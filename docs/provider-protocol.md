# 第三方模型接入

每个模型独立配置服务地址、模型 ID、类型和 API Key。地址填服务根路径，例如 `https://your-gateway.example/v1` 或 `http://127.0.0.1:11434/v1`。程序会在此路径后追加接口路径。不要把 `/chat/completions` 填入根地址。允许本地 HTTP 服务；密钥只通过 `Authorization: Bearer …` 发送到模型服务，不会附在参考图下载请求中。

这是兼容接口和可配置 JSON 视频适配器，不代表能直接调用所有厂商原生协议。需要签名鉴权、特殊 HTTP Header、WebSocket 或非 JSON 任务创建的服务，应先通过兼容网关或新增适配器接入。

## 读取与选择模型

添加或编辑连接时，先填写 Base URL 和 API Key，再点击“读取模型列表”，即可选择服务商返回的模型 ID。也可以直接填写自定义模型名，不必读取列表或先保存连接。

模型列表通过 Rust 服务请求 `GET {base_url}/models`，兼容 `{"data":[{"id":"model-id"}]}` 格式。列表按 ID 排序并去重，不根据名称猜测文本、图像或视频能力，连接类型需按服务商说明选择。部分服务不提供 `/models`，或只列出部分模型，此时可继续手动填写。

编辑连接时可留空 API Key 以复用已存密钥；读取列表只在接口地址与保存记录一致时复用。变更地址后需要重新填写密钥，避免把已有密钥自动发送到其他服务。

## 文本

调用 `POST {base_url}/chat/completions`，携带 `model` 和 `messages`，默认 `stream: true`。Rust 服务聚合 SSE 中的 `choices[0].delta.content` 后再解析完整 JSON，忽略心跳与推理字段；不会把未完成的输出保存为分镜。仍兼容服务商直接返回标准 `choices[0].message.content` 字符串、对象或 text 数组。返回内容应为 JSON 对象；允许包在 JSON 代码围栏里。

文本连接默认每次请求最多等待 600 秒，`timeout_seconds` 可设置为 30–1800 秒；这是包含流式读取的单次请求总时限，连接建立仍限制为 15 秒。`max_retries` 是遇到 HTTP 502、503、504 后的额外重试次数（0–2，默认 1），仅在模型尚未返回输出时生效。读取中断、输出截断、业务错误和 4xx 不自动重放，以免重复生成。代理超时后上游可能已经消耗用量，自动重试仍可能重复计费；可设为 0 关闭。

文本连接表单可直接调整流式、等待时长和重试次数。服务不支持 SSE 时可关闭流式，但非流式请求更容易触发反向代理的空闲超时。分镜请求会精简不参与写作的角色技术字段，并要求场景提示词简洁；人物设定仍由渲染阶段完整补入。任务列表会显示等待输出、已接收字符数和网关重试状态。

默认发送 `response_format: {"type":"json_object"}`。不支持该参数的模型可以在高级配置关闭：

```json
{
  "stream": true,
  "timeout_seconds": 600,
  "max_retries": 1,
  "json_mode": false,
  "extra_body": {
    "temperature": 0.3,
    "max_tokens": 8000
  }
}
```

高级配置 `extra_body` 合并进请求体，不允许覆盖模型、消息、流式开关或镜头提示词等核心字段；流式开关使用顶层 `stream`。文本连接测试会发送一条最多 8 tokens、独立限制为 45 秒的短请求，可能产生少量费用；这项短测试不使用正式生成的 600 秒时限。图像和视频的连接测试仅请求 `/models`，不创建收费产物；其通过只表示服务可访问，不验证生成格式和模型权限。部分有效的图像、视频服务不提供 `/models`，因此此测试失败也不能单独判断生成接口是否可用。

使用 sub2api、Nginx 或 OpenResty 时，参见 [超时排查与配置](sub2api-timeout.md)。延长客户端等待不能覆盖前置代理更短的超时限制。

## 图像与角色参考图

默认调用 `POST {base_url}/images/generations`：

```json
{"model":"image-model-id","prompt":"镜头提示词","n":1}
```

支持响应 `{"data":[{"url":"https://cdn.example/image.png"}]}` 或 `data[0].b64_json`。base64 图像存到本地 `/media/`，限定 PNG、JPEG、WebP、GIF 和 16 MiB。外部素材地址由服务商维护，可能过期，作品完成后应及时导出素材。

角色的“生成三视图”使用一次图像请求，要求在同一张设定图中并排呈现正面、侧面、背面的完整全身，保持人物身份、体型、服装、配饰和画面比例一致。参考图仍保存在 `reference_image_url`，旧版单人立绘和手动填写的参考图继续可用。角色卡片、角色档案和放大预览均完整显示图片；锁定角色也可查看。替换已锁定角色的图片时，先解锁再重新生成，完成后人工确认三视图是否符合设定。

三视图通过提示词约束布局，图像模型需具备多视角人物设定图能力。画幅尺寸仍使用图像连接的 `extra_body.size`，可按服务商支持的选项设置较宽画幅，便于并排显示；本程序不强制发送可能不受模型支持的尺寸值。

只有服务商明确支持时才启用 `supports_seed`。固定 seed 是辅助参数，不能单独保证角色身份。

在“模型连接 → 图像模型 → 配置”的“图像参考方式”中选择参考模式，无需手写 JSON。选择结果与高级配置的 `reference_mode` 双向同步；旧连接未配置时显示“未启用”。参考模式有三种：

| reference_mode | 行为 |
| --- | --- |
| `none`（默认） | 文生图；带有角色参考图的请求会被拒绝 |
| `images` | 把参考 URL 列表放进 JSON 的 `reference_images`；需要兼容网关明确支持该字段 |
| `edits` | 调用 `/images/edits`，使用 multipart `image[]` 上传参考图 |

示例：

```json
{
  "reference_mode": "edits",
  "supports_seed": false,
  "extra_body": {"size":"1024x1536"}
}
```

`images` 模式的 `reference_images` 是本平台的网关约定，并非所有 OpenAI 兼容图像接口的通用标准。`edits` 模式要求服务支持 `image[]` multipart 字段。本地 `/media/` 图像会被转换为 data URI 或上传文件，模型服务无需能访问你的 localhost。

跨章人物一致性来自共用的角色档案、固定描述、参考图和可用时的 seed；生成模型是否保持身份仍需要人工审片。每个模型有自己的参考数量、尺寸和提示词限制，可在 `extra_body` 配置服务支持的参数。

## 视频

默认接口：

- 创建：`POST {base_url}/videos`
- 查询：`GET {base_url}/videos/{id}`
- 创建返回：`{"id":"remote-task-id","status":"queued"}`
- 完成返回：`{"id":"remote-task-id","status":"completed","video_url":"https://cdn.example/clip.mp4"}`

通用视频接口可在“模型连接 → 视频模型 → 配置”的“人物参考图”中选择是否传递角色参考图；仅在服务商支持 `reference_images` 时启用。MiniMax-H3 的 Gradio 服务请在“视频接口协议”中选择对应协议，其首帧流程无需该选项；提供兼容 API 的 H3 服务使用通用 JSON 协议，按实际 API 参数配置。

“分镜首帧”（`reference_mode: "first_frame"`）适合只接受单张参考图的 API：平台要求先生成分镜画面，再将这张完整画面放入 `reference_images` 数组；多人物镜头也只上传这一张图。人物档案仍必须锁定且有参考图。自定义模板继续使用 `{{reference_images}}`，它在此模式下代表单张分镜图，而不是逐人物参考图列表。该模式只用于视频连接。

默认 JSON 请求体包含 `model`、`prompt`、`image_url`、`reference_images`、`duration`（整数秒）、`aspect_ratio`；启用 `supports_seed` 后包含 `seed`。人物镜头须设置 `reference_mode: "images"`（逐人物参考图）或 `"first_frame"`（唯一分镜首帧），明确服务会接收相应图片。

MiniMax-H3 使用单独的 Gradio 协议：选择 `protocol: "gradio_h3"` 后，通过登录会话、上传首帧和 SSE 事件接口生成视频，无需设置 `reference_mode: "images"` 或 JSON 请求模板。人物镜头仍需锁定人物参考图，并先生成分镜画面；实际传给 H3 的唯一图片是分镜画面。详见 [MiniMax-H3 接入](minimax-h3.md)。

如服务的字段不同，可以配置路径、JSON 请求模板与响应 JSON Pointer。例如：

```json
{
  "reference_mode": "images",
  "video_path": "/video/tasks",
  "poll_path": "/video/tasks/{id}",
  "request_template": {
    "model": "{{model}}",
    "input": {
      "text": "{{prompt}}",
      "first_frame": "{{image_url}}",
      "character_images": "{{reference_images}}"
    },
    "parameters": {
      "duration": "{{duration}}",
      "ratio": "{{aspect_ratio}}",
      "seed": "{{seed}}"
    }
  },
  "id_pointer": "/data/task_id",
  "status_pointer": "/data/status",
  "url_pointer": "/data/result/video_url",
  "success_statuses": ["SUCCEEDED"],
  "failure_statuses": ["FAILED", "CANCELLED"],
  "poll_interval_seconds": 5
}
```

上例用于说明字段映射，需要根据服务商实际文档修改，不对应某家厂商的原生协议。路径相对于模型根地址，不能切换其他 origin。`poll_path` 必须包含 `{id}`。状态匹配不区分大小写。默认成功状态为 completed / succeeded / success / done，失败状态为 failed / error / cancelled / canceled。服务报告成功但缺少视频 URL 时，任务会失败并提示检查映射。

模板支持 `{{model}}`、`{{prompt}}`、`{{image_url}}`、`{{reference_images}}`、`{{seed}}`、`{{duration}}`、`{{aspect_ratio}}`。整个字符串等于占位符时保留 JSON 类型：参考图仍是数组、时长和种子仍是整数、无首帧时仍是 null；在普通字符串中嵌入时进行文字替换。带人物参考的模板必须实际包含 `{{reference_images}}`。

### 同步视频：Wakeloom

支持一次 POST 等待生成完成，直接返回成片 URL 的接口。模型连接填写：

- 类型：视频模型
- Base URL：`https://gateway.example/v1`
- 模型：`wakeloom-video`
- API Key：按服务商要求填写。请将示例中的 `.example` 地址替换为实际服务地址。

高级 JSON 配置：

```json
{
  "reference_mode": "none",
  "supports_seed": true,
  "video_path": "/videos/generations",
  "url_pointer": "/url",
  "media_base_url": "https://media.example",
  "timeout_seconds": 1800,
  "request_template": {
    "model": "{{model}}",
    "prompt": "{{prompt}}",
    "duration": "{{duration}}",
    "size": "864x480",
    "seed": "{{seed}}"
  }
}
```

请求发送到 `{base_url}/videos/generations`，模板中的时长与种子会作为数字发送。`size` 固定为示例中的 `864x480`，可按接口支持的尺寸修改。无状态字段但含有效 `url` 的响应直接视为生成完成，不会再把下载地址当作任务 ID 轮询。

例如返回 `{"url":"/v1/videos/099183cb"}`，会保存为 `https://media.example/v1/videos/099183cb`。`media_base_url` 用于拼接远端相对素材路径；以 `/` 开头的路径从下载服务器根路径解析。未配置时按模型 Base URL 的标准相对 URL 规则解析。现有绝对 HTTP(S) 地址和本地 `/media/` 地址继续可用。下载服务器不得在地址中嵌入密钥；视频下载不会携带模型连接的 Authorization。

视频提交默认仍为 180 秒，可用 `timeout_seconds` 设置 30–3600 秒；示例等待 1800 秒。同步生成不自动重试，因为取消本地等待或发生超时后，远端任务可能继续生成并消耗算力，重新提交可能产生重复任务。

这份接口示例只包含文字提示词，没有首帧或人物参考图参数，因此按纯文生视频配置，可生成无人物的空镜。明确不使用 `{{image_url}}` 的视频模板可以不先生成分镜图；默认视频接口仍要求首帧。带人物的镜头仍要求服务接收 `{{reference_images}}`，不会用纯文字接口代替人物参考图。服务支持参考图后，再按实际字段扩展模板和 `reference_mode`。

## 存储与变更

密钥保存在本机 SQLite 文件中，API 列表与保存响应只返回 `has_api_key`。更新配置且地址不变时，空 API Key 保留原密钥；已有密钥的连接变更地址时，必须填写新密钥或通过 API 显式提交 `clear_api_key: true` 清除后保存。不要把凭据放进高级配置，常见的密钥字段会被拒绝。配置有进行中的任务时不能修改或删除，避免同一个任务的轮询跳到另一个模型地址。

服务的响应错误会截断并隐藏当前 API Key。HTTP 重定向被禁用，模型地址与下载地址必须直接可访问。
