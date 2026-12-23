# API 速查

所有 JSON 写请求使用 `Content-Type: application/json`。错误返回 `{"error":"说明"}`；运行中输入不可修改时返回 409。服务默认 `http://127.0.0.1:3000`。

| 方法 | 路径 | 行为 |
| --- | --- | --- |
| GET | `/api/health` | 服务及 FFmpeg 状态 |
| GET / POST | `/api/projects` | 作品列表 / 创建作品 |
| POST | `/api/projects/import` | 导入小说并分章 |
| POST | `/api/projects/demo` | 导入原创示例 |
| GET / PUT / DELETE | `/api/projects/{id}` | 作品详情 / 修改 / 删除 |
| GET / PUT | `/api/projects/{id}/novel` | 读取 / 保存小说创作设定与章节大纲 |
| GET | `/api/projects/{id}/export` | 导出作品 JSON |
| GET / PUT | `/api/chapters/{id}` | 章节正文与分镜 |
| GET | `/api/chapters/{id}/subtitles` | 下载 SRT |
| GET / POST | `/api/projects/{id}/characters` | 人物列表 / 创建人物 |
| PUT / DELETE | `/api/characters/{id}` | 修改 / 删除人物 |
| GET / POST | `/api/providers` | 连接列表（隐藏密钥）/ 保存连接 |
| POST | `/api/providers/models` | 使用未保存或已有连接读取服务商的可选模型 |
| DELETE | `/api/providers/{id}` | 删除连接 |
| POST | `/api/providers/{id}/test` | 测试接口 |
| GET / POST | `/api/jobs` | 任务列表 / 创建任务 |
| DELETE | `/api/jobs/{id}` | 删除排队中或已结束的任务记录；运行中的任务返回 409 |
| POST | `/api/jobs/{id}/cancel` | 取消 |
| POST | `/api/jobs/{id}/retry` | 创建一个新任务重试并复用可恢复状态 |

导入：

```json
{"title":"作品名称","author":"作者","content":"第一章 来信\n正文…","style":"电影写实","aspect_ratio":"9:16"}
```

返回 `{project,chapters,characters}`。作品详情返回同样结构，列表接口直接返回数组。章节的 `script` 是 `{title,summary,shots:[...]}`，每个 shot 保存角色 ID、画面、镜头、时长、台词、旁白、提示词与媒体地址。

任务创建：

```json
{"project_id":"uuid","chapter_id":"uuid","kind":"script","provider_id":"可选uuid"}
```

`kind` 为 `novel_outline`、`novel_chapter`、`characters`、`portrait`、`script`、`images`、`videos`、`compose`。`novel_outline` 使用文本模型生成章节大纲；`novel_chapter` 不传 `chapter_id` 时写下一章，传入时重写指定章节。可用 `chapter_number` 确认界面显示的目标章号，目标已变化时返回 409。同一大纲或同一章只能有一项写作任务处于排队或运行状态。`characters` 可省略章节分析全作品；`portrait` 使用 `character_id`；其余需要 `chapter_id`。`images` / `videos` 可用 `shot_ids` 限定镜头。省略 `provider_id` 时使用对应类型的第一个启用连接；`compose` 无需模型。

从思路创建小说时，`POST /api/projects` 增加可选的 `novel`：

```json
{
  "title": "雾港夜航",
  "author": "作者",
  "style": "电影写实",
  "aspect_ratio": "9:16",
  "novel": {
    "idea": "一位失忆的灯塔守望者，每晚收到来自未来的信。",
    "genre": "悬疑",
    "writing_style": "克制、细腻，侧重人物行动与对话",
    "chapter_count": 12,
    "target_words": 2000
  }
}
```

创作计划与作品在同一事务中保存。`GET /api/projects/{id}/novel` 返回以上设定以及 `project_id`、`outline`、`updated_at`。尚未保存计划的作品返回默认设定，`idea` 初始取作品简介。`PUT` 提交完整设定，可带 `outline: [{"number":1,"title":"来信","summary":"发现第一封信。"}]`；完整大纲的章号需从 1 连续编号，条目数与 `chapter_count` 相同。已写章节对应的条目不能修改，生成中的作品返回 409。

`idea` 必填且最多 10,000 字符；`genre` 最多 100 字符；`writing_style` 最多 2,000 字符；`chapter_count` 为 1–200，默认 12；`target_words` 为 300–5,000，默认 2,000。目标字数会传给模型，实际生成长度由模型决定。写作任务、失败重试及取消沿用现有任务 API；目标章号在入队时确定。失败与取消不会保存部分正文。作品 JSON 导出包含小说创作计划，且不包含连接密钥。

`portrait` 生成一张包含正面、侧面、背面全身视角的角色三视图设定图，完成后更新角色的 `reference_image_url` 和 `version`，角色保持未锁定以便检查后确认。

同一作品可提交多个生成任务。平台按提交顺序逐项执行，提交时必须满足任务的素材要求。任务状态为 `queued` → `running` → `completed` / `failed` / `cancelled`。GET `/api/jobs` 按提交顺序倒序返回，可用 `?project_id=uuid` 过滤作品。已完成镜头默认跳过，手动修改镜头设定会清除对应旧媒体。

删除任务只移除任务记录及其重试信息，保留已生成的角色、分镜、图片和视频。排队中的任务删除后不再执行；删除与队列认领在同一事务中检查状态，任务已转为 `running` 时返回 409，需等待完成或取消后再删除。

角色更新可附 `version` 检测旧编辑；锁定角色需先提交 `{"locked":false}` 解锁。模型保存有 `id` 时更新，地址不变时留空 Key 保留已有 Key，`clear_api_key:true` 显式清除。已有密钥的连接变更地址时，必须填写新密钥或显式清除，才能保存。

读取模型列表：

```json
{"base_url":"https://your-gateway.example/v1","api_key":"可选密钥","id":"可选的已有连接 ID"}
```

服务端请求 `GET {base_url}/models`，返回 `{"models":[{"id":"model-id","owned_by":"可选服务商"}]}`；模型 ID 去重并排序。该操作不保存连接，也不要求先填写连接名称或模型名。编辑已有连接时，地址与保存记录一致且 Key 留空，才会复用已存密钥；地址变更后需要重新填写密钥。空列表或不支持该接口时，仍可在保存连接时指定自定义模型名。

MiniMax-H3 视频连接使用 `config.protocol: "gradio_h3"`，`base_url` 填 Gradio 服务根地址，`model` 填 `MiniMax-H3`；用户名放在 `config.gradio_username`，密码放在专用 `api_key` 字段。密码保存后不回显，空字符串保留已有密码；改变服务地址或认证协议需重新提供凭据。`timeout_seconds` 为 30–3600 秒，H3 默认 1800 秒。该协议不读取 `/models`，测试连接仅登录并检查命名接口。人物镜头必须已锁定角色参考图并生成分镜图；H3 将分镜图作为唯一视频首帧。具体行为见 [H3 接入](minimax-h3.md)。
