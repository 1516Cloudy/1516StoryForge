use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use storyforge::{gradio, models::Provider, providers::VideoSubmission, AppState};
use tokio::sync::Notify;

const PASSWORD: &str = "test-password-never-echo";
const COOKIE: &str = "access-token=private-cookie-never-echo";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfirst-frame-png";
const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\0\0isommp42";

struct StreamReply {
    bytes: Vec<u8>,
    pause: Option<Arc<Notify>>,
    // Emit a first chunk before waiting, to model cancellation during a read.
    before_pause: usize,
}

impl StreamReply {
    fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            bytes: bytes.into(),
            pause: None,
            before_pause: 0,
        }
    }

    fn body(self) -> Body {
        let pieces: VecDeque<_> = self.bytes.chunks(7).map(Vec::from).collect();
        Body::from_stream(futures_util::stream::unfold(
            (pieces, self.pause, self.before_pause),
            |(mut pieces, pause, remaining)| async move {
                let mut next_pause = pause;
                if remaining == 0 {
                    if let Some(pause) = next_pause.take() {
                        pause.notified().await;
                    }
                }
                let piece = pieces.pop_front()?;
                Some((
                    Ok::<_, std::io::Error>(piece),
                    (pieces, next_pause, remaining.saturating_sub(1)),
                ))
            },
        ))
    }
}

type CapturedRequest = (String, Option<String>, Option<String>);

struct MockState {
    prefix: String,
    requests: Mutex<Vec<CapturedRequest>>,
    calls: Mutex<Vec<(String, Value)>>,
    uploads: Mutex<Vec<Vec<u8>>>,
    events: Mutex<VecDeque<StreamReply>>,
    files: Mutex<VecDeque<StreamReply>>,
    login_ok: AtomicBool,
    file_status: Mutex<StatusCode>,
    event_gets: AtomicUsize,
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

async fn handler(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let cookie = request
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let auth = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    state
        .requests
        .lock()
        .unwrap()
        .push((path.clone(), cookie.clone(), auth));
    if path == "/h3/login" {
        let bytes = to_bytes(request.into_body(), 64 * 1024).await.unwrap();
        let form = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(form.contains("username=director"));
        assert!(form.contains(&format!("password={PASSWORD}")));
        return if state.login_ok.load(Ordering::SeqCst) {
            (
                [(header::SET_COOKIE, format!("{COOKIE}; HttpOnly; Path=/"))],
                Json(json!({"success":true})),
            )
                .into_response()
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":format!("{PASSWORD} {COOKIE}")})),
            )
                .into_response()
        };
    }
    if path == "/h3/reference.png" {
        assert!(
            cookie.is_none(),
            "input image download received the session cookie"
        );
        return ([(header::CONTENT_TYPE, "image/png")], PNG).into_response();
    }
    assert_eq!(
        cookie.as_deref(),
        Some(COOKIE),
        "session cookie missing on {path}"
    );
    if path == "/h3/config" {
        return Json(json!({"api_prefix":state.prefix,"protocol":"sse_v3"})).into_response();
    }
    let root = format!("/h3{}", state.prefix);
    if path == format!("{root}/info") {
        return Json(json!({"named_endpoints":{"/generate":{"parameters":[]},"/generate_from_image":{"parameters":[]}}})).into_response();
    }
    if path == format!("{root}/upload") {
        let content_type = request
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(content_type.starts_with("multipart/form-data; boundary="));
        let bytes = to_bytes(request.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        state.uploads.lock().unwrap().push(bytes.to_vec());
        return Json(json!(["/tmp/gradio/cache/first-frame.png"])).into_response();
    }
    if path.starts_with(&format!("{root}/call/")) && method == "POST" {
        let bytes = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap();
        state.calls.lock().unwrap().push((path, body));
        return Json(json!({"event_id":"event-1"})).into_response();
    }
    if path.starts_with(&format!("{root}/call/")) && method == "GET" {
        state.event_gets.fetch_add(1, Ordering::SeqCst);
        let reply = state
            .events
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| StreamReply::bytes(b"event: error\ndata: null\n\n"));
        return ([(header::CONTENT_TYPE, "text/event-stream")], reply.body()).into_response();
    }
    if path.starts_with(&format!("{root}/file=")) {
        let status = *state.file_status.lock().unwrap();
        let reply = state
            .files
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| StreamReply::bytes(MP4));
        return (status, [(header::CONTENT_TYPE, "video/mp4")], reply.body()).into_response();
    }
    (StatusCode::NOT_FOUND, "unexpected mock route").into_response()
}

impl Mock {
    async fn new(prefix: &str) -> Self {
        let state = Arc::new(MockState {
            prefix: prefix.into(),
            requests: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            uploads: Mutex::new(vec![]),
            events: Mutex::new(VecDeque::new()),
            files: Mutex::new(VecDeque::new()),
            login_ok: AtomicBool::new(true),
            file_status: Mutex::new(StatusCode::OK),
            event_gets: AtomicUsize::new(0),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/h3", listener.local_addr().unwrap());
        let router = Router::new().fallback(handler).with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { url, state, task }
    }

    fn provider(&self) -> Provider {
        Provider {
            id: "h3".into(),
            name: "H3".into(),
            kind: "video".into(),
            base_url: self.url.clone(),
            api_key: PASSWORD.into(),
            model: "fixed-server-workflow".into(),
            enabled: true,
            config: json!({"protocol":"gradio_h3","gradio_username":"director","timeout_seconds":30}),
        }
    }

    fn complete(&self, output: Value) {
        let event = format!("event: heartbeat\r\ndata: null\r\n\r\nevent: generating\r\ndata: [\"进行中\"]\r\n\r\nevent: complete\r\ndata: {}\r\n\r\n",json!([output]));
        self.state
            .events
            .lock()
            .unwrap()
            .push_back(StreamReply::bytes(event.into_bytes()));
    }
}

fn state() -> (tempfile::TempDir, AppState) {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    (directory, state)
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn authenticated_mounted_image_submit_returns_event_before_completion_and_downloads_mp4() {
    let (_dir, state) = state();
    let server = Mock::new("/gradio_api").await;
    let provider = server.provider();
    gradio::test_connection(&state, &provider).await.unwrap();
    tokio::fs::write(state.data_dir.join("media/first.png"), PNG)
        .await
        .unwrap();
    let result = gradio::submit(
        &state,
        &provider,
        "她沿雾巷缓慢转身",
        Some("/media/first.png"),
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        VideoSubmission::Pending("generate_from_image:event-1".into())
    );
    assert_eq!(
        server.state.event_gets.load(Ordering::SeqCst),
        0,
        "submit waited for the full result"
    );
    let calls = server.state.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0, "/h3/gradio_api/call/generate_from_image");
    assert_eq!(
        calls[0].1,
        json!({"data":[{"path":"/tmp/gradio/cache/first-frame.png","orig_name":"first-frame.png","mime_type":"image/png","meta":{"_type":"gradio.FileData"}},"她沿雾巷缓慢转身"]})
    );
    let uploads = server.state.uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].windows(PNG.len()).any(|window| window == PNG));
    assert!(String::from_utf8_lossy(&uploads[0]).contains("name=\"files\""));
    server.complete(json!({"video":{"path":"/tmp/gradio/out.mp4","url":format!("{}/gradio_api/file=/tmp/gradio/out.mp4",server.url),"meta":{"_type":"gradio.FileData"}},"subtitles":null}));
    let local = gradio::poll(&state, &provider, "generate_from_image:event-1")
        .await
        .unwrap()
        .unwrap();
    assert!(local.starts_with("/media/"));
    assert_eq!(
        tokio::fs::read(state.data_dir.join(local.trim_start_matches('/')))
            .await
            .unwrap(),
        MP4
    );
    for (_, _, auth) in server.state.requests.lock().unwrap().iter() {
        assert!(auth.is_none(), "password was sent as a bearer token");
    }
}

#[tokio::test]
async fn text_only_old_prefix_and_path_only_result_are_supported() {
    let (_dir, state) = state();
    let server = Mock::new("").await;
    let provider = server.provider();
    let pending = gradio::submit(&state, &provider, "雨落空巷，无人物", None)
        .await
        .unwrap();
    assert_eq!(pending, VideoSubmission::Pending("generate:event-1".into()));
    assert_eq!(
        server.state.calls.lock().unwrap()[0].1,
        json!({"data":["雨落空巷，无人物"]})
    );
    assert!(server.state.uploads.lock().unwrap().is_empty());
    server
        .complete(json!({"path":"/tmp/gradio/video file.mp4","meta":{"_type":"gradio.FileData"}}));
    assert!(gradio::poll(&state, &provider, "generate:event-1")
        .await
        .unwrap()
        .is_some());
    assert!(server
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(path, _, _)| path.starts_with("/h3/file=")));
}

#[tokio::test]
async fn data_uri_and_remote_first_frame_keep_login_credentials_off_image_downloads() {
    let (_dir, state) = state();
    let server = Mock::new("/gradio_api").await;
    let provider = server.provider();
    let encoded = format!("data:image/png;base64,{}", STANDARD.encode(PNG));
    gradio::submit(&state, &provider, "first", Some(&encoded))
        .await
        .unwrap();
    gradio::submit(
        &state,
        &provider,
        "second",
        Some(&format!("{}/reference.png", server.url)),
    )
    .await
    .unwrap();
    let bad = format!("data:image/png;base64,{}", STANDARD.encode(b"not an image"));
    assert!(gradio::submit(&state, &provider, "bad", Some(&bad))
        .await
        .is_err());
    tokio::fs::write(state.data_dir.join("media/animated.gif"), b"GIF89abogusgif")
        .await
        .unwrap();
    assert!(
        gradio::submit(&state, &provider, "gif", Some("/media/animated.gif"))
            .await
            .is_err()
    );
    let mut oversized = PNG.to_vec();
    oversized.resize(10 * 1024 * 1024 + 1, 0);
    tokio::fs::write(state.data_dir.join("media/large.png"), oversized)
        .await
        .unwrap();
    assert!(
        gradio::submit(&state, &provider, "large", Some("/media/large.png"))
            .await
            .is_err()
    );
    assert_eq!(server.state.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cancelling_event_wait_requeries_the_same_id_without_another_submission() {
    let (_dir, state) = state();
    let server = Mock::new("/gradio_api").await;
    let provider = server.provider();
    gradio::submit(&state, &provider, "a scene", None)
        .await
        .unwrap();
    let release = Arc::new(Notify::new());
    server.state.events.lock().unwrap().push_back(StreamReply {
        bytes: b"event: heartbeat\ndata: null\n\nevent: complete\ndata: []\n\n".to_vec(),
        pause: Some(release.clone()),
        before_pause: 5,
    });
    let cloned_state = state.clone();
    let cloned_provider = provider.clone();
    let waiting = tokio::spawn(async move {
        gradio::poll(&cloned_state, &cloned_provider, "generate:event-1").await
    });
    wait_until(|| server.state.event_gets.load(Ordering::SeqCst) == 1).await;
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    release.notify_one();
    server.complete(json!({"path":"/tmp/gradio/resumed.mp4"}));
    assert!(gradio::poll(&state, &provider, "generate:event-1")
        .await
        .unwrap()
        .is_some());
    assert_eq!(server.state.calls.lock().unwrap().len(), 1);
    let paths: Vec<_> = server
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _, _)| path.contains("/call/generate/event-1"))
        .map(|(path, _, _)| path.clone())
        .collect();
    assert_eq!(paths.len(), 2);
}

#[tokio::test]
async fn errors_truncation_external_files_and_invalid_videos_never_echo_secrets_or_leave_parts() {
    let (_dir, state) = state();
    let server = Mock::new("/gradio_api").await;
    let provider = server.provider();
    server.state.login_ok.store(false, Ordering::SeqCst);
    let error = gradio::submit(&state, &provider, "x", None)
        .await
        .unwrap_err();
    assert!(!error.1.contains(PASSWORD));
    assert!(!error.1.contains(COOKIE));
    server.state.login_ok.store(true, Ordering::SeqCst);
    for event in [
        format!("event: error\ndata: {{\"error\":\"{PASSWORD} {COOKIE}\"}}\n\n"),
        "event: complete\ndata: [broken]\n\n".into(),
        "event: generating\ndata: []\n\n".into(),
        "event: complete\ndata: []".into(),
    ] {
        server
            .state
            .events
            .lock()
            .unwrap()
            .push_back(StreamReply::bytes(event.into_bytes()));
        let error = gradio::poll(&state, &provider, "generate:event-1")
            .await
            .unwrap_err();
        assert!(!error.1.contains(PASSWORD));
        assert!(!error.1.contains(COOKIE));
    }
    server.complete(json!({"url":"https://external.example/gradio_api/file=/tmp/out.mp4","path":"/tmp/out.mp4"}));
    assert!(gradio::poll(&state, &provider, "generate:event-1")
        .await
        .unwrap_err()
        .1
        .contains("同一服务"));
    server.complete(json!({"url":format!("{}/admin",server.url)}));
    assert!(gradio::poll(&state, &provider, "generate:event-1")
        .await
        .is_err());
    server
        .state
        .files
        .lock()
        .unwrap()
        .push_back(StreamReply::bytes(b"<html>Login required</html>"));
    server.complete(json!({"path":"/tmp/gradio/output.mp4"}));
    assert!(gradio::poll(&state, &provider, "generate:event-1")
        .await
        .unwrap_err()
        .1
        .contains("不是 MP4"));
    let files: Vec<_> = std::fs::read_dir(state.data_dir.join("media"))
        .unwrap()
        .collect();
    assert!(
        files.is_empty(),
        "failed download left a partial or final file"
    );
    assert!(gradio::poll(&state, &provider, "generate:../../login")
        .await
        .is_err());
}

#[tokio::test]
async fn cancelling_mp4_download_removes_partial_file_and_nonrecoverable_events_are_explicit() {
    let (_dir, state) = state();
    let server = Mock::new("/gradio_api").await;
    let provider = server.provider();
    let release = Arc::new(Notify::new());
    let mut bytes = MP4.to_vec();
    bytes.extend_from_slice(&[0u8; 1024]);
    server.state.files.lock().unwrap().push_back(StreamReply {
        bytes,
        pause: Some(release.clone()),
        before_pause: 3,
    });
    server.complete(json!({"path":"/tmp/gradio/output.mp4"}));
    let cloned_state = state.clone();
    let cloned_provider = provider.clone();
    let downloading = tokio::spawn(async move {
        gradio::poll(&cloned_state, &cloned_provider, "generate:event-1").await
    });
    wait_until(|| {
        std::fs::read_dir(state.data_dir.join("media"))
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")
            })
    })
    .await;
    downloading.abort();
    assert!(downloading.await.unwrap_err().is_cancelled());
    release.notify_one();
    wait_until(|| {
        std::fs::read_dir(state.data_dir.join("media"))
            .unwrap()
            .next()
            .is_none()
    })
    .await;
    // A cleared event is an error; polling must never silently submit another one.
    server.complete(json!({"path":"/tmp/gradio/lost.mp4"}));
    *server.state.file_status.lock().unwrap() = StatusCode::GONE;
    let error = gradio::poll(&state, &provider, "generate:event-1")
        .await
        .unwrap_err();
    assert!(error.1.contains("无法恢复"));
    assert!(error.1.contains("新建任务"));
    assert!(server.state.calls.lock().unwrap().is_empty());
}
