//! Same-project jobs run in insertion order and use preceding jobs' completed inputs.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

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
struct ImageMock {
    requests: Arc<Mutex<Vec<Value>>>,
    release_first: Arc<Notify>,
    hold_first: bool,
    fail_first: bool,
}

async fn image(
    State(mock): State<ImageMock>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let index = {
        let mut requests = mock.requests.lock().unwrap();
        let index = requests.len();
        requests.push(body);
        index
    };
    if index == 0 && mock.hold_first {
        mock.release_first.notified().await;
    }
    if index == 0 && mock.fail_first {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":{"message":"fixture image generation failed"}})),
        );
    }
    (
        StatusCode::OK,
        Json(json!({"data":[{"url":format!("https://images.example/portrait-{index}.png")}]})),
    )
}

struct Fixture {
    _directory: tempfile::TempDir,
    state: AppState,
    router: Router,
    mock: ImageMock,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(hold_first: bool, fail_first: bool) -> Self {
        let mock = ImageMock {
            hold_first,
            fail_first,
            ..ImageMock::default()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server_app = Router::new()
            .route("/v1/images/generations", post(image))
            .with_state(mock.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, server_app).await.unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let project = Project {
            id: "project".into(),
            title: "排队生成角色".into(),
            author: String::new(),
            description: String::new(),
            style: "电影写实".into(),
            aspect_ratio: "9:16".into(),
            created_at: now(),
            updated_at: now(),
        };
        state.db.put("projects", &project.id, &project).unwrap();
        for (id, name) in [("first", "沈知微"), ("second", "顾怀川")] {
            let character = Character {
                id: id.into(),
                project_id: project.id.clone(),
                name: name.into(),
                aliases: vec![],
                description: "钟表师".into(),
                appearance: "黑色短发".into(),
                voice: String::new(),
                wardrobe: "黑色外套".into(),
                reference_image_url: None,
                seed: 42,
                locked: false,
                version: 1,
            };
            state
                .db
                .put("characters", &character.id, &character)
                .unwrap();
        }
        let provider = Provider {
            id: "image-provider".into(),
            name: "队列测试图像模型".into(),
            kind: "image".into(),
            base_url,
            api_key: String::new(),
            model: "fixture-image".into(),
            enabled: true,
            config: json!({}),
        };
        state.db.put("providers", &provider.id, &provider).unwrap();
        let router = app(state.clone());
        Self {
            _directory: directory,
            state,
            router,
            mock,
            server,
        }
    }

    async fn enqueue(&self, character: &str) -> Job {
        let body = success(
            &self.router,
            "/api/jobs",
            json!({
                "project_id":"project","kind":"portrait",
                "provider_id":"image-provider","character_id":character
            }),
        )
        .await;
        assert_eq!(body["status"], "queued");
        self.state
            .db
            .get("jobs", body["id"].as_str().unwrap())
            .unwrap()
    }

    async fn ended(&self, id: &str) -> Job {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let job: Job = self.state.db.get("jobs", id).unwrap();
                if !matches!(job.status.as_str(), "queued" | "running") {
                    return job;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("job did not finish: {id}"))
    }

    async fn requested(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.mock.requests.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("mock did not receive the expected image request");
    }

    fn character(&self, id: &str) -> Character {
        self.state.db.get("characters", id).unwrap()
    }
}

async fn success(router: &Router, path: &str, body: Value) -> Value {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(status.is_success(), "{path} returned {status}: {body}");
    body
}

#[tokio::test]
async fn same_project_portraits_run_fifo_and_later_jobs_use_updated_character_inputs() {
    let f = Fixture::new(true, false).await;
    let mut first = f.enqueue("first").await;
    let mut second = f.enqueue("second").await;
    // Clock adjustment must not reorder durable queue insertion.
    first.created_at = "2030-01-01T00:00:00Z".into();
    second.created_at = "2020-01-01T00:00:00Z".into();
    f.state.db.put("jobs", &first.id, &first).unwrap();
    f.state.db.put("jobs", &second.id, &second).unwrap();
    jobs::start_worker(f.state.clone());
    f.requested(1).await;
    let running: Job = f.state.db.get("jobs", &first.id).unwrap();
    let queued: Job = f.state.db.get("jobs", &second.id).unwrap();
    assert_eq!(running.status, "running");
    assert_eq!(queued.status, "queued");
    assert!(f.mock.requests.lock().unwrap()[0]["prompt"]
        .as_str()
        .unwrap()
        .contains("沈知微"));
    f.mock.release_first.notify_one();
    assert_eq!(f.ended(&first.id).await.status, "completed");
    let completed = f.ended(&second.id).await;
    assert_eq!(completed.status, "completed", "{completed:?}");
    assert_eq!(f.character("first").version, 2);
    assert_eq!(f.character("second").version, 2);
    assert_eq!(
        f.character("first").reference_image_url.as_deref(),
        Some("https://images.example/portrait-0.png")
    );
    assert_eq!(
        f.character("second").reference_image_url.as_deref(),
        Some("https://images.example/portrait-1.png")
    );
    assert_eq!(f.mock.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn failed_first_job_does_not_block_the_next_job_in_the_same_project() {
    let f = Fixture::new(false, true).await;
    let first = f.enqueue("first").await;
    let second = f.enqueue("second").await;
    jobs::start_worker(f.state.clone());
    let failed = f.ended(&first.id).await;
    assert_eq!(failed.status, "failed");
    let completed = f.ended(&second.id).await;
    assert_eq!(completed.status, "completed", "{completed:?}");
    assert_eq!(f.character("first").reference_image_url, None);
    assert_eq!(f.character("second").version, 2);
    assert_eq!(f.mock.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cancelling_a_running_job_allows_the_next_same_project_job_to_finish() {
    let f = Fixture::new(true, false).await;
    let first = f.enqueue("first").await;
    jobs::start_worker(f.state.clone());
    f.requested(1).await;
    let second = f.enqueue("second").await;
    success(
        &f.router,
        &format!("/api/jobs/{}/cancel", first.id),
        json!({}),
    )
    .await;
    let completed = f.ended(&second.id).await;
    assert_eq!(completed.status, "completed", "{completed:?}");
    f.mock.release_first.notify_one();
    assert_eq!(f.ended(&first.id).await.status, "cancelled");
    assert_eq!(f.character("first").reference_image_url, None);
    assert_eq!(f.character("first").version, 1);
    assert_eq!(f.character("second").version, 2);
    assert_eq!(f.mock.requests.lock().unwrap().len(), 2);
}
