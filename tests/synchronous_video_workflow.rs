//! Prompt-only video templates must work without bypassing character reference rules.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, Method, StatusCode},
    Json, Router,
};
use serde_json::{json, Value};
use storyforge::{app, jobs, models::*, AppState};
use tower::ServiceExt;

fn prompt_only_config() -> Value {
    json!({
        "reference_mode":"none", "video_path":"/videos/generations", "url_pointer":"/url",
        "request_template":{"model":"{{model}}","prompt":"{{prompt}}","duration":"{{duration}}","size":"864x480","seed":"{{seed}}"}
    })
}

fn fixture(state: &AppState, base_url: String) -> (Project, Chapter, Provider) {
    let project = Project {
        id: "project".into(),
        title: "空镜测试".into(),
        author: String::new(),
        description: String::new(),
        style: "电影写实".into(),
        aspect_ratio: "16:9".into(),
        created_at: now(),
        updated_at: now(),
    };
    let chapter = Chapter {
        id: "chapter".into(),
        project_id: project.id.clone(),
        number: 1,
        title: "湖上清晨".into(),
        content: "红灯笼飘过晨雾中的湖面。".into(),
        summary: String::new(),
        status: "script_ready".into(),
        script: Some(Storyboard {
            title: "湖上清晨".into(),
            summary: String::new(),
            shots: vec![Shot {
                id: "shot".into(),
                number: 1,
                description: "红灯笼飘过湖面".into(),
                dialogue: String::new(),
                narration: String::new(),
                camera: "远景".into(),
                duration_seconds: 5,
                character_ids: vec![],
                image_prompt: "A red paper lantern above a misty lake.".into(),
                video_prompt: "A red paper lantern drifting over a misty lake.".into(),
                image_url: None,
                video_url: None,
            }],
        }),
        video_url: None,
    };
    let provider = Provider {
        id: "provider".into(),
        name: "同步文生视频".into(),
        kind: "video".into(),
        base_url,
        api_key: String::new(),
        model: "wakeloom-video".into(),
        enabled: true,
        config: prompt_only_config(),
    };
    state.db.put("projects", &project.id, &project).unwrap();
    state.db.put("chapters", &chapter.id, &chapter).unwrap();
    state.db.put("providers", &provider.id, &provider).unwrap();
    (project, chapter, provider)
}

async fn enqueue(router: &Router) -> (StatusCode, Value) {
    let response = router.clone().oneshot(
        Request::builder().method("POST").uri("/api/jobs")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"project_id":"project","chapter_id":"chapter","kind":"videos","provider_id":"provider"}).to_string())).unwrap()
    ).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

type Requests = Arc<Mutex<Vec<(Method, String, Value)>>>;

async fn synchronous_video(State(requests): State<Requests>, request: Request) -> Json<Value> {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    requests.lock().unwrap().push((
        parts.method,
        parts.uri.path().into(),
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ));
    Json(
        json!({"created":1,"model":"wakeloom-video","duration":5.167,"width":864,"height":480,"seed":42,"url":"https://cdn.example/generated.mp4"}),
    )
}

#[tokio::test]
async fn prompt_only_video_without_first_frame_completes_without_polling() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    let requests = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/gpuz/v1", listener.local_addr().unwrap());
    let mock_app = Router::new()
        .fallback(synchronous_video)
        .with_state(requests.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, mock_app).await.unwrap();
    });
    fixture(&state, base_url);
    let router = app(state.clone());
    jobs::start_worker(state.clone());
    let (status, created) = enqueue(&router).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let job = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let job: Job = state.db.get("jobs", id).unwrap();
            if !matches!(job.status.as_str(), "queued" | "running") {
                break job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(job.status, "completed", "{job:?}");
    assert_eq!(job.payload["remote_videos"], json!({}));
    let chapter: Chapter = state.db.get("chapters", "chapter").unwrap();
    assert_eq!(chapter.status, "video_ready");
    let shot = &chapter.script.as_ref().unwrap().shots[0];
    assert_eq!(shot.image_url, None);
    assert_eq!(
        shot.video_url.as_deref(),
        Some("https://cdn.example/generated.mp4")
    );
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "synchronous completion must not start polling"
    );
    let (method, path, body) = &requests[0];
    assert_eq!(*method, Method::POST);
    assert_eq!(path, "/gpuz/v1/videos/generations");
    assert_eq!(body.as_object().unwrap().len(), 5);
    assert_eq!(body["duration"], 5);
    assert_eq!(body["seed"], 42);
    assert_eq!(body["size"], "864x480");
    server.abort();
}

#[tokio::test]
async fn cast_guards_and_default_first_frame_requirement_preserve_existing_data() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    let (_, mut chapter, mut provider) = fixture(&state, "http://127.0.0.1:1/v1".into());
    let router = app(state.clone());
    provider.config = json!({});
    state.db.put("providers", &provider.id, &provider).unwrap();
    let (status, error) = enqueue(&router).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("分镜图"));

    provider.config = prompt_only_config();
    state.db.put("providers", &provider.id, &provider).unwrap();
    let mut character = Character {
        id: "character".into(),
        project_id: "project".into(),
        name: "旅人".into(),
        aliases: vec![],
        description: "湖边旅人".into(),
        appearance: "短发".into(),
        voice: String::new(),
        wardrobe: "黑色外套".into(),
        reference_image_url: Some("/media/reference.png".into()),
        seed: 42,
        locked: true,
        version: 1,
    };
    chapter.script.as_mut().unwrap().shots[0].character_ids = vec![character.id.clone()];
    chapter.video_url = Some("/media/old-chapter.mp4".into());
    state.db.put("chapters", &chapter.id, &chapter).unwrap();
    state
        .db
        .put("characters", &character.id, &character)
        .unwrap();
    let (status, error) = enqueue(&router).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("人物参考图"));

    provider.config["reference_mode"] = json!("images");
    state.db.put("providers", &provider.id, &provider).unwrap();
    let (status, error) = enqueue(&router).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("reference_images"));

    character.locked = false;
    state
        .db
        .put("characters", &character.id, &character)
        .unwrap();
    let (status, error) = enqueue(&router).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("锁定"));
    assert!(state.db.list::<Job>("jobs").unwrap().is_empty());
    let saved: Chapter = state.db.get("chapters", &chapter.id).unwrap();
    assert_eq!(json!(saved), json!(chapter));
}

#[tokio::test]
async fn first_frame_mode_requires_a_scene_for_every_shot_and_keeps_cast_guards() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::open(directory.path()).unwrap();
    let (_, mut chapter, mut provider) = fixture(&state, "http://127.0.0.1:1/v1".into());
    let router = app(state.clone());
    provider.config = json!({"reference_mode":"first_frame","request_template":{"prompt":"{{prompt}}","reference_images":"{{reference_images}}"}});
    state.db.put("providers", &provider.id, &provider).unwrap();
    for image in [None, Some(""), Some(" ")] {
        chapter.script.as_mut().unwrap().shots[0].image_url = image.map(str::to_string);
        state.db.put("chapters", &chapter.id, &chapter).unwrap();
        let (status, error) = enqueue(&router).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert!(error.to_string().contains("分镜图"), "{error}");
    }
    chapter.script.as_mut().unwrap().shots[0].image_url = Some("/media/scene.png".into());
    state.db.put("chapters", &chapter.id, &chapter).unwrap();
    provider.config["request_template"] = json!({"prompt":"{{prompt}}"});
    state.db.put("providers", &provider.id, &provider).unwrap();
    let (status, error) = enqueue(&router).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("{{reference_images}}"));
    provider.config["request_template"]["reference_images"] = json!("{{reference_images}}");
    state.db.put("providers", &provider.id, &provider).unwrap();
    for (id, locked, reference) in [("one", true, Some("/media/one.png")), ("two", false, None)] {
        let cast = Character {
            id: id.into(),
            project_id: "project".into(),
            name: id.into(),
            aliases: vec![],
            description: "Traveler".into(),
            appearance: "Black jacket".into(),
            voice: String::new(),
            wardrobe: String::new(),
            reference_image_url: reference.map(str::to_string),
            seed: 42,
            locked,
            version: 1,
        };
        state.db.put("characters", id, &cast).unwrap();
    }
    chapter.script.as_mut().unwrap().shots[0].character_ids = vec!["one".into(), "two".into()];
    state.db.put("chapters", &chapter.id, &chapter).unwrap();
    let (status, error) = enqueue(&router).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("锁定"));
    let mut cast: Character = state.db.get("characters", "two").unwrap();
    cast.locked = true;
    state.db.put("characters", &cast.id, &cast).unwrap();
    assert_eq!(
        enqueue(&router).await.0,
        StatusCode::BAD_REQUEST,
        "locked characters still need a reference image"
    );
    cast.reference_image_url = Some("/media/two.png".into());
    state.db.put("characters", &cast.id, &cast).unwrap();
    assert!(state.db.list::<Job>("jobs").unwrap().is_empty());
    let (status, job) = enqueue(&router).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(state.db.list::<Job>("jobs").unwrap().len(), 1);
}
