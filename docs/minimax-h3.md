# MiniMax-H3 视频连接

本适配针对以下 Gradio 接口：

```python
client = Client(URL, auth=(USERNAME, PASSWORD))
client.predict(handle_file("reference.png"), "动作与场景描述", api_name="/generate_from_image")
client.predict("视频描述", api_name="/generate")
```

平台使用 Rust 原生 HTTP 适配，无需在本机安装 Python 或 `gradio_client`。

## 添加连接

在“模型连接”添加视频模型，选择“MiniMax-H3（Gradio）”协议。填写本轮 Notebook 的服务根地址、用户名和密码；根地址是 Gradio 服务地址，不是 Kaggle Notebook 编辑页，也不需要添加 `/v1`。模型名称使用固定的 `MiniMax-H3`。

也可以选择本机 `connection.json` 导入表单。文件内容在本机读取，点击保存后才写入本机模型连接。密码使用已有的隐藏凭据存储，不写在高级配置中，保存后不回显。编辑同一连接时，密码留空表示保留；更换服务地址或协议时需要重新填写相应凭据。

对应的高级配置为：

```json
{
  "protocol": "gradio_h3",
  "gradio_username": "YOUR_USERNAME",
  "timeout_seconds": 1800
}
```

密码填写在专用密码字段。使用保存接口时密码沿用 `api_key` 请求字段，不能写进 `config`。该协议不使用 OpenAI 的 Bearer 认证，也不请求 `/models`；“测试连接”仅登录并检查生成接口，不生成视频。

## 从分镜生成视频

- 人物镜头：先完成并锁定人物参考图，再生成包含人物与场景的分镜画面。H3 把这张分镜画面作为首帧；平台不把人物三视图拼成场景首帧。
- 无人物空镜：有分镜画面时使用图生视频，没有画面时使用纯文字生成。
- 任务逐个处理。提交后保存 Gradio 事件 ID，再通过 SSE 等待结果；不会因等待时间较长而自动重新提交生成。
- 生成的 MP4 会通过已登录会话下载到本机媒体目录，预览、导出和整集合成使用本机文件。

参考图片支持 PNG、JPEG、WebP，限制为 10 MiB；1600 万像素上限、照片方向校正与居中裁切由服务端处理。建议先准备正方形画面。服务固定生成 512×512、124 帧、24 FPS、20 步且带音频的视频，时长约 5.17 秒。平台不向该接口发送自定义时长、尺寸或随机种子；整集合成仍按作品画幅和镜头时长裁切或补足，因此长镜头可能出现画面停留。

首帧有助于保持主体与场景特征，不能保证人脸、服装和细节完全一致，也不能保证多段视频之间角色完全一致。

## 等待、重试与会话失效

默认单次结果等待上限为 1800 秒，可设为 30–3600 秒。实际生成速度取决于 Notebook 的 GPU、队列与提示词；用户提供的本轮实测为文生约 9 分钟、图生约 11 分钟。

取消只停止本机处理，服务端可能仍在生成。重试已获得事件 ID 的任务时会查询原事件，避免重复提交；如果 Gradio 已清除该事件，或 Notebook 会话停止，原事件无法恢复，需要重新启动 Notebook、更新连接后手动创建新任务。提交请求发出但尚未收到事件 ID 就断线时，也无法保证再次提交不会产生重复任务。

Notebook 停止、回收或重新启动后，地址和密码可能变化，需要更新连接；已经成功下载到本机的成片仍可使用。平台不会在本机读取服务返回的 `/kaggle/...` 路径，这些路径只用于同源的 Gradio 文件下载接口。

适配依据：[Gradio 官方 HTTP 调用说明](https://github.com/gradio-app/gradio/blob/main/guides/09_gradio-clients-and-lite/03_querying-gradio-apps-with-curl.md)、[Gradio 服务端路由](https://github.com/gradio-app/gradio/blob/main/gradio/routes.py)。


## 使用新版同步 JSON API

如果部署已开放 `/models` 和 `/videos/generations` 并使用 Bearer API Key，选择“通用 JSON 兼容接口”，无需 Gradio 用户名。此 API 与前面的 Gradio 协议分开配置。

视频 API 只接受一张 `reference_images`，请选择“人物参考图 → 分镜首帧”，先生成包含所有人物的分镜画面。下面的模板仅发送服务支持的字段，避免顶层 `image_url`、镜头自定义画幅或整数时长导致 422：

```json
{
  "reference_mode": "first_frame",
  "request_template": {
    "model": "{{model}}",
    "prompt": "{{prompt}}",
    "reference_images": "{{reference_images}}",
    "seed": "{{seed}}",
    "size": "512x512"
  },
  "supports_seed": true,
  "timeout_seconds": 1800,
  "url_pointer": "/url",
  "video_path": "/videos/generations"
}
```

模型名为 `minimax-h3`，Base URL 可用服务根地址，也可用末尾含 `/v1` 的地址。模板省略 `duration`、`aspect_ratio`，服务固定生成 512×512、124 帧／24 fps（约 5.17 秒）。提示词上限 2000 字，参考图上限 10 MB、1600 万像素。服务一次生成一个任务，忙时返回 409。

这是同步请求，服务每 10 秒发送 JSON 空白以保持连接，最后返回顶层 `url`；平台等待完整 JSON 后读取视频地址。签名链接有效 24 小时，Notebook 停止后也无法下载，因此生成后应及时下载保存。生成失败可能在 HTTP 200 中返回 `error`，平台仍按失败处理。

此配置依据部署目录的 `json_api.py` 和 `advanced-config.json` 核对；使用分镜首帧代替逐人物图列表，以满足单张参考图限制。

## 在 AMD GPU 上运行开放权重

部署脚本使用 SGLang Diffusion 和 MiniMax-H3 FL2VA BF16。同一组权重支持文生视频和单张首帧图生视频。运行环境为 Linux、AMD Instinct 192 GB 显存、支持 ROCm 的 PyTorch，以及至少约 150 GiB 可用磁盘。魔搭免费 Notebook 的实例管理页限制远程调用。该类实例可以在 Notebook 内验证推理。连接本机的「1516短剧工厂」 需要支持远程访问的部署环境。[魔搭 Notebook 官方文档](https://www.modelscope.cn/docs/notebook/intro)

把 `scripts/minimax-h3/` 放到 GPU 实例，并确认终端能找到 `ffmpeg` 和 `ffprobe`。将 `H3_DATA_DIR` 设为实际模型存储路径。魔搭实例可先用 `df -h /root` 检查临时磁盘容量。实例回收会清除临时磁盘，可以把生成的视频复制到 `/mnt/workspace` 保存。

```bash
export H3_DATA_DIR=/root/storyforge-minimax-h3
bash deploy.sh install
bash deploy.sh serve
```

服务就绪后，可以用另一个终端运行 `bash deploy.sh smoke`，用相同的 `H3_DATA_DIR` 生成一段测试 MP4。

对于支持远程访问的环境，可以在另一个终端设置 `H3_GRADIO_PASSWORD` 并运行 `bash deploy.sh bridge`。默认用户名为 `storyforge`，Gradio 监听 `127.0.0.1:7860`。通过环境提供的受保护端口转发连接后，在本机的「1516短剧工厂」 的「模型连接」新增视频模型，协议选择「MiniMax-H3（Gradio）」，填写转发后的根地址、用户名和密码，保存后执行「测试连接」。该部署生成 512 × 512、124 帧、24 fps 带音频的视频，时长约 5.17 秒。
