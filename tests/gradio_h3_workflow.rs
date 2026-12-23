use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use storyforge::{app, models::*, AppState};
use tower::ServiceExt;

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
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn connection() -> Value {
    json!({"name":"H3","kind":"video","model":"MiniMax-H3","base_url":"http://127.0.0.1:1/h3",
        "api_key":"  private-h3-password  ","config":{"protocol":"gradio_h3","gradio_username":"test-user","timeout_seconds":1800}})
}

#[tokio::test]
async fn password_is_private_exact_and_cannot_silently_cross_protocols_or_origins() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    let router = app(state.clone());
    let (status, saved) = request(&router, "POST", "/api/providers", connection()).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["has_api_key"], true);
    assert!(!saved.to_string().contains("private-h3-password"));
    let id = saved["id"].as_str().unwrap();
    let provider: Provider = state.db.get("providers", id).unwrap();
    assert_eq!(provider.api_key, "  private-h3-password  ");
    let mut edit = saved.clone();
    edit["api_key"] = json!("");
    assert_eq!(
        request(&router, "POST", "/api/providers", edit.clone())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        state.db.get::<Provider>("providers", id).unwrap().api_key,
        provider.api_key
    );
    edit["base_url"] = json!("http://127.0.0.1:2");
    assert_eq!(
        request(&router, "POST", "/api/providers", edit).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut edit = saved.clone();
    edit["config"] = json!({});
    assert_eq!(
        request(&router, "POST", "/api/providers", edit.clone())
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    edit["clear_api_key"] = json!(true);
    assert_eq!(
        request(&router, "POST", "/api/providers", edit).await.0,
        StatusCode::OK
    );
    let mut generic = state.db.get::<Provider>("providers", id).unwrap();
    generic.api_key = "old-bearer-key".into();
    state.db.put("providers", id, &generic).unwrap();
    let mut switch = saved.clone();
    switch["api_key"] = json!("");
    assert_eq!(
        request(&router, "POST", "/api/providers", switch).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut next = connection();
    next["id"] = json!(id);
    assert_eq!(
        request(&router, "POST", "/api/providers", next).await.0,
        StatusCode::OK
    );
    let (status, discovered) = request(
        &router,
        "POST",
        "/api/providers/models",
        json!({"id":id,"base_url":provider.base_url}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "H3 must not send a password as bearer auth to /models"
    );
    assert!(!discovered.to_string().contains("private-h3-password"));
    for change in [
        json!({"protocol":"unknown"}),
        json!({"protocol":"gradio_h3","gradio_username":""}),
        json!({"protocol":"gradio_h3","gradio_username":"user","password":"unsafe"}),
    ] {
        let mut invalid = connection();
        invalid["config"] = change;
        assert_eq!(
            request(&router, "POST", "/api/providers", invalid).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut invalid = connection();
    invalid["kind"] = json!("text");
    assert_eq!(
        request(&router, "POST", "/api/providers", invalid).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn h3_uses_a_scene_first_frame_for_cast_and_allows_text_only_empty_shots() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    let router = app(state.clone());
    let project = json!({"title":"H3分镜","content":"第一章 港口\n旅人站在港口。"});
    let (_, detail) = request(&router, "POST", "/api/projects", project).await;
    let project_id = detail["project"]["id"].as_str().unwrap();
    let chapter_id = detail["chapters"][0]["id"].as_str().unwrap();
    let (_, cast) = request(&router, "POST", &format!("/api/projects/{project_id}/characters"), json!({"name":"旅人","appearance":"短发，黑色外套","reference_image_url":"/media/turnaround.png","locked":true})).await;
    let mut chapter: Chapter = state.db.get("chapters", chapter_id).unwrap();
    chapter.script = Some(Storyboard {
        title: "港口".into(),
        summary: String::new(),
        shots: vec![Shot {
            id: "shot".into(),
            number: 1,
            description: "旅人站在港口".into(),
            dialogue: String::new(),
            narration: String::new(),
            camera: "中景".into(),
            duration_seconds: 8,
            character_ids: vec![cast["id"].as_str().unwrap().into()],
            image_prompt: "A traveler at a harbor".into(),
            video_prompt: "Slow pan at the harbor".into(),
            image_url: None,
            video_url: None,
        }],
    });
    state.db.put("chapters", chapter_id, &chapter).unwrap();
    let (_, provider) = request(&router, "POST", "/api/providers", connection()).await;
    let req = json!({"project_id":project_id,"chapter_id":chapter_id,"provider_id":provider["id"],"kind":"videos"});
    let (status, error) = request(&router, "POST", "/api/jobs", req.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(error.to_string().contains("分镜图"));
    assert!(state.db.list::<Job>("jobs").unwrap().is_empty());
    chapter.script.as_mut().unwrap().shots[0].image_url = Some("/media/scene.png".into());
    state.db.put("chapters", chapter_id, &chapter).unwrap();
    let (status, job) = request(&router, "POST", "/api/jobs", req.clone()).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(
        state
            .db
            .get::<Chapter>("chapters", chapter_id)
            .unwrap()
            .script
            .unwrap()
            .shots[0]
            .duration_seconds,
        8
    );
    request(
        &router,
        "DELETE",
        &format!("/api/jobs/{}", job["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    let mut character: Character = state
        .db
        .get("characters", cast["id"].as_str().unwrap())
        .unwrap();
    character.locked = false;
    state
        .db
        .put("characters", &character.id, &character)
        .unwrap();
    assert_eq!(
        request(&router, "POST", "/api/jobs", req.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    let shot = &mut chapter.script.as_mut().unwrap().shots[0];
    shot.character_ids.clear();
    shot.image_url = None;
    state.db.put("chapters", chapter_id, &chapter).unwrap();
    let (status, queued) = request(&router, "POST", "/api/jobs", req).await;
    assert_eq!(status, StatusCode::OK, "{queued}");
    assert_eq!(queued["status"], "queued");
}
