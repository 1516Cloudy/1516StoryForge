//! Exercises the actual queue and HTTP adapters against an in-process third-party server.
//! Media URLs are protocol fixtures; no generated video or external account is required.
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use storyforge::{app, jobs, models::*, AppState};
use tower::ServiceExt;

#[derive(Clone)]
struct MockState {
    base_url: String,
    character_id: Arc<Mutex<String>>,
    image_requests: Arc<Mutex<Vec<Value>>>,
    video_requests: Arc<Mutex<Vec<Value>>>,
    submits: Arc<AtomicUsize>,
    stall_video: Arc<AtomicBool>,
    wrong_auth: Arc<AtomicBool>,
}

struct MockServer {
    state: MockState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn observe_auth(state: &MockState, headers: &HeaderMap) {
    if headers.get("authorization").and_then(|s| s.to_str().ok())
        != Some("Bearer integration-secret")
    {
        state.wrong_auth.store(true, Ordering::SeqCst);
    }
}

async fn mock_chat(
    State(state): State<MockState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    observe_auth(&state, &headers);
    let system = body["messages"][0]["content"].as_str().unwrap_or_default();
    let result = if system.contains("角色设计师") {
        json!({"characters":[{
            "name":"沈知微", "aliases":["知微"], "description":"年轻钟表师",
            "appearance":"二十六岁，黑色齐肩短发，左眼下有浅痣", "voice":"清亮平静", "wardrobe":"米白针织衫与深灰长裙"
        }]})
    } else {
        json!({"title":"雾中的来信", "summary":"钟表师收到陌生来信。", "shots":[{
            "number":1, "description":"沈知微站在钟表铺门口拆开信封。", "dialogue":"沈知微：谁寄来的？", "narration":"",
            "camera":"中景，缓慢推进", "duration_seconds":5,
            "character_ids":[state.character_id.lock().unwrap().clone()],
            "image_prompt":"A clockmaker opening a letter at her workshop entrance.",
            "video_prompt":"Slowly push in as the clockmaker opens the envelope."
        }]})
    };
    Json(json!({"choices":[{"message":{"content":result.to_string()}}]}))
}

async fn mock_image(
    State(state): State<MockState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    observe_auth(&state, &headers);
    let mut requests = state.image_requests.lock().unwrap();
    requests.push(body);
    Json(json!({"data":[{"url":format!("{}/generated-{}.png", state.base_url, requests.len())}]}))
}

async fn mock_video(
    State(state): State<MockState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    observe_auth(&state, &headers);
    state.video_requests.lock().unwrap().push(body);
    let number = state.submits.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({"id":format!("remote-{number}"), "status":"queued"}))
}

async fn mock_poll(
    State(state): State<MockState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Json<Value> {
    observe_auth(&state, &headers);
    if state.stall_video.load(Ordering::SeqCst) {
        Json(json!({"id":id,"status":"processing"}))
    } else {
        Json(
            json!({"id":id,"status":"completed","video_url":format!("{}/{}.mp4",state.base_url,id)}),
        )
    }
}

async fn mock_server() -> MockServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let state = MockState {
        base_url: format!("http://{}", listener.local_addr().unwrap()),
        character_id: Arc::new(Mutex::new(String::new())),
        image_requests: Arc::new(Mutex::new(Vec::new())),
        video_requests: Arc::new(Mutex::new(Vec::new())),
        submits: Arc::new(AtomicUsize::new(0)),
        stall_video: Arc::new(AtomicBool::new(false)),
        wrong_auth: Arc::new(AtomicBool::new(false)),
    };
    let router = Router::new()
        .route("/v1/chat/completions", post(mock_chat))
        .route("/v1/images/generations", post(mock_image))
        .route("/v1/videos", post(mock_video))
        .route("/v1/videos/{id}", get(mock_poll))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    MockServer { state, task }
}

async fn request(router: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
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
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let result: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("invalid JSON response: {}", String::from_utf8_lossy(&bytes)));
    (status, result)
}

async fn success(router: &Router, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(router, method, path, body).await;
    assert!(status.is_success(), "{method} {path} => {status}: {value}");
    value
}

async fn wait_for_job(state: &AppState, id: &str, predicate: impl Fn(&Job) -> bool) -> Job {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let job: Job = state.db.get("jobs", id).unwrap();
            if predicate(&job) {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let job: Job = state.db.get("jobs", id).unwrap();
        panic!("job timed out: {job:?}")
    })
}

async fn completed(state: &AppState, id: &str) -> Job {
    let job = wait_for_job(state, id, |j| {
        matches!(j.status.as_str(), "completed" | "failed" | "cancelled")
    })
    .await;
    assert_eq!(job.status, "completed", "job failed: {job:?}");
    job
}

async fn enqueue(router: &Router, state: &AppState, body: Value) -> Job {
    let value = success(router, "POST", "/api/jobs", body).await;
    completed(state, value["id"].as_str().unwrap()).await
}

async fn add_providers(router: &Router, server: &MockServer) {
    for kind in ["text", "image", "video"] {
        let value = success(router,"POST","/api/providers",json!({
            "name":format!("integration-{kind}"), "kind":kind, "base_url":format!("{}/v1",server.state.base_url),
            "api_key":"integration-secret", "model":format!("mock-{kind}"), "enabled":true,
            "config":{"reference_mode":"images","supports_seed":true,"poll_interval_seconds":1}
        })).await;
        assert!(
            value.get("api_key").is_none(),
            "provider response exposed its credential"
        );
        assert_eq!(value["has_api_key"], true);
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    state: AppState,
    router: Router,
    server: MockServer,
    project_id: String,
    chapter_id: String,
    character_id: String,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let router = app(state.clone());
        let server = mock_server().await;
        add_providers(&router, &server).await;
        jobs::start_worker(state.clone());
        let imported = success(&router,"POST","/api/projects/import",json!({
            "title":"雾都来信", "content":"第一章 雾中的来信\n沈知微是年轻钟表师，她收到一封奇怪的来信。"
        })).await;
        let project_id = imported["project"]["id"].as_str().unwrap().to_owned();
        let chapter_id = imported["chapters"][0]["id"].as_str().unwrap().to_owned();
        enqueue(
            &router,
            &state,
            json!({"project_id":project_id,"kind":"characters"}),
        )
        .await;
        let detail = success(
            &router,
            "GET",
            &format!("/api/projects/{project_id}"),
            Value::Null,
        )
        .await;
        let character_id = detail["characters"][0]["id"].as_str().unwrap().to_owned();
        *server.state.character_id.lock().unwrap() = character_id.clone();
        Self {
            _directory: directory,
            state,
            router,
            server,
            project_id,
            chapter_id,
            character_id,
        }
    }

    async fn generate_script(&self) {
        success(
            &self.router,
            "PUT",
            &format!("/api/characters/{}", self.character_id),
            json!({"locked":true}),
        )
        .await;
        enqueue(
            &self.router,
            &self.state,
            json!({"project_id":self.project_id,"chapter_id":self.chapter_id,"kind":"script"}),
        )
        .await;
    }

    async fn set_reference(&self) {
        success(&self.router,"PUT",&format!("/api/characters/{}",self.character_id),json!({
            "locked":false,"reference_image_url":format!("{}/reference.png",self.server.state.base_url)
        })).await;
        success(
            &self.router,
            "PUT",
            &format!("/api/characters/{}", self.character_id),
            json!({"locked":true}),
        )
        .await;
    }

    async fn generate_images(&self) {
        enqueue(
            &self.router,
            &self.state,
            json!({"project_id":self.project_id,"chapter_id":self.chapter_id,"kind":"images"}),
        )
        .await;
    }

    async fn pending_video(&self) -> Job {
        self.server.state.stall_video.store(true, Ordering::SeqCst);
        let value = success(
            &self.router,
            "POST",
            "/api/jobs",
            json!({"project_id":self.project_id,"chapter_id":self.chapter_id,"kind":"videos"}),
        )
        .await;
        wait_for_job(&self.state, value["id"].as_str().unwrap(), |j| {
            j.payload["remote_videos"]
                .as_object()
                .is_some_and(|r| !r.is_empty())
        })
        .await
    }
}

#[tokio::test]
async fn portrait_generates_one_turnaround_sheet_with_the_character_identity() {
    let fixture = Fixture::new().await;
    success(
        &fixture.router,
        "PUT",
        &format!("/api/projects/{}", fixture.project_id),
        json!({"style":"细腻水彩写实"}),
    )
    .await;
    success(
        &fixture.router,
        "PUT",
        &format!("/api/characters/{}", fixture.character_id),
        json!({"seed":123456789}),
    )
    .await;
    let before: Character = fixture
        .state
        .db
        .get("characters", &fixture.character_id)
        .unwrap();
    enqueue(
        &fixture.router,
        &fixture.state,
        json!({"project_id":fixture.project_id,"character_id":fixture.character_id,"kind":"portrait"}),
    )
    .await;
    let character: Character = fixture
        .state
        .db
        .get("characters", &fixture.character_id)
        .unwrap();
    assert_eq!(character.version, before.version + 1);
    assert!(
        !character.locked,
        "the turnaround must remain available for review"
    );
    assert!(character
        .reference_image_url
        .as_deref()
        .is_some_and(|url| url.contains("generated-1.png")));
    let requests = fixture.server.state.image_requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "a turnaround is one image request");
    let request = &requests[0];
    let prompt = request["prompt"].as_str().unwrap();
    assert!(prompt.contains("THREE full-body views of the SAME person"));
    for view in ["FRONT view", "SIDE PROFILE view", "BACK view"] {
        assert!(prompt.contains(view), "turnaround is missing {view}");
    }
    for design in [
        "细腻水彩写实",
        &fixture.character_id,
        &before.appearance,
        &before.wardrobe,
        "same scale",
        "same ground line",
        "No close-ups",
    ] {
        assert!(
            prompt.contains(design),
            "missing character design: {design}"
        );
    }
    assert_eq!(request["seed"], 123456789);
    assert_eq!(request["n"], 1);
    assert!(!fixture.server.state.wrong_auth.load(Ordering::SeqCst));
}

#[tokio::test]
async fn novel_to_cast_script_images_and_video_preserves_identity_context() {
    let fixture = Fixture::new().await;
    let (status, _) = request(
        &fixture.router,
        "POST",
        "/api/jobs",
        json!({
            "project_id":fixture.project_id,"chapter_id":fixture.chapter_id,"kind":"script"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unlocked cast must block scripts"
    );
    fixture.generate_script().await;
    let (status, _) = request(
        &fixture.router,
        "POST",
        "/api/jobs",
        json!({
            "project_id":fixture.project_id,"chapter_id":fixture.chapter_id,"kind":"images"
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a locked cast without reference images must block media"
    );
    fixture.set_reference().await;
    fixture.generate_images().await;
    enqueue(
        &fixture.router,
        &fixture.state,
        json!({"project_id":fixture.project_id,"chapter_id":fixture.chapter_id,"kind":"videos"}),
    )
    .await;
    let chapter: Chapter = fixture
        .state
        .db
        .get("chapters", &fixture.chapter_id)
        .unwrap();
    assert_eq!(chapter.status, "video_ready");
    let shot = &chapter.script.unwrap().shots[0];
    assert!(shot.image_url.as_ref().unwrap().contains("generated-1.png"));
    assert!(shot.video_url.as_ref().unwrap().contains("remote-1.mp4"));
    let image_requests = fixture.server.state.image_requests.lock().unwrap();
    let image = &image_requests[0];
    assert!(image["prompt"]
        .as_str()
        .unwrap()
        .contains(&fixture.character_id));
    assert!(image["prompt"].as_str().unwrap().contains("黑色齐肩短发"));
    assert_eq!(
        image["reference_images"][0],
        format!("{}/reference.png", fixture.server.state.base_url)
    );
    let video_requests = fixture.server.state.video_requests.lock().unwrap();
    assert_eq!(
        video_requests[0]["image_url"],
        *shot.image_url.as_ref().unwrap()
    );
    assert_eq!(
        video_requests[0]["reference_images"],
        image["reference_images"]
    );
    for (kind, request) in [("image", image), ("video", &video_requests[0])] {
        let prompt = request["prompt"].as_str().unwrap();
        assert!(
            prompt.contains("multiple views of ONE person"),
            "{kind} generation must treat turnaround views as one identity"
        );
        assert!(
            prompt.contains("Do not reproduce the sheet layout or duplicate that character"),
            "{kind} generation must not copy the turnaround layout"
        );
        assert!(prompt.contains("Render only the shot's cast and scene"));
    }
    assert_eq!(video_requests[0]["seed"], image["seed"]);
    assert!(!fixture.server.state.wrong_auth.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancelled_video_retries_the_persisted_remote_id_without_second_submission() {
    let fixture = Fixture::new().await;
    fixture.generate_script().await;
    fixture.set_reference().await;
    fixture.generate_images().await;
    let pending = fixture.pending_video().await;
    success(
        &fixture.router,
        "POST",
        &format!("/api/jobs/{}/cancel", pending.id),
        json!({}),
    )
    .await;
    fixture
        .server
        .state
        .stall_video
        .store(false, Ordering::SeqCst);
    let retried = success(
        &fixture.router,
        "POST",
        &format!("/api/jobs/{}/retry", pending.id),
        json!({}),
    )
    .await;
    completed(&fixture.state, retried["id"].as_str().unwrap()).await;
    assert_eq!(
        fixture.server.state.submits.load(Ordering::SeqCst),
        1,
        "retry submitted a second billed video"
    );
    let original: Job = fixture.state.db.get("jobs", &pending.id).unwrap();
    assert_eq!(original.status, "cancelled");
}

#[tokio::test]
async fn retry_rejects_remote_video_when_its_first_frame_changed() {
    let fixture = Fixture::new().await;
    fixture.generate_script().await;
    fixture.set_reference().await;
    fixture.generate_images().await;
    let pending = fixture.pending_video().await;
    success(
        &fixture.router,
        "POST",
        &format!("/api/jobs/{}/cancel", pending.id),
        json!({}),
    )
    .await;
    // Replacing a first frame can also happen when an expired media URL is refreshed.
    // Keep the shot ID and all narrative fields, so only its video input changes.
    let mut chapter: Chapter = fixture
        .state
        .db
        .get("chapters", &fixture.chapter_id)
        .unwrap();
    chapter.script.as_mut().unwrap().shots[0].image_url =
        Some(format!("{}/replacement.png", fixture.server.state.base_url));
    fixture
        .state
        .db
        .put("chapters", &chapter.id, &chapter)
        .unwrap();
    let (status, body) = request(
        &fixture.router,
        "POST",
        &format!("/api/jobs/{}/retry", pending.id),
        json!({}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "old remote video was incorrectly reused: {body}"
    );
    assert_eq!(fixture.server.state.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn restart_recovery_keeps_remote_ids_and_completed_shots() {
    let fixture = Fixture::new().await;
    fixture.generate_script().await;
    fixture.set_reference().await;
    fixture.generate_images().await;
    let pending = fixture.pending_video().await;
    let chapter_before: Chapter = fixture
        .state
        .db
        .get("chapters", &fixture.chapter_id)
        .unwrap();
    // Opening the same durable store models the state visible to a replacement process.
    let reopened = AppState::open(fixture._directory.path()).unwrap();
    jobs::recover(&reopened).unwrap();
    let recovered: Job = reopened.db.get("jobs", &pending.id).unwrap();
    assert_eq!(recovered.status, "failed");
    assert_eq!(
        recovered.payload["remote_videos"],
        pending.payload["remote_videos"]
    );
    let chapter_after: Chapter = reopened.db.get("chapters", &fixture.chapter_id).unwrap();
    assert_eq!(
        chapter_after.script.unwrap().shots[0].image_url,
        chapter_before.script.unwrap().shots[0].image_url
    );
    fixture
        .server
        .state
        .stall_video
        .store(false, Ordering::SeqCst);
    let retried = success(
        &fixture.router,
        "POST",
        &format!("/api/jobs/{}/retry", pending.id),
        json!({}),
    )
    .await;
    completed(&fixture.state, retried["id"].as_str().unwrap()).await;
    assert_eq!(fixture.server.state.submits.load(Ordering::SeqCst), 1);
}
