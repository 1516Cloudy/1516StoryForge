use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue},
    routing::{get, post, put},
    Json, Router,
};
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    db::Db,
    error::{ApiError, ApiResult},
    import::split_chapters,
    models::{new_id, now, Chapter, Character, Job, Project, Storyboard},
    writing::{self, NovelInput},
    AppState,
};

#[derive(Serialize)]
pub struct ProjectDetail {
    pub project: Project,
    pub chapters: Vec<Chapter>,
    pub characters: Vec<Character>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/import", post(import_project))
        .route("/api/projects/demo", post(demo_project))
        .route(
            "/api/projects/{id}",
            get(project_detail)
                .put(update_project)
                .delete(delete_project),
        )
        .route(
            "/api/projects/{id}/characters",
            get(list_characters).post(create_character),
        )
        .route("/api/projects/{id}/export", get(export_project))
        .route("/api/chapters/{id}", get(get_chapter).put(update_chapter))
        .route("/api/chapters/{id}/subtitles", get(subtitles))
        .route(
            "/api/characters/{id}",
            put(update_character).delete(delete_character),
        )
}

#[derive(Deserialize)]
struct CreateProject {
    title: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_style")]
    style: String,
    #[serde(default = "default_ratio")]
    aspect_ratio: String,
    content: Option<String>,
    novel: Option<NovelInput>,
}

fn default_style() -> String {
    "电影写实".into()
}
fn default_ratio() -> String {
    "9:16".into()
}

async fn list_projects(State(state): State<AppState>) -> ApiResult<Json<Vec<Project>>> {
    let mut projects = state.db.list::<Project>("projects")?;
    projects.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(Json(projects))
}

async fn create_project(
    State(state): State<AppState>,
    Json(input): Json<CreateProject>,
) -> ApiResult<Json<ProjectDetail>> {
    create(&state.db, input).map(Json)
}

async fn import_project(
    State(state): State<AppState>,
    Json(input): Json<CreateProject>,
) -> ApiResult<Json<ProjectDetail>> {
    if input.content.as_ref().is_none_or(|s| s.trim().is_empty()) {
        return Err(ApiError::bad("请提供小说正文 content"));
    }
    create(&state.db, input).map(Json)
}

async fn demo_project(State(state): State<AppState>) -> ApiResult<Json<ProjectDetail>> {
    create(
        &state.db,
        CreateProject {
            title: "雾都来信".into(),
            author: "示例原创".into(),
            description: "一封没有邮戳的信，带她走进一座让时间逆行的钟楼。".into(),
            style: default_style(),
            aspect_ratio: default_ratio(),
            content: Some(include_str!("../examples/sample-novel.txt").into()),
            novel: None,
        },
    )
    .map(Json)
}

fn create(db: &Db, input: CreateProject) -> ApiResult<ProjectDetail> {
    validate_text(&input.title, "作品名称", 120, true)?;
    validate_text(&input.author, "作者", 120, false)?;
    validate_text(&input.description, "作品简介", 3000, false)?;
    validate_text(&input.style, "画面风格", 1000, true)?;
    validate_ratio(&input.aspect_ratio)?;
    let timestamp = now();
    let project = Project {
        id: new_id(),
        title: input.title.trim().into(),
        author: input.author.trim().into(),
        description: input.description,
        style: input.style,
        aspect_ratio: input.aspect_ratio,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };
    let chapters = match input.content {
        Some(content) if !content.is_empty() => split_chapters(&content)?
            .into_iter()
            .enumerate()
            .map(|(i, parsed)| Chapter {
                id: new_id(),
                project_id: project.id.clone(),
                number: i as u32 + 1,
                title: parsed.title,
                content: parsed.content,
                summary: String::new(),
                status: "imported".into(),
                script: None,
                video_url: None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let novel = input
        .novel
        .map(|input| input.into_plan(&project))
        .transpose()?;
    db.transaction(|tx| {
        Db::put_tx(tx, "projects", &project.id, &project)?;
        if let Some(plan) = &novel {
            Db::put_tx(tx, "novels", &project.id, plan)?;
        }
        for chapter in &chapters {
            Db::put_tx(tx, "chapters", &chapter.id, chapter)?;
        }
        Ok(())
    })?;
    Ok(ProjectDetail {
        project,
        chapters,
        characters: Vec::new(),
    })
}

fn detail(db: &Db, id: &str) -> ApiResult<ProjectDetail> {
    db.transaction(|tx| detail_tx(tx, id))
}

fn detail_tx(tx: &Transaction<'_>, id: &str) -> ApiResult<ProjectDetail> {
    let project = Db::get_tx(tx, "projects", id)?;
    let mut chapters: Vec<_> = Db::list_tx::<Chapter>(tx, "chapters")?
        .into_iter()
        .filter(|c| c.project_id == id)
        .collect();
    chapters.sort_by_key(|c| c.number);
    let mut characters: Vec<_> = Db::list_tx::<Character>(tx, "characters")?
        .into_iter()
        .filter(|c| c.project_id == id)
        .collect();
    characters.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(ProjectDetail {
        project,
        chapters,
        characters,
    })
}

async fn project_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<ProjectDetail>> {
    detail(&state.db, &id).map(Json)
}

async fn update_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<Value>,
) -> ApiResult<Json<Project>> {
    require_object(&patch)?;
    state.db.transaction(|tx| {
        assert_idle(tx, &id)?;
        let mut project: Project = Db::get_tx(tx, "projects", &id)?;
        let old_style = project.style.clone();
        let old_ratio = project.aspect_ratio.clone();
        assign_string(&patch, "title", &mut project.title)?;
        assign_string(&patch, "author", &mut project.author)?;
        assign_string(&patch, "description", &mut project.description)?;
        assign_string(&patch, "style", &mut project.style)?;
        assign_string(&patch, "aspect_ratio", &mut project.aspect_ratio)?;
        validate_text(&project.title, "作品名称", 120, true)?;
        validate_text(&project.author, "作者", 120, false)?;
        validate_text(&project.description, "作品简介", 3000, false)?;
        validate_text(&project.style, "画面风格", 1000, true)?;
        validate_ratio(&project.aspect_ratio)?;
        if project.style != old_style || project.aspect_ratio != old_ratio {
            for mut chapter in Db::list_tx::<Chapter>(tx, "chapters")?
                .into_iter()
                .filter(|c| c.project_id == id)
            {
                clear_assets(&mut chapter);
                Db::put_tx(tx, "chapters", &chapter.id, &chapter)?;
            }
        }
        project.updated_at = now();
        Db::put_tx(tx, "projects", &id, &project)?;
        Ok(Json(project))
    })
}

async fn delete_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.db.transaction(|tx| {
        let _: Project = Db::get_tx(tx, "projects", &id)?;
        assert_idle(tx, &id)?;
        for chapter in Db::list_tx::<Chapter>(tx, "chapters")?
            .into_iter()
            .filter(|c| c.project_id == id)
        {
            Db::delete_tx(tx, "chapters", &chapter.id)?;
        }
        for character in Db::list_tx::<Character>(tx, "characters")?
            .into_iter()
            .filter(|c| c.project_id == id)
        {
            Db::delete_tx(tx, "characters", &character.id)?;
        }
        for job in Db::list_tx::<Job>(tx, "jobs")?
            .into_iter()
            .filter(|j| j.project_id == id)
        {
            Db::delete_tx(tx, "jobs", &job.id)?;
        }
        Db::delete_tx(tx, "novels", &id)?;
        Db::delete_tx(tx, "projects", &id)?;
        Ok(Json(json!({"deleted": true})))
    })
}

async fn get_chapter(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Chapter>> {
    state.db.get("chapters", &id).map(Json)
}

async fn update_chapter(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<Value>,
) -> ApiResult<Json<Chapter>> {
    require_object(&patch)?;
    state.db.transaction(|tx| {
        let mut chapter: Chapter = Db::get_tx(tx, "chapters", &id)?;
        assert_idle(tx, &chapter.project_id)?;
        let old_content = chapter.content.clone();
        assign_string(&patch, "title", &mut chapter.title)?;
        assign_string(&patch, "content", &mut chapter.content)?;
        validate_text(&chapter.title, "章节名称", 160, true)?;
        if chapter.content.len() > crate::import::MAX_NOVEL_BYTES
            || chapter.content.trim().is_empty()
        {
            return Err(ApiError::bad("章节正文不能为空，且不能超过 10 MB"));
        }
        if chapter.content != old_content {
            if patch.get("script").is_some() {
                return Err(ApiError::bad("请先保存正文，再编辑或重新生成分镜"));
            }
            chapter.script = None;
            chapter.summary.clear();
            chapter.video_url = None;
            chapter.status = "imported".into();
        } else if let Some(script_value) = patch.get("script") {
            if script_value.is_null() {
                chapter.script = None;
                chapter.summary.clear();
                chapter.status = "imported".into();
            } else {
                let mut script: Storyboard = serde_json::from_value(script_value.clone())?;
                let cast: Vec<_> = Db::list_tx::<Character>(tx, "characters")?
                    .into_iter()
                    .filter(|c| c.project_id == chapter.project_id)
                    .collect();
                validate_storyboard(&script, &cast)?;
                let previous = chapter.script.as_ref();
                let mut used_ids = std::collections::HashSet::new();
                for (i, shot) in script.shots.iter_mut().enumerate() {
                    // Only server-owned outputs from unchanged shots may survive an edit.
                    let old = previous.and_then(|b| b.shots.iter().find(|old| old.id == shot.id));
                    if !used_ids.insert(shot.id.clone()) {
                        return Err(ApiError::bad("分镜 ID 不能重复"));
                    }
                    let unchanged =
                        old.is_some_and(|old| shot_definition(old) == shot_definition(shot));
                    if old.is_none() {
                        shot.id = new_id();
                    }
                    shot.number = i as u32 + 1;
                    shot.image_url = if unchanged {
                        old.and_then(|s| s.image_url.clone())
                    } else {
                        None
                    };
                    shot.video_url = if unchanged {
                        old.and_then(|s| s.video_url.clone())
                    } else {
                        None
                    };
                }
                chapter.summary = script.summary.clone();
                chapter.script = Some(script);
                chapter.status = "script_ready".into();
            }
            chapter.video_url = None;
        }
        Db::put_tx(tx, "chapters", &id, &chapter)?;
        touch_project(tx, &chapter.project_id)?;
        Ok(Json(chapter))
    })
}

fn shot_definition(shot: &crate::models::Shot) -> Value {
    json!({"description":shot.description,"dialogue":shot.dialogue,"narration":shot.narration,"camera":shot.camera,"duration_seconds":shot.duration_seconds,"character_ids":shot.character_ids,"image_prompt":shot.image_prompt,"video_prompt":shot.video_prompt})
}

async fn list_characters(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<Character>>> {
    let _: Project = state.db.get("projects", &id)?;
    Ok(Json(
        state
            .db
            .list::<Character>("characters")?
            .into_iter()
            .filter(|c| c.project_id == id)
            .collect(),
    ))
}

#[derive(Deserialize)]
struct CreateCharacter {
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
    reference_image_url: Option<String>,
    seed: Option<u64>,
    #[serde(default)]
    locked: bool,
}

async fn create_character(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<CreateCharacter>,
) -> ApiResult<Json<Character>> {
    state.db.transaction(|tx| {
        let _: Project = Db::get_tx(tx, "projects", &id)?;
        assert_idle(tx, &id)?;
        let character = Character {
            id: new_id(),
            project_id: id.clone(),
            name: input.name.trim().into(),
            aliases: input.aliases,
            description: input.description,
            appearance: input.appearance,
            voice: input.voice,
            wardrobe: input.wardrobe,
            reference_image_url: input.reference_image_url,
            seed: input.seed.unwrap_or(42),
            locked: input.locked,
            version: 1,
        };
        validate_character(&character)?;
        assert_unique_character(tx, &character)?;
        Db::put_tx(tx, "characters", &character.id, &character)?;
        touch_project(tx, &id)?;
        Ok(Json(character))
    })
}

async fn update_character(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<Value>,
) -> ApiResult<Json<Character>> {
    require_object(&patch)?;
    state.db.transaction(|tx| {
        let previous: Character = Db::get_tx(tx, "characters", &id)?;
        assert_idle(tx, &previous.project_id)?;
        let character = apply_character_patch(&previous, &patch)?;
        validate_character(&character)?;
        assert_unique_character(tx, &character)?;
        if character_identity(&previous) != character_identity(&character) {
            invalidate_character_assets(tx, &character.project_id, &id)?;
        }
        Db::put_tx(tx, "characters", &id, &character)?;
        touch_project(tx, &character.project_id)?;
        Ok(Json(character))
    })
}

fn character_identity(character: &Character) -> Value {
    json!({
        "name": character.name, "aliases": character.aliases, "description": character.description,
        "appearance": character.appearance, "wardrobe": character.wardrobe, "voice": character.voice,
        "seed": character.seed, "reference": character.reference_image_url,
    })
}

fn apply_character_patch(previous: &Character, patch: &Value) -> ApiResult<Character> {
    if let Some(version) = patch.get("version") {
        if version.as_u64() != Some(previous.version.into()) {
            return Err(ApiError::conflict("角色已被更新，请刷新后重新保存"));
        }
    }
    let mut character = previous.clone();
    assign_string(patch, "name", &mut character.name)?;
    character.name = character.name.trim().into();
    assign_string(patch, "description", &mut character.description)?;
    assign_string(patch, "appearance", &mut character.appearance)?;
    assign_string(patch, "voice", &mut character.voice)?;
    assign_string(patch, "wardrobe", &mut character.wardrobe)?;
    if let Some(value) = patch.get("aliases") {
        character.aliases = serde_json::from_value(value.clone())?;
    }
    if let Some(value) = patch.get("reference_image_url") {
        character.reference_image_url = serde_json::from_value(value.clone())?;
    }
    if let Some(value) = patch.get("seed") {
        character.seed = value
            .as_u64()
            .ok_or_else(|| ApiError::bad("seed 必须是非负整数"))?;
    }
    if let Some(value) = patch.get("locked") {
        character.locked = value
            .as_bool()
            .ok_or_else(|| ApiError::bad("locked 必须是布尔值"))?;
    }
    let identity_changed = character_identity(previous) != character_identity(&character);
    if previous.locked
        && identity_changed
        && patch.get("locked").and_then(Value::as_bool) != Some(false)
    {
        return Err(ApiError::conflict("角色已锁定，请先解锁再修改角色设定"));
    }
    character.version = previous
        .version
        .checked_add(1)
        .ok_or_else(|| ApiError::conflict("角色版本已达到上限"))?;
    Ok(character)
}

async fn delete_character(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    state.db.transaction(|tx| {
        let character: Character = Db::get_tx(tx, "characters", &id)?;
        assert_idle(tx, &character.project_id)?;
        if character.locked {
            return Err(ApiError::conflict("请先解锁角色再删除"));
        }
        let referenced = Db::list_tx::<Chapter>(tx, "chapters")?.iter().any(|c| {
            c.project_id == character.project_id
                && c.script
                    .as_ref()
                    .is_some_and(|s| s.shots.iter().any(|s| s.character_ids.contains(&id)))
        });
        if referenced {
            return Err(ApiError::conflict("角色仍被分镜使用，请先在分镜中移除角色"));
        }
        Db::delete_tx(tx, "characters", &id)?;
        touch_project(tx, &character.project_id)?;
        Ok(Json(json!({"deleted": true})))
    })
}

pub fn invalidate_character_assets(
    tx: &Transaction<'_>,
    project_id: &str,
    character_id: &str,
) -> ApiResult<()> {
    for mut chapter in Db::list_tx::<Chapter>(tx, "chapters")?
        .into_iter()
        .filter(|c| c.project_id == project_id)
    {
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

pub fn clear_assets(chapter: &mut Chapter) {
    if let Some(script) = chapter.script.as_mut() {
        for shot in &mut script.shots {
            shot.image_url = None;
            shot.video_url = None;
        }
        chapter.status = "script_ready".into();
    } else {
        chapter.status = "imported".into();
    }
    chapter.video_url = None;
}

pub fn validate_storyboard(script: &Storyboard, cast: &[Character]) -> ApiResult<()> {
    validate_text(&script.title, "分镜标题", 200, true)?;
    validate_text(&script.summary, "剧情摘要", 5000, false)?;
    if script.shots.is_empty() || script.shots.len() > 60 {
        return Err(ApiError::bad("每章分镜数量必须为 1 至 60"));
    }
    let mut duration = 0u32;
    for shot in &script.shots {
        validate_text(&shot.description, "分镜描述", 5000, true)?;
        validate_text(&shot.camera, "运镜", 1000, false)?;
        validate_text(&shot.dialogue, "对白", 5000, false)?;
        validate_text(&shot.narration, "旁白", 5000, false)?;
        validate_text(&shot.image_prompt, "画面提示词", 15000, true)?;
        validate_text(&shot.video_prompt, "视频提示词", 15000, true)?;
        if !(1..=60).contains(&shot.duration_seconds) {
            return Err(ApiError::bad("单镜头时长必须为 1 至 60 秒"));
        }
        duration += shot.duration_seconds;
        if shot
            .character_ids
            .iter()
            .any(|id| !cast.iter().any(|c| &c.id == id))
        {
            return Err(ApiError::bad(
                "分镜引用了不属于当前作品的角色，请先建立角色档案",
            ));
        }
    }
    if duration > 1800 {
        return Err(ApiError::bad("单章总时长不能超过 30 分钟"));
    }
    Ok(())
}

pub fn validate_character(character: &Character) -> ApiResult<()> {
    validate_text(&character.name, "角色姓名", 80, true)?;
    validate_text(&character.appearance, "外貌设定", 5000, true)?;
    validate_text(&character.description, "角色简介", 3000, false)?;
    validate_text(&character.voice, "声音设定", 2000, false)?;
    validate_text(&character.wardrobe, "服装设定", 3000, false)?;
    if character.aliases.len() > 30 {
        return Err(ApiError::bad("角色别名不能超过 30 个"));
    }
    for alias in &character.aliases {
        validate_text(alias, "角色别名", 80, true)?;
    }
    if character.seed > 4_294_967_295 {
        return Err(ApiError::bad("seed 不能超过 4294967295"));
    }
    if let Some(url) = &character.reference_image_url {
        validate_reference_url(url)?;
    }
    Ok(())
}

pub fn validate_reference_url(url: &str) -> ApiResult<()> {
    if url.len() > 4000 {
        return Err(ApiError::bad("参考图地址过长"));
    }
    if url.starts_with("/media/") && !url.contains("..") && !url.contains(['\\', '\r', '\n']) {
        return Ok(());
    }
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| ApiError::bad("参考图地址必须是有效的 HTTP(S) 地址"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(ApiError::bad(
            "参考图地址必须是有效的 HTTP(S) 地址，且不能包含账号密码",
        ));
    }
    Ok(())
}

fn assert_unique_character(tx: &Transaction<'_>, candidate: &Character) -> ApiResult<()> {
    let names: Vec<_> = std::iter::once(&candidate.name)
        .chain(candidate.aliases.iter())
        .map(|s| s.trim().to_lowercase())
        .collect();
    for existing in Db::list_tx::<Character>(tx, "characters")?
        .into_iter()
        .filter(|c| c.project_id == candidate.project_id && c.id != candidate.id)
    {
        if std::iter::once(&existing.name)
            .chain(existing.aliases.iter())
            .any(|s| names.contains(&s.trim().to_lowercase()))
        {
            return Err(ApiError::conflict(format!(
                "姓名或别名与已有角色“{}”重复",
                existing.name
            )));
        }
    }
    Ok(())
}

pub fn assert_idle(tx: &Transaction<'_>, project_id: &str) -> ApiResult<()> {
    if Db::list_tx::<Job>(tx, "jobs")?
        .iter()
        .any(|j| j.project_id == project_id && matches!(j.status.as_str(), "queued" | "running"))
    {
        return Err(ApiError::conflict(
            "作品正在生成，请等待任务完成或取消后再编辑",
        ));
    }
    Ok(())
}

pub fn touch_project(tx: &Transaction<'_>, project_id: &str) -> ApiResult<()> {
    let mut project: Project = Db::get_tx(tx, "projects", project_id)?;
    project.updated_at = now();
    Db::put_tx(tx, "projects", project_id, &project)
}

fn require_object(patch: &Value) -> ApiResult<()> {
    if !patch.is_object() {
        return Err(ApiError::bad("请求正文必须是 JSON 对象"));
    }
    Ok(())
}

fn assign_string(patch: &Value, field: &str, target: &mut String) -> ApiResult<()> {
    if let Some(value) = patch.get(field) {
        *target = value
            .as_str()
            .ok_or_else(|| ApiError::bad(format!("{field} 必须是字符串")))?
            .to_owned();
    }
    Ok(())
}

fn validate_text(value: &str, label: &str, max: usize, required: bool) -> ApiResult<()> {
    if required && value.trim().is_empty() {
        return Err(ApiError::bad(format!("{label}不能为空")));
    }
    if value.chars().count() > max {
        return Err(ApiError::bad(format!("{label}不能超过 {max} 字")));
    }
    Ok(())
}

fn validate_ratio(ratio: &str) -> ApiResult<()> {
    if !matches!(ratio, "9:16" | "16:9" | "1:1") {
        return Err(ApiError::bad("画面比例支持 9:16、16:9 或 1:1"));
    }
    Ok(())
}

async fn export_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<(HeaderMap, Json<Value>)> {
    let value = state.db.transaction(|tx| {
        let detail = detail_tx(tx, &id)?;
        let novel = writing::plan_tx(tx, &detail.project)?;
        Ok(json!({"format": "storyforge-project", "version": 1, "exported_at": now(), "project": detail.project, "chapters": detail.chapters, "characters": detail.characters, "novel": novel}))
    })?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=storyforge-project.json"),
    );
    Ok((headers, Json(value)))
}

async fn subtitles(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<(HeaderMap, String)> {
    let chapter: Chapter = state.db.get("chapters", &id)?;
    let script = chapter
        .script
        .ok_or_else(|| ApiError::bad("请先生成分镜"))?;
    let content = render_subtitles(&script);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-subrip; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=chapter.srt"),
    );
    Ok((headers, content))
}

fn render_subtitles(script: &Storyboard) -> String {
    let mut cursor = 0;
    let mut index = 0;
    let mut output = String::new();
    for shot in &script.shots {
        let end = cursor + shot.duration_seconds;
        let text: String = [&shot.dialogue, &shot.narration]
            .iter()
            .flat_map(|s| s.lines())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            index += 1;
            output.push_str(&format!(
                "{index}\n{} --> {}\n{text}\n\n",
                srt_time(cursor),
                srt_time(end)
            ));
        }
        cursor = end;
    }
    output
}

fn srt_time(seconds: u32) -> String {
    format!(
        "{:02}:{:02}:{:02},000",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Shot;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn request(app: Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let response = app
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
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn character() -> Character {
        Character {
            id: "cast-1".into(),
            project_id: "project-1".into(),
            name: "沈知微".into(),
            aliases: vec![],
            description: "钟表师".into(),
            appearance: "黑色短发".into(),
            voice: "平静".into(),
            wardrobe: "白衣".into(),
            reference_image_url: None,
            seed: 42,
            locked: true,
            version: 3,
        }
    }

    fn storyboard() -> Storyboard {
        Storyboard {
            title: "雾中的信".into(),
            summary: "发现来信".into(),
            shots: vec![Shot {
                id: "shot-1".into(),
                number: 1,
                description: "她拆开信封".into(),
                dialogue: "谁寄来的？".into(),
                narration: String::new(),
                camera: "近景".into(),
                duration_seconds: 5,
                character_ids: vec!["cast-1".into()],
                image_prompt: "信封特写".into(),
                video_prompt: "缓慢推进".into(),
                image_url: Some("/media/old.png".into()),
                video_url: Some("/media/old.mp4".into()),
            }],
        }
    }

    #[test]
    fn locked_identity_requires_explicit_unlock_and_version_matches() {
        let original = character();
        assert!(apply_character_patch(&original, &json!({"appearance":"长发"})).is_err());
        assert!(apply_character_patch(&original, &json!({"locked":false,"version":2})).is_err());
        let edited = apply_character_patch(
            &original,
            &json!({"appearance":"长发","locked":false,"version":3}),
        )
        .unwrap();
        assert_eq!(edited.appearance, "长发");
        assert!(!edited.locked);
        assert_eq!(edited.version, 4);
    }

    #[test]
    fn reference_change_invalidates_linked_assets_but_keeps_script() {
        let db = Db::open(std::path::Path::new(":memory:")).unwrap();
        let chapter = Chapter {
            id: "chapter-1".into(),
            project_id: "project-1".into(),
            number: 1,
            title: "章节".into(),
            content: "正文".into(),
            summary: String::new(),
            status: "video_ready".into(),
            script: Some(storyboard()),
            video_url: Some("/media/episode.mp4".into()),
        };
        db.put("chapters", &chapter.id, &chapter).unwrap();
        db.transaction(|tx| invalidate_character_assets(tx, "project-1", "cast-1"))
            .unwrap();
        let updated: Chapter = db.get("chapters", "chapter-1").unwrap();
        assert_eq!(updated.status, "script_ready");
        assert!(updated.video_url.is_none());
        let shot = &updated.script.unwrap().shots[0];
        assert!(shot.image_url.is_none());
        assert!(shot.video_url.is_none());
        assert_eq!(shot.dialogue, "谁寄来的？");
    }

    #[test]
    fn foreign_character_and_invalid_duration_are_rejected() {
        let mut script = storyboard();
        assert!(validate_storyboard(&script, &[]).is_err());
        assert!(validate_storyboard(&script, &[character()]).is_ok());
        script.shots[0].duration_seconds = 0;
        assert!(validate_storyboard(&script, &[character()]).is_err());
    }

    #[test]
    fn subtitles_keep_gaps_for_silent_shots() {
        let mut script = storyboard();
        let mut silent = script.shots[0].clone();
        silent.dialogue.clear();
        silent.duration_seconds = 3;
        script.shots.insert(0, silent);
        assert!(
            render_subtitles(&script).starts_with("1\n00:00:03,000 --> 00:00:08,000\n谁寄来的？")
        );
    }

    #[tokio::test]
    async fn imported_project_and_character_lock_are_enforced_through_api() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let app = router().with_state(state.clone());
        let (status, detail) = request(
            app.clone(),
            "POST",
            "/api/projects/import",
            json!({
                "title":"来信", "content":"序言\n第一章 雨\n原文。\n第二章 雾\n尾声。"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["chapters"].as_array().unwrap().len(), 3);
        let project_id = detail["project"]["id"].as_str().unwrap();
        let (status, cast) = request(
            app.clone(),
            "POST",
            &format!("/api/projects/{project_id}/characters"),
            json!({
                "name":"沈知微", "appearance":"黑色短发", "locked":true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let character_id = cast["id"].as_str().unwrap();
        let (status, _) = request(
            app.clone(),
            "PUT",
            &format!("/api/characters/{character_id}"),
            json!({"appearance":"长发"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, changed) = request(
            app.clone(),
            "PUT",
            &format!("/api/characters/{character_id}"),
            json!({"appearance":"长发","locked":false,"version":1}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(changed["version"], 2);

        let timestamp = now();
        let job = Job {
            id: new_id(),
            project_id: project_id.into(),
            chapter_id: None,
            kind: "extract".into(),
            status: "queued".into(),
            progress: 0,
            message: String::new(),
            error: None,
            created_at: timestamp.clone(),
            updated_at: timestamp,
            provider_id: None,
            payload: json!({}),
        };
        state.db.put("jobs", &job.id, &job).unwrap();
        let (status, _) = request(
            app,
            "DELETE",
            &format!("/api/projects/{project_id}"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(state.db.get::<Project>("projects", project_id).is_ok());
    }

    #[tokio::test]
    async fn editing_one_shot_preserves_other_server_assets_and_rejects_duplicate_ids() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::open(directory.path()).unwrap();
        let app = router().with_state(state.clone());
        let (status, detail) = request(
            app.clone(),
            "POST",
            "/api/projects/import",
            json!({
                "title":"局部分镜编辑", "content":"第一章 来信\n她在门口发现一封信。"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let chapter_id = detail["chapters"][0]["id"].as_str().unwrap();
        let mut chapter: Chapter = state.db.get("chapters", chapter_id).unwrap();
        let mut board = storyboard();
        board.shots[0].character_ids.clear();
        let mut second = board.shots[0].clone();
        second.id = "shot-2".into();
        second.number = 2;
        second.description = "空镜：信封静静躺在门口。".into();
        second.image_url = Some("/media/server-second.png".into());
        second.video_url = Some("/media/server-second.mp4".into());
        board.shots.push(second);
        chapter.script = Some(board.clone());
        chapter.status = "completed".into();
        chapter.video_url = Some("/media/server-episode.mp4".into());
        state.db.put("chapters", chapter_id, &chapter).unwrap();

        let mut edited = board;
        edited.shots[0].description = "她蹲下拾起信封。".into();
        // A client must not be able to replace trusted output URLs on either shot.
        for shot in &mut edited.shots {
            shot.image_url = Some("https://untrusted.example/forged.png".into());
            shot.video_url = Some("https://untrusted.example/forged.mp4".into());
        }
        let (status, response) = request(
            app.clone(),
            "PUT",
            &format!("/api/chapters/{chapter_id}"),
            json!({"script":edited}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let shots = response["script"]["shots"].as_array().unwrap();
        assert_eq!(shots[0]["id"], "shot-1");
        assert!(shots[0]["image_url"].is_null());
        assert!(shots[0]["video_url"].is_null());
        assert_eq!(shots[1]["id"], "shot-2");
        assert_eq!(shots[1]["image_url"], "/media/server-second.png");
        assert_eq!(shots[1]["video_url"], "/media/server-second.mp4");
        assert!(response["video_url"].is_null());

        let saved: Chapter = state.db.get("chapters", chapter_id).unwrap();
        let mut duplicate = saved.script.clone().unwrap();
        duplicate.shots[1].id = duplicate.shots[0].id.clone();
        let (status, _) = request(
            app,
            "PUT",
            &format!("/api/chapters/{chapter_id}"),
            json!({"script":duplicate}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let after_rejection: Chapter = state.db.get("chapters", chapter_id).unwrap();
        assert_eq!(
            serde_json::to_value(after_rejection).unwrap(),
            serde_json::to_value(saved).unwrap(),
            "rejected edits must not alter persisted shots or outputs"
        );
    }
}
