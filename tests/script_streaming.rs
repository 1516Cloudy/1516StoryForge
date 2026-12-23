//! Real queue coverage for streamed scripts, progress, and cancellation safety.
use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures_util::stream;
use serde_json::{json, Value};
use storyforge::{app, jobs, models::*, AppState};
use tokio::sync::Notify;
use tower::ServiceExt;

const CHARACTER_ID: &str = "locked-character";
const FIRST_CHARS: usize = 30;

#[derive(Clone, Default)]
struct MockState {
    requests: Arc<Mutex<Vec<Value>>>,
    release_first: Arc<Notify>,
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

fn generated_storyboard() -> Value {
    json!({
        "title":"流式来信", "summary":"沈知微在钟表铺收到一封陌生来信。",
        "shots":[{
            "number":1, "description":"沈知微站在钟表铺门口拆开来信。",
            "dialogue":"沈知微：谁寄来的？", "narration":"", "camera":"中景，缓慢推进",
            "duration_seconds":5, "character_ids":[CHARACTER_ID],
            "image_prompt":"A clockmaker opening a letter at her workshop entrance.",
            "video_prompt":"Slowly push in as the clockmaker opens the envelope."
        }]
    })
}

fn delta(content: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"choices":[{"index":0,"delta":{"content":content},"finish_reason":null}]})
    )
}

async fn chat(
    State(state): State<MockState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(
        headers[header::AUTHORIZATION],
        "Bearer local-stream-fixture"
    );
    let hold = {
        let mut requests = state.requests.lock().unwrap();
        let first = requests.is_empty();
        requests.push(body);
        first
    };
    let content = generated_storyboard().to_string();
    let first: String = content.chars().take(FIRST_CHARS).collect();
    let rest: String = content.chars().skip(FIRST_CHARS).collect();
    let chunks = VecDeque::from([
        format!(": keepalive\n\n{}", delta(&first)),
        delta(&rest),
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into(),
    ]);
    let output = stream::unfold(
        (chunks, 0, hold, state.release_first),
        |(mut chunks, index, hold, release)| async move {
            let chunk = chunks.pop_front()?;
            if hold && index == 1 {
                release.notified().await;
            }
            Some((
                Ok::<Bytes, Infallible>(Bytes::from(chunk)),
                (chunks, index + 1, hold, release),
            ))
        },
    );
    (
        [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
        Body::from_stream(output),
    )
        .into_response()
}

struct Fixture {
    directory: tempfile::TempDir,
    state: AppState,
    router: Router,
    mock: Mock,
    original_chapter: Chapter,
    character: Character,
}

impl Fixture {
    async fn new(existing_assets: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let mock_state = MockState::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mock_app = Router::new()
            .route("/v1/chat/completions", post(chat))
            .with_state(mock_state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });
        let project = Project {
            id: "project".into(),
            title: "雾都来信".into(),
            author: "测试作者".into(),
            description: String::new(),
            style: "电影写实".into(),
            aspect_ratio: "9:16".into(),
            created_at: now(),
            updated_at: now(),
        };
        let character = Character {
            id: CHARACTER_ID.into(),
            project_id: project.id.clone(),
            name: "沈知微".into(),
            aliases: vec!["知微".into()],
            description: "年轻钟表师".into(),
            appearance: "黑色齐肩短发，左眼下有一颗浅痣".into(),
            voice: "清亮平静".into(),
            wardrobe: "米白针织衫与深灰长裙".into(),
            reference_image_url: Some("/media/reference.png".into()),
            seed: 927,
            locked: true,
            version: 3,
        };
        let mut chapter = Chapter {
            id: "chapter".into(),
            project_id: project.id.clone(),
            number: 1,
            title: "第一章 雾中的来信".into(),
            content: "沈知微是年轻钟表师，她在钟表铺门口收到一封陌生来信。".into(),
            summary: String::new(),
            status: "imported".into(),
            script: None,
            video_url: None,
        };
        if existing_assets {
            let mut old: Storyboard = serde_json::from_value(generated_storyboard()).unwrap();
            old.title = "已确认的旧分镜".into();
            old.summary = "原有剧情梗概".into();
            old.shots[0].id = "existing-shot".into();
            old.shots[0].image_url = Some("/media/shot.png".into());
            old.shots[0].video_url = Some("/media/shot.mp4".into());
            chapter.summary = old.summary.clone();
            chapter.script = Some(old);
            chapter.video_url = Some("/media/chapter.mp4".into());
            chapter.status = "video_ready".into();
        }
        let next_chapter = Chapter {
            id: "next-chapter".into(),
            number: 2,
            title: "第二章".into(),
            summary: String::new(),
            status: "imported".into(),
            script: None,
            video_url: None,
            ..chapter.clone()
        };
        let provider = Provider {
            id: "provider".into(),
            name: "本地流式测试".into(),
            kind: "text".into(),
            base_url,
            api_key: "local-stream-fixture".into(),
            model: "fixture-model".into(),
            enabled: true,
            config: json!({"max_retries":0}),
        };
        state.db.put("projects", &project.id, &project).unwrap();
        state
            .db
            .put("characters", &character.id, &character)
            .unwrap();
        state.db.put("chapters", &chapter.id, &chapter).unwrap();
        state
            .db
            .put("chapters", &next_chapter.id, &next_chapter)
            .unwrap();
        state.db.put("providers", &provider.id, &provider).unwrap();
        for name in ["reference.png", "shot.png", "shot.mp4", "chapter.mp4"] {
            std::fs::write(directory.path().join("media").join(name), name.as_bytes()).unwrap();
        }
        let router = app(state.clone());
        jobs::start_worker(state.clone());
        Self {
            directory,
            state,
            router,
            mock: Mock {
                state: mock_state,
                task,
            },
            original_chapter: chapter,
            character,
        }
    }

    async fn enqueue(&self, chapter_id: &str) -> String {
        let (status, result) = api(
            &self.router,
            "/api/jobs",
            json!({"project_id":"project","chapter_id":chapter_id,"kind":"script","provider_id":"provider"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        result["id"].as_str().unwrap().into()
    }

    fn assert_assets_unchanged(&self) {
        let chapter: Chapter = self.state.db.get("chapters", "chapter").unwrap();
        assert_eq!(json!(chapter), json!(self.original_chapter));
        let character: Character = self.state.db.get("characters", CHARACTER_ID).unwrap();
        assert_eq!(json!(character), json!(self.character));
        for name in ["reference.png", "shot.png", "shot.mp4", "chapter.mp4"] {
            assert_eq!(
                std::fs::read(self.directory.path().join("media").join(name)).unwrap(),
                name.as_bytes()
            );
        }
    }
}

async fn api(router: &Router, path: &str, value: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(value.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn wait_for_job(state: &AppState, id: &str, predicate: impl Fn(&Job) -> bool) -> Job {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let job: Job = state.db.get("jobs", id).unwrap();
            if predicate(&job) {
                return job;
            }
            assert_ne!(job.status, "failed", "script failed: {job:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker did not reach the expected stream stage")
}

#[tokio::test]
async fn streamed_script_reports_progress_and_preserves_locked_identity() {
    let fixture = Fixture::new(false).await;
    let id = fixture.enqueue("chapter").await;
    let running = wait_for_job(&fixture.state, &id, |job| {
        job.status == "running" && job.message.contains("已收到")
    })
    .await;
    assert_eq!(
        running.message,
        format!("正在接收章节分镜，已收到 {FIRST_CHARS} 字符")
    );
    assert_eq!(running.progress, 15);
    fixture.assert_assets_unchanged();
    {
        let requests = fixture.mock.state.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["stream"], true);
        let user = requests[0]["messages"][1]["content"].as_str().unwrap();
        let identities = user
            .split_once("锁定的角色档案：")
            .unwrap()
            .1
            .split_once("\n章节：")
            .unwrap()
            .0;
        let identities: Value = serde_json::from_str(identities).unwrap();
        let identity = &identities[0];
        assert_eq!(identity["id"], CHARACTER_ID);
        assert_eq!(identity["name"], fixture.character.name);
        assert_eq!(identity["description"], fixture.character.description);
        assert_eq!(identity["appearance"], fixture.character.appearance);
        assert_eq!(identity["wardrobe"], fixture.character.wardrobe);
        assert_eq!(identity["voice"], fixture.character.voice);
        assert!(identity.get("reference_image_url").is_none());
        assert!(identity.get("seed").is_none());
    }
    fixture.mock.state.release_first.notify_one();
    let done = wait_for_job(&fixture.state, &id, |job| job.status == "completed").await;
    assert_eq!(done.progress, 100);
    let chapter: Chapter = fixture.state.db.get("chapters", "chapter").unwrap();
    assert_eq!(chapter.status, "script_ready");
    let board = chapter.script.unwrap();
    assert_eq!(board.title, "流式来信");
    assert_eq!(board.shots.len(), 1);
    assert_eq!(board.shots[0].character_ids, [CHARACTER_ID]);
    assert!(board.shots[0].image_url.is_none());
    assert!(board.shots[0].video_url.is_none());
    let character: Character = fixture.state.db.get("characters", CHARACTER_ID).unwrap();
    assert_eq!(json!(character), json!(fixture.character));
}

#[tokio::test]
async fn cancelling_partial_script_keeps_existing_storyboard_and_media() {
    let fixture = Fixture::new(true).await;
    let id = fixture.enqueue("chapter").await;
    wait_for_job(&fixture.state, &id, |job| {
        job.status == "running" && job.message.contains("已收到")
    })
    .await;
    fixture.assert_assets_unchanged();
    let (status, cancelled) = api(
        &fixture.router,
        &format!("/api/jobs/{id}/cancel"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["status"], "cancelled");
    fixture.mock.state.release_first.notify_one();
    // A subsequent job completing proves the worker moved past the cancelled
    // stream, including the race where its remaining output arrives immediately.
    let next = fixture.enqueue("next-chapter").await;
    wait_for_job(&fixture.state, &next, |job| job.status == "completed").await;
    let cancelled: Job = fixture.state.db.get("jobs", &id).unwrap();
    assert_eq!(cancelled.status, "cancelled");
    fixture.assert_assets_unchanged();
    assert_eq!(fixture.mock.state.requests.lock().unwrap().len(), 2);
}
