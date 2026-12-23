//! Third-party model adapters. Credentials never leave the configured model origin.
use std::{collections::BTreeMap, time::Duration};

use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    routing::{delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use reqwest::{multipart, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::{
    db::Db,
    error::{ApiError, ApiResult},
    models::{new_id, Job, Provider},
    AppState,
};

const IMAGE_LIMIT: usize = 16 * 1024 * 1024;
const JSON_LIMIT: usize = 24 * 1024 * 1024;
const MODEL_LIST_LIMIT: usize = 10_000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/providers", get(list_providers).post(save_provider))
        .route("/api/providers/models", post(discover_models))
        .route("/api/providers/{id}", delete(delete_provider))
        .route("/api/providers/{id}/test", post(test_provider))
}

#[derive(Deserialize)]
struct ProviderInput {
    id: Option<String>,
    name: String,
    kind: String,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
    model: String,
    enabled: Option<bool>,
    config: Option<Value>,
    #[serde(default)]
    clear_api_key: bool,
}

#[derive(Deserialize)]
struct ModelDiscoveryInput {
    base_url: String,
    api_key: Option<String>,
    id: Option<String>,
}

async fn discover_models(
    State(state): State<AppState>,
    Json(input): Json<ModelDiscoveryInput>,
) -> ApiResult<Json<Value>> {
    let base_url = normalized_base_url(&input.base_url)?;
    let previous = input
        .id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|id| state.db.get::<Provider>("providers", id))
        .transpose()?;
    if previous.as_ref().is_some_and(crate::gradio::is_h3) {
        return Err(ApiError::bad(
            "MiniMax-H3 使用固定工作流，无需读取 OpenAI 模型列表，请使用测试连接检查服务",
        ));
    }
    let api_key = match input.api_key.filter(|key| !key.trim().is_empty()) {
        Some(key) => key.trim().to_string(),
        None => match previous {
            Some(provider) if !provider.api_key.is_empty() => {
                if normalized_base_url(&provider.base_url)? != base_url {
                    return Err(ApiError::bad(
                        "接口地址已更改，请重新填写 API Key 后读取模型列表",
                    ));
                }
                provider.api_key
            }
            _ => String::new(),
        },
    };
    if api_key.len() > 4096 || api_key.contains(['\r', '\n']) {
        return Err(ApiError::bad("API Key 格式无效"));
    }
    // Discovery works before a connection has a name, model, or saved record.
    let provider = Provider {
        id: String::new(),
        name: String::new(),
        kind: "text".into(),
        base_url,
        api_key,
        model: String::new(),
        enabled: true,
        config: json!({}),
    };
    let response = model_json(
        &provider,
        authorized(state.client.get(endpoint(&provider, "/models")?), &provider)
            .timeout(Duration::from_secs(30)),
    )
    .await?;
    let models = response
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| upstream("模型列表格式不兼容，需要包含 data 数组；也可以手动填写模型 ID"))?;
    if models.len() > MODEL_LIST_LIMIT {
        return Err(upstream("模型列表过大，请手动填写模型 ID"));
    }
    let mut normalized = BTreeMap::<String, Option<String>>::new();
    for model in models {
        let Some(id) = model.get("id").and_then(Value::as_str) else {
            return Err(upstream(
                "模型列表中缺少有效的模型 ID；也可以手动填写模型 ID",
            ));
        };
        if !valid_model_label(id)
            || (!provider.api_key.is_empty() && id.contains(&provider.api_key))
        {
            return Err(upstream("模型列表包含无效的模型 ID；也可以手动填写模型 ID"));
        }
        let owner = model
            .get("owned_by")
            .and_then(Value::as_str)
            .filter(|owner| valid_model_label(owner))
            .filter(|owner| provider.api_key.is_empty() || !owner.contains(&provider.api_key))
            .map(str::to_owned);
        normalized
            .entry(id.to_owned())
            .and_modify(|existing| {
                if existing.is_none() {
                    existing.clone_from(&owner);
                }
            })
            .or_insert(owner);
    }
    let models = normalized
        .into_iter()
        .map(|(id, owner)| {
            let mut model = json!({"id": id});
            if let Some(owner) = owner {
                model["owned_by"] = json!(owner);
            }
            model
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"models": models})))
}

fn valid_model_label(value: &str) -> bool {
    !value.trim().is_empty()
        && value == value.trim()
        && value.len() <= 200
        && !value.chars().any(char::is_control)
}

fn public_provider(provider: &Provider) -> Value {
    json!({
        "id": provider.id, "name": provider.name, "kind": provider.kind,
        "base_url": provider.base_url, "model": provider.model,
        "enabled": provider.enabled, "config": provider.config,
        "has_api_key": !provider.api_key.is_empty(),
    })
}

async fn list_providers(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(
        state
            .db
            .list::<Provider>("providers")?
            .iter()
            .map(public_provider)
            .collect(),
    ))
}

fn ensure_idle(tx: &rusqlite::Transaction<'_>, id: &str) -> ApiResult<()> {
    if Db::list_tx::<Job>(tx, "jobs")?.iter().any(|job| {
        job.provider_id.as_deref() == Some(id)
            && matches!(job.status.as_str(), "queued" | "running")
    }) {
        return Err(ApiError::conflict(
            "此模型有进行中的任务，请等待完成或取消任务后再修改",
        ));
    }
    Ok(())
}

async fn save_provider(
    State(state): State<AppState>,
    Json(input): Json<ProviderInput>,
) -> ApiResult<Json<Value>> {
    let base_url = normalized_base_url(&input.base_url)?;
    let provider = state.db.transaction(|tx| {
        let previous = match input.id.as_deref() {
            Some(id) if !id.is_empty() => {
                ensure_idle(tx, id)?;
                Some(Db::get_tx::<Provider>(tx, "providers", id)?)
            }
            _ => None,
        };
        let config = input.config.unwrap_or_else(|| {
            previous
                .as_ref()
                .map(|p| p.config.clone())
                .unwrap_or_else(|| json!({}))
        });
        let h3 = config.get("protocol").and_then(Value::as_str) == Some("gradio_h3");
        let supplied_key = input.api_key.filter(|key| {
            if h3 {
                !key.is_empty()
            } else {
                !key.trim().is_empty()
            }
        });
        if !input.clear_api_key && supplied_key.is_none() {
            if let Some(previous) = previous.as_ref().filter(|p| !p.api_key.is_empty()) {
                if normalized_base_url(&previous.base_url)? != base_url {
                    return Err(ApiError::bad(
                        "接口地址已更改，请重新填写 API Key，或明确清除已保存的密钥",
                    ));
                }
                if crate::gradio::is_h3(previous) != h3 {
                    return Err(ApiError::bad(
                        "视频协议已改变，请重新填写新协议的登录密码或 API Key，或明确清除已有凭据",
                    ));
                }
            }
        }
        let key = if input.clear_api_key {
            String::new()
        } else {
            supplied_key.unwrap_or_else(|| {
                previous
                    .as_ref()
                    .map(|p| p.api_key.clone())
                    .unwrap_or_default()
            })
        };
        let provider = Provider {
            id: previous
                .as_ref()
                .map(|p| p.id.clone())
                .unwrap_or_else(new_id),
            name: input.name.trim().to_string(),
            kind: input.kind,
            base_url,
            api_key: if h3 { key } else { key.trim().to_string() },
            model: input.model.trim().to_string(),
            enabled: input
                .enabled
                .or_else(|| previous.as_ref().map(|p| p.enabled))
                .unwrap_or(true),
            config,
        };
        validate_provider(&provider)?;
        Db::put_tx(tx, "providers", &provider.id, &provider)?;
        Ok(provider)
    })?;
    Ok(Json(public_provider(&provider)))
}

async fn delete_provider(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    state.db.transaction(|tx| {
        Db::get_tx::<Provider>(tx, "providers", &id)?;
        ensure_idle(tx, &id)?;
        Db::delete_tx(tx, "providers", &id)
    })?;
    Ok(Json(json!({"ok": true})))
}

async fn test_provider(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let provider = state.db.get::<Provider>("providers", &id)?;
    validate_provider(&provider)?;
    if crate::gradio::is_h3(&provider) {
        crate::gradio::test_connection(&state, &provider).await?;
        Ok(Json(
            json!({"ok": true, "message": "MiniMax-H3 登录和生成接口可访问。未提交视频生成任务；Notebook 停止后请更新地址和凭据。"}),
        ))
    } else if provider.kind == "text" {
        let mut body = json!({
            "model": provider.model,
            "messages": [{"role": "user", "content": "Reply with OK."}],
            "max_tokens": 8,
        });
        merge_extra(&mut body, &provider, &["model", "messages"])?;
        // Keep a connection test small even when production requests use a large token budget.
        if body.get("max_completion_tokens").is_some() {
            body.as_object_mut().unwrap().remove("max_tokens");
            body["max_completion_tokens"] = json!(8);
        } else {
            body["max_tokens"] = json!(8);
        }
        let response = model_json(
            &provider,
            authorized(
                state.client.post(endpoint(&provider, "/chat/completions")?),
                &provider,
            )
            .json(&body)
            .timeout(Duration::from_secs(45)),
        )
        .await?;
        if response.pointer("/choices/0/message").is_none() {
            return Err(upstream(
                "接口已响应，但不是兼容的 chat/completions 返回格式",
            ));
        }
        Ok(Json(
            json!({"ok": true, "message": "文本模型已连通，测试请求成功（会产生少量文本调用费用）"}),
        ))
    } else {
        model_json(
            &provider,
            authorized(state.client.get(endpoint(&provider, "/models")?), &provider)
                .timeout(Duration::from_secs(30)),
        )
        .await?;
        Ok(Json(json!({
            "ok": true,
            "message": "模型服务的 /models 接口可访问。未创建图像或视频，生成能力与请求模板需在实际任务中验证。"
        })))
    }
}

pub fn validate_provider(provider: &Provider) -> ApiResult<()> {
    if provider.name.is_empty() || provider.name.chars().count() > 100 {
        return Err(ApiError::bad("模型名称需要 1 至 100 个字符"));
    }
    if !matches!(provider.kind.as_str(), "text" | "image" | "video") {
        return Err(ApiError::bad("模型类型只能为 text、image 或 video"));
    }
    if provider.model.is_empty() || provider.model.len() > 200 {
        return Err(ApiError::bad("请填写模型 ID（不超过 200 字节）"));
    }
    if provider.api_key.len() > 4096 || provider.api_key.contains(['\r', '\n']) {
        return Err(ApiError::bad("API Key 格式无效"));
    }
    validate_base_url(&provider.base_url)?;
    if !provider.config.is_null() && !provider.config.is_object() {
        return Err(ApiError::bad("高级配置必须是 JSON 对象"));
    }
    if provider.config.to_string().len() > 64 * 1024 {
        return Err(ApiError::bad("高级配置过大"));
    }
    if contains_secret_field(&provider.config) {
        return Err(ApiError::bad(
            "请把密钥填写在 API Key 字段，不要写入高级配置",
        ));
    }
    if let Some(protocol) = provider.config.get("protocol") {
        if !matches!(protocol.as_str(), Some("json" | "gradio_h3")) {
            return Err(ApiError::bad("视频协议只能为 json 或 gradio_h3"));
        }
        if provider.kind != "video" {
            return Err(ApiError::bad("视频协议只适用于视频模型连接"));
        }
    }
    if crate::gradio::is_h3(provider) {
        crate::gradio::validate_provider(provider)?;
    }
    if let Some(extra) = provider.config.get("extra_body") {
        if !extra.is_object() {
            return Err(ApiError::bad("extra_body 必须是 JSON 对象"));
        }
    }
    if let Some(mode) = provider.config.get("reference_mode") {
        if mode.as_str() == Some("first_frame") {
            if provider.kind != "video" {
                return Err(ApiError::bad("分镜首帧参考方式只能用于视频模型连接"));
            }
        } else if !matches!(mode.as_str(), Some("none" | "images" | "edits")) {
            return Err(ApiError::bad("reference_mode 只能为 none、images 或 edits"));
        }
    }
    for key in ["supports_seed", "json_mode", "stream"] {
        if provider
            .config
            .get(key)
            .is_some_and(|value| !value.is_boolean())
        {
            return Err(ApiError::bad(format!("{key} 必须为布尔值")));
        }
    }
    if provider.kind == "text" {
        text_settings(provider)?;
    }
    if provider.kind == "video" {
        video_timeout(provider)?;
        if let Some(base) = provider.config.get("media_base_url") {
            let base = base
                .as_str()
                .ok_or_else(|| ApiError::bad("media_base_url 必须是 HTTP(S) 地址"))?;
            video_media_base_url(base)?;
        }
    }
    for key in ["video_path", "poll_path"] {
        if let Some(path) = provider.config.get(key) {
            let path = path
                .as_str()
                .ok_or_else(|| ApiError::bad(format!("{key} 必须是字符串")))?;
            validate_endpoint_path(path)?;
            if key == "poll_path" && !path.contains("{id}") {
                return Err(ApiError::bad("poll_path 需要包含 {id}"));
            }
        }
    }
    for key in ["id_pointer", "status_pointer", "url_pointer"] {
        if let Some(pointer) = provider.config.get(key) {
            let pointer = pointer
                .as_str()
                .ok_or_else(|| ApiError::bad(format!("{key} 必须是 JSON Pointer 字符串")))?;
            if !pointer.starts_with('/') || pointer.len() > 300 {
                return Err(ApiError::bad(format!("{key} 需要以 / 开头，例如 /data/id")));
            }
        }
    }
    for key in ["success_statuses", "failure_statuses"] {
        if let Some(statuses) = provider.config.get(key) {
            if statuses.as_array().is_none_or(|values| {
                values.is_empty() || values.len() > 20 || values.iter().any(|v| !v.is_string())
            }) {
                return Err(ApiError::bad(format!("{key} 必须是非空字符串数组")));
            }
        }
    }
    if let Some(interval) = provider.config.get("poll_interval_seconds") {
        if interval.as_u64().is_none_or(|v| !(1..=120).contains(&v)) {
            return Err(ApiError::bad(
                "poll_interval_seconds 需要为 1 至 120 的整数",
            ));
        }
    }
    if let Some(template) = provider.config.get("request_template") {
        if !template.is_object() {
            return Err(ApiError::bad("request_template 必须是 JSON 对象"));
        }
    }
    Ok(())
}

fn validate_base_url(value: &str) -> ApiResult<Url> {
    let url = Url::parse(value).map_err(|_| ApiError::bad("模型地址不是有效 URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ApiError::bad(
            "模型地址必须是 HTTP(S) 地址；密钥不能放在 URL 中",
        ));
    }
    Ok(url)
}

fn normalized_base_url(value: &str) -> ApiResult<String> {
    Ok(validate_base_url(value.trim())?
        .as_str()
        .trim_end_matches('/')
        .to_string())
}

fn validate_endpoint_path(path: &str) -> ApiResult<()> {
    if path.is_empty()
        || path.len() > 500
        || path.contains("://")
        || path.contains(['?', '#', '\\'])
        || path.split('/').any(|part| part == "..")
    {
        return Err(ApiError::bad(
            "接口路径必须是同一模型服务内的相对路径，不能包含查询参数或上级路径",
        ));
    }
    Ok(())
}

pub(crate) fn endpoint(provider: &Provider, path: &str) -> ApiResult<Url> {
    validate_base_url(&provider.base_url)?;
    validate_endpoint_path(path)?;
    Url::parse(&format!(
        "{}/{}",
        provider.base_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    ))
    .map_err(|_| ApiError::bad("接口路径无效"))
}

fn contains_secret_field(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, value)| {
            let key = key.to_lowercase().replace(['_', '-'], "");
            matches!(
                key.as_str(),
                "apikey"
                    | "authorization"
                    | "password"
                    | "secret"
                    | "secretkey"
                    | "clientsecret"
                    | "token"
                    | "accesstoken"
                    | "bearertoken"
            ) || contains_secret_field(value)
        }),
        Value::Array(values) => values.iter().any(contains_secret_field),
        _ => false,
    }
}

fn authorized(builder: RequestBuilder, provider: &Provider) -> RequestBuilder {
    if provider.api_key.is_empty() {
        builder
    } else {
        builder.bearer_auth(&provider.api_key)
    }
}

pub(crate) fn upstream(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, message.into())
}

pub fn redact_error(message: &str, provider: &Provider) -> String {
    let redacted = if provider.api_key.is_empty() {
        message.to_string()
    } else {
        message.replace(&provider.api_key, "[已隐藏密钥]")
    };
    redacted.chars().take(700).collect()
}

pub(crate) async fn limited_bytes(response: reqwest::Response, limit: usize) -> ApiResult<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(upstream("模型响应或参考素材超过大小限制"));
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| upstream("读取模型响应失败，请检查连接后重试"))?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(upstream("模型响应或参考素材超过大小限制"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn model_json(provider: &Provider, builder: RequestBuilder) -> ApiResult<Value> {
    let response = builder.send().await.map_err(|error| {
        if error.is_timeout() {
            upstream("模型请求超时，请稍后重试")
        } else {
            upstream("无法连接模型服务，请检查地址、网络或 TLS 配置")
        }
    })?;
    let status = response.status();
    let bytes = limited_bytes(response, JSON_LIMIT).await?;
    if !status.is_success() {
        return Err(model_status_error(provider, status, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|_| upstream("模型服务返回了无效 JSON"))
}

fn merge_extra(body: &mut Value, provider: &Provider, protected: &[&str]) -> ApiResult<()> {
    if let Some(extra) = provider.config.get("extra_body") {
        let extra = extra
            .as_object()
            .ok_or_else(|| ApiError::bad("extra_body 必须是 JSON 对象"))?;
        let destination = body
            .as_object_mut()
            .ok_or_else(|| ApiError::bad("请求体必须是 JSON 对象"))?;
        for (key, value) in extra {
            if protected.contains(&key.as_str()) {
                return Err(ApiError::bad(format!(
                    "extra_body 不能覆盖 {key}，请使用对应配置项"
                )));
            }
            destination.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

/// Text progress is informational; it never exposes model content or credentials.
#[derive(Debug, Clone, Copy)]
pub enum TextEvent {
    Receiving(usize),
    /// `attempt` counts extra attempts, beginning with 1; the initial call is excluded.
    Retrying {
        attempt: u64,
        max_retries: u64,
    },
}

fn text_settings(provider: &Provider) -> ApiResult<(u64, u64)> {
    let timeout = match provider.config.get("timeout_seconds") {
        Some(value) => value
            .as_u64()
            .filter(|v| (30..=1800).contains(v))
            .ok_or_else(|| ApiError::bad("timeout_seconds 需要为 30 至 1800 的整数"))?,
        None => 600,
    };
    let retries = match provider.config.get("max_retries") {
        Some(value) => value
            .as_u64()
            .filter(|v| *v <= 2)
            .ok_or_else(|| ApiError::bad("max_retries 需要为 0 至 2 的整数"))?,
        None => 1,
    };
    Ok((timeout, retries))
}

fn model_status_error(provider: &Provider, status: StatusCode, bytes: &[u8]) -> ApiError {
    let body = String::from_utf8_lossy(bytes);
    let html = body.trim_start().to_ascii_lowercase();
    let detail = if html.starts_with("<!doctype html")
        || html.starts_with("<html")
        || html.starts_with("<head")
    {
        if status == StatusCode::GATEWAY_TIMEOUT {
            "网关等待上游模型超时。请检查 sub2api / 反向代理超时与流式转发设置，或换用更快的模型。"
                .into()
        } else {
            "网关暂时不可用，请检查模型服务与反向代理。".into()
        }
    } else {
        redact_error(&body, provider)
    };
    upstream(format!("模型服务返回 HTTP {status}：{detail}"))
}

fn text_response_content(response: &Value, provider: &Provider) -> ApiResult<Value> {
    if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
        return Err(upstream(format!(
            "文本模型返回错误：{}",
            redact_error(&error.to_string(), provider)
        )));
    }
    if let Some(reason) = response
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
    {
        validate_text_finish(reason)?;
    }
    let content = response
        .pointer("/choices/0/message/content")
        .ok_or_else(|| upstream("文本模型缺少 choices[0].message.content"))?;
    if content.is_object() {
        return Ok(content.clone());
    }
    parse_model_json(&text_part(content)?)
}

fn text_part(content: &Value) -> ApiResult<String> {
    if let Some(text) = content.as_str() {
        Ok(text.into())
    } else if let Some(parts) = content.as_array() {
        Ok(parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""))
    } else if content.is_null() {
        Ok(String::new())
    } else {
        Err(upstream("文本模型返回了不支持的 content 类型"))
    }
}

fn validate_text_finish(reason: &str) -> ApiResult<()> {
    match reason {
        "stop" => Ok(()),
        "length" => Err(upstream(
            "文本模型输出被长度限制截断，请提高输出 token 上限或缩短章节后重试",
        )),
        "content_filter" => Err(upstream("文本模型因内容过滤而停止，未保存不完整的分镜")),
        _ => Err(upstream("文本模型未正常完成文本输出，未保存不完整的分镜")),
    }
}

#[derive(Default)]
struct TextStream {
    content: String,
    event_data: Vec<String>,
    event_error: bool,
    finished: bool,
    received_chars: usize,
    last_report: usize,
}

impl TextStream {
    fn line(
        &mut self,
        line: &[u8],
        provider: &Provider,
        on_event: &impl Fn(TextEvent),
    ) -> ApiResult<()> {
        let line = std::str::from_utf8(line)
            .map_err(|_| upstream("文本流包含无效 UTF-8"))?
            .trim_end_matches('\r')
            .trim_start_matches('\u{feff}');
        if line.is_empty() {
            return self.event(provider, on_event);
        }
        if line.starts_with(':') {
            return Ok(());
        }
        if let Some(data) = line.strip_prefix("data:") {
            self.event_data
                .push(data.strip_prefix(' ').unwrap_or(data).into());
        } else if let Some(event) = line.strip_prefix("event:") {
            self.event_error = event.trim() == "error";
        }
        Ok(())
    }

    fn event(&mut self, provider: &Provider, on_event: &impl Fn(TextEvent)) -> ApiResult<()> {
        if self.event_data.is_empty() {
            if self.event_error {
                return Err(upstream("文本模型返回流式错误"));
            }
            return Ok(());
        }
        let data = std::mem::take(&mut self.event_data).join("\n");
        if data.trim() == "[DONE]" {
            self.finished = true;
            return Ok(());
        }
        let value: Value =
            serde_json::from_str(&data).map_err(|_| upstream("文本模型返回了无效的流式 JSON"))?;
        if self.event_error || value.get("error").is_some_and(|error| !error.is_null()) {
            let error = value.get("error").unwrap_or(&value);
            return Err(upstream(format!(
                "文本模型返回流式错误：{}",
                redact_error(&error.to_string(), provider)
            )));
        }
        self.event_error = false;
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        let Some(choice) = choices
            .iter()
            .find(|choice| choice.get("index").and_then(Value::as_u64).unwrap_or(0) == 0)
        else {
            return Ok(());
        };
        if let Some(content) = choice.pointer("/delta/content") {
            let text = text_part(content)?;
            self.received_chars += text.chars().count();
            self.content.push_str(&text);
            if self.content.len() > JSON_LIMIT {
                return Err(upstream("文本模型输出超过大小限制"));
            }
            if self.received_chars > 0
                && (self.last_report == 0 || self.received_chars - self.last_report >= 500)
            {
                self.last_report = self.received_chars;
                on_event(TextEvent::Receiving(self.received_chars));
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            validate_text_finish(reason)?;
            self.finished = true;
        }
        Ok(())
    }
}

async fn read_text_stream(
    response: reqwest::Response,
    provider: &Provider,
    on_event: &impl Fn(TextEvent),
) -> ApiResult<Value> {
    let mut source = response.bytes_stream();
    let mut pending = Vec::new();
    let mut total = 0usize;
    let mut text = TextStream::default();
    while let Some(chunk) = source.next().await {
        let chunk = chunk.map_err(|error| {
            if error.is_timeout() {
                upstream(
                    "文本模型请求超时，已停止等待；不会自动重放已开始的生成，请检查代理或手动重试",
                )
            } else {
                upstream("文本模型流式连接中断，未保存不完整的分镜，请手动重试")
            }
        })?;
        total = total.saturating_add(chunk.len());
        if total > JSON_LIMIT {
            return Err(upstream("文本模型流式响应超过大小限制"));
        }
        pending.extend_from_slice(&chunk);
        let mut consumed = 0;
        for (index, byte) in pending.iter().enumerate() {
            if *byte == b'\n' {
                text.line(&pending[consumed..index], provider, on_event)?;
                consumed = index + 1;
                if text.finished {
                    return parse_model_json(&text.content);
                }
            }
        }
        pending.drain(..consumed);
    }
    if !pending.is_empty() {
        text.line(&pending, provider, on_event)?;
    }
    text.event(provider, on_event)?;
    if !text.finished {
        return Err(upstream(
            "文本模型流在完成标记前中断，未保存不完整的分镜，请手动重试",
        ));
    }
    parse_model_json(&text.content)
}

pub async fn chat(
    state: &AppState,
    provider: &Provider,
    system: &str,
    user: &str,
) -> ApiResult<Value> {
    chat_with_progress(state, provider, system, user, |_| {}).await
}

pub async fn chat_with_progress(
    state: &AppState,
    provider: &Provider,
    system: &str,
    user: &str,
    on_event: impl Fn(TextEvent),
) -> ApiResult<Value> {
    let (timeout, max_retries) = text_settings(provider)?;
    let stream = match provider.config.get("stream") {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| ApiError::bad("stream 必须为布尔值"))?,
        None => true,
    };
    let mut body = json!({
        "model": provider.model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "stream": stream,
    });
    if provider
        .config
        .get("json_mode")
        .and_then(Value::as_bool)
        .unwrap_or(true)
    {
        body["response_format"] = json!({"type": "json_object"});
    }
    merge_extra(&mut body, provider, &["model", "messages", "stream"])?;
    for attempt in 0..=max_retries {
        let response = authorized(state.client.post(endpoint(provider, "/chat/completions")?), provider)
            .header(reqwest::header::ACCEPT, if stream { "text/event-stream, application/json" } else { "application/json" })
            .json(&body).timeout(Duration::from_secs(timeout)).send().await.map_err(|error| {
                if error.is_timeout() { upstream(format!("文本模型请求超时（{timeout} 秒），请检查 sub2api / 代理超时配置或换用更快的模型")) }
                else { upstream("无法连接模型服务，请检查地址、网络或 TLS 配置") }
            })?;
        let status = response.status();
        if !status.is_success() {
            let bytes = limited_bytes(response, JSON_LIMIT).await?;
            if matches!(
                status,
                StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            ) && attempt < max_retries
            {
                on_event(TextEvent::Retrying {
                    attempt: attempt + 1,
                    max_retries,
                });
                tokio::time::sleep(Duration::from_secs(attempt + 1)).await;
                continue;
            }
            return Err(model_status_error(provider, status, &bytes));
        }
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"))
            });
        if is_sse {
            return read_text_stream(response, provider, &on_event).await;
        }
        // Some compatible gateways ignore `stream`; their complete JSON remains supported.
        let bytes = limited_bytes(response, JSON_LIMIT).await?;
        let response: Value = serde_json::from_slice(&bytes).map_err(|_| {
            upstream("文本模型服务返回了无效 JSON；流式接口应返回 text/event-stream")
        })?;
        let content = text_response_content(&response, provider)?;
        on_event(TextEvent::Receiving(content.to_string().chars().count()));
        return Ok(content);
    }
    unreachable!("bounded text retry loop always returns")
}

fn parse_model_json(content: &str) -> ApiResult<Value> {
    let trimmed = content.trim();
    let json_content = if trimmed.starts_with("```") {
        trimmed
            .split_once('\n')
            .map(|(_, text)| text)
            .unwrap_or(trimmed)
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(trimmed)
            .trim()
    } else {
        trimmed
    };
    serde_json::from_str(json_content).map_err(|_| {
        upstream("文本模型没有返回有效 JSON，请使用支持 JSON 输出的模型或关闭 json_mode 后重试")
    })
}

pub(crate) fn image_kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(("image/jpeg", "jpg"))
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("image/gif", "gif"))
    } else {
        None
    }
}

pub fn validate_media_url(value: &str) -> ApiResult<()> {
    if let Some(filename) = value.strip_prefix("/media/") {
        if !filename.is_empty()
            && filename.len() <= 200
            && filename
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            && !filename.contains("..")
        {
            return Ok(());
        }
        return Err(ApiError::bad("本地素材路径无效"));
    }
    let url = Url::parse(value).map_err(|_| ApiError::bad("素材地址无效"))?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ApiError::bad(
            "素材地址必须为 HTTP(S) URL 或本地 /media 文件",
        ));
    }
    if value.len() > 16 * 1024 {
        return Err(ApiError::bad("素材地址过长"));
    }
    Ok(())
}

pub(crate) async fn reference_bytes(
    state: &AppState,
    reference: &str,
) -> ApiResult<(Vec<u8>, &'static str, &'static str)> {
    validate_media_url(reference)?;
    let bytes = if let Some(filename) = reference.strip_prefix("/media/") {
        let path = state.data_dir.join("media").join(filename);
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|_| ApiError::bad("本地参考图不存在"))?;
        if metadata.len() > IMAGE_LIMIT as u64 {
            return Err(ApiError::bad("参考图不能超过 16 MiB"));
        }
        tokio::fs::read(path).await?
    } else {
        // Deliberately no Authorization header: media hosts never receive provider credentials.
        let response = state
            .client
            .get(reference)
            .timeout(Duration::from_secs(45))
            .send()
            .await
            .map_err(|_| upstream("参考图下载失败"))?;
        if !response.status().is_success() {
            return Err(upstream("参考图地址不可访问"));
        }
        limited_bytes(response, IMAGE_LIMIT).await?
    };
    let (mime, extension) = image_kind(&bytes)
        .ok_or_else(|| ApiError::bad("参考图需要为 PNG、JPEG、WebP 或 GIF 文件"))?;
    Ok((bytes, mime, extension))
}

async fn external_reference(state: &AppState, reference: &str) -> ApiResult<String> {
    validate_media_url(reference)?;
    if reference.starts_with("/media/") {
        let (bytes, mime, _) = reference_bytes(state, reference).await?;
        Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
    } else {
        Ok(reference.to_string())
    }
}

async fn store_image(state: &AppState, encoded: &str) -> ApiResult<String> {
    if encoded.len() > IMAGE_LIMIT * 4 / 3 + 8 {
        return Err(upstream("生成图像超过 16 MiB"));
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| upstream("图像模型返回了无效 base64"))?;
    let (_, extension) =
        image_kind(&bytes).ok_or_else(|| upstream("模型返回的图像不是 PNG、JPEG、WebP 或 GIF"))?;
    let name = format!("{}.{}", new_id(), extension);
    tokio::fs::create_dir_all(state.data_dir.join("media")).await?;
    tokio::fs::write(state.data_dir.join("media").join(&name), bytes).await?;
    Ok(format!("/media/{name}"))
}

pub async fn generate_image(
    state: &AppState,
    provider: &Provider,
    prompt: &str,
    references: &[String],
    seed: u64,
) -> ApiResult<String> {
    if references.len() > 8 {
        return Err(ApiError::bad("单镜头参考人物最多为 8 位"));
    }
    let reference_mode = provider
        .config
        .get("reference_mode")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if !references.is_empty() && reference_mode == "none" {
        return Err(ApiError::bad("此图像模型未启用参考图。请在模型配置的“图像参考方式”中选择服务商支持的标准图片编辑或自定义网关方式，以传递角色参考图"));
    }
    let response = if reference_mode == "edits" && !references.is_empty() {
        let mut form = multipart::Form::new()
            .text("model", provider.model.clone())
            .text("prompt", prompt.to_string())
            .text("n", "1");
        for (index, reference) in references.iter().enumerate() {
            let (bytes, mime, extension) = reference_bytes(state, reference).await?;
            let part = multipart::Part::bytes(bytes)
                .file_name(format!("reference-{index}.{extension}"))
                .mime_str(mime)
                .map_err(|_| ApiError::bad("参考图类型无效"))?;
            form = form.part("image[]", part);
        }
        if provider
            .config
            .get("supports_seed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            form = form.text("seed", seed.to_string());
        }
        if let Some(extra) = provider.config.get("extra_body").and_then(Value::as_object) {
            for (key, value) in extra {
                if [
                    "model",
                    "prompt",
                    "image",
                    "image[]",
                    "images",
                    "reference_images",
                    "seed",
                ]
                .contains(&key.as_str())
                {
                    return Err(ApiError::bad(format!("extra_body 不能覆盖 {key}")));
                }
                form = form.text(
                    key.clone(),
                    value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string()),
                );
            }
        }
        model_json(
            provider,
            authorized(
                state.client.post(endpoint(provider, "/images/edits")?),
                provider,
            )
            .multipart(form)
            .timeout(Duration::from_secs(180)),
        )
        .await?
    } else {
        let mut body = json!({"model": provider.model, "prompt": prompt, "n": 1});
        if provider
            .config
            .get("supports_seed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            body["seed"] = json!(seed);
        }
        if !references.is_empty() {
            let mut images = Vec::new();
            for reference in references {
                images.push(external_reference(state, reference).await?);
            }
            body["reference_images"] = json!(images);
        }
        merge_extra(
            &mut body,
            provider,
            &[
                "model",
                "prompt",
                "n",
                "reference_images",
                "image",
                "images",
                "seed",
            ],
        )?;
        model_json(
            provider,
            authorized(
                state
                    .client
                    .post(endpoint(provider, "/images/generations")?),
                provider,
            )
            .json(&body)
            .timeout(Duration::from_secs(180)),
        )
        .await?
    };
    if let Some(encoded) = response.pointer("/data/0/b64_json").and_then(Value::as_str) {
        return store_image(state, encoded).await;
    }
    let url = response
        .pointer("/data/0/url")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream("图像模型缺少 data[0].url 或 data[0].b64_json"))?;
    validate_media_url(url).map_err(|_| upstream("图像模型返回了不支持的素材地址"))?;
    Ok(url.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoSubmission {
    Completed(String),
    Pending(String),
}

pub(crate) fn video_timeout(provider: &Provider) -> ApiResult<u64> {
    match provider.config.get("timeout_seconds") {
        Some(value) => value
            .as_u64()
            .filter(|value| (30..=3600).contains(value))
            .ok_or_else(|| ApiError::bad("视频 timeout_seconds 需要为 30 至 3600 的整数")),
        None => Ok(if crate::gradio::is_h3(provider) {
            1800
        } else {
            180
        }),
    }
}

// Keep the adapter's public call explicit about all identity and temporal inputs.
#[allow(clippy::too_many_arguments)]
pub async fn submit_video(
    state: &AppState,
    provider: &Provider,
    prompt: &str,
    image_url: Option<&str>,
    references: &[String],
    seed: u64,
    duration: u32,
    aspect_ratio: &str,
) -> ApiResult<VideoSubmission> {
    if crate::gradio::is_h3(provider) {
        if !references.is_empty() && image_url.is_none() {
            return Err(ApiError::bad(
                "MiniMax-H3 人物镜头需要先生成分镜图，再将该画面作为视频首帧",
            ));
        }
        return crate::gradio::submit(state, provider, prompt, image_url).await;
    }
    let timeout = video_timeout(provider)?;
    if references.len() > 8 {
        return Err(ApiError::bad("单镜头参考人物最多为 8 位"));
    }
    let reference_mode = provider
        .config
        .get("reference_mode")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let first_frame = reference_mode == "first_frame";
    if !references.is_empty() && !matches!(reference_mode, "images" | "first_frame") {
        return Err(ApiError::bad(
            "视频模型未启用人物参考图，请在视频配置的“人物参考图”中选择传递角色参考图或使用分镜首帧，并确认服务商支持",
        ));
    }
    let template = provider.config.get("request_template");
    if (first_frame || !references.is_empty())
        && template.is_some_and(|template| !template.to_string().contains("{{reference_images}}"))
    {
        return Err(ApiError::bad("当前自定义视频请求模板没有传递人物参考图，请在高级配置中为模板添加 {{reference_images}}，或移除模板以使用默认请求"));
    }
    if first_frame && image_url.is_none_or(|url| url.trim().is_empty()) {
        return Err(ApiError::bad(
            "“人物参考图”已设为分镜首帧，请先生成分镜图，再生成视频",
        ));
    }
    let image = match image_url.filter(|_| {
        first_frame
            || template.is_none_or(|template| template.to_string().contains("{{image_url}}"))
    }) {
        Some(url) => json!(external_reference(state, url).await?),
        None => Value::Null,
    };
    let images = if first_frame {
        vec![image.clone()]
    } else {
        let mut images = Vec::new();
        for reference in references {
            images.push(json!(external_reference(state, reference).await?));
        }
        images
    };
    let values = BTreeMap::from([
        ("model", json!(provider.model)),
        ("prompt", json!(prompt)),
        ("image_url", image),
        ("reference_images", json!(images)),
        ("seed", json!(seed)),
        ("duration", json!(duration)),
        ("aspect_ratio", json!(aspect_ratio)),
    ]);
    let mut body = if let Some(template) = template {
        render_template(template, &values)?
    } else {
        let mut body = Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect(),
        );
        if !provider
            .config
            .get("supports_seed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            body.as_object_mut().unwrap().remove("seed");
        }
        body
    };
    merge_extra(
        &mut body,
        provider,
        &[
            "model",
            "prompt",
            "image_url",
            "reference_images",
            "seed",
            "duration",
            "aspect_ratio",
        ],
    )?;
    let path = config_str(provider, "video_path", "/videos");
    let response = model_json(
        provider,
        authorized(state.client.post(endpoint(provider, path)?), provider)
            .json(&body)
            .timeout(Duration::from_secs(timeout)),
    )
    .await?;
    parse_video_response(provider, &response, false)
}

pub async fn poll_video(
    state: &AppState,
    provider: &Provider,
    remote_id: &str,
) -> ApiResult<Option<String>> {
    if crate::gradio::is_h3(provider) {
        return crate::gradio::poll(state, provider, remote_id).await;
    }
    if remote_id.is_empty() || remote_id.len() > 500 {
        return Err(upstream("视频任务 ID 无效"));
    }
    let encoded_id: String = remote_id
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    let template = config_str(provider, "poll_path", "/videos/{id}");
    if !template.contains("{id}") {
        return Err(ApiError::bad("poll_path 需要包含 {id}"));
    }
    let path = template.replace("{id}", &encoded_id);
    let response = model_json(
        provider,
        authorized(state.client.get(endpoint(provider, &path)?), provider)
            .timeout(Duration::from_secs(45)),
    )
    .await?;
    match parse_video_response(provider, &response, true)? {
        VideoSubmission::Completed(url) => Ok(Some(url)),
        VideoSubmission::Pending(_) => Ok(None),
    }
}

fn config_str<'a>(provider: &'a Provider, key: &str, default: &'a str) -> &'a str {
    provider
        .config
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
}

fn video_media_base_url(value: &str) -> ApiResult<Url> {
    if value.trim() != value || value.contains('\\') || value.chars().any(char::is_control) {
        return Err(ApiError::bad("media_base_url 地址无效"));
    }
    validate_base_url(value).map_err(|_| {
        ApiError::bad("media_base_url 必须是 HTTP(S) 地址，不能包含凭据、查询参数或片段")
    })
}

fn video_media_url(provider: &Provider, value: &str) -> ApiResult<String> {
    if value.is_empty()
        || value.len() > 16 * 1024
        || value.starts_with("//")
        || value.trim() != value
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return Err(ApiError::bad("视频素材相对地址无效"));
    }
    if value.starts_with("/media/") || Url::parse(value).is_ok() {
        validate_media_url(value)?;
        return Ok(value.to_string());
    }
    let base = config_str(provider, "media_base_url", &provider.base_url);
    let base = video_media_base_url(base)?;
    let url = base
        .join(value)
        .map_err(|_| ApiError::bad("视频素材相对地址无效"))?;
    if url.origin() != base.origin() {
        return Err(ApiError::bad("视频素材相对地址不能切换服务地址"));
    }
    validate_media_url(url.as_str())?;
    Ok(url.to_string())
}

fn parse_video_response(
    provider: &Provider,
    response: &Value,
    polling: bool,
) -> ApiResult<VideoSubmission> {
    if let Some(error) = response.get("error").filter(|error| match error {
        Value::Object(fields) => !fields.is_empty(),
        Value::String(message) => !message.trim().is_empty(),
        _ => false,
    }) {
        return Err(upstream(format!(
            "视频模型返回错误：{}",
            redact_error(&error.to_string(), provider)
        )));
    }
    let status = response
        .pointer(config_str(provider, "status_pointer", "/status"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let success = status_in(
        provider,
        "success_statuses",
        &["completed", "succeeded", "success", "done"],
        &status,
    );
    let failure = status_in(
        provider,
        "failure_statuses",
        &["failed", "error", "cancelled", "canceled"],
        &status,
    );
    if failure {
        let detail = response
            .pointer("/error/message")
            .or_else(|| response.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("服务商未提供错误详情");
        return Err(upstream(format!(
            "视频任务失败：{}",
            redact_error(detail, provider)
        )));
    }
    if let Some(url) = response
        .pointer(config_str(provider, "url_pointer", "/video_url"))
        .and_then(Value::as_str)
    {
        // A URL attached to a still-running task is not necessarily its final artifact.
        if success || status.is_empty() {
            let url = video_media_url(provider, url).map_err(|_| {
                upstream("视频服务返回了不支持的素材地址，请检查 media_base_url 配置")
            })?;
            return Ok(VideoSubmission::Completed(url));
        }
    }
    if success {
        return Err(upstream(
            "视频服务报告成功但缺少视频 URL，请检查 url_pointer 配置",
        ));
    }
    let id = response
        .pointer(config_str(provider, "id_pointer", "/id"))
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_string)
                .or_else(|| value.as_u64().map(|id| id.to_string()))
        });
    if polling {
        if status.is_empty() && id.is_none() {
            return Err(upstream(
                "视频轮询响应缺少任务状态，请检查 status_pointer 配置",
            ));
        }
        Ok(VideoSubmission::Pending(id.unwrap_or_default()))
    } else {
        let id = id
            .filter(|id| !id.is_empty() && id.len() <= 500)
            .ok_or_else(|| {
                upstream("视频服务缺少任务 ID 或视频 URL，请检查 id_pointer / url_pointer 配置")
            })?;
        Ok(VideoSubmission::Pending(id))
    }
}

fn status_in(provider: &Provider, key: &str, defaults: &[&str], status: &str) -> bool {
    if let Some(values) = provider.config.get(key).and_then(Value::as_array) {
        values
            .iter()
            .filter_map(Value::as_str)
            .any(|value| value.eq_ignore_ascii_case(status))
    } else {
        defaults.contains(&status)
    }
}

fn render_template(template: &Value, values: &BTreeMap<&str, Value>) -> ApiResult<Value> {
    match template {
        Value::String(text) => {
            for (key, value) in values {
                if text == &format!("{{{{{key}}}}}") {
                    return Ok(value.clone());
                }
            }
            let mut output = text.clone();
            for (key, value) in values {
                let replacement = match value {
                    Value::String(value) => value.clone(),
                    _ => value.to_string(),
                };
                output = output.replace(&format!("{{{{{key}}}}}"), &replacement);
            }
            if output.contains("{{") || output.contains("}}") {
                return Err(ApiError::bad("request_template 包含未知占位符"));
            }
            Ok(Value::String(output))
        }
        Value::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|item| render_template(item, values))
                .collect::<ApiResult<_>>()?,
        )),
        Value::Object(map) => {
            let map: Map<String, Value> = map
                .iter()
                .map(|(key, value)| Ok((key.clone(), render_template(value, values)?)))
                .collect::<ApiResult<_>>()?;
            Ok(Value::Object(map))
        }
        _ => Ok(template.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(config: Value) -> Provider {
        Provider {
            id: "test".into(),
            name: "test".into(),
            kind: "video".into(),
            base_url: "http://localhost:9000/v1".into(),
            api_key: "secret-example-key".into(),
            model: "test-model".into(),
            enabled: true,
            config,
        }
    }

    #[test]
    fn typed_placeholders_preserve_arrays_numbers_and_null() {
        let values = BTreeMap::from([
            ("seed", json!(42)),
            ("reference_images", json!(["a", "b"])),
            ("image_url", Value::Null),
            ("prompt", json!("rain")),
        ]);
        let rendered = render_template(&json!({"seed":"{{seed}}", "refs":"{{reference_images}}", "image":"{{image_url}}", "prompt":"Scene: {{prompt}}"}), &values).unwrap();
        assert_eq!(
            rendered,
            json!({"seed":42,"refs":["a","b"],"image":null,"prompt":"Scene: rain"})
        );
        assert!(render_template(&json!("{{unknown}}"), &values).is_err());
    }

    #[test]
    fn endpoint_rejects_credentials_and_external_paths() {
        for value in [
            "https://user:key@example.com/v1",
            "https://example.com/v1?key=secret",
            "file:///tmp/api",
            "https://example.com/#a",
        ] {
            assert!(validate_base_url(value).is_err(), "{value}");
        }
        assert!(endpoint(&provider(json!({})), "https://other.test/api").is_err());
        assert_eq!(
            endpoint(&provider(json!({})), "/videos").unwrap().as_str(),
            "http://localhost:9000/v1/videos"
        );
    }

    #[test]
    fn parser_accepts_json_fences_and_rejects_prose() {
        assert_eq!(
            parse_model_json("```json\n{\"a\": 1}\n```").unwrap(),
            json!({"a":1})
        );
        assert!(parse_model_json("I could not create JSON").is_err());
    }

    #[test]
    fn redacts_key_before_truncating() {
        let p = provider(json!({}));
        let result = redact_error("error containing secret-example-key, rejected", &p);
        assert!(!result.contains(&p.api_key));
        assert!(result.contains("已隐藏"));
        assert_eq!(redact_error(&"中".repeat(1000), &p).chars().count(), 700);
        assert!(validate_provider(&provider(json!({"extra_body":{"api_key":"bad"}}))).is_err());
    }

    #[test]
    fn video_response_maps_custom_paths_and_never_accepts_failed_url() {
        let p = provider(
            json!({"id_pointer":"/data/task_id", "status_pointer":"/data/state", "url_pointer":"/data/url", "success_statuses":["ready"]}),
        );
        assert_eq!(
            parse_video_response(
                &p,
                &json!({"data":{"state":"ready","url":"https://cdn.test/v.mp4"}}),
                false
            )
            .unwrap(),
            VideoSubmission::Completed("https://cdn.test/v.mp4".into())
        );
        assert_eq!(
            parse_video_response(
                &p,
                &json!({"data":{"state":"pending","task_id":123}}),
                false
            )
            .unwrap(),
            VideoSubmission::Pending("123".into())
        );
        assert!(parse_video_response(&p, &json!({"data":{"state":"ready"}}), true).is_err());
        assert!(parse_video_response(
            &p,
            &json!({"data":{"state":"failed","url":"https://cdn.test/v.mp4"}}),
            true
        )
        .is_err());
    }

    #[test]
    fn video_relative_media_urls_use_a_validated_origin_and_keep_existing_urls() {
        let p = provider(json!({"media_base_url":"http://cdn.test:8081"}));
        assert_eq!(
            video_media_url(&p, "/v1/videos/id").unwrap(),
            "http://cdn.test:8081/v1/videos/id"
        );
        assert_eq!(
            video_media_url(&provider(json!({})), "/v1/videos/id").unwrap(),
            "http://localhost:9000/v1/videos/id"
        );
        for value in ["https://cdn.test/v.mp4?signature=x", "/media/local.mp4"] {
            assert_eq!(video_media_url(&p, value).unwrap(), value);
        }
        for value in [
            "//other.test/v.mp4",
            " //other.test/v.mp4",
            "/\\other.test/v.mp4",
            "\t/v1/videos/id",
            "/v1/vid\neos/id",
            "file:///tmp/v.mp4",
            "javascript:alert(1)",
            "/media/../secret",
            "",
        ] {
            assert!(video_media_url(&p, value).is_err(), "{value}");
        }
        assert_eq!(video_timeout(&provider(json!({}))).unwrap(), 180);
        for seconds in [30, 1800, 3600] {
            assert_eq!(
                video_timeout(&provider(json!({"timeout_seconds":seconds}))).unwrap(),
                seconds
            );
        }
    }

    #[test]
    fn media_urls_are_limited_to_safe_schemes_and_paths() {
        for value in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "/media/../secret",
            "/media/a/b.png",
            "data:image/svg+xml,<svg>",
        ] {
            assert!(validate_media_url(value).is_err(), "{value}");
        }
        for value in ["https://cdn.test/ref.png?signature=x", "/media/abc-123.png"] {
            assert!(validate_media_url(value).is_ok());
        }
    }
}
