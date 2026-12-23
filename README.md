# 1516短剧工厂

[产品主页](https://www.1516.cloud/products/storyforge) · [桌面版构建](docs/desktop.md) · [模型接入](docs/provider-protocol.md)

1516短剧工厂是一款用 Rust 开发的本地短剧生产工具。导入小说后，按章节编写分镜、管理角色和镜头素材，再用 FFmpeg 合成视频，导出字幕和项目文件。

作品和模型连接保存在本机。调用外部模型时，相关正文、提示词和参考素材会发送给你配置的服务商，可能产生费用。示例导入、分章、编辑和项目导出无需模型密钥。

也可从故事思路开始创作小说：生成章节大纲后，一次写一章，检查、修改正文后再继续下一章。写好的章节可直接进入短剧制作。

![1516短剧工厂的创作工作台，展示示例小说《雾都来信》的三章目录和原文](docs/workspace.png)

## 桌面应用

Tauri 桌面版可在 Mac 上生成 `.app` / `.dmg`，在 Windows 上生成 NSIS `.exe` 安装器。应用启动时自动运行 Rust 服务，FFmpeg 随包携带，作品保存到系统应用数据目录。

```bash
# 在 macOS 构建安装包
bash scripts/package-desktop.sh
```

Windows 使用 `scripts/package-windows.ps1`。签名状态、构建依赖、数据位置和 GitHub Actions 配置见 [桌面打包说明](docs/desktop.md)。

## 启动

本地网页版使用 Axum、SQLite 和 Tokio。界面随 Rust 程序编译，无需 Node.js 或独立数据库服务。安装 Git 与 Rust 1.85.1 或更新版本后，在终端运行以下命令。

```bash
git clone https://github.com/1516Cloudy/1516StoryForge.git
cd 1516StoryForge
cargo run --locked
```

打开 <http://127.0.0.1:3000>，点击「试试示例小说」查看分章结果。按 `Ctrl+C` 停止服务。使用 `cargo build --release --locked` 构建优化版，程序位于 `target/release/storyforge`（Windows 为 `storyforge.exe`）。

整集视频合成需要 FFmpeg。已有 FFmpeg 可直接使用；当前项目也支持只安装到项目目录：

```bash
bash scripts/install-ffmpeg.sh
```

该脚本用 Python 下载 imageio-ffmpeg 附带的二进制，Rust 服务会自动识别 `.tools` 中的 FFmpeg。Python 仅在此安装步骤使用。其他安装方式可用 `STORYFORGE_FFMPEG=/absolute/path/to/ffmpeg` 指定位置。

## 从小说到短剧

1. **导入小说**：TXT / Markdown，支持文件拖拽与正文粘贴，文件支持 UTF-8 / GB18030。识别中文章、回、节、卷和英文 Chapter 标题；前言保留为序章，无标题时按段落拆分。最大 10 MB、2000 章。
2. **配置模型**：在“模型连接”分别添加文本、图像、视频连接，填写服务商的 Base URL（一般包含 `/v1`）和 API Key，点击“读取模型列表”后选择模型，也可直接填写自定义模型 ID。支持多个第三方连接，也支持无密钥的本地服务。
3. **角色定稿**：使用文本模型提取人物，补充外貌、服装、声音设定。使用图像模型生成同一人物正面、侧面、背面的全身三视图设定图，或填写已有图片 URL；在角色卡片和档案中预览完整图片，点击放大检查后锁定角色。
4. **生成分镜**：选中章节生成短剧剧本，得到景别、运镜、台词、旁白、时长、角色 ID 和图像/视频提示词。可手动编辑原文和分镜。
5. **生成媒体**：先生成分镜画面，再按镜头生成视频。人物镜头必须使用锁定档案和参考图，模型必须支持对应参考图协议。
6. **导出作品**：FFmpeg 按镜头顺序合成章节 MP4，统一画幅、帧率与音频轨，按分镜时长裁切或补足。支持单独下载视频、SRT 字幕与项目 JSON。

“试试示例小说”导入原创的《雾都来信》，只创建小说章节，不生成或伪造 AI 结果。所有模型生成都需要你配置的实际服务。

## 按思路写小说

点击“按思路写小说”，填写作品名称、故事思路、题材、文风、计划章数及每章目标字数。创建后在“小说创作”中选择文本模型，生成并检查章节大纲，再点击生成下一章。每次只生成一章；可以查看、手动编辑正文，也可以确认后重写指定章节。

后续章节会带上故事设定、大纲、前文摘要和最近正文，手动修改的正文也会进入上下文。已有正文的大纲条目锁定，尚未写作的条目仍可调整。生成中的作品暂时不能修改输入。

完整流程、重写行为和限制见 [小说创作说明](docs/novel-writing.md)。

## OpenAI 兼容模型

文本调用 `POST {base_url}/chat/completions`，支持 JSON 输出和 Markdown JSON 围栏。默认启用 `response_format: {"type":"json_object"}`，不支持 JSON mode 的服务可以配置 `{"json_mode":false}`。

图像默认调用 `POST {base_url}/images/generations`，解析 `data[0].url` 或 `data[0].b64_json`。角色参考图有两种协议：

```json
{"reference_mode":"edits","extra_body":{"size":"1024x1536"}}
```

`edits` 使用 multipart `images/edits` 的 `image[]` 字段；`images` 使用 JSON `images/generations` 的 `reference_images` 字段，此字段是部分兼容服务提供的扩展。只有服务商明确支持随机种子时，再设置 `"supports_seed":true`。纯文生图可保持 `reference_mode:"none"`，但不能生成人物分镜。

视频模型配置提供“人物参考图”选项：可传入逐人物参考图，或选择“分镜首帧”将完整分镜画面作为唯一参考，适配仅支持单图的 API。视频服务不存在统一的 OpenAI 兼容 JSON 协议，本项目提供可配置的提交地址、轮询地址、请求模板和响应字段映射。默认提交 `/videos`、轮询 `/videos/{id}`；实际服务若使用 multipart 或不同原生鉴权，需要额外适配。详细示例参见 [第三方模型接入协议](docs/provider-protocol.md)。

```json
{
  "reference_mode": "images",
  "video_path": "/videos",
  "poll_path": "/videos/{id}",
  "request_template": {
    "model": "{{model}}",
    "prompt": "{{prompt}}",
    "image_url": "{{image_url}}",
    "reference_images": "{{reference_images}}",
    "duration": "{{duration}}",
    "aspect_ratio": "{{aspect_ratio}}"
  },
  "id_pointer": "/id",
  "status_pointer": "/status",
  "url_pointer": "/video_url",
  "poll_interval_seconds": 5
}
```

模板中的完整占位符保留 JSON 类型，例如 `duration` 会成为数字，`reference_images` 会成为数组。本地参考图自动转为 data URI；远端 URL 直接传递，需确保服务商能访问且接受该格式。

文本连接测试会发出一个很小的实际文本请求。图像/视频测试仅访问 `/models`，不会创建收费媒体任务，也不能证明该接口的生成协议已兼容。

## 人物一致性与任务恢复

每个角色拥有全作品共享的稳定 ID、版本、固定外貌、服装、声音描述、参考图和种子。生成提示强制引用锁定档案，按人物 ID 绑定参考图；拒绝未知角色和缺少参考图的人物镜头。编辑角色或视觉风格后，受影响镜头的旧媒体会失效，避免混用旧设定。

这些机制降低角色漂移，最终相似度仍取决于模型的多参考图、身份保持能力；本版本没有人脸相似度自动评分、LoRA 训练或自动重新抽卡。声音目前是角色描述并传入生成提示；没有单独的 TTS、声纹克隆或口型同步服务。SRT 按镜头台词/旁白分配时间，未执行语音识别对齐，也没有自动烧录字幕。

任务和已完成镜头持久化到 SQLite。单个工作进程串行执行任务，同一作品在生成中禁止修改输入。支持取消和手动重试；远端视频任务 ID 会立即保存，重试查询原任务。源图、人物、分镜或模型变更后拒绝复用旧的远端视频。服务重启后，运行中的任务标记失败并保留进度，排队任务继续执行。

任务列表支持删除排队中、已完成、失败和已取消的任务记录；正在生成的任务需结束或取消后再删除。删除记录会同时移除该任务的重试信息，已生成的角色、分镜和媒体素材继续保留。

文本生成默认使用流式接收，单次最多等待 600 秒；网关 502/503/504 在尚无输出时默认额外重试一次。模型连接可调整这些设置，任务中可看到接收字符数。使用 sub2api / OpenResty 时请同时检查 [代理超时配置](docs/sub2api-timeout.md)。

视频连接也支持同步返回成片 URL，可配置等待时长与下载服务器，适配 Wakeloom 的 `/videos/generations`。配置示例与人物参考图限制见 [第三方模型接入](docs/provider-protocol.md#同步视频wakeloom)。

MiniMax-H3 的 Kaggle / Gradio 服务可在视频连接中选择“MiniMax-H3（Gradio）”，填写服务根地址、用户名和密码，或导入本机 `connection.json`。支持分镜图作为首帧生成视频，以及无人物空镜的纯文字生成；成片会下载到本机保存。它使用单张场景首帧，不接收多个人物三视图数组。使用方法与固定输出规格见 [MiniMax-H3 接入说明](docs/minimax-h3.md)。

取消会停止本地处理，已提交到服务商的任务可能继续生成和计费。请求发出但尚未收到任务 ID 就断线时，服务商没有幂等接口，重试仍可能再次计费。

## 数据与配置

默认数据保存于 `data/studio.sqlite3`，生成的本地媒体保存在 `data/media/`。备份请在停止服务后复制整个 `data` 目录。API Key 保存在本地 SQLite，不通过 API 回显；项目导出不包含模型连接与密钥。不要把数据目录上传到公开仓库。

| 环境变量 | 默认值 | 用途 |
| --- | --- | --- |
| `STORYFORGE_ADDR` | `127.0.0.1:3000` | 监听地址（仅允许回环地址） |
| `STORYFORGE_DATA_DIR` | `data` | 数据目录 |
| `STORYFORGE_FFMPEG` | 自动发现 / `ffmpeg` | FFmpeg 路径 |
| `RUST_LOG` | `storyforge=info,tower_http=info` | 日志过滤 |

这是本地单用户版本，包含同源写入保护，未实现多用户登录、配额和公网服务。远程使用可通过有认证的 SSH 隧道连接。

## 开发与验证

```bash
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
# 安装 FFmpeg 后，单独验证实际视频合成与音轨
cargo test --locked --test compose -- --ignored
```

测试使用本地模拟模型接口，验证导入、数据回滚、角色锁定、资产失效、密钥隐藏、图像参考、视频模板、异步任务和重试；不需要真实模型密钥。真实服务的生成质量及厂商协议需在填入连接后验证。

源码分工：`src/domain.rs` 作品与角色 API、`src/import.rs` 分章、`src/writing.rs` 小说大纲与逐章创作、`src/providers.rs` 第三方适配、`src/jobs.rs` 持久化任务与合成、`web/` 创作工作台。接口速查见 [API 文档](docs/api.md)。
