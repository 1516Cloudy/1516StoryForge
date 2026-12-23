use crate::{
    db::Db,
    error::{ApiError, ApiResult},
    models::*,
    providers::{self, VideoSubmission},
    writing, AppState,
};
use axum::{
    extract::{Path as ApiPath, Query, State},
    routing::{delete, get, post},
    Json, Router,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/jobs", get(list).post(create))
        .route("/api/jobs/{id}", delete(delete_job))
        .route("/api/jobs/{id}/cancel", post(cancel))
        .route("/api/jobs/{id}/retry", post(retry))
}

#[derive(Deserialize)]
struct JobQuery {
    project_id: Option<String>,
}

async fn list(
    State(state): State<AppState>,
    Query(query): Query<JobQuery>,
) -> ApiResult<Json<Vec<Job>>> {
    let mut jobs: Vec<Job> = state.db.list("jobs")?;
    jobs.retain(|j| {
        query
            .project_id
            .as_ref()
            .is_none_or(|id| id == &j.project_id)
    });
    jobs.reverse(); // The database returns jobs in submission order.
    Ok(Json(jobs.into_iter().map(public_job).collect()))
}

fn public_job(mut job: Job) -> Job {
    // Polling must not resend the full novel or model request configuration.
    if let Some(payload) = job.payload.as_object_mut() {
        payload.remove("source");
        payload.remove("provider");
        payload.remove("refresh_source");
    }
    job
}

#[derive(Clone, Deserialize)]
pub struct JobRequest {
    pub project_id: String,
    pub chapter_id: Option<String>,
    pub chapter_number: Option<u32>,
    pub kind: String,
    pub provider_id: Option<String>,
    pub character_id: Option<String>,
    pub shot_ids: Option<Vec<String>>,
}

impl JobRequest {
    fn from_job(job: &Job) -> ApiResult<Self> {
        Ok(Self {
            project_id: job.project_id.clone(),
            chapter_id: job.chapter_id.clone(),
            chapter_number: None,
            kind: job.kind.clone(),
            provider_id: job.provider_id.clone(),
            character_id: job
                .payload
                .get("character_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            shot_ids: job
                .payload
                .get("shot_ids")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()?,
        })
    }
}

fn provider_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "characters" | "script" | "novel_outline" | "novel_chapter" => Some("text"),
        "images" | "portrait" => Some("image"),
        "videos" => Some("video"),
        _ => None,
    }
}

fn provider_signature(provider: Option<&Provider>) -> Value {
    json!(provider
        .map(|p| json!({"id":p.id,"model":p.model,"base_url":p.base_url,"config":p.config})))
}

fn selected_provider(state: &AppState, req: &JobRequest) -> ApiResult<Option<Provider>> {
    let Some(kind) = provider_kind(&req.kind) else {
        return Ok(None);
    };
    let provider = if let Some(id) = &req.provider_id {
        state.db.get::<Provider>("providers", id)?
    } else {
        state
            .db
            .list::<Provider>("providers")?
            .into_iter()
            .find(|p| p.kind == kind && p.enabled)
            .ok_or_else(|| ApiError::bad(format!("请先在模型设置中配置并启用{kind}模型")))?
    };
    if provider.kind != kind || !provider.enabled {
        return Err(ApiError::bad("模型类型不匹配或模型未启用"));
    }
    Ok(Some(provider))
}

fn project_characters(state: &AppState, project_id: &str) -> ApiResult<Vec<Character>> {
    let mut characters: Vec<Character> = state
        .db
        .list::<Character>("characters")?
        .into_iter()
        .filter(|c| c.project_id == project_id)
        .collect();
    characters.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(characters)
}

fn snapshot(
    kind: &str,
    project: &Project,
    chapter: Option<&Chapter>,
    characters: &[Character],
) -> Value {
    let shots=chapter.and_then(|c|c.script.as_ref()).map(|script| script.shots.iter().map(|s|json!({"id":s.id,"number":s.number,"description":s.description,"dialogue":s.dialogue,"narration":s.narration,"camera":s.camera,"duration_seconds":s.duration_seconds,"character_ids":s.character_ids,"image_prompt":s.image_prompt,"video_prompt":s.video_prompt})).collect::<Vec<_>>());
    let input_media = match kind {
        "videos" => chapter.and_then(|c| c.script.as_ref()).map(|b| {
            b.shots
                .iter()
                .map(|s| json!({"id":s.id,"image_url":s.image_url}))
                .collect::<Vec<_>>()
        }),
        "compose" => chapter.and_then(|c| c.script.as_ref()).map(|b| {
            b.shots
                .iter()
                .map(|s| json!({"id":s.id,"video_url":s.video_url}))
                .collect::<Vec<_>>()
        }),
        _ => None,
    };
    json!({"style":project.style,"aspect_ratio":project.aspect_ratio,"content":chapter.map(|c|&c.content),"shots":shots,"characters":characters,"input_media":input_media})
}

fn source_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    project: &Project,
    chapter: Option<&Chapter>,
    characters: &[Character],
) -> ApiResult<Value> {
    if matches!(kind, "novel_outline" | "novel_chapter") {
        return writing::source_tx(tx, project);
    }
    let mut source = snapshot(kind, project, chapter, characters);
    if kind == "characters" && chapter.is_none() {
        let mut chapters: Vec<Chapter> = Db::list_tx::<Chapter>(tx, "chapters")?
            .into_iter()
            .filter(|c| c.project_id == project.id)
            .collect();
        chapters.sort_by_key(|c| c.number);
        source["chapters"] = json!(chapters
            .iter()
            .map(|c| json!({"id":c.id,"title":c.title,"content":c.content}))
            .collect::<Vec<_>>());
    }
    Ok(source)
}

fn ensure_references(characters: &[Character], shots: &[Shot]) -> ApiResult<()> {
    for shot in shots {
        for id in &shot.character_ids {
            let c = characters
                .iter()
                .find(|c| &c.id == id)
                .ok_or_else(|| ApiError::bad("分镜引用了不存在的人物，请重新生成或编辑分镜"))?;
            if !c.locked || c.reference_image_url.as_deref().is_none_or(str::is_empty) {
                return Err(ApiError::bad(format!(
                    "请为「{}」设置参考图并锁定档案后再生成镜头",
                    c.name
                )));
            }
        }
    }
    Ok(())
}

fn validate_inputs(
    tx: &rusqlite::Transaction<'_>,
    req: &JobRequest,
    project: &Project,
    chapter: Option<&Chapter>,
    characters: &[Character],
    provider: Option<&Provider>,
    previous: Option<&Job>,
) -> ApiResult<Option<u32>> {
    if chapter.is_some_and(|c| c.project_id != project.id) {
        return Err(ApiError::bad("章节不属于当前作品"));
    }
    let chapter_number = if matches!(req.kind.as_str(), "novel_outline" | "novel_chapter") {
        if req.character_id.is_some() || req.shot_ids.is_some() {
            return Err(ApiError::bad("小说写作任务不接受人物或分镜选择"));
        }
        writing::prepare_job(tx, project, &req.kind, chapter, previous)?
    } else {
        None
    };
    if req.chapter_number.is_some() && req.chapter_number != chapter_number {
        return Err(ApiError::conflict("目标章节已变化，请重新选择章节"));
    }
    if req.kind == "characters"
        && !Db::list_tx::<Chapter>(tx, "chapters")?
            .iter()
            .any(|c| c.project_id == project.id && !c.content.trim().is_empty())
    {
        return Err(ApiError::bad("请先导入小说"));
    }
    if req.kind == "portrait" {
        let id = req
            .character_id
            .as_deref()
            .ok_or_else(|| ApiError::bad("缺少人物 ID"))?;
        let c = characters
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| ApiError::bad("人物不属于当前作品"))?;
        if c.locked {
            return Err(ApiError::conflict("请先解锁人物档案，再重新生成参考图"));
        }
    }
    if matches!(
        req.kind.as_str(),
        "script" | "images" | "videos" | "compose"
    ) {
        let c = chapter.ok_or_else(|| ApiError::bad("请选择章节"))?;
        if req.kind == "script" {
            if characters.is_empty() || characters.iter().any(|c| !c.locked) {
                return Err(ApiError::bad("请先提取人物，并确认锁定所有角色档案"));
            }
            if c.content.chars().count() > 30000 {
                return Err(ApiError::bad("单章超过 30000 字，请拆分章节后再生成剧本"));
            }
        } else {
            let script = c
                .script
                .as_ref()
                .ok_or_else(|| ApiError::bad("请先生成分镜剧本"))?;
            if script.shots.is_empty() {
                return Err(ApiError::bad("分镜剧本为空"));
            }
            if let Some(ids) = &req.shot_ids {
                if ids.is_empty()
                    || ids
                        .iter()
                        .any(|id| !script.shots.iter().any(|s| &s.id == id))
                {
                    return Err(ApiError::bad("分镜选择无效"));
                }
            }
            let shots: Vec<Shot> = script
                .shots
                .iter()
                .filter(|s| req.shot_ids.as_ref().is_none_or(|ids| ids.contains(&s.id)))
                .cloned()
                .collect();
            if req.kind != "compose" {
                ensure_references(characters, &shots)?;
            }
            if req.kind == "images"
                && provider
                    .and_then(|p| p.config.get("reference_mode"))
                    .and_then(Value::as_str)
                    .unwrap_or("none")
                    == "none"
                && shots.iter().any(|s| !s.character_ids.is_empty())
            {
                return Err(ApiError::bad("此图像接口未启用参考图。请到“模型连接”配置当前图像模型，在“图像参考方式”中选择服务商支持的标准图片编辑或自定义网关方式"));
            }
            if req.kind == "videos" && shots.iter().any(|s| !s.character_ids.is_empty()) {
                let p = provider.unwrap();
                if crate::gradio::is_h3(p) {
                    if shots.iter().any(|s| {
                        !s.character_ids.is_empty()
                            && s.image_url.as_deref().is_none_or(str::is_empty)
                    }) {
                        return Err(ApiError::bad(
                            "MiniMax-H3 人物镜头需要先生成分镜图；平台会将分镜画面作为视频首帧",
                        ));
                    }
                } else {
                    if !matches!(
                        p.config.get("reference_mode").and_then(Value::as_str),
                        Some("images" | "first_frame")
                    ) {
                        return Err(ApiError::bad("人物视频未启用角色参考图。请在模型连接的视频配置中，将“人物参考图”设为传递角色参考图或使用分镜首帧，并确认服务商支持"));
                    }
                    if p.config
                        .get("request_template")
                        .is_some_and(|t| !t.to_string().contains("{{reference_images}}"))
                    {
                        return Err(ApiError::bad("当前自定义视频请求模板没有传递人物参考图，请在高级配置中为模板添加 {{reference_images}}，或移除模板以使用默认请求"));
                    }
                }
            }
            let first_frame = provider.is_some_and(|p| {
                !crate::gradio::is_h3(p)
                    && p.config.get("reference_mode").and_then(Value::as_str) == Some("first_frame")
            });
            if req.kind == "videos" && first_frame {
                if provider
                    .unwrap()
                    .config
                    .get("request_template")
                    .is_some_and(|t| !t.to_string().contains("{{reference_images}}"))
                {
                    return Err(ApiError::bad("当前自定义视频请求模板没有传递分镜首帧，请在高级配置中为模板添加 {{reference_images}}，或移除模板以使用默认请求"));
                }
                if shots.iter().any(|s| {
                    s.image_url
                        .as_deref()
                        .is_none_or(|url| url.trim().is_empty())
                }) {
                    return Err(ApiError::bad(
                        "“人物参考图”已设为分镜首帧，请先为所选镜头生成分镜图，再生成视频",
                    ));
                }
            }
            let needs_first_frame = provider.is_none_or(|p| {
                !crate::gradio::is_h3(p)
                    && p.config
                        .get("request_template")
                        .filter(|t| t.is_object())
                        .is_none_or(|t| t.to_string().contains("{{image_url}}"))
            });
            if req.kind == "videos"
                && needs_first_frame
                && shots.iter().any(|s| s.image_url.is_none())
            {
                return Err(ApiError::bad("请先为所选镜头生成分镜图，再生成视频"));
            }
            if req.kind == "compose" && script.shots.iter().any(|s| s.video_url.is_none()) {
                return Err(ApiError::bad("请先完成所有镜头视频"));
            }
        }
    }
    Ok(chapter_number)
}

fn enqueue(state: &AppState, req: JobRequest, resume: Option<&Job>) -> ApiResult<Job> {
    if ![
        "characters",
        "portrait",
        "script",
        "images",
        "videos",
        "compose",
        "novel_outline",
        "novel_chapter",
    ]
    .contains(&req.kind.as_str())
    {
        return Err(ApiError::bad("不支持的任务类型"));
    }
    let provider = selected_provider(state, &req)?;
    state.db.transaction(|tx| {
        let provider = provider
            .as_ref()
            .map(|p| Db::get_tx::<Provider>(tx, "providers", &p.id))
            .transpose()?;
        if provider
            .as_ref()
            .is_some_and(|p| !p.enabled || Some(p.kind.as_str()) != provider_kind(&req.kind))
        {
            return Err(ApiError::conflict("模型配置已改变，请重新创建任务"));
        }
        let project: Project = Db::get_tx(tx, "projects", &req.project_id)?;
        let active: Vec<Job> = Db::list_tx::<Job>(tx, "jobs")?
            .into_iter()
            .filter(|j| {
                j.project_id == project.id && matches!(j.status.as_str(), "queued" | "running")
            })
            .collect();
        let mut characters: Vec<Character> = Db::list_tx::<Character>(tx, "characters")?
            .into_iter()
            .filter(|c| c.project_id == project.id)
            .collect();
        characters.sort_by(|a, b| a.id.cmp(&b.id));
        let chapter: Option<Chapter> = req
            .chapter_id
            .as_ref()
            .map(|id| Db::get_tx(tx, "chapters", id))
            .transpose()?;
        let chapter_number = validate_inputs(
            tx,
            &req,
            &project,
            chapter.as_ref(),
            &characters,
            provider.as_ref(),
            resume,
        )?;
        if active
            .iter()
            .filter(|j| j.kind == req.kind)
            .any(|j| match req.kind.as_str() {
                "novel_outline" => true,
                "novel_chapter" => {
                    j.payload["chapter_number"].as_u64() == chapter_number.map(u64::from)
                }
                _ => false,
            })
        {
            return Err(ApiError::conflict("该小说大纲或章节已有生成任务"));
        }
        let source = source_tx(tx, &req.kind, &project, chapter.as_ref(), &characters)?;
        let mut payload = json!({
            "character_id": req.character_id,
            "shot_ids": req.shot_ids,
            "source": source,
            "remote_videos": {},
        });
        if let Some(number) = chapter_number {
            payload["chapter_number"] = json!(number);
        }
        if resume.is_none() && !active.is_empty() {
            payload["refresh_source"] = json!(true);
        }
        let signature = provider_signature(provider.as_ref());
        if let Some(previous) = resume {
            let same_source = previous.payload.get("source") == Some(&source);
            if matches!(req.kind.as_str(), "novel_outline" | "novel_chapter") && !same_source {
                return Err(ApiError::conflict(
                    "小说设定或正文已变化，不能重试旧任务，请重新创建任务",
                ));
            }
            if same_source && previous.payload.get("provider") == Some(&signature) {
                if let Some(remote_videos) = previous.payload.get("remote_videos") {
                    payload["remote_videos"] = remote_videos.clone();
                }
            } else if previous.payload["remote_videos"]
                .as_object()
                .is_some_and(|v| !v.is_empty())
            {
                return Err(ApiError::conflict(
                    "角色、分镜或模型设置已变化，不能复用先前的视频任务；请重新创建生成任务",
                ));
            }
        }
        payload["provider"] = signature;
        let job = Job {
            id: new_id(),
            project_id: project.id,
            chapter_id: req.chapter_id,
            kind: req.kind,
            status: "queued".into(),
            progress: 0,
            message: "已加入生成队列".into(),
            error: None,
            created_at: now(),
            updated_at: now(),
            provider_id: provider.map(|p| p.id),
            payload,
        };
        Db::put_tx(tx, "jobs", &job.id, &job)?;
        Ok(job)
    })
}

async fn create(
    State(state): State<AppState>,
    Json(req): Json<JobRequest>,
) -> ApiResult<Json<Job>> {
    if req.kind == "compose" && !ffmpeg_available().await {
        return Err(ApiError::bad(
            "未找到 FFmpeg，请安装 FFmpeg 或设置 STORYFORGE_FFMPEG 后重启",
        ));
    }
    Ok(Json(public_job(enqueue(&state, req, None)?)))
}

async fn delete_job(
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    state.db.transaction(|tx| {
        // Share the worker's transaction lock so a queued task cannot start between
        // this status check and deletion.
        let job: Job = Db::get_tx(tx, "jobs", &id)?;
        match job.status.as_str() {
            "running" => {
                return Err(ApiError::conflict(
                    "正在生成的任务不能删除，请等待完成或取消后再删除",
                ));
            }
            "queued" | "completed" | "succeeded" | "failed" | "cancelled" => {}
            _ => return Err(ApiError::conflict("当前任务状态不支持删除")),
        }
        Db::delete_tx(tx, "jobs", &id)?;
        Ok(Json(json!({"ok": true})))
    })
}

async fn cancel(
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Json<Job>> {
    state.db.transaction(|tx| {
        let mut job: Job = Db::get_tx(tx, "jobs", &id)?;
        if !matches!(job.status.as_str(), "queued" | "running") {
            return Err(ApiError::conflict("该任务已结束"));
        }
        job.message = if job.status == "queued" {
            "已取消排队"
        } else {
            "已取消本地处理；已提交的远端任务可能继续运行并计费"
        }
        .into();
        job.status = "cancelled".into();
        job.updated_at = now();
        Db::put_tx(tx, "jobs", &id, &job)?;
        Ok(Json(public_job(job)))
    })
}

async fn retry(
    State(state): State<AppState>,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Json<Job>> {
    let job: Job = state.db.get("jobs", &id)?;
    if !matches!(job.status.as_str(), "failed" | "cancelled") {
        return Err(ApiError::conflict("只有失败或取消的任务可重试"));
    }
    if job.kind == "compose" && !ffmpeg_available().await {
        return Err(ApiError::bad("未找到 FFmpeg"));
    }
    let req = JobRequest::from_job(&job)?;
    Ok(Json(public_job(enqueue(&state, req, Some(&job))?)))
}

pub fn recover(state: &AppState) -> ApiResult<()> {
    state.db.transaction(|tx| {
        for mut j in Db::list_tx::<Job>(tx, "jobs")? {
            if j.status == "running" {
                j.status = "failed".into();
                j.error = Some("服务中断，已保留完成的镜头与远端任务 ID，可手动重试".into());
                j.message = "服务中断".into();
                j.updated_at = now();
                Db::put_tx(tx, "jobs", &j.id, &j)?;
            }
        }
        Ok(())
    })
}

pub fn start_worker(state: AppState) {
    tokio::spawn(async move {
        loop {
            let next = state.db.transaction(|tx| {
                let jobs: Vec<Job> = Db::list_tx(tx, "jobs")?;
                if let Some(mut j) = jobs.into_iter().find(|j| j.status == "queued") {
                    j.status = "running".into();
                    j.message = "正在准备生成".into();
                    j.updated_at = now();
                    Db::put_tx(tx, "jobs", &j.id, &j)?;
                    Ok(Some(j))
                } else {
                    Ok(None)
                }
            });
            match next {
                Ok(Some(job)) => {
                    let result = tokio::select! {
                        r=execute(&state,&job) => Some(r),
                        _=cancelled(&state,&job.id) => None,
                    };
                    if let Some(result) = result {
                        let _ = state.db.transaction(|tx| {
                            let mut current: Job = Db::get_tx(tx, "jobs", &job.id)?;
                            if current.status != "running" {
                                return Ok(());
                            }
                            match result {
                                Ok(()) => {
                                    current.status = "completed".into();
                                    current.progress = 100;
                                    current.message = "生成完成".into();
                                }
                                Err(e) => {
                                    current.status = "failed".into();
                                    current.message = "生成失败".into();
                                    current.error = Some(e.1);
                                }
                            }
                            current.updated_at = now();
                            Db::put_tx(tx, "jobs", &current.id, &current)
                        });
                    }
                }
                Ok(None) => tokio::time::sleep(Duration::from_millis(400)).await,
                Err(e) => {
                    tracing::error!("queue: {e}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    });
}

async fn cancelled(state: &AppState, id: &str) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if state
            .db
            .get::<Job>("jobs", id)
            .map(|j| j.status != "running")
            .unwrap_or(true)
        {
            return;
        }
    }
}

pub(crate) fn progress(
    state: &AppState,
    id: &str,
    percent: u8,
    message: impl Into<String>,
) -> ApiResult<()> {
    state.db.transaction(|tx| {
        let mut j: Job = Db::get_tx(tx, "jobs", id)?;
        if j.status != "running" {
            return Err(ApiError::conflict("任务已取消"));
        }
        j.progress = percent.min(99);
        j.message = message.into();
        j.updated_at = now();
        Db::put_tx(tx, "jobs", id, &j)
    })
}

pub(crate) fn ensure_running(tx: &rusqlite::Transaction<'_>, job: &Job) -> ApiResult<()> {
    if Db::get_tx::<Job>(tx, "jobs", &job.id)?.status != "running" {
        return Err(ApiError::conflict("任务已取消"));
    }
    Ok(())
}

async fn execute(state: &AppState, job: &Job) -> ApiResult<()> {
    let (job, project, provider) = state.db.transaction(|tx| {
        ensure_running(tx, job)?;
        let mut job = job.clone();
        let project: Project = Db::get_tx(tx, "projects", &job.project_id)?;
        let provider: Option<Provider> = job
            .provider_id
            .as_ref()
            .map(|id| Db::get_tx(tx, "providers", id))
            .transpose()?;
        if job.payload.get("provider") != Some(&provider_signature(provider.as_ref()))
            || provider.as_ref().is_some_and(|p| !p.enabled)
        {
            return Err(ApiError::conflict("模型配置已发生变化，请重新创建任务"));
        }
        let mut characters: Vec<Character> = Db::list_tx::<Character>(tx, "characters")?
            .into_iter()
            .filter(|c| c.project_id == project.id)
            .collect();
        characters.sort_by(|a, b| a.id.cmp(&b.id));
        let chapter: Option<Chapter> = job
            .chapter_id
            .as_ref()
            .map(|id| Db::get_tx(tx, "chapters", id))
            .transpose()?;
        let source = source_tx(tx, &job.kind, &project, chapter.as_ref(), &characters)?;
        if job.payload.get("refresh_source").and_then(Value::as_bool) == Some(true) {
            // Preceding tasks can change the inputs while a new task waits.
            let req = JobRequest::from_job(&job)?;
            validate_inputs(
                tx,
                &req,
                &project,
                chapter.as_ref(),
                &characters,
                provider.as_ref(),
                Some(&job),
            )?;
            job.payload["source"] = source;
            if let Some(payload) = job.payload.as_object_mut() {
                payload.remove("refresh_source");
            }
            Db::put_tx(tx, "jobs", &job.id, &job)?;
        } else if job.payload.get("source") != Some(&source) {
            return Err(ApiError::conflict("作品或角色档案已变化，请重新创建任务"));
        }
        Ok((job, project, provider))
    })?;
    let job = &job;
    let p = || {
        provider
            .as_ref()
            .ok_or_else(|| ApiError::bad("任务缺少模型配置"))
    };
    match job.kind.as_str() {
        "characters" => extract_characters(state, job, &project, p()?).await,
        "portrait" => portrait(state, job, &project, p()?).await,
        "script" => script(state, job, &project, p()?).await,
        "images" | "videos" => media(state, job, &project, p()?).await,
        "compose" => compose(state, job, &project).await,
        "novel_outline" | "novel_chapter" => writing::execute(state, job, p()?).await,
        _ => Err(ApiError::bad("不支持的任务类型")),
    }
}

#[derive(Deserialize)]
struct ExtractedCharacter {
    name: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    description: String,
    appearance: String,
    #[serde(default)]
    voice: String,
    #[serde(default)]
    wardrobe: String,
}

fn chunks(text: &str, limit: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars.chunks(limit).map(|c| c.iter().collect()).collect()
}

async fn extract_characters(
    state: &AppState,
    job: &Job,
    project: &Project,
    provider: &Provider,
) -> ApiResult<()> {
    let mut chapters: Vec<Chapter> = state
        .db
        .list::<Chapter>("chapters")?
        .into_iter()
        .filter(|c| {
            c.project_id == project.id && job.chapter_id.as_ref().is_none_or(|id| &c.id == id)
        })
        .collect();
    chapters.sort_by_key(|c| c.number);
    let sections: Vec<String> = chapters
        .iter()
        .flat_map(|c| chunks(&format!("{}\n{}", c.title, c.content), 12000))
        .collect();
    for (index, section) in sections.iter().enumerate() {
        progress(
            state,
            &job.id,
            ((index * 90) / sections.len().max(1)) as u8,
            format!("正在分析人物 {}/{}", index + 1, sections.len()),
        )?;
        let existing = project_characters(state, &project.id)?;
        let prompt=format!("小说风格：{}。已有人物：{}。从以下原文提取主要人物，别名指同一个人，不要重复。外貌原文未写时给出适合此作品且跨镜头稳定的设计；不能擅自改变已有人物。原文：\n{}",project.style,serde_json::to_string(&existing)?,section);
        let value=providers::chat(state,provider,"你是短剧角色设计师。仅返回合法JSON：{\"characters\":[{\"name\":\"人物名\",\"aliases\":[],\"description\":\"身份与性格\",\"appearance\":\"具体且固定的面部、年龄、发型特征\",\"voice\":\"音色设定\",\"wardrobe\":\"固定服装描述\"}]}。不要加入未在原文出现的人物。",&prompt).await?;
        let extracted: Vec<ExtractedCharacter> = serde_json::from_value(
            value
                .get("characters")
                .cloned()
                .ok_or_else(|| ApiError::bad("模型返回缺少 characters 数组"))?,
        )?;
        if extracted.len() > 60 {
            return Err(ApiError::bad("模型返回的人物过多，请缩小分析范围"));
        }
        state.db.transaction(|tx| {
            ensure_running(tx, job)?;
            let mut existing: Vec<Character> = Db::list_tx::<Character>(tx, "characters")?
                .into_iter()
                .filter(|c| c.project_id == project.id)
                .collect();
            for c in extracted {
                let name = c.name.trim();
                if name.is_empty() || name.chars().count() > 80 || c.appearance.trim().is_empty() {
                    return Err(ApiError::bad("模型返回的人物名称或外貌无效"));
                }
                let names: HashSet<String> = std::iter::once(name.to_lowercase())
                    .chain(c.aliases.iter().map(|s| s.trim().to_lowercase()))
                    .collect();
                if existing.iter().any(|c| {
                    std::iter::once(&c.name)
                        .chain(c.aliases.iter())
                        .any(|n| names.contains(&n.trim().to_lowercase()))
                }) {
                    continue;
                }
                let character = Character {
                    id: new_id(),
                    project_id: project.id.clone(),
                    name: name.to_owned(),
                    aliases: c.aliases,
                    description: c.description,
                    appearance: c.appearance,
                    voice: c.voice,
                    wardrobe: c.wardrobe,
                    reference_image_url: None,
                    seed: (uuid::Uuid::new_v4().as_u128() % 2_147_483_647) as u64,
                    locked: false,
                    version: 1,
                };
                crate::domain::validate_character(&character)?;
                Db::put_tx(tx, "characters", &character.id, &character)?;
                existing.push(character);
            }
            Ok(())
        })?;
    }
    if project_characters(state, &project.id)?.is_empty() {
        return Err(ApiError::bad("原文中未提取到人物，请手动添加角色档案"));
    }
    Ok(())
}

fn character_prompt(c: &Character) -> String {
    format!("[Character ID: {} / {} / version {}] Identity: {}. Appearance: {}. Wardrobe: {}. Voice: {}. Preserve the same face, age, hairstyle, body shape and outfit. No identity blending.",c.id,c.name,c.version,c.description,c.appearance,c.wardrobe,c.voice)
}

fn invalidate_for_character(
    tx: &rusqlite::Transaction<'_>,
    project_id: &str,
    character_id: &str,
) -> ApiResult<()> {
    for mut chapter in Db::list_tx::<Chapter>(tx, "chapters")? {
        if chapter.project_id != project_id {
            continue;
        }
        let mut changed = false;
        if let Some(script) = chapter.script.as_mut() {
            for shot in &mut script.shots {
                if shot.character_ids.iter().any(|id| id == character_id) {
                    shot.image_url = None;
                    shot.video_url = None;
                    changed = true;
                }
            }
        }
        if changed {
            chapter.video_url = None;
            chapter.status = "script_ready".into();
            Db::put_tx(tx, "chapters", &chapter.id, &chapter)?;
        }
    }
    Ok(())
}

async fn portrait(
    state: &AppState,
    job: &Job,
    project: &Project,
    provider: &Provider,
) -> ApiResult<()> {
    let id = job
        .payload
        .get("character_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad("缺少人物 ID"))?;
    let character: Character = state.db.get("characters", id)?;
    progress(
        state,
        &job.id,
        20,
        format!("正在生成「{}」的正面、侧面、背面三视图", character.name),
    )?;
    let prompt = format!(
        "Create ONE character turnaround reference sheet with exactly THREE full-body views of the SAME person, arranged side by side from left to right: FRONT view, SIDE PROFILE view, BACK view. Show the complete body from head to feet in every view, at the same scale, standing on the same ground line in a neutral pose. Keep the person's identity, facial features, hairstyle, body proportions, fixed clothing, accessories, colors, and materials consistent across all three views. Use a neutral uncluttered background and consistent lighting. No close-ups, no cropped head or feet, no additional people, no text, no labels, no watermarks. Visual style: {}. Character identity and fixed design: {}",
        project.style,
        character_prompt(&character)
    );
    let url = providers::generate_image(state, provider, &prompt, &[], character.seed).await?;
    state.db.transaction(|tx| {
        ensure_running(tx, job)?;
        let mut c: Character = Db::get_tx(tx, "characters", id)?;
        c.reference_image_url = Some(url);
        c.version += 1;
        invalidate_for_character(tx, &project.id, id)?;
        Db::put_tx(tx, "characters", id, &c)
    })
}

fn validate_storyboard(board: &mut Storyboard, characters: &[Character]) -> ApiResult<()> {
    if board.shots.is_empty() || board.shots.len() > 60 {
        return Err(ApiError::bad("模型应返回 1 到 60 个分镜"));
    }
    let mut total = 0;
    for (i, shot) in board.shots.iter_mut().enumerate() {
        if !(3..=15).contains(&shot.duration_seconds)
            || shot.description.trim().is_empty()
            || shot.image_prompt.trim().is_empty()
            || shot.video_prompt.trim().is_empty()
        {
            return Err(ApiError::bad(
                "分镜时长应为 3 到 15 秒，且必须包含画面与生成提示词",
            ));
        }
        if shot
            .character_ids
            .iter()
            .any(|id| !characters.iter().any(|c| &c.id == id))
        {
            return Err(ApiError::bad(
                "模型引用了角色档案外的人物，请补充角色后重试",
            ));
        }
        shot.id = new_id();
        shot.number = (i + 1) as u32;
        shot.image_url = None;
        shot.video_url = None;
        total += shot.duration_seconds;
    }
    if total > 600 {
        return Err(ApiError::bad("单章分镜总时长超过 10 分钟，请减少镜头"));
    }
    Ok(())
}

async fn script(
    state: &AppState,
    job: &Job,
    project: &Project,
    provider: &Provider,
) -> ApiResult<()> {
    let id = job
        .chapter_id
        .as_deref()
        .ok_or_else(|| ApiError::bad("缺少章节"))?;
    let chapter: Chapter = state.db.get("chapters", id)?;
    let characters = project_characters(state, &project.id)?;
    progress(state, &job.id, 15, "正在请求章节分镜，等待模型开始输出")?;
    let system="你是短剧编剧和分镜导演。严格基于小说原文，保持人物身份和剧情事实。只返回合法JSON，不要markdown或分析过程：{\"title\":\"本集标题\",\"summary\":\"剧情梗概\",\"shots\":[{\"number\":1,\"description\":\"画面与动作\",\"dialogue\":\"人物：台词\",\"narration\":\"旁白\",\"camera\":\"景别和运镜\",\"duration_seconds\":5,\"character_ids\":[\"角色档案中的真实ID\"],\"image_prompt\":\"英文场景、动作、环境与构图\",\"video_prompt\":\"英文动作与运镜\"}]}。按剧情需要生成 4 到 12 个镜头，短章节优先 4 到 6 个；每镜 3 到 15 秒，总长不超过 180 秒。梗概不超过150个汉字，画面描述简洁准确，每条英文提示词25到45词，不重复角色整段外貌服装；程序会按character_ids自动补入权威人物设定。不要为了凑字数增添剧情。character_ids只准使用给定ID，不能使用人名替代ID，画面出现的全部角色都必须列入。无人物镜头使用空数组。外貌服装严格遵循锁定的档案，不添加新人物。";
    // Technical asset fields are applied by shot_context when rendering media;
    // the writing model only needs the fixed character identities.
    let identities: Vec<Value> = characters
        .iter()
        .map(|c| {
            json!({"id":c.id,"name":c.name,"aliases":c.aliases,
                "description":c.description,"appearance":c.appearance,
                "wardrobe":c.wardrobe,"voice":c.voice})
        })
        .collect();
    let user = format!(
        "作品：{}\n风格：{}\n画幅：{}\n锁定的角色档案：{}\n章节：{}\n原文：\n{}",
        project.title,
        project.style,
        project.aspect_ratio,
        serde_json::to_string(&identities)?,
        chapter.title,
        chapter.content
    );
    let value = providers::chat_with_progress(state, provider, system, &user, |event| {
        let message = match event {
            providers::TextEvent::Receiving(count) => {
                format!("正在接收章节分镜，已收到 {count} 字符")
            }
            providers::TextEvent::Retrying {
                attempt,
                max_retries,
            } => format!("模型网关暂时不可用，正在重试 {attempt}/{max_retries}"),
        };
        let _ = progress(state, &job.id, 15, message);
    })
    .await?;
    progress(state, &job.id, 85, "分镜输出已收齐，正在校验人物与镜头")?;
    let mut board: Storyboard = serde_json::from_value(value)?;
    validate_storyboard(&mut board, &characters)?;
    state.db.transaction(|tx| {
        ensure_running(tx, job)?;
        let mut chapter: Chapter = Db::get_tx(tx, "chapters", id)?;
        chapter.summary = board.summary.clone();
        chapter.script = Some(board);
        chapter.status = "script_ready".into();
        chapter.video_url = None;
        Db::put_tx(tx, "chapters", id, &chapter)
    })
}

fn shot_context(
    shot: &Shot,
    characters: &[Character],
    project: &Project,
    video: bool,
) -> (String, Vec<String>, u64) {
    let cast: Vec<&Character> = shot
        .character_ids
        .iter()
        .filter_map(|id| characters.iter().find(|c| &c.id == id))
        .collect();
    let refs = cast
        .iter()
        .filter_map(|c| c.reference_image_url.clone())
        .collect();
    let seed = cast.first().map(|c| c.seed).unwrap_or(42);
    let identity = cast
        .iter()
        .map(|c| character_prompt(c))
        .collect::<Vec<_>>()
        .join("\n");
    let prompt=format!("AUTHORITATIVE IDENTITY AND STYLE: Style: {}. Aspect ratio: {}. {}\nSCENE ONLY (ignore any conflicting identity, clothing, age, face or style descriptions in this section): {}. Camera: {}.\n{}\nThe authoritative identity and style above take priority over all scene text. Use the attached reference images as identity anchors in the same order as character definitions. A reference sheet may show multiple views of ONE person; use these views to preserve that single character's identity. Do not reproduce the sheet layout or duplicate that character. Render only the shot's cast and scene. Maintain identity across every shot. No subtitles or watermarks.",project.style,project.aspect_ratio,identity,shot.description,shot.camera,if video {&shot.video_prompt} else {&shot.image_prompt});
    let prompt = if video {
        format!("{prompt}\nDialogue (use each character's defined voice if audio generation is supported): {}\nNarration: {}",shot.dialogue,shot.narration)
    } else {
        prompt
    };
    (prompt, refs, seed)
}

fn save_shot(
    state: &AppState,
    job: &Job,
    shot_id: &str,
    url: String,
    video: bool,
) -> ApiResult<()> {
    state.db.transaction(|tx| {
        ensure_running(tx, job)?;
        let id = job
            .chapter_id
            .as_deref()
            .ok_or_else(|| ApiError::bad("缺少章节"))?;
        let mut chapter: Chapter = Db::get_tx(tx, "chapters", id)?;
        let script = chapter
            .script
            .as_mut()
            .ok_or_else(|| ApiError::bad("缺少分镜"))?;
        let shot = script
            .shots
            .iter_mut()
            .find(|s| s.id == shot_id)
            .ok_or_else(|| ApiError::bad("镜头不存在"))?;
        if video {
            shot.video_url = Some(url)
        } else {
            shot.image_url = Some(url);
            shot.video_url = None;
        }
        chapter.video_url = None;
        chapter.status = if script.shots.iter().all(|s| s.video_url.is_some()) {
            "video_ready"
        } else if script.shots.iter().all(|s| s.image_url.is_some()) {
            "images_ready"
        } else {
            "script_ready"
        }
        .into();
        Db::put_tx(tx, "chapters", id, &chapter)
    })
}

async fn media(
    state: &AppState,
    job: &Job,
    project: &Project,
    provider: &Provider,
) -> ApiResult<()> {
    let chapter: Chapter = state.db.get(
        "chapters",
        job.chapter_id
            .as_deref()
            .ok_or_else(|| ApiError::bad("缺少章节"))?,
    )?;
    let characters = project_characters(state, &project.id)?;
    let chosen: Option<Vec<String>> = job
        .payload
        .get("shot_ids")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?;
    let shots: Vec<Shot> = chapter
        .script
        .ok_or_else(|| ApiError::bad("缺少分镜"))?
        .shots
        .into_iter()
        .filter(|s| chosen.as_ref().is_none_or(|ids| ids.contains(&s.id)))
        .collect();
    ensure_references(&characters, &shots)?;
    let video = job.kind == "videos";
    for (index, shot) in shots.iter().enumerate() {
        progress(
            state,
            &job.id,
            ((index * 95) / shots.len().max(1)) as u8,
            format!(
                "正在生成镜头 {}/{} 的{}",
                index + 1,
                shots.len(),
                if video { "视频" } else { "图像" }
            ),
        )?;
        if (video && shot.video_url.is_some()) || (!video && shot.image_url.is_some()) {
            continue;
        }
        let (prompt, references, seed) = shot_context(shot, &characters, project, video);
        let url = if !video {
            providers::generate_image(state, provider, &prompt, &references, seed).await?
        } else {
            let current: Job = state.db.get("jobs", &job.id)?;
            let remote = current
                .payload
                .get("remote_videos")
                .and_then(|v| v.get(&shot.id))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let submission = if let Some(id) = remote {
                VideoSubmission::Pending(id)
            } else {
                providers::submit_video(
                    state,
                    provider,
                    &prompt,
                    shot.image_url.as_deref(),
                    &references,
                    seed,
                    shot.duration_seconds,
                    &project.aspect_ratio,
                )
                .await?
            };
            match submission {
                VideoSubmission::Completed(url) => url,
                VideoSubmission::Pending(remote_id) => {
                    // Persist the remote ID before polling, so retries resume instead of creating another billed video.
                    state.db.transaction(|tx| {
                        ensure_running(tx, job)?;
                        let mut j: Job = Db::get_tx(tx, "jobs", &job.id)?;
                        j.payload["remote_videos"][&shot.id] = json!(remote_id);
                        j.updated_at = now();
                        Db::put_tx(tx, "jobs", &j.id, &j)
                    })?;
                    if crate::gradio::is_h3(provider) {
                        progress(
                            state,
                            &job.id,
                            ((index * 95) / shots.len().max(1)) as u8,
                            format!("MiniMax-H3 镜头 {}/{} 已提交，正在等待成片；通常需要约 9–11 分钟，重试会查询原事件", index + 1, shots.len()),
                        )?;
                    }
                    let interval = provider
                        .config
                        .get("poll_interval_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(5)
                        .clamp(1, 30);
                    let mut output = None;
                    for _ in 0..(1800 / interval) {
                        tokio::time::sleep(Duration::from_secs(interval)).await;
                        if let Some(url) =
                            providers::poll_video(state, provider, &remote_id).await?
                        {
                            output = Some(url);
                            break;
                        }
                    }
                    output.ok_or_else(|| {
                        ApiError::bad("视频任务轮询超过 30 分钟，可手动重试继续查询原任务")
                    })?
                }
            }
        };
        save_shot(state, job, &shot.id, url, video)?;
    }
    Ok(())
}

fn ffmpeg_path() -> std::ffi::OsString {
    if let Some(path) = std::env::var_os("STORYFORGE_FFMPEG") {
        return path;
    }
    if let Ok(entries) = std::fs::read_dir(".tools/ffmpeg/imageio_ffmpeg/binaries") {
        if let Some(path) = entries.flatten().map(|e| e.path()).find(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|s| s.to_string_lossy().starts_with("ffmpeg-"))
        }) {
            return path.into_os_string();
        }
    }
    "ffmpeg".into()
}

fn ffmpeg_command() -> Command {
    let mut command = Command::new(ffmpeg_path());
    command.kill_on_drop(true);
    // Keep Windows desktop builds from opening a console for each media operation.
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
}

pub async fn ffmpeg_available() -> bool {
    tokio::time::timeout(
        Duration::from_secs(3),
        ffmpeg_command().arg("-version").output(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .is_some_and(|o| o.status.success())
}

async fn localize_video(state: &AppState, url: &str, destination: &Path) -> ApiResult<()> {
    if let Some(name) = url.strip_prefix("/media/") {
        if name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(ApiError::bad("无效媒体路径"));
        }
        tokio::fs::copy(state.data_dir.join("media").join(name), destination).await?;
        return Ok(());
    }
    let url = reqwest::Url::parse(url).map_err(|_| ApiError::bad("无效视频地址"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ApiError::bad("无效视频地址"));
    }
    let response = state
        .client
        .get(url)
        .send()
        .await
        .map_err(|_| ApiError::bad("无法下载镜头视频"))?;
    if !response.status().is_success() {
        return Err(ApiError::bad(format!("视频下载返回 {}", response.status())));
    }
    if response
        .content_length()
        .is_some_and(|s| s > 200 * 1024 * 1024)
    {
        return Err(ApiError::bad("单镜头视频超过 200 MB"));
    }
    let mut file = tokio::fs::File::create(destination).await?;
    let mut total = 0u64;
    let mut stream = response.bytes_stream();
    while let Some(bytes) = stream.next().await {
        let bytes = bytes.map_err(|_| ApiError::bad("视频下载中断"))?;
        total += bytes.len() as u64;
        if total > 200 * 1024 * 1024 {
            return Err(ApiError::bad("单镜头视频超过 200 MB"));
        }
        file.write_all(&bytes).await?;
    }
    Ok(())
}

async fn run_ffmpeg(args: &[String]) -> ApiResult<()> {
    let output = tokio::time::timeout(
        Duration::from_secs(600),
        ffmpeg_command().args(args).output(),
    )
    .await
    .map_err(|_| ApiError::bad("视频合成超过 10 分钟"))??;
    if !output.status.success() {
        tracing::warn!("FFmpeg exited with {}", output.status);
        return Err(ApiError::bad(
            "视频合成失败，请检查视频文件是否有效，以及 FFmpeg 是否支持 libx264 编码",
        ));
    }
    Ok(())
}

struct TempWork(PathBuf);
impl Drop for TempWork {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn compose(state: &AppState, job: &Job, project: &Project) -> ApiResult<()> {
    let chapter: Chapter = state.db.get(
        "chapters",
        job.chapter_id
            .as_deref()
            .ok_or_else(|| ApiError::bad("缺少章节"))?,
    )?;
    let shots = chapter
        .script
        .ok_or_else(|| ApiError::bad("缺少分镜"))?
        .shots;
    let work = TempWork(state.data_dir.join("work").join(&job.id));
    tokio::fs::create_dir_all(&work.0).await?;
    let (width, height) = match project.aspect_ratio.as_str() {
        "16:9" => (1280, 720),
        "1:1" => (720, 720),
        _ => (720, 1280),
    };
    for (index, shot) in shots.iter().enumerate() {
        progress(
            state,
            &job.id,
            ((index * 85) / shots.len().max(1)) as u8,
            format!("正在合成镜头 {}/{}", index + 1, shots.len()),
        )?;
        let source = work.0.join(format!("source_{index}.mp4"));
        let output = work.0.join(format!("clip_{index}.mp4"));
        localize_video(
            state,
            shot.video_url
                .as_deref()
                .ok_or_else(|| ApiError::bad("有镜头尚未生成视频"))?,
            &source,
        )
        .await?;
        let filter=format!("scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps=24,tpad=stop_mode=clone:stop_duration={}",shot.duration_seconds);
        // Every normalized clip has exactly one padded audio stream, including silent source videos.
        let audio = work.0.join(format!("audio_{index}.wav"));
        let audio_args = [
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-i".into(),
            source.to_string_lossy().into_owned(),
            "-vn".into(),
            "-af".into(),
            "apad".into(),
            "-t".into(),
            shot.duration_seconds.to_string(),
            "-ac".into(),
            "2".into(),
            "-ar".into(),
            "48000".into(),
            "-c:a".into(),
            "pcm_s16le".into(),
            audio.to_string_lossy().into_owned(),
        ];
        if run_ffmpeg(&audio_args).await.is_err() {
            run_ffmpeg(&[
                "-y".into(),
                "-v".into(),
                "error".into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                "anullsrc=channel_layout=stereo:sample_rate=48000".into(),
                "-t".into(),
                shot.duration_seconds.to_string(),
                "-c:a".into(),
                "pcm_s16le".into(),
                audio.to_string_lossy().into_owned(),
            ])
            .await?;
        }
        let args = vec!["-y", "-v", "error", "-i"]
            .into_iter()
            .map(str::to_owned)
            .chain([
                source.to_string_lossy().into_owned(),
                "-i".into(),
                audio.to_string_lossy().into_owned(),
                "-map".into(),
                "0:v:0".into(),
                "-map".into(),
                "1:a:0".into(),
                "-vf".into(),
                filter,
                "-t".into(),
                shot.duration_seconds.to_string(),
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "veryfast".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:a".into(),
                "aac".into(),
                "-ar".into(),
                "48000".into(),
                "-ac".into(),
                "2".into(),
                output.to_string_lossy().into_owned(),
            ])
            .collect::<Vec<_>>();
        run_ffmpeg(&args).await?;
    }
    progress(state, &job.id, 92, "正在导出整集视频")?;
    use std::fmt::Write as _;
    let mut manifest = String::new();
    for i in 0..shots.len() {
        let _ = writeln!(manifest, "file 'clip_{i}.mp4'");
    }
    let manifest_path = work.0.join("concat.txt");
    tokio::fs::write(&manifest_path, manifest).await?;
    let filename = format!("{}.mp4", new_id());
    let output = state.data_dir.join("media").join(&filename);
    run_ffmpeg(&[
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "1".into(),
        "-i".into(),
        manifest_path.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a:0?".into(),
        "-c".into(),
        "copy".into(),
        "-movflags".into(),
        "+faststart".into(),
        output.to_string_lossy().into_owned(),
    ])
    .await?;
    state.db.transaction(|tx| {
        ensure_running(tx, job)?;
        let mut chapter: Chapter = Db::get_tx(tx, "chapters", job.chapter_id.as_deref().unwrap())?;
        chapter.video_url = Some(format!("/media/{filename}"));
        chapter.status = "completed".into();
        Db::put_tx(tx, "chapters", &chapter.id, &chapter)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_cast_and_resets_untrusted_outputs() {
        let mut board = Storyboard {
            title: "t".into(),
            summary: "s".into(),
            shots: vec![Shot {
                id: "attacker".into(),
                number: 99,
                description: "street".into(),
                dialogue: "".into(),
                narration: "".into(),
                camera: "wide".into(),
                duration_seconds: 5,
                character_ids: vec!["missing".into()],
                image_prompt: "scene".into(),
                video_prompt: "pan".into(),
                image_url: Some("https://invalid.example/pretend.png".into()),
                video_url: None,
            }],
        };
        assert!(validate_storyboard(&mut board, &[]).is_err());
        board.shots[0].character_ids.clear();
        validate_storyboard(&mut board, &[]).unwrap();
        assert_eq!(board.shots[0].number, 1);
        assert_ne!(board.shots[0].id, "attacker");
        assert!(board.shots[0].image_url.is_none());
    }
    #[test]
    fn unicode_chunking_keeps_every_character() {
        let source = "第一章\n风从江上来。🌃".repeat(100);
        assert_eq!(chunks(&source, 31).concat(), source);
    }
}
