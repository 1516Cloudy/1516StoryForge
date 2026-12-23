//! Job history deletion must not remove generated assets or race the worker.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use storyforge::{app, jobs, models::*, AppState};
use tokio::sync::Notify;
use tower::ServiceExt;

#[derive(Clone, Default)]
struct MockState {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
    hold_first: bool,
}

async fn chat(State(state): State<MockState>) -> Json<Value> {
    let index = state.calls.fetch_add(1, Ordering::SeqCst);
    state.started.notify_one();
    if index == 0 && state.hold_first {
        state.release.notified().await;
    }
    // The fixture already has a character; an empty extraction is valid.
    Json(json!({"choices":[{"message":{"content":"{\"characters\":[]}"}}]}))
}

struct Mock {
    state: MockState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    state: AppState,
    router: Router,
    project: Project,
    mock: Mock,
}

impl Fixture {
    async fn new(hold_first: bool) -> Self {
        let mock_state = MockState {
            hold_first,
            ..MockState::default()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mock_app = Router::new()
            .route("/v1/chat/completions", post(chat))
            .with_state(mock_state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let project = Project {
            id: "project".into(),
            title: "任务删除测试".into(),
            author: String::new(),
            description: String::new(),
            style: "电影写实".into(),
            aspect_ratio: "9:16".into(),
            created_at: now(),
            updated_at: now(),
        };
        let character = Character {
            id: "character".into(),
            project_id: project.id.clone(),
            name: "沈知微".into(),
            aliases: vec![],
            description: "钟表师".into(),
            appearance: "黑色齐肩短发".into(),
            voice: "清亮".into(),
            wardrobe: "米白针织衫".into(),
            reference_image_url: Some("/media/reference.png".into()),
            seed: 42,
            locked: true,
            version: 1,
        };
        let chapter = Chapter {
            id: "chapter".into(),
            project_id: project.id.clone(),
            number: 1,
            title: "第一章".into(),
            content: "沈知微打开一封信。".into(),
            summary: "收到来信".into(),
            status: "video_ready".into(),
            script: Some(Storyboard {
                title: "第一章".into(),
                summary: "收到来信".into(),
                shots: vec![Shot {
                    id: "shot".into(),
                    number: 1,
                    description: "沈知微拆信".into(),
                    dialogue: String::new(),
                    narration: String::new(),
                    camera: "中景".into(),
                    duration_seconds: 5,
                    character_ids: vec![character.id.clone()],
                    image_prompt: "Open a letter".into(),
                    video_prompt: "Open a letter".into(),
                    image_url: Some("/media/shot.png".into()),
                    video_url: Some("/media/shot.mp4".into()),
                }],
            }),
            video_url: Some("/media/chapter.mp4".into()),
        };
        let provider = Provider {
            id: "provider".into(),
            name: "本地删除测试模型".into(),
            kind: "text".into(),
            base_url,
            api_key: "local-fixture-key".into(),
            model: "fixture".into(),
            enabled: true,
            config: json!({}),
        };
        state.db.put("projects", &project.id, &project).unwrap();
        state
            .db
            .put("characters", &character.id, &character)
            .unwrap();
        state.db.put("chapters", &chapter.id, &chapter).unwrap();
        state.db.put("providers", &provider.id, &provider).unwrap();
        for name in ["reference.png", "shot.png", "shot.mp4", "chapter.mp4"] {
            std::fs::write(directory.path().join("media").join(name), name.as_bytes()).unwrap();
        }
        let router = app(state.clone());
        Self {
            directory,
            state,
            router,
            project,
            mock: Mock {
                state: mock_state,
                task,
            },
        }
    }

    fn job(&self, status: &str) -> Job {
        Job {
            id: new_id(),
            project_id: self.project.id.clone(),
            chapter_id: Some("chapter".into()),
            kind: "videos".into(),
            status: status.into(),
            progress: 70,
            message: "测试任务".into(),
            error: None,
            created_at: now(),
            updated_at: now(),
            provider_id: Some("provider".into()),
            payload: json!({"remote_videos":{"shot":{"id":"remote-fixture"}}}),
        }
    }

    fn assets(&self) -> Vec<Vec<Value>> {
        ["projects", "chapters", "characters", "providers"]
            .into_iter()
            .map(|kind| self.state.db.list::<Value>(kind).unwrap())
            .collect()
    }

    async fn enqueue_characters(&self) -> String {
        let (status, body) = api(
            &self.router,
            "POST",
            "/api/jobs",
            json!({"project_id":self.project.id,"kind":"characters","provider_id":"provider"}),
        )
        .await;
        assert!(status.is_success(), "{body}");
        body["id"].as_str().unwrap().to_owned()
    }
}

async fn api(router: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn completed(state: &AppState, id: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let job: Job = state.db.get("jobs", id).unwrap();
            if matches!(job.status.as_str(), "completed" | "failed" | "cancelled") {
                assert_eq!(job.status, "completed", "{job:?}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("worker did not finish the surviving task");
}

#[tokio::test]
async fn deleting_queued_and_finished_history_preserves_all_generated_assets() {
    let fixture = Fixture::new(false).await;
    let before = fixture.assets();
    for status in ["queued", "completed", "succeeded", "failed", "cancelled"] {
        let job = fixture.job(status);
        fixture.state.db.put("jobs", &job.id, &job).unwrap();
        let (response, body) = api(
            &fixture.router,
            "DELETE",
            &format!("/api/jobs/{}", job.id),
            Value::Null,
        )
        .await;
        assert_eq!(response, StatusCode::OK, "{status}: {body}");
        assert_eq!(body, json!({"ok":true}));
        assert_eq!(
            fixture.state.db.get::<Job>("jobs", &job.id).unwrap_err().0,
            StatusCode::NOT_FOUND
        );
        let (retry, _) = api(
            &fixture.router,
            "POST",
            &format!("/api/jobs/{}/retry", job.id),
            json!({}),
        )
        .await;
        assert_eq!(retry, StatusCode::NOT_FOUND);
    }
    assert!(fixture.state.db.list::<Job>("jobs").unwrap().is_empty());
    assert_eq!(fixture.assets(), before);
    for name in ["reference.png", "shot.png", "shot.mp4", "chapter.mp4"] {
        assert_eq!(
            std::fs::read(fixture.directory.path().join("media").join(name)).unwrap(),
            name.as_bytes()
        );
    }
    assert_eq!(fixture.mock.state.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn deleting_running_or_unknown_status_is_rejected_and_missing_is_404() {
    let fixture = Fixture::new(false).await;
    for status in ["running", "unknown"] {
        let job = fixture.job(status);
        fixture.state.db.put("jobs", &job.id, &job).unwrap();
        let (response, body) = api(
            &fixture.router,
            "DELETE",
            &format!("/api/jobs/{}", job.id),
            Value::Null,
        )
        .await;
        assert_eq!(response, StatusCode::CONFLICT, "{body}");
        let remaining: Job = fixture.state.db.get("jobs", &job.id).unwrap();
        assert_eq!(serde_json::to_value(remaining).unwrap(), json!(job));
    }
    let (response, _) = api(&fixture.router, "DELETE", "/api/jobs/missing", Value::Null).await;
    assert_eq!(response, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn worker_skips_deleted_queued_job_and_runs_the_next_job() {
    let fixture = Fixture::new(false).await;
    let removed = fixture.enqueue_characters().await;
    let (status, _) = api(
        &fixture.router,
        "DELETE",
        &format!("/api/jobs/{removed}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let surviving = fixture.enqueue_characters().await;
    jobs::start_worker(fixture.state.clone());
    completed(&fixture.state, &surviving).await;
    assert_eq!(fixture.mock.state.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.state.db.list::<Job>("jobs").unwrap().len(), 1);
    assert!(fixture.state.db.get::<Job>("jobs", &removed).is_err());
}

#[tokio::test]
async fn deleting_cancelled_inflight_job_does_not_resurrect_it_or_block_the_worker() {
    let fixture = Fixture::new(true).await;
    let before = fixture.assets();
    let removed = fixture.enqueue_characters().await;
    jobs::start_worker(fixture.state.clone());
    tokio::time::timeout(
        Duration::from_secs(10),
        fixture.mock.state.started.notified(),
    )
    .await
    .expect("model request did not start");
    let (running, _) = api(
        &fixture.router,
        "DELETE",
        &format!("/api/jobs/{removed}"),
        Value::Null,
    )
    .await;
    assert_eq!(running, StatusCode::CONFLICT);
    let (cancelled, _) = api(
        &fixture.router,
        "POST",
        &format!("/api/jobs/{removed}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(cancelled, StatusCode::OK);
    let (deleted, _) = api(
        &fixture.router,
        "DELETE",
        &format!("/api/jobs/{removed}"),
        Value::Null,
    )
    .await;
    assert_eq!(deleted, StatusCode::OK);
    let surviving = fixture.enqueue_characters().await;
    fixture.mock.state.release.notify_one();
    completed(&fixture.state, &surviving).await;
    assert_eq!(fixture.mock.state.calls.load(Ordering::SeqCst), 2);
    assert!(fixture.state.db.get::<Job>("jobs", &removed).is_err());
    assert_eq!(fixture.state.db.list::<Job>("jobs").unwrap().len(), 1);
    assert_eq!(fixture.assets(), before);
}
