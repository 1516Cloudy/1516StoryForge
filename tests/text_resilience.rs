//! Text generation must survive gateways without replaying partially emitted output.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use storyforge::{
    models::Provider,
    providers::{self, TextEvent},
    AppState,
};

const SECRET: &str = "synthetic-text-key-never-display";
struct Reply {
    status: StatusCode,
    content_type: &'static str,
    delay: Duration,
    pieces: Vec<Vec<u8>>,
}
impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: StatusCode::OK,
            delay: Duration::ZERO,
            content_type: "application/json",
            pieces: vec![value.to_string().into_bytes()],
        }
    }
    fn sse(text: &str) -> Self {
        // Deliberately split UTF-8 characters, CRLF, field names and JSON tokens.
        Self {
            status: StatusCode::OK,
            delay: Duration::ZERO,
            content_type: "text/event-stream; charset=utf-8",
            pieces: text.as_bytes().chunks(7).map(|p| p.to_vec()).collect(),
        }
    }
    fn error(status: StatusCode, text: &str) -> Self {
        Self {
            status,
            delay: Duration::ZERO,
            content_type: "text/html",
            pieces: vec![text.as_bytes().to_vec()],
        }
    }
}
#[derive(Default)]
struct MockState {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<Value>>,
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
    let bytes = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
    state
        .requests
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&bytes).unwrap());
    let reply = state
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| Reply::error(StatusCode::INTERNAL_SERVER_ERROR, "unexpected retry"));
    let body = Body::from_stream(futures_util::stream::unfold(
        (reply.pieces.into_iter(), reply.delay),
        |(mut pieces, delay)| async move {
            let piece = pieces.next()?;
            tokio::time::sleep(delay).await;
            Some((Ok::<_, std::io::Error>(piece), (pieces, delay)))
        },
    ));
    (
        reply.status,
        [(header::CONTENT_TYPE, reply.content_type)],
        body,
    )
        .into_response()
}
async fn mock(replies: Vec<Reply>) -> Mock {
    let state = Arc::new(MockState::default());
    state.replies.lock().unwrap().extend(replies);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().fallback(capture).with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Mock { url, state, task }
}
fn provider(mock: &Mock, config: Value) -> Provider {
    Provider {
        id: "text-fixture".into(),
        name: "本地流式测试".into(),
        kind: "text".into(),
        base_url: mock.url.clone(),
        api_key: SECRET.into(),
        model: "fixture".into(),
        enabled: true,
        config,
    }
}
fn content_reply() -> Reply {
    Reply::json(json!({"choices":[{"message":{"content":"{\"ok\":true}"},"finish_reason":"stop"}]}))
}
fn event(value: Value) -> String {
    format!("data: {}\n\n", value)
}

#[tokio::test]
async fn sse_reassembles_fragmented_unicode_and_ignores_reasoning_heartbeats_and_usage() {
    let mut stream = String::from(": heartbeat\r\n\r\nevent: message\r\n");
    stream.push_str(&event(json!({"choices":[{"index":0,"delta":{"reasoning_content":"secret reasoning","content":null},"finish_reason":null}]})));
    for fragment in ["{\"人物\":", "\"沈知微\"}"] {
        stream.push_str(&event(
            json!({"choices":[{"index":0,"delta":{"content":fragment},"finish_reason":null}]}),
        ));
    }
    stream.push_str(&event(
        json!({"choices":[],"usage":{"completion_tokens":10}}),
    ));
    stream.push_str(&event(
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
    ));
    stream.push_str("data: [DONE]\n\n");
    let mock = mock(vec![Reply::sse(&stream)]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let events = Mutex::new(Vec::new());
    let result = providers::chat_with_progress(
        &state,
        &provider(&mock, json!({})),
        "system",
        "source",
        |event| events.lock().unwrap().push(event),
    )
    .await
    .unwrap();
    assert_eq!(result, json!({"人物":"沈知微"}));
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, TextEvent::Receiving(_))));
    let requests = mock.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["stream"], true);
    assert_eq!(requests[0]["messages"][0]["content"], "system");
}

#[tokio::test]
async fn nonstream_fallback_and_explicit_opt_out_preserve_extra_body() {
    let mock = mock(vec![content_reply(), content_reply()]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    assert_eq!(
        providers::chat(&state, &provider(&mock, json!({})), "s", "u")
            .await
            .unwrap(),
        json!({"ok":true})
    );
    let config = json!({"stream":false,"timeout_seconds":900,"max_retries":0,"extra_body":{"max_completion_tokens":6000,"temperature":0.2}});
    assert_eq!(
        providers::chat(&state, &provider(&mock, config), "s", "u")
            .await
            .unwrap(),
        json!({"ok":true})
    );
    let requests = mock.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["stream"], false);
    assert_eq!(requests[1]["max_completion_tokens"], 6000);
    assert_eq!(requests[1]["temperature"], 0.2);
}

#[tokio::test]
async fn gateway_504_retries_once_before_output_and_reports_retry() {
    let mock = mock(vec![
        Reply::error(
            StatusCode::GATEWAY_TIMEOUT,
            "<html><head>504 Gateway Time-out</head></html>",
        ),
        content_reply(),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let events = Mutex::new(Vec::new());
    let result =
        providers::chat_with_progress(&state, &provider(&mock, json!({})), "s", "u", |e| {
            events.lock().unwrap().push(e)
        })
        .await
        .unwrap();
    assert_eq!(result, json!({"ok":true}));
    assert_eq!(mock.state.requests.lock().unwrap().len(), 2);
    assert!(events.lock().unwrap().iter().any(|e| matches!(
        e,
        TextEvent::Retrying {
            attempt: 1,
            max_retries: 1
        }
    )));
}

#[tokio::test]
async fn retries_are_bounded_and_html_is_readable_without_exposing_a_key() {
    let html = format!("<html><head>504 {SECRET}</head><body>openresty</body></html>");
    let mock = mock(vec![
        Reply::error(StatusCode::GATEWAY_TIMEOUT, &html),
        Reply::error(StatusCode::GATEWAY_TIMEOUT, &html),
        content_reply(),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let error = providers::chat(&state, &provider(&mock, json!({})), "s", "u")
        .await
        .unwrap_err();
    assert!(error.1.contains("504"));
    assert!(error.1.contains("网关"));
    assert!(!error.1.contains("<html>"));
    assert!(!error.1.contains(SECRET));
    assert_eq!(mock.state.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn authentication_failure_and_disabled_retries_never_replay() {
    for (status, config) in [
        (StatusCode::UNAUTHORIZED, json!({})),
        (StatusCode::GATEWAY_TIMEOUT, json!({"max_retries":0})),
    ] {
        let mock = mock(vec![
            Reply::error(status, &format!("upstream rejected {SECRET}")),
            content_reply(),
        ])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::open(dir.path()).unwrap();
        let error = providers::chat(&state, &provider(&mock, config), "s", "u")
            .await
            .unwrap_err();
        assert!(!error.1.contains(SECRET));
        assert_eq!(mock.state.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn premature_eof_model_errors_and_output_limit_never_replay_or_accept_partial_json() {
    let delta = event(
        json!({"choices":[{"index":0,"delta":{"content":"{\"ok\":true}"},"finish_reason":null}]}),
    );
    let cases = [
        (delta.clone(), "完成标记"),
        (
            format!(
                "{delta}{}",
                event(json!({"error":{"message":format!("stream error {SECRET}")}}))
            ),
            "流式错误",
        ),
        (
            format!(
                "{delta}{}",
                event(json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}))
            ),
            "截断",
        ),
        ("data: invalid json\n\n".into(), "流式 JSON"),
    ];
    for (stream, message) in cases {
        let mock = mock(vec![Reply::sse(&stream), content_reply()]).await;
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::open(dir.path()).unwrap();
        let error = providers::chat(&state, &provider(&mock, json!({})), "s", "u")
            .await
            .unwrap_err();
        assert!(error.1.contains(message), "{}", error.1);
        assert!(!error.1.contains(SECRET));
        assert_eq!(mock.state.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn done_marker_without_finish_reason_and_final_event_without_newline_are_supported() {
    let delta = event(json!({"choices":[{"index":0,"delta":{"content":"{\"ok\":true}"}}]}));
    let mock = mock(vec![Reply::sse(&format!("{delta}data: [DONE]"))]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    assert_eq!(
        providers::chat(&state, &provider(&mock, json!({})), "s", "u")
            .await
            .unwrap(),
        json!({"ok":true})
    );
}

#[tokio::test]
async fn invalid_text_settings_and_stream_override_fail_before_sending() {
    let mock = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    for config in [
        json!({"timeout_seconds":0}),
        json!({"timeout_seconds":1801}),
        json!({"timeout_seconds":"600"}),
        json!({"max_retries":3}),
        json!({"max_retries":-1}),
        json!({"extra_body":{"stream":false}}),
    ] {
        assert!(providers::chat(&state, &provider(&mock, config), "s", "u")
            .await
            .is_err());
    }
    assert!(providers::validate_provider(&provider(&mock, json!({"stream":"yes"}))).is_err());
    assert!(mock.state.requests.lock().unwrap().is_empty());
    // The default request budget is longer than the former 180-second deadline.
    assert!(providers::validate_provider(&provider(
        &mock,
        json!({"timeout_seconds":600,"stream":true,"max_retries":2})
    ))
    .is_ok());
}

#[tokio::test]
async fn saving_invalid_text_settings_is_rejected_without_persisting_or_sending() {
    let mock = mock(vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::open(dir.path()).unwrap();
    let router = providers::router().with_state(state.clone());
    for config in [
        json!({"timeout_seconds":29}),
        json!({"max_retries":3}),
        json!({"stream":"true"}),
    ] {
        let response=router.clone().oneshot(Request::builder().method("POST").uri("/api/providers")
            .header(header::CONTENT_TYPE,"application/json")
            .body(Body::from(json!({"name":"invalid","kind":"text","base_url":mock.url,"model":"fixture","config":config}).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(state.db.list::<Provider>("providers").unwrap().is_empty());
    assert!(mock.state.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn text_budget_overrides_the_client_timeout_through_stream_body_reads() {
    let first = event(json!({"choices":[{"index":0,"delta":{"content":"{\"ok\":true}"}}]}));
    let last = event(json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}));
    let reply = Reply {
        status: StatusCode::OK,
        content_type: "text/event-stream",
        delay: Duration::from_millis(150),
        pieces: vec![first.into_bytes(), last.into_bytes()],
    };
    let mock = mock(vec![reply]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::open(dir.path()).unwrap();
    state.client = reqwest::Client::builder()
        .timeout(Duration::from_millis(100))
        .build()
        .unwrap();
    let started = std::time::Instant::now();
    let result = providers::chat(
        &state,
        &provider(&mock, json!({"timeout_seconds":30})),
        "s",
        "u",
    )
    .await
    .unwrap();
    assert_eq!(result, json!({"ok":true}));
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(mock.state.requests.lock().unwrap().len(), 1);
}
