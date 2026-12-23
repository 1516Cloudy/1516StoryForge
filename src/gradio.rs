//! MiniMax-H3's fixed Gradio workflow: one first-frame image plus a prompt, or text only.
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, COOKIE, SET_COOKIE},
    multipart::{Form, Part},
    RequestBuilder, Response, Url,
};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::{
    error::{ApiError, ApiResult},
    models::{new_id, Provider},
    providers::{self, upstream, VideoSubmission},
    AppState,
};

const IMAGE_LIMIT: usize = 10 * 1024 * 1024;
const JSON_LIMIT: usize = 1024 * 1024;
const VIDEO_LIMIT: u64 = 200 * 1024 * 1024;

pub fn is_h3(provider: &Provider) -> bool {
    provider.config.get("protocol").and_then(Value::as_str) == Some("gradio_h3")
}

pub fn validate_provider(provider: &Provider) -> ApiResult<()> {
    if provider.kind != "video" {
        return Err(ApiError::bad("Gradio H3 仅支持视频模型"));
    }
    let username = provider
        .config
        .get("gradio_username")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad("请填写 Gradio 用户名 gradio_username"))?;
    if username.trim().is_empty()
        || username.chars().count() > 200
        || username.contains(['\r', '\n'])
    {
        return Err(ApiError::bad("Gradio 用户名需要为 1 至 200 个字符"));
    }
    if provider.api_key.is_empty()
        || provider.api_key.len() > 4096
        || provider.api_key.contains(['\r', '\n'])
    {
        return Err(ApiError::bad(
            "请在密码字段填写 Gradio 登录密码（不超过 4096 字节）",
        ));
    }
    providers::endpoint(provider, "config")?;
    providers::video_timeout(provider)?;
    Ok(())
}

fn transport_error(error: reqwest::Error) -> ApiError {
    if error.is_timeout() {
        upstream("Gradio 请求超时；远端任务可能仍在运行，可尝试重试查询原任务")
    } else {
        upstream("Gradio 连接或结果读取中断；可尝试重试查询原任务")
    }
}

fn status_error(status: reqwest::StatusCode) -> ApiError {
    if matches!(status.as_u16(), 401 | 403) {
        upstream("Gradio 登录失效或无访问权限，请检查用户名和密码")
    } else if matches!(status.as_u16(), 404 | 410) {
        upstream("Gradio 接口或原任务已不存在；服务可能已重启或清理事件，无法恢复时请明确新建任务")
    } else {
        upstream(format!("Gradio 服务返回 HTTP {status}，请检查服务状态"))
    }
}

async fn checked(builder: RequestBuilder) -> ApiResult<Response> {
    let response = builder.send().await.map_err(transport_error)?;
    if !response.status().is_success() {
        return Err(status_error(response.status()));
    }
    Ok(response)
}

async fn json_response(response: Response) -> ApiResult<Value> {
    let bytes = providers::limited_bytes(response, JSON_LIMIT).await?;
    serde_json::from_slice(&bytes).map_err(|_| upstream("Gradio 服务返回了无效 JSON"))
}

struct Session<'a> {
    provider: &'a Provider,
    prefix: String,
    cookies: BTreeMap<String, String>,
}

impl<'a> Session<'a> {
    async fn open(state: &AppState, provider: &'a Provider) -> ApiResult<Self> {
        validate_provider(provider)?;
        let response = checked(
            state
                .client
                .post(providers::endpoint(provider, "login")?)
                .form(&[
                    (
                        "username",
                        provider.config["gradio_username"].as_str().unwrap(),
                    ),
                    ("password", provider.api_key.as_str()),
                ])
                .timeout(Duration::from_secs(45)),
        )
        .await?;
        let mut session = Self {
            provider,
            prefix: String::new(),
            cookies: BTreeMap::new(),
        };
        session.capture_cookies(response.headers())?;
        if json_response(response).await?["success"] != true || session.cookies.is_empty() {
            return Err(upstream("Gradio 登录失败，请检查用户名和密码"));
        }
        let response = checked(
            session
                .authenticated(state.client.get(providers::endpoint(provider, "config")?))?
                .timeout(Duration::from_secs(45)),
        )
        .await?;
        session.capture_cookies(response.headers())?;
        let config = json_response(response).await?;
        // Gradio 4 uses an empty prefix; newer releases publish /gradio_api in /config.
        let prefix = config
            .get("api_prefix")
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| upstream("Gradio api_prefix 格式无效"))
            })
            .transpose()?
            .unwrap_or("");
        if prefix.len() > 200
            || prefix.split('/').any(|part| part == "." || part == "..")
            || !prefix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-'))
        {
            return Err(upstream("Gradio api_prefix 必须是同源相对路径"));
        }
        session.prefix = prefix.trim_matches('/').to_owned();
        Ok(session)
    }

    fn capture_cookies(&mut self, headers: &HeaderMap) -> ApiResult<()> {
        for header in headers.get_all(SET_COOKIE) {
            let cookie = header
                .to_str()
                .map_err(|_| upstream("Gradio 登录会话格式无效"))?;
            let Some((name, value)) = cookie.split(';').next().unwrap_or_default().split_once('=')
            else {
                continue;
            };
            if name.is_empty()
                || name
                    .bytes()
                    .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'-' | b'_'))
            {
                return Err(upstream("Gradio 登录会话格式无效"));
            }
            self.cookies.insert(name.to_owned(), value.to_owned());
        }
        if self
            .cookies
            .iter()
            .map(|(name, value)| name.len() + value.len() + 2)
            .sum::<usize>()
            > 16 * 1024
        {
            return Err(upstream("Gradio 登录会话过大"));
        }
        Ok(())
    }

    fn authenticated(&self, builder: RequestBuilder) -> ApiResult<RequestBuilder> {
        let cookies = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        let header =
            HeaderValue::from_str(&cookies).map_err(|_| upstream("Gradio 登录会话格式无效"))?;
        Ok(builder.header(COOKIE, header))
    }

    fn endpoint(&self, path: &str) -> ApiResult<Url> {
        let path = if self.prefix.is_empty() {
            path.to_owned()
        } else {
            format!("{}/{path}", self.prefix)
        };
        providers::endpoint(self.provider, &path)
    }

    fn file_url(&self, output: &Value) -> ApiResult<Url> {
        let output = output.get("video").unwrap_or(output);
        let url = output
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty());
        let path = output
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty());
        let expected = self.endpoint("file=placeholder")?;
        let prefix = expected.path().strip_suffix("placeholder").unwrap();
        let mut resolved = if let Some(url) = url {
            if url.len() > 16 * 1024 {
                return Err(upstream("Gradio 视频地址过长"));
            }
            if let Ok(absolute) = Url::parse(url) {
                absolute
            } else {
                let base =
                    Url::parse(&self.provider.base_url).map_err(|_| upstream("Gradio 地址无效"))?;
                if url.starts_with('/')
                    && url.starts_with(&format!("{}/", base.path().trim_end_matches('/')))
                {
                    base.join(url)
                        .map_err(|_| upstream("Gradio 视频地址无效"))?
                } else {
                    // Keep the app's mount path for /gradio_api/file=... as well as relative URLs.
                    let root = format!("{}/", self.provider.base_url.trim_end_matches('/'));
                    Url::parse(&root)
                        .unwrap()
                        .join(url.trim_start_matches('/'))
                        .map_err(|_| upstream("Gradio 视频地址无效"))?
                }
            }
        } else if let Some(path) = path {
            if path.len() > 4096 || path.contains(['\0', '\r', '\n']) {
                return Err(upstream("Gradio 返回的服务端文件路径无效"));
            }
            // A returned server path is only sent to Gradio's authenticated file route.
            // It is never opened as a file on this machine.
            let mut url = self.endpoint("file=placeholder")?;
            url.set_path(&format!("{prefix}{path}"));
            url
        } else {
            return Err(upstream(
                "Gradio 完成结果缺少 FileData 或 VideoData 视频文件",
            ));
        };
        if resolved.origin() != expected.origin()
            || !resolved.username().is_empty()
            || resolved.password().is_some()
            || !resolved.path().starts_with(prefix)
            || resolved.path().len() == prefix.len()
        {
            return Err(upstream("Gradio 视频必须通过同一服务的 file= 路由下载"));
        }
        resolved.set_fragment(None);
        Ok(resolved)
    }
}

pub async fn test_connection(state: &AppState, provider: &Provider) -> ApiResult<()> {
    let session = Session::open(state, provider).await?;
    let response = checked(
        session
            .authenticated(state.client.get(session.endpoint("info")?))?
            .timeout(Duration::from_secs(45)),
    )
    .await?;
    let info = json_response(response).await?;
    if info
        .get("named_endpoints")
        .and_then(Value::as_object)
        .is_none_or(|endpoints| {
            !endpoints.contains_key("/generate") && !endpoints.contains_key("/generate_from_image")
        })
    {
        return Err(upstream(
            "Gradio 未提供 /generate 或 /generate_from_image 接口",
        ));
    }
    Ok(())
}

async fn first_frame(
    state: &AppState,
    source: &str,
) -> ApiResult<(Vec<u8>, &'static str, &'static str)> {
    let result = if let Some(data) = source.strip_prefix("data:") {
        let (header, encoded) = data
            .split_once(',')
            .ok_or_else(|| ApiError::bad("首帧 data URI 格式无效"))?;
        if !matches!(
            header,
            "image/png;base64" | "image/jpeg;base64" | "image/webp;base64"
        ) || encoded.len() > IMAGE_LIMIT * 4 / 3 + 8
        {
            return Err(ApiError::bad(
                "H3 首帧需为不超过 10 MiB 的 PNG、JPEG 或 WebP",
            ));
        }
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| ApiError::bad("首帧 base64 格式无效"))?;
        let (mime, extension) =
            providers::image_kind(&bytes).ok_or_else(|| ApiError::bad("首帧不是有效图像"))?;
        if header != format!("{mime};base64") {
            return Err(ApiError::bad("首帧数据与声明的图像类型不匹配"));
        }
        (bytes, mime, extension)
    } else {
        providers::reference_bytes(state, source).await?
    };
    if result.0.len() > IMAGE_LIMIT
        || !matches!(result.1, "image/png" | "image/jpeg" | "image/webp")
    {
        return Err(ApiError::bad(
            "H3 首帧需为不超过 10 MiB 的 PNG、JPEG 或 WebP",
        ));
    }
    Ok(result)
}

fn event_id(value: &str) -> ApiResult<()> {
    if value.is_empty()
        || value.len() > 200
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(upstream("Gradio 返回的事件 ID 无效"));
    }
    Ok(())
}

pub async fn submit(
    state: &AppState,
    provider: &Provider,
    prompt: &str,
    image_url: Option<&str>,
) -> ApiResult<VideoSubmission> {
    if prompt.trim().is_empty() || prompt.chars().count() > 30000 {
        return Err(ApiError::bad("H3 视频提示词需要为 1 至 30000 字"));
    }
    let session = Session::open(state, provider).await?;
    let (name, data) = if let Some(source) = image_url {
        let (bytes, mime, extension) = first_frame(state, source).await?;
        let filename = format!("first-frame.{extension}");
        let part = Part::bytes(bytes)
            .file_name(filename.clone())
            .mime_str(mime)
            .map_err(|_| ApiError::bad("首帧图像类型无效"))?;
        let response = checked(
            session
                .authenticated(state.client.post(session.endpoint("upload")?))?
                .multipart(Form::new().part("files", part))
                .timeout(Duration::from_secs(120)),
        )
        .await?;
        let uploaded = json_response(response).await?;
        let path = uploaded
            .as_array()
            .filter(|paths| paths.len() == 1)
            .and_then(|paths| paths[0].as_str())
            .filter(|path| {
                !path.is_empty() && path.len() <= 4096 && !path.contains(['\0', '\r', '\n'])
            })
            .ok_or_else(|| upstream("Gradio 上传响应缺少服务端首帧路径"))?;
        (
            "generate_from_image",
            json!([{"path":path,"orig_name":filename,"mime_type":mime,"meta":{"_type":"gradio.FileData"}},prompt]),
        )
    } else {
        ("generate", json!([prompt]))
    };
    let response = checked(
        session
            .authenticated(
                state
                    .client
                    .post(session.endpoint(&format!("call/{name}"))?),
            )?
            .json(&json!({"data":data}))
            .timeout(Duration::from_secs(60)),
    )
    .await?;
    let result = json_response(response).await?;
    let id = result
        .get("event_id")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream("Gradio 响应缺少 event_id"))?;
    event_id(id)?;
    Ok(VideoSubmission::Pending(format!("{name}:{id}")))
}

fn sse_event(name: &str, data: &[String]) -> ApiResult<Option<Value>> {
    match name {
        "complete" => serde_json::from_str(&data.join("\n"))
            .map(Some)
            .map_err(|_| upstream("Gradio complete 事件缺少有效 JSON")),
        "error" => Err(upstream(
            "Gradio 生成失败，请查看服务端任务日志；未重新提交生成",
        )),
        _ => Ok(None),
    }
}

async fn complete_event(response: Response) -> ApiResult<Value> {
    if !response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
    {
        return Err(upstream("Gradio 结果接口未返回 SSE 事件流"));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut name = String::new();
    let mut data = Vec::new();
    let mut event_size = 0usize;
    let mut total = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(transport_error)?;
        total = total.saturating_add(chunk.len());
        if total > 8 * JSON_LIMIT || buffer.len().saturating_add(chunk.len()) > JSON_LIMIT {
            return Err(upstream("Gradio 事件流超过大小限制"));
        }
        buffer.extend_from_slice(&chunk);
        while let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<_> = buffer.drain(..=index).collect();
            let line = std::str::from_utf8(&line[..line.len() - 1])
                .map_err(|_| upstream("Gradio SSE 编码无效"))?
                .trim_end_matches('\r');
            if line.is_empty() {
                if let Some(value) = sse_event(&name, &data)? {
                    return Ok(value);
                }
                name.clear();
                data.clear();
                event_size = 0;
            } else if let Some(value) = line.strip_prefix("event:") {
                name = value.trim_start().to_owned();
            } else if let Some(value) = line.strip_prefix("data:") {
                let value = value.strip_prefix(' ').unwrap_or(value);
                event_size = event_size.saturating_add(value.len());
                if event_size > JSON_LIMIT {
                    return Err(upstream("Gradio 单个事件超过大小限制"));
                }
                data.push(value.to_owned());
            }
        }
    }
    Err(upstream(
        "Gradio 结果流在 complete 前中断；可尝试查询原事件，若服务已清理事件则需新建任务",
    ))
}

struct PartialDownload {
    path: PathBuf,
    file: Option<tokio::fs::File>,
}

impl Drop for PartialDownload {
    fn drop(&mut self) {
        self.file.take();
        if std::fs::remove_file(&self.path).is_err() && self.path.exists() {
            // Windows may briefly retain an in-flight async write after cancellation.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let path = self.path.clone();
                runtime.spawn(async move {
                    for _ in 0..5 {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        if tokio::fs::remove_file(&path).await.is_ok() || !path.exists() {
                            break;
                        }
                    }
                });
            }
        }
    }
}

async fn download(state: &AppState, session: &Session<'_>, url: Url) -> ApiResult<String> {
    let response = checked(
        session
            .authenticated(state.client.get(url))?
            .timeout(Duration::from_secs(300)),
    )
    .await?;
    if response
        .content_length()
        .is_some_and(|length| length > VIDEO_LIMIT)
    {
        return Err(upstream("Gradio 视频超过 200 MiB"));
    }
    let id = new_id();
    let media = state.data_dir.join("media");
    tokio::fs::create_dir_all(&media).await?;
    let path = media.join(format!(".gradio-{id}.part"));
    // Create and install the guard without yielding, so cancellation cannot leave
    // a file that finishes opening after its cleanup guard has already run.
    let file = tokio::fs::File::from_std(std::fs::File::create(&path)?);
    let mut partial = PartialDownload {
        path: path.clone(),
        file: Some(file),
    };
    let mut stream = response.bytes_stream();
    let mut total = 0u64;
    let mut header = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(transport_error)?;
        total = total.saturating_add(chunk.len() as u64);
        if total > VIDEO_LIMIT {
            return Err(upstream("Gradio 视频超过 200 MiB"));
        }
        if header.len() < 12 {
            header.extend_from_slice(&chunk[..chunk.len().min(12 - header.len())]);
            if header.len() >= 12 && &header[4..8] != b"ftyp" {
                return Err(upstream("Gradio 返回的文件不是 MP4 视频"));
            }
        }
        partial.file.as_mut().unwrap().write_all(&chunk).await?;
    }
    if header.len() < 12 || &header[4..8] != b"ftyp" {
        return Err(upstream("Gradio 返回的文件不是 MP4 视频"));
    }
    partial.file.as_mut().unwrap().flush().await?;
    drop(partial.file.take());
    let filename = format!("{id}.mp4");
    tokio::fs::rename(&path, media.join(&filename)).await?;
    Ok(format!("/media/{filename}"))
}

pub async fn poll(
    state: &AppState,
    provider: &Provider,
    remote_id: &str,
) -> ApiResult<Option<String>> {
    let (name, id) = remote_id
        .split_once(':')
        .ok_or_else(|| ApiError::bad("Gradio 任务 ID 格式无效"))?;
    if !matches!(name, "generate" | "generate_from_image") {
        return Err(ApiError::bad("Gradio 任务接口无效"));
    }
    event_id(id)?;
    let session = Session::open(state, provider).await?;
    let response = checked(
        session
            .authenticated(
                state
                    .client
                    .get(session.endpoint(&format!("call/{name}/{id}"))?),
            )?
            .header(ACCEPT, "text/event-stream")
            .timeout(Duration::from_secs(providers::video_timeout(provider)?)),
    )
    .await?;
    let result = complete_event(response).await?;
    let file = result
        .as_array()
        .and_then(|outputs| outputs.first())
        .ok_or_else(|| upstream("Gradio complete 缺少视频输出"))?;
    let url = session.file_url(file)?;
    download(state, &session, url).await.map(Some)
}
