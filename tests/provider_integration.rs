use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use storyforge::{
    models::{new_id, now, Job, Provider},
    providers::{self, VideoSubmission},
    AppState,
};
use tower::ServiceExt;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9Zl1sAAAAASUVORK5CYII=";
const SECRET: &str = "private-test-key-do-not-expose";

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    content_type: &'static str,
    bytes: Vec<u8>,
}
impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "application/json",
            bytes: serde_json::to_vec(&value).unwrap(),
        }
    }
}

#[derive(Debug)]
struct Captured {
    method: Method,
    path: String,
    headers: HeaderMap,
    bytes: Vec<u8>,
}
#[derive(Default)]
struct MockState {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<Captured>>,
}
struct Mock {
    url: String,
    state: Arc<MockState>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn capture(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 32 * 1024 * 1024).await.unwrap();
    state.requests.lock().unwrap().push(Captured {
        method: parts.method,
        path: parts.uri.path().to_string(),
        headers: parts.headers,
        bytes: bytes.to_vec(),
    });
    let reply = state.replies.lock().unwrap().pop_front().unwrap_or(Reply {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        content_type: "application/json",
        bytes: b"{}".to_vec(),
    });
    (
        reply.status,
        [(header::CONTENT_TYPE, reply.content_type)],
        reply.bytes,
    )
        .into_response()
}

async fn mock(replies: Vec<Reply>) -> Mock {
    let state = Arc::new(MockState::default());
    state.replies.lock().unwrap().extend(replies);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(capture).with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Mock { url, state, task }
}

fn provider(service: &Mock, kind: &str, config: Value) -> Provider {
    Provider {
        id: new_id(),
        name: "本地协议测试".into(),
        kind: kind.into(),
        base_url: format!("{}/v1", service.url),
        api_key: SECRET.into(),
        model: "fixture-model".into(),
        enabled: true,
        config,
    }
}

async fn api(router: Router, method: Method, path: &str, value: Value) -> (StatusCode, Value) {
    let response = router
        .oneshot(
            Request::builder()
                .method(method)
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

#[tokio::test]
async fn model_discovery_works_before_save_and_does_not_restrict_custom_models() {
    let service = mock(vec![Reply::json(json!({"data":[
        {"id":"z-image","owned_by":"studio"},
        {"id":"a-text"},
        {"id":"z-image","owned_by":"studio","secret_field":"ignored"}
    ]}))])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let router = providers::router().with_state(state.clone());
    let base_url = format!("{}/v1/", service.url);
    let (status, result) = api(
        router.clone(),
        Method::POST,
        "/api/providers/models",
        json!({"base_url":base_url,"api_key":SECRET}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        result,
        json!({"models":[{"id":"a-text"},{"id":"z-image","owned_by":"studio"}]})
    );
    assert!(state.db.list::<Provider>("providers").unwrap().is_empty());
    {
        let requests = service.state.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, Method::GET);
        assert_eq!(requests[0].path, "/v1/models");
        assert_eq!(
            requests[0].headers[header::AUTHORIZATION],
            format!("Bearer {SECRET}")
        );
    }
    let (status, saved) = api(
        router,
        Method::POST,
        "/api/providers",
        json!({"name":"自定义连接","kind":"text","base_url":base_url,
            "api_key":SECRET,"model":"unlisted-custom-model"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["model"], "unlisted-custom-model");
    assert!(!saved.to_string().contains(SECRET));
}

#[tokio::test]
async fn model_discovery_reuses_saved_key_only_for_the_same_address() {
    let service = mock(vec![
        Reply::json(json!({"data":[{"id":"saved-model"}]})),
        Reply::json(json!({"data":[{"id":"new-address-model"}]})),
    ])
    .await;
    let other = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let p = provider(&service, "text", json!({}));
    state.db.put("providers", &p.id, &p).unwrap();
    let router = providers::router().with_state(state.clone());
    let (status, result) = api(
        router.clone(),
        Method::POST,
        "/api/providers/models",
        json!({"id":p.id,"base_url":format!("{}/", p.base_url),"api_key":""}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result, json!({"models":[{"id":"saved-model"}]}));
    assert!(!result.to_string().contains(SECRET));
    for base_url in [format!("{}/v2", service.url), format!("{}/v1", other.url)] {
        let (status, error) = api(
            router.clone(),
            Method::POST,
            "/api/providers/models",
            json!({"id":p.id,"base_url":base_url}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error.to_string().contains("重新填写 API Key"));
        assert!(!error.to_string().contains(SECRET));
    }
    assert!(other.state.requests.lock().unwrap().is_empty());
    assert_eq!(service.state.requests.lock().unwrap().len(), 1);
    let (status, _) = api(
        router,
        Method::POST,
        "/api/providers/models",
        json!({"id":p.id,"base_url":format!("{}/v2", service.url),"api_key":"replacement-key"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let requests = service.state.requests.lock().unwrap();
    assert_eq!(
        requests[0].headers[header::AUTHORIZATION],
        format!("Bearer {SECRET}")
    );
    assert_eq!(
        requests[1].headers[header::AUTHORIZATION],
        "Bearer replacement-key"
    );
    assert_eq!(requests[1].path, "/v2/models");
    assert_eq!(
        state
            .db
            .get::<Provider>("providers", &p.id)
            .unwrap()
            .api_key,
        SECRET
    );
    assert_eq!(
        state
            .db
            .get::<Provider>("providers", &p.id)
            .unwrap()
            .base_url,
        p.base_url
    );
}

#[tokio::test]
async fn saving_a_changed_address_requires_a_new_key_or_explicit_clear() {
    let service = mock(vec![]).await;
    let other = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let p = provider(&service, "text", json!({}));
    state.db.put("providers", &p.id, &p).unwrap();
    let router = providers::router().with_state(state.clone());
    let baseline = json!({"id":p.id,"name":p.name,"kind":p.kind,
        "base_url":p.base_url,"model":p.model,"config":p.config});
    for base_url in [format!("{}/v2", service.url), format!("{}/v1", other.url)] {
        for key in [None, Some("")] {
            let mut update = baseline.clone();
            update["base_url"] = json!(base_url);
            if let Some(key) = key {
                update["api_key"] = json!(key);
            }
            let (status, error) = api(router.clone(), Method::POST, "/api/providers", update).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(error.to_string().contains("重新填写 API Key"));
            assert!(!error.to_string().contains(SECRET));
            let unchanged = state.db.get::<Provider>("providers", &p.id).unwrap();
            assert_eq!(serde_json::to_value(unchanged).unwrap(), json!(p));
        }
    }
    let mut update = baseline.clone();
    update["base_url"] = json!(format!("{}/", p.base_url));
    update["api_key"] = json!("");
    let (status, saved) = api(router.clone(), Method::POST, "/api/providers", update).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["base_url"], p.base_url);
    assert_eq!(
        state
            .db
            .get::<Provider>("providers", &p.id)
            .unwrap()
            .api_key,
        SECRET
    );

    let mut update = baseline.clone();
    update["base_url"] = json!(format!("{}/v2", service.url));
    update["api_key"] = json!("replacement-key");
    let (status, saved) = api(router.clone(), Method::POST, "/api/providers", update).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!saved.to_string().contains("replacement-key"));
    let changed = state.db.get::<Provider>("providers", &p.id).unwrap();
    assert_eq!(changed.base_url, format!("{}/v2", service.url));
    assert_eq!(changed.api_key, "replacement-key");

    let mut update = baseline;
    update["base_url"] = json!(format!("{}/v1", other.url));
    update["clear_api_key"] = json!(true);
    let (status, saved) = api(router, Method::POST, "/api/providers", update).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["has_api_key"], false);
    let cleared = state.db.get::<Provider>("providers", &p.id).unwrap();
    assert_eq!(cleared.base_url, format!("{}/v1", other.url));
    assert!(cleared.api_key.is_empty());
    assert!(service.state.requests.lock().unwrap().is_empty());
    assert!(other.state.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn model_discovery_accepts_an_empty_public_list_without_authentication() {
    let service = mock(vec![Reply::json(json!({"data":[]}))]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let (status, result) = api(
        providers::router().with_state(state),
        Method::POST,
        "/api/providers/models",
        json!({"base_url":format!("{}/v1", service.url)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result, json!({"models":[]}));
    assert!(service.state.requests.lock().unwrap()[0]
        .headers
        .get(header::AUTHORIZATION)
        .is_none());
}

#[tokio::test]
async fn model_discovery_rejects_malformed_lists_and_redacts_upstream_errors() {
    let service = mock(vec![
        Reply::json(json!({"models":["not-openai-format"]})),
        Reply::json(json!({"data":[{"name":"missing-id"}]})),
        Reply::json(json!({"data":[{"id":"x".repeat(201)}]})),
        Reply::json(json!({"data":[{"id":"bad\nmodel"}]})),
        Reply::json(json!({"data":[{"id":SECRET}]})),
        Reply {
            status: StatusCode::UNAUTHORIZED,
            content_type: "application/json",
            bytes: json!({"error":format!("rejected key {SECRET}")})
                .to_string()
                .into_bytes(),
        },
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let router = providers::router().with_state(state);
    for _ in 0..6 {
        let (status, error) = api(
            router.clone(),
            Method::POST,
            "/api/providers/models",
            json!({"base_url":format!("{}/v1", service.url),"api_key":SECRET}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(!error.to_string().contains(SECRET));
    }
}

#[tokio::test]
async fn model_discovery_validates_address_and_key_before_sending() {
    let service = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let router = providers::router().with_state(state);
    for body in [
        json!({"base_url":format!("{}/v1?key=private", service.url)}),
        json!({"base_url":format!("{}/v1", service.url),"api_key":"bad\nkey"}),
    ] {
        let (status, _) = api(router.clone(), Method::POST, "/api/providers/models", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(service.state.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn chat_sends_fixed_messages_and_public_api_never_returns_key() {
    let service = mock(vec![Reply::json(
        json!({"choices":[{"message":{"content":"```json\n{\"characters\":[]}\n```"}}]}),
    )])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let p = provider(&service, "text", json!({"extra_body":{"temperature":0.25}}));
    state.db.put("providers", &p.id, &p).unwrap();
    let result = providers::chat(&state, &p, "fixed system", "novel content")
        .await
        .unwrap();
    assert_eq!(result, json!({"characters":[]}));
    {
        let requests = service.state.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.path, "/v1/chat/completions");
        assert_eq!(
            request.headers[header::AUTHORIZATION],
            format!("Bearer {SECRET}")
        );
        let body: Value = serde_json::from_slice(&request.bytes).unwrap();
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(
            body["messages"][0],
            json!({"role":"system","content":"fixed system"})
        );
        assert_eq!(body["messages"][1]["content"], "novel content");
        assert_eq!(body["temperature"], 0.25);
        assert_eq!(body["response_format"]["type"], "json_object");
    }
    let router = providers::router().with_state(state.clone());
    let (status, listed) = api(router.clone(), Method::GET, "/api/providers", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["has_api_key"], true);
    assert!(listed[0].get("api_key").is_none());
    assert!(!listed.to_string().contains(SECRET));

    let update = json!({"id":p.id,"name":p.name,"kind":p.kind,"base_url":p.base_url,"model":p.model,"api_key":"","config":{}});
    let (status, saved) = api(
        router.clone(),
        Method::POST,
        "/api/providers",
        update.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["has_api_key"], true);
    assert!(!saved.to_string().contains(SECRET));
    assert_eq!(
        state
            .db
            .get::<Provider>("providers", &p.id)
            .unwrap()
            .api_key,
        SECRET
    );

    let job = Job {
        id: new_id(),
        project_id: "project".into(),
        chapter_id: None,
        kind: "script".into(),
        status: "queued".into(),
        progress: 0,
        message: String::new(),
        error: None,
        created_at: now(),
        updated_at: now(),
        provider_id: Some(p.id.clone()),
        payload: json!({}),
    };
    state.db.put("jobs", &job.id, &job).unwrap();
    assert_eq!(
        api(router.clone(), Method::POST, "/api/providers", update)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api(
            router,
            Method::DELETE,
            &format!("/api/providers/{}", p.id),
            Value::Null
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn images_pass_character_references_and_store_base64_locally() {
    let service = mock(vec![Reply::json(json!({"data":[{"b64_json":PNG}]}))]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let p = provider(
        &service,
        "image",
        json!({"reference_mode":"images","supports_seed":true}),
    );
    let refs = vec!["https://cdn.example/locked-character.png".to_string()];
    let output = providers::generate_image(&state, &p, "fixed character descriptors", &refs, 12345)
        .await
        .unwrap();
    assert!(output.starts_with("/media/"));
    assert_eq!(
        std::fs::read(dir.path().join(output.trim_start_matches('/'))).unwrap(),
        STANDARD.decode(PNG).unwrap()
    );
    {
        let requests = service.state.requests.lock().unwrap();
        assert_eq!(requests[0].path, "/v1/images/generations");
        let body: Value = serde_json::from_slice(&requests[0].bytes).unwrap();
        assert_eq!(body["reference_images"], json!(refs));
        assert_eq!(body["seed"], 12345);
        assert_eq!(body["prompt"], "fixed character descriptors");
    }
    let unsupported = provider(&service, "image", json!({}));
    assert!(
        providers::generate_image(&state, &unsupported, "prompt", &refs, 1)
            .await
            .unwrap_err()
            .1
            .contains("参考图")
    );
    assert_eq!(service.state.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn video_custom_template_preserves_json_types_and_polls_custom_paths() {
    let service = mock(vec![
        Reply::json(json!({"data":{"task_id":"remote-123","state":"queued"}})),
        Reply::json(json!({"data":{"task_id":"remote-123","state":"processing"}})),
        Reply::json(json!({"data":{"task_id":"remote-123","state":"READY","result":{"url":"https://cdn.example/result.mp4"}}})),
    ]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("media/reference.png"),
        STANDARD.decode(PNG).unwrap(),
    )
    .unwrap();
    let p = provider(
        &service,
        "video",
        json!({
            "reference_mode":"images", "video_path":"/tasks", "poll_path":"/tasks/{id}",
            "request_template":{"model":"{{model}}","input":{"text":"{{prompt}}","first_frame":"{{image_url}}","refs":"{{reference_images}}"},"seed":"{{seed}}","duration":"{{duration}}","ratio":"{{aspect_ratio}}"},
            "id_pointer":"/data/task_id", "status_pointer":"/data/state", "url_pointer":"/data/result/url", "success_statuses":["ready"],
        }),
    );
    let result = providers::submit_video(
        &state,
        &p,
        "camera movement",
        Some("/media/reference.png"),
        &["/media/reference.png".into()],
        42,
        6,
        "9:16",
    )
    .await
    .unwrap();
    assert_eq!(result, VideoSubmission::Pending("remote-123".into()));
    assert_eq!(
        providers::poll_video(&state, &p, "remote-123")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        providers::poll_video(&state, &p, "remote-123")
            .await
            .unwrap(),
        Some("https://cdn.example/result.mp4".into())
    );
    let requests = service.state.requests.lock().unwrap();
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        vec!["/v1/tasks", "/v1/tasks/remote-123", "/v1/tasks/remote-123"]
    );
    assert_eq!(requests[1].method, Method::GET);
    let body: Value = serde_json::from_slice(&requests[0].bytes).unwrap();
    assert_eq!(body["seed"], 42);
    assert_eq!(body["duration"], 6);
    assert_eq!(body["ratio"], "9:16");
    assert_eq!(body["input"]["text"], "camera movement");
    assert!(body["input"]["refs"].is_array());
    assert_eq!(
        body["input"]["refs"][0],
        format!("data:image/png;base64,{PNG}")
    );
    assert_eq!(
        body["input"]["first_frame"],
        format!("data:image/png;base64,{PNG}")
    );
}

#[tokio::test]
async fn synchronous_video_uses_exact_template_and_separate_media_origin() {
    let service = mock(vec![Reply::json(json!({
        "created":123,"model":"wakeloom-video","duration":5.167,
        "width":864,"height":480,"seed":1234,"url":"/v1/videos/result-id"
    }))])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let mut p = provider(
        &service,
        "video",
        json!({
            "video_path":"/videos/generations","url_pointer":"/url",
            "media_base_url":"http://media.example:8081","timeout_seconds":1800,
            "request_template":{"model":"{{model}}","prompt":"{{prompt}}", "duration":"{{duration}}","size":"864x480","seed":"{{seed}}"}
        }),
    );
    p.base_url = format!("{}/gpuz/v1", service.url);
    p.model = "wakeloom-video".into();
    let result = providers::submit_video(
        &state,
        &p,
        "a red lantern",
        Some("/media/missing-unused-first-frame.png"),
        &[],
        1234,
        5,
        "16:9",
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        VideoSubmission::Completed("http://media.example:8081/v1/videos/result-id".into())
    );
    let requests = service.state.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "synchronous completion must not poll or fetch media"
    );
    assert_eq!(requests[0].method, Method::POST);
    assert_eq!(requests[0].path, "/gpuz/v1/videos/generations");
    assert_eq!(
        requests[0].headers[header::AUTHORIZATION],
        format!("Bearer {SECRET}")
    );
    let body: Value = serde_json::from_slice(&requests[0].bytes).unwrap();
    assert_eq!(
        body,
        json!({"model":"wakeloom-video","prompt":"a red lantern","duration":5,"size":"864x480","seed":1234})
    );
}

fn first_frame_config() -> Value {
    json!({
        "reference_mode":"first_frame", "video_path":"/videos/generations", "url_pointer":"/url",
        "supports_seed":true, "timeout_seconds":1800,
        "request_template":{"model":"{{model}}","prompt":"{{prompt}}","reference_images":"{{reference_images}}","seed":"{{seed}}","size":"512x512"}
    })
}

#[tokio::test]
async fn first_frame_video_sends_only_the_scene_and_accepts_synchronous_json_heartbeats() {
    let response = json!({"url":"https://h3.example/media/result.mp4?expires=1&signature=test","model":"minimax-h3","size":"512x512","duration":124.0/24.0,"error":false});
    let service = mock(vec![
        Reply {
            status: StatusCode::OK,
            content_type: "application/json",
            bytes: format!("\n\n\n{response}").into_bytes(),
        },
        Reply::json(response.clone()),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("media/scene.png"),
        STANDARD.decode(PNG).unwrap(),
    )
    .unwrap();
    let mut p = provider(&service, "video", first_frame_config());
    p.model = "minimax-h3".into();
    let references = vec![
        "/media/unused-cast-one.png".into(),
        "/media/unused-cast-two.png".into(),
    ];
    let result = providers::submit_video(
        &state,
        &p,
        "Two travelers in a harbor",
        Some("/media/scene.png"),
        &references,
        42,
        8,
        "16:9",
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        VideoSubmission::Completed(response["url"].as_str().unwrap().into())
    );
    p.config["request_template"]["first_frame"] = json!("{{image_url}}");
    providers::submit_video(
        &state,
        &p,
        "Two travelers in a harbor",
        Some("/media/scene.png"),
        &references,
        42,
        8,
        "16:9",
    )
    .await
    .unwrap();
    let requests = service.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "synchronous results must not poll");
    assert!(requests
        .iter()
        .all(|request| request.method == Method::POST));
    let body: Value = serde_json::from_slice(&requests[0].bytes).unwrap();
    assert_eq!(requests[0].path, "/v1/videos/generations");
    assert_eq!(
        body,
        json!({"model":"minimax-h3","prompt":"Two travelers in a harbor","reference_images":[format!("data:image/png;base64,{PNG}")],"seed":42,"size":"512x512"})
    );
    let body: Value = serde_json::from_slice(&requests[1].bytes).unwrap();
    assert_eq!(
        body["first_frame"], body["reference_images"][0],
        "image_url placeholder remains available"
    );
}

#[tokio::test]
async fn first_frame_video_rejects_missing_frames_and_templates_before_requesting() {
    let service = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let mut p = provider(&service, "video", first_frame_config());
    for image in [None, Some(""), Some(" "), Some("file:///tmp/scene.png")] {
        let error = providers::submit_video(&state, &p, "A harbor", image, &[], 42, 8, "16:9")
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
    }
    p.config["request_template"] = json!({"prompt":"{{prompt}}"});
    let error = providers::submit_video(
        &state,
        &p,
        "A harbor",
        Some("/media/unused-scene.png"),
        &[],
        42,
        8,
        "16:9",
    )
    .await
    .unwrap_err();
    assert!(error.1.contains("{{reference_images}}"));
    assert!(service.state.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn first_frame_reference_mode_is_only_available_for_video_connections() {
    let service = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let router = providers::router().with_state(state.clone());
    for kind in ["image", "text", "video"] {
        let (status, result) = api(router.clone(), Method::POST, "/api/providers", json!({
            "name":"first frame", "kind":kind,"model":"minimax-h3","base_url":service.url,"config":first_frame_config()
        })).await;
        assert_eq!(
            status,
            if kind == "video" {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            },
            "{result}"
        );
    }
    assert_eq!(state.db.list::<Provider>("providers").unwrap().len(), 1);
    assert!(service.state.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn synchronous_video_error_objects_show_the_failure_without_polling_or_exposing_keys() {
    let service = mock(vec![Reply::json(json!({"id":"must-not-poll","error":{"code":"generation_timeout","message":format!("Generation exceeded 1800 seconds {SECRET}")}}))]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let p = provider(&service, "video", json!({"url_pointer":"/url"}));
    let error = providers::submit_video(&state, &p, "A harbor", None, &[], 42, 8, "16:9")
        .await
        .unwrap_err();
    assert_eq!(error.0, StatusCode::BAD_GATEWAY);
    assert!(error.1.contains("generation_timeout"));
    assert!(error.1.contains("Generation exceeded 1800 seconds"));
    assert!(!error.1.contains(SECRET));
    assert_eq!(service.state.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn synchronous_video_timeout_overrides_the_default_client_budget_and_never_retries() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        axum::Json(json!({"url":"/v1/videos/slow-result"}))
    });
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::open(dir.path()).unwrap();
    state.client = reqwest::Client::builder()
        .timeout(Duration::from_millis(40))
        .build()
        .unwrap();
    let p = Provider {
        id: new_id(),
        name: "同步视频".into(),
        kind: "video".into(),
        base_url: base_url.clone(),
        api_key: String::new(),
        model: "wakeloom-video".into(),
        enabled: true,
        config: json!({"timeout_seconds":30,"url_pointer":"/url"}),
    };
    let result = providers::submit_video(&state, &p, "lantern", None, &[], 1234, 5, "16:9").await;
    task.abort();
    assert_eq!(
        result.unwrap(),
        VideoSubmission::Completed(format!("{}/videos/slow-result", base_url))
    );

    let service = mock(vec![
        Reply {
            status: StatusCode::GATEWAY_TIMEOUT,
            content_type: "application/json",
            bytes: b"{}".to_vec(),
        },
        Reply::json(json!({"url":"/v1/videos/unexpected-retry"})),
    ])
    .await;
    let p = provider(
        &service,
        "video",
        json!({"url_pointer":"/url","timeout_seconds":600,"max_retries":2}),
    );
    assert!(
        providers::submit_video(&state, &p, "lantern", None, &[], 1234, 5, "16:9")
            .await
            .is_err()
    );
    assert_eq!(
        service.state.requests.lock().unwrap().len(),
        1,
        "video generation must never replay automatically"
    );
}

#[tokio::test]
async fn video_configuration_rejects_invalid_timeout_and_media_base_before_saving() {
    let service = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let router = providers::router().with_state(state.clone());
    for config in [
        json!({"timeout_seconds":29}),
        json!({"timeout_seconds":3601}),
        json!({"timeout_seconds":"1800"}),
        json!({"media_base_url":"//other.example"}),
        json!({"media_base_url":"file:///tmp"}),
        json!({"media_base_url":"https://user:key@example.com"}),
        json!({"media_base_url":"https://cdn.example?key=secret"}),
        json!({"media_base_url":"https://cdn.example#fragment"}),
        json!({"media_base_url":" https://cdn.example"}),
        json!({"media_base_url":"https://cdn.example\\other"}),
        json!({"media_base_url":42}),
    ] {
        let (status, _) = api(
            router.clone(),
            Method::POST,
            "/api/providers",
            json!({
                "name":"同步视频","kind":"video","base_url":format!("{}/v1",service.url),
                "model":"wakeloom-video","config":config
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{config}");
    }
    assert!(state.db.list::<Provider>("providers").unwrap().is_empty());
    assert!(service.state.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn edits_download_references_without_authorization_and_hide_failed_provider_key() {
    let reference = mock(vec![Reply {
        status: StatusCode::OK,
        content_type: "image/png",
        bytes: STANDARD.decode(PNG).unwrap(),
    }])
    .await;
    let service = mock(vec![
        Reply::json(json!({"data":[{"url":"https://cdn.example/edited.png"}]})),
        Reply {
            status: StatusCode::UNAUTHORIZED,
            content_type: "application/json",
            bytes: serde_json::to_vec(
                &json!({"error":{"message":format!("rejected key {SECRET}")}}),
            )
            .unwrap(),
        },
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let p = provider(&service, "image", json!({"reference_mode":"edits"}));
    let output = providers::generate_image(
        &state,
        &p,
        "portrait",
        &[format!("{}/reference.png", reference.url)],
        1,
    )
    .await
    .unwrap();
    assert_eq!(output, "https://cdn.example/edited.png");
    assert!(reference.state.requests.lock().unwrap()[0]
        .headers
        .get(header::AUTHORIZATION)
        .is_none());
    {
        let requests = service.state.requests.lock().unwrap();
        assert_eq!(requests[0].path, "/v1/images/edits");
        assert_eq!(
            requests[0].headers[header::AUTHORIZATION],
            format!("Bearer {SECRET}")
        );
        assert!(requests[0].headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("multipart/form-data; boundary="));
        assert!(String::from_utf8_lossy(&requests[0].bytes).contains("name=\"image[]\""));
    }
    let text = provider(&service, "text", json!({}));
    let error = providers::chat(&state, &text, "system", "user")
        .await
        .unwrap_err();
    assert_eq!(error.0, StatusCode::BAD_GATEWAY);
    assert!(error.1.contains("401"));
    assert!(!error.1.contains(SECRET));
    assert!(error.1.contains("已隐藏"));
}
