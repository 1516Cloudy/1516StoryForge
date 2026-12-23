#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
use storyforge::{app as router, jobs, AppState};
use tauri::{webview::DownloadEvent, Manager, WebviewUrl, WebviewWindowBuilder};

fn bundled_ffmpeg() -> Option<PathBuf> {
    let filename = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let executable = std::env::current_exe().ok()?;
    let parent = executable.parent()?;
    let direct = parent.join(filename);
    if direct.is_file() {
        return Some(direct);
    }
    // `tauri dev` runs from target/debug rather than an installed application bundle.
    let target = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        }
    } else if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else {
        return None;
    };
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let development = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("binaries")
        .join(format!("ffmpeg-{target}{suffix}"));
    development.is_file().then_some(development)
}

fn unique_download(directory: &Path, suggested: &Path) -> PathBuf {
    let name = suggested
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("storyforge-export"));
    let mut destination = directory.join(name);
    let stem = Path::new(name)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let extension = Path::new(name)
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    let mut index = 1;
    while destination.exists() {
        destination = directory.join(format!("{stem} ({index}){extension}"));
        index += 1;
    }
    destination
}

fn main() {
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .setup(|application| {
            let data = std::env::var_os("STORYFORGE_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or(application.path().app_data_dir()?);
            std::fs::create_dir_all(&data)?;
            let logs = application.path().app_log_dir()?;
            std::fs::create_dir_all(&logs)?;
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(logs.join("storyforge.log"))?;
            let _ = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "storyforge=info,storyforge_desktop=info".into()),
                )
                .with_writer(Mutex::new(log))
                .try_init();
            if std::env::var_os("STORYFORGE_FFMPEG").is_none() {
                if let Some(ffmpeg) = bundled_ffmpeg() {
                    std::env::set_var("STORYFORGE_FFMPEG", ffmpeg);
                }
            }
            let state = AppState::open(&data)?;
            jobs::recover(&state)?;
            let listener =
                tauri::async_runtime::block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
            let origin = format!("http://{}", listener.local_addr()?);
            tracing::info!("desktop server {origin}, data {}", data.display());
            tauri::async_runtime::spawn(async move {
                jobs::start_worker(state.clone());
                if let Err(error) = axum::serve(listener, router(state)).await {
                    tracing::error!("desktop server stopped: {error}");
                }
            });
            let allowed_origin = origin.clone();
            WebviewWindowBuilder::new(application, "main", WebviewUrl::External(origin.parse()?))
                .title("1516短剧工厂")
                .inner_size(1440.0, 960.0)
                .min_inner_size(900.0, 640.0)
                .center()
                .disable_drag_drop_handler()
                .on_navigation(move |url| {
                    url.origin().ascii_serialization() == allowed_origin || url.scheme() == "blob"
                })
                .on_download(|webview, event| {
                    match event {
                        DownloadEvent::Requested { destination, .. } => {
                            if let Ok(downloads) = webview.app_handle().path().download_dir() {
                                if std::fs::create_dir_all(&downloads).is_ok() {
                                    *destination = unique_download(&downloads, destination);
                                }
                            }
                        }
                        DownloadEvent::Finished { success, path, .. } => {
                            tracing::info!("download finished success={success}, path={path:?}");
                        }
                        _ => {}
                    }
                    true
                })
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(error) = result {
        tracing::error!("desktop startup failed: {error}");
        eprintln!("1516短剧工厂启动失败：{error}");
        std::process::exit(1);
    }
}
