# 桌面应用

桌面版使用 Tauri 2，在原生窗口中运行现有工作台。Rust 服务随应用启动并使用空闲的本地端口；不用手动启动终端、安装 Rust、Node.js 或数据库。FFmpeg 随安装包携带，首次使用仍需在“模型连接”填写实际服务地址与密钥，再读取模型列表选择模型，或填写自定义模型名。

## macOS

在 Mac 上安装 Rust、Node.js 22、Python 3 和 Xcode Command Line Tools 后，在项目根目录运行：

```bash
bash scripts/package-desktop.sh
```

脚本先准备当前 Rust 主机架构对应的 FFmpeg，再安装锁定的 Tauri CLI 并构建应用。Apple Silicon 主机生成 arm64 应用，Intel 主机生成 x86_64 应用；本脚本不生成 Universal 二进制。

产物：

- `target/release/bundle/macos/1516短剧工厂.app`：可直接启动的应用。
- `target/release/bundle/dmg/*.dmg`：拖入“应用程序”文件夹的安装镜像。
- `dist/*.dmg`、`dist/1516StoryForge-macOS.app.zip`：方便交付的副本与压缩包。

脚本同时为 `dist` 中本次生成的安装包和 ZIP 写入 `.sha256` 校验文件，可在该目录运行 `shasum -a 256 -c 文件名.sha256` 校验。

当前配置使用 ad hoc 签名，尚未配置 Apple Developer ID 和公证。给其他 Mac 分发正式安装包时，可在 Tauri 的 macOS 配置和构建环境中加入自己的 Developer ID 签名及公证凭据。此阶段的包用于本地安装与测试。

## Windows EXE

在 64 位 Windows 上准备：

- Rust 的 `x86_64-pc-windows-msvc` 工具链。
- Visual Studio Build Tools 的“使用 C++ 的桌面开发”组件与 Windows SDK。
- Node.js 22、Python 3。

然后在 PowerShell 运行：

```powershell
./scripts/package-windows.ps1
```

脚本构建 NSIS `*-setup.exe`，产物位于 `target/release/bundle/nsis/`，并复制到 `dist/`。安装器包含应用和 FFmpeg；缺少系统 WebView2 Runtime 时会使用微软引导程序联网安装。

当前 Mac 环境没有执行 Windows 安装包构建或 Windows 运行验证。Windows 的构建脚本和 CI 已提供，需在 Windows 机器或对应 runner 上执行后验证。

## CI 构建

`.github/workflows/desktop.yml` 提供手动触发的工作流，分别使用 macOS 和 Windows runner，先运行后端测试，再生成原生安装包。项目推送到 GitHub 后，在 Actions 中运行 **Desktop packages**；构建成功后可下载 `storyforge-macOS-*` 和 `storyforge-Windows-*` artifacts。

工作流只上传构建产物，不创建 Release，也不自动发布或配置商业签名。

## 桌面开发

```bash
npm ci
python3 scripts/prepare-desktop.py
npm run desktop:dev
```

Windows 用 `python` 调用准备脚本。原网页服务仍可单独通过 `cargo run --locked` 启动。

## 数据保存

1516短剧工厂保留原应用标识 `com.storyforge.studio`，升级后沿用原有桌面版的作品和模型连接。首次使用前建议先备份以下目录。

| 平台 | 默认目录 |
| --- | --- |
| macOS | `~/Library/Application Support/com.storyforge.studio/` |
| Windows | `%APPDATA%\com.storyforge.studio\` |

该目录保存 SQLite 数据库、媒体和模型连接。安装包不包含当前开发目录中的小说、参考图或密钥。网页开发版的 `data/` 与桌面版数据分开；备份桌面数据时请退出应用后复制整个应用数据目录。

## FFmpeg 构建依赖

`scripts/prepare-desktop.py` 默认使用固定版本 `imageio-ffmpeg==0.6.0` 附带的本机 FFmpeg，缺失时只安装到项目 `.tools/ffmpeg/`，不会修改全局 Python 包。打包时仅复制 FFmpeg 二进制和第三方声明，运行应用不需要 Python。

也可将 `STORYFORGE_FFMPEG` 设置为同一目标架构的自备 FFmpeg 路径。准备脚本检查 `libx264` 编码器，并记录版本、构建信息、SHA-256 与许可声明到 `desktop/resources/third-party/`，这些声明随应用分发。自备二进制的许可及源码来源由构建者确认。

打包规范参照 Tauri 官方的 [macOS 应用包](https://v2.tauri.app/distribute/macos-application-bundle/)、[DMG](https://v2.tauri.app/distribute/dmg/)、[Windows 安装器](https://v2.tauri.app/distribute/windows-installer/) 和 [外部二进制](https://v2.tauri.app/develop/sidecar/) 文档。
