use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use storyforge::{
    app, jobs,
    models::{Chapter, Job, Project, Storyboard},
    writing::NovelPlan,
    AppState,
};
use tokio::sync::Notify;
use tower::ServiceExt;

struct Reply {
    value: Value,
    status: StatusCode,
    release: Option<Arc<Notify>>,
}

impl Reply {
    fn json(value: Value) -> Self {
        Self {
            value,
            status: StatusCode::OK,
            release: None,
        }
    }
}

#[derive(Default)]
struct MockState {
    requests: Mutex<Vec<Value>>,
    replies: Mutex<VecDeque<Reply>>,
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

async fn chat(State(state): State<Arc<MockState>>, Json(request): Json<Value>) -> Response {
    state.requests.lock().unwrap().push(request);
    let reply = state
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected model request");
    if let Some(release) = reply.release {
        release.notified().await;
    }
    if reply.status.is_success() {
        Json(json!({"choices":[{"message":{"content":reply.value.to_string()}}]})).into_response()
    } else {
        (reply.status, Json(reply.value)).into_response()
    }
}

impl Mock {
    async fn new() -> Self {
        let state = Arc::new(MockState::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/v1/chat/completions", post(chat))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, state, task }
    }

    fn reply(&self, value: Value) {
        self.state
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::json(value));
    }

    fn delayed(&self, value: Value) -> Arc<Notify> {
        let release = Arc::new(Notify::new());
        self.state.replies.lock().unwrap().push_back(Reply {
            value,
            status: StatusCode::OK,
            release: Some(release.clone()),
        });
        release
    }

    async fn requested(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.state.requests.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap();
    }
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
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("invalid JSON: {}", String::from_utf8_lossy(&bytes)));
    (status, value)
}

async fn success(router: &Router, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(router, method, path, body).await;
    assert!(status.is_success(), "{method} {path}: {status} {value}");
    value
}

struct Fixture {
    _dir: tempfile::TempDir,
    state: AppState,
    router: Router,
    model: Mock,
}

impl Fixture {
    async fn new(worker: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let router = app(state.clone());
        let model = Mock::new().await;
        success(
            &router,
            "POST",
            "/api/providers",
            json!({
                "name":"novel mock", "kind":"text", "base_url":model.url,
                "model":"novel-writer", "enabled":true,"config":{"stream":false,"max_retries":0}
            }),
        )
        .await;
        if worker {
            jobs::start_worker(state.clone());
        }
        Self {
            _dir: directory,
            state,
            router,
            model,
        }
    }

    async fn project(&self, with_outline: bool) -> String {
        let mut plan = settings();
        if with_outline {
            plan["outline"] = outline()["outline"].clone();
        }
        success(
            &self.router,
            "POST",
            "/api/projects",
            json!({"title":"时间修补师", "novel":plan}),
        )
        .await["project"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn enqueue(&self, project: &str, kind: &str, chapter: Option<&str>) -> Job {
        let value = success(
            &self.router,
            "POST",
            "/api/jobs",
            json!({"project_id":project,"kind":kind,"chapter_id":chapter}),
        )
        .await;
        serde_json::from_value(value).unwrap()
    }

    async fn ended(&self, id: &str) -> Job {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let job: Job = self.state.db.get("jobs", id).unwrap();
                if matches!(job.status.as_str(), "completed" | "failed" | "cancelled") {
                    return job;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn generate(&self, project: &str, kind: &str, chapter: Option<&str>) -> Job {
        let job = self.enqueue(project, kind, chapter).await;
        let result = self.ended(&job.id).await;
        assert_eq!(result.status, "completed", "{result:?}");
        result
    }

    fn chapters(&self, project: &str) -> Vec<Chapter> {
        let mut chapters: Vec<_> = self
            .state
            .db
            .list::<Chapter>("chapters")
            .unwrap()
            .into_iter()
            .filter(|c| c.project_id == project)
            .collect();
        chapters.sort_by_key(|chapter| chapter.number);
        chapters
    }

    async fn plan(&self, project: &str) -> Value {
        success(
            &self.router,
            "GET",
            &format!("/api/projects/{project}/novel"),
            Value::Null,
        )
        .await
    }
}

fn settings() -> Value {
    json!({"idea":"钟表师修补时间裂缝，寻找失踪的姐姐。", "genre":"悬疑奇幻", "writing_style":"克制细腻，第三人称叙事", "chapter_count":2,"target_words":500})
}

fn outline() -> Value {
    json!({"outline":[
        {"number":1,"title":"停摆的钟","summary":"沈知微在钟铺发现姐姐留下的时钟，进入雾巷。"},
        {"number":2,"title":"时间裂缝","summary":"沈知微在雾巷修复裂缝，找回姐姐并付出代价。"}
    ]})
}

fn prose(number: u32) -> Value {
    json!({"title":format!("第{number}章 时钟"),"content":format!("沈知微推开钟铺的门。第{number}道钟声响起，她握紧姐姐留下的旧怀表。雾气从门缝渗进来，她沿着刻痕走入夜色。"),"summary":format!("原始摘要{number}：沈知微带着怀表进入雾巷。")})
}

fn chapter_value(f: &Fixture, id: &str) -> Value {
    serde_json::to_value(f.state.db.get::<Chapter>("chapters", id).unwrap()).unwrap()
}

#[tokio::test]
async fn plan_creation_validation_legacy_export_and_deletion() {
    let f = Fixture::new(false).await;
    let (status, _) = request(
        &f.router,
        "POST",
        "/api/projects",
        json!({"title":"invalid","novel":{"idea":"hello","chapter_count":0}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(f.state.db.list::<Project>("projects").unwrap().is_empty());
    assert!(f.state.db.list::<NovelPlan>("novels").unwrap().is_empty());
    let id = f.project(false).await;
    let plan = f.plan(&id).await;
    assert_eq!(plan["idea"], settings()["idea"]);
    assert_eq!(plan["project_id"], id);
    for (field, invalid) in [
        ("idea", json!(" ")),
        ("idea", json!("思".repeat(10001))),
        ("genre", json!("x".repeat(101))),
        ("writing_style", json!("x".repeat(2001))),
        ("chapter_count", json!(201)),
        ("target_words", json!(299)),
        ("target_words", json!(5001)),
        ("outline", json!([{"number":1,"title":"a","summary":"b"}])),
    ] {
        let mut input = plan.clone();
        input[field] = invalid;
        let (status, _) = request(
            &f.router,
            "PUT",
            &format!("/api/projects/{id}/novel"),
            input,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert_eq!(f.plan(&id).await, plan, "invalid edit mutated {field}");
    }
    let mut input = settings();
    input["outline"] = outline()["outline"].clone();
    let saved = success(
        &f.router,
        "PUT",
        &format!("/api/projects/{id}/novel"),
        input,
    )
    .await;
    assert_eq!(saved["outline"][1]["number"], 2);
    let exported = success(
        &f.router,
        "GET",
        &format!("/api/projects/{id}/export"),
        Value::Null,
    )
    .await;
    assert_eq!(exported["novel"], saved);
    let legacy = success(
        &f.router,
        "POST",
        "/api/projects/import",
        json!({"title":"旧小说","description":"原作简介","content":"第一章 旧时钟\n旧小说正文。"}),
    )
    .await;
    let legacy_id = legacy["project"]["id"].as_str().unwrap();
    assert_eq!(legacy["chapters"].as_array().unwrap().len(), 1);
    let default = f.plan(legacy_id).await;
    assert_eq!(default["idea"], "原作简介");
    assert_eq!(default["chapter_count"], 12);
    assert_eq!(default["target_words"], 2000);
    assert_eq!(default["outline"], json!([]));
    success(
        &f.router,
        "DELETE",
        &format!("/api/projects/{id}"),
        Value::Null,
    )
    .await;
    assert!(f.state.db.get::<NovelPlan>("novels", &id).is_err());
    assert_eq!(
        request(
            &f.router,
            "GET",
            &format!("/api/projects/{id}/novel"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn outline_then_each_chapter_uses_full_plan_and_latest_edited_prose() {
    let f = Fixture::new(true).await;
    let id = f.project(false).await;
    f.model.reply(outline());
    f.generate(&id, "novel_outline", None).await;
    let plan = f.plan(&id).await;
    assert_eq!(plan["outline"], outline()["outline"]);
    f.model.reply(prose(1));
    let first_job = f.generate(&id, "novel_chapter", None).await;
    assert_eq!(first_job.payload["chapter_number"], 1);
    let first = f.chapters(&id).remove(0);
    assert_eq!(first.status, "imported");
    let edited = "人工修订：沈知微把旧怀表留在钟铺，手中只拿着姐姐的红丝带。";
    let changed = success(
        &f.router,
        "PUT",
        &format!("/api/chapters/{}", first.id),
        json!({"title":"人工新标题","content":edited}),
    )
    .await;
    assert_eq!(changed["summary"], "");
    f.model.reply(prose(2));
    let second_job = f.generate(&id, "novel_chapter", None).await;
    assert_eq!(second_job.payload["chapter_number"], 2);
    let chapters = f.chapters(&id);
    assert_eq!(
        chapters.iter().map(|c| c.number).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(chapters[0].id, first.id);
    assert_eq!(chapters[0].content, edited);
    let calls = f.model.state.requests.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    let context: Value =
        serde_json::from_str(calls[2]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(context["novel"]["idea"], settings()["idea"]);
    assert_eq!(context["novel"]["genre"], settings()["genre"]);
    assert_eq!(
        context["novel"]["writing_style"],
        settings()["writing_style"]
    );
    assert_eq!(context["novel"]["outline"], outline()["outline"]);
    assert_eq!(context["target_chapter"]["number"], 2);
    assert_eq!(context["previous_chapters"][0]["summary"], "");
    assert_eq!(context["previous_chapters"][0]["content_excerpt"], edited);
    assert_eq!(context["recent_manuscript"][0]["content"], edited);
    assert!(!context.to_string().contains("原始摘要1"));
    drop(calls);
    let (status, _) = request(
        &f.router,
        "POST",
        "/api/jobs",
        json!({"project_id":id,"kind":"novel_chapter"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = request(
        &f.router,
        "POST",
        "/api/jobs",
        json!({"project_id":id,"kind":"novel_outline"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

fn attach_assets(f: &Fixture, chapter: &Chapter) -> Value {
    let mut chapter = chapter.clone();
    chapter.script = Some(Storyboard {
        title: "已有分镜".into(),
        summary: chapter.summary.clone(),
        shots: vec![],
    });
    chapter.video_url = Some(format!("https://example.test/{}.mp4", chapter.number));
    chapter.status = "video_ready".into();
    f.state.db.put("chapters", &chapter.id, &chapter).unwrap();
    serde_json::to_value(chapter).unwrap()
}

#[tokio::test]
async fn rewrite_only_commits_valid_complete_uncancelled_output_and_clears_its_own_assets() {
    let f = Fixture::new(true).await;
    let id = f.project(true).await;
    for n in [1, 2] {
        f.model.reply(prose(n));
        f.generate(&id, "novel_chapter", None).await;
    }
    let chapters = f.chapters(&id);
    let first = attach_assets(&f, &chapters[0]);
    let second = attach_assets(&f, &chapters[1]);
    f.model
        .reply(json!({"title":"坏输出","content":" ","summary":"不能保存"}));
    let invalid = f.enqueue(&id, "novel_chapter", Some(&chapters[0].id)).await;
    assert_eq!(f.ended(&invalid.id).await.status, "failed");
    assert_eq!(chapter_value(&f, &chapters[0].id), first);
    f.model.state.replies.lock().unwrap().push_back(Reply {
        value: json!({"error":"gateway timeout"}),
        status: StatusCode::GATEWAY_TIMEOUT,
        release: None,
    });
    let error = f.enqueue(&id, "novel_chapter", Some(&chapters[0].id)).await;
    assert_eq!(f.ended(&error.id).await.status, "failed");
    assert_eq!(chapter_value(&f, &chapters[0].id), first);
    let release = f.model.delayed(prose(1));
    let pending = f.enqueue(&id, "novel_chapter", Some(&chapters[0].id)).await;
    f.model.requested(5).await;
    let (status, _) = request(
        &f.router,
        "PUT",
        &format!("/api/projects/{id}/novel"),
        f.plan(&id).await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    success(
        &f.router,
        "POST",
        &format!("/api/jobs/{}/cancel", pending.id),
        json!({}),
    )
    .await;
    release.notify_one();
    assert_eq!(f.ended(&pending.id).await.status, "cancelled");
    f.model.reply(json!({"title":"重写完成","content":"新的完整正文。沈知微终于找到姐姐，时钟重新走动。","summary":"姐妹重逢。"}));
    let retried = success(
        &f.router,
        "POST",
        &format!("/api/jobs/{}/retry", pending.id),
        json!({}),
    )
    .await;
    let completed = f.ended(retried["id"].as_str().unwrap()).await;
    assert_eq!(completed.status, "completed", "{completed:?}");
    assert_eq!(completed.payload["chapter_number"], 1);
    let rewritten = chapter_value(&f, &chapters[0].id);
    assert_eq!(rewritten["id"], first["id"]);
    assert_eq!(rewritten["title"], "重写完成");
    assert_eq!(rewritten["script"], Value::Null);
    assert_eq!(rewritten["video_url"], Value::Null);
    assert_eq!(chapter_value(&f, &chapters[1].id), second);
}

#[tokio::test]
async fn outline_validation_and_written_entry_guards_preserve_previous_plan() {
    let f = Fixture::new(true).await;
    let id = f.project(true).await;
    let original = f.plan(&id).await;
    f.model
        .reply(json!({"outline":[{"number":1,"title":"不完整","summary":"只有一章"}]}));
    let invalid = f.enqueue(&id, "novel_outline", None).await;
    assert_eq!(f.ended(&invalid.id).await.status, "failed");
    assert_eq!(f.plan(&id).await, original);
    let mut duplicate = original.clone();
    duplicate["outline"][1]["number"] = json!(1);
    assert_eq!(
        request(
            &f.router,
            "PUT",
            &format!("/api/projects/{id}/novel"),
            duplicate
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    f.model.reply(prose(1));
    f.generate(&id, "novel_chapter", None).await;
    let mut changed = original.clone();
    changed["outline"][0]["summary"] = json!("改写已写剧情");
    assert_eq!(
        request(
            &f.router,
            "PUT",
            &format!("/api/projects/{id}/novel"),
            changed
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut changed = original.clone();
    changed["outline"] = json!([]);
    assert_eq!(
        request(
            &f.router,
            "PUT",
            &format!("/api/projects/{id}/novel"),
            changed
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut future = original.clone();
    future["outline"][1]["summary"] = json!("姐姐主动归来，姐妹一起修补时钟。");
    future["writing_style"] = json!("更舒缓的节奏");
    let saved = success(
        &f.router,
        "PUT",
        &format!("/api/projects/{id}/novel"),
        future,
    )
    .await;
    assert_eq!(saved["outline"][0], original["outline"][0]);
    assert_ne!(saved["outline"][1], original["outline"][1]);
}

#[tokio::test]
async fn queued_and_cancelled_jobs_cannot_retarget_or_use_stale_plan() {
    let f = Fixture::new(false).await;
    let id = f.project(true).await;
    let queued = f.enqueue(&id, "novel_chapter", None).await;
    assert_eq!(
        request(
            &f.router,
            "POST",
            "/api/jobs",
            json!({"project_id":id,"kind":"novel_chapter","chapter_number":1})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let plan = f.plan(&id).await;
    assert_eq!(
        request(
            &f.router,
            "PUT",
            &format!("/api/projects/{id}/novel"),
            plan.clone()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    success(
        &f.router,
        "POST",
        &format!("/api/jobs/{}/cancel", queued.id),
        json!({}),
    )
    .await;
    let mut edited = plan.clone();
    edited["idea"] = json!("新的故事思路");
    success(
        &f.router,
        "PUT",
        &format!("/api/projects/{id}/novel"),
        edited,
    )
    .await;
    assert_eq!(
        request(
            &f.router,
            "POST",
            &format!("/api/jobs/{}/retry", queued.id),
            json!({})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let pending = f.enqueue(&id, "novel_chapter", None).await;
    success(
        &f.router,
        "POST",
        &format!("/api/jobs/{}/cancel", pending.id),
        json!({}),
    )
    .await;
    jobs::start_worker(f.state.clone());
    f.model.reply(prose(1));
    f.generate(&id, "novel_chapter", None).await;
    let before = f.chapters(&id);
    assert_eq!(
        request(
            &f.router,
            "POST",
            "/api/jobs",
            json!({"project_id":id,"kind":"novel_chapter","chapter_number":1})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &f.router,
            "POST",
            &format!("/api/jobs/{}/retry", pending.id),
            json!({})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.chapters(&id).len(), before.len());
    assert_eq!(f.model.state.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn stale_source_during_request_and_before_worker_start_cannot_overwrite_prose() {
    let f = Fixture::new(false).await;
    let id = f.project(true).await;
    let queued = f.enqueue(&id, "novel_chapter", None).await;
    let mut plan: NovelPlan = f.state.db.get("novels", &id).unwrap();
    plan.idea = "外部更新的思路".into();
    f.state.db.put("novels", &id, &plan).unwrap();
    jobs::start_worker(f.state.clone());
    let failed = f.ended(&queued.id).await;
    assert_eq!(failed.status, "failed");
    assert!(f.model.state.requests.lock().unwrap().is_empty());
    f.model.reply(prose(1));
    f.generate(&id, "novel_chapter", None).await;
    let chapter = f.chapters(&id).remove(0);
    let release = f.model.delayed(prose(1));
    let writing = f.enqueue(&id, "novel_chapter", Some(&chapter.id)).await;
    f.model.requested(2).await;
    let mut edited = chapter.clone();
    edited.content = "外部人工修订正文，不得覆盖。".into();
    edited.summary.clear();
    f.state.db.put("chapters", &edited.id, &edited).unwrap();
    release.notify_one();
    assert_eq!(f.ended(&writing.id).await.status, "failed");
    assert_eq!(f.chapters(&id)[0].content, edited.content);
}
