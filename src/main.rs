use std::{net::SocketAddr, path::PathBuf};
use storyforge::{app, jobs, AppState};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "storyforge=info,tower_http=info".into()),
        )
        .init();
    let data =
        PathBuf::from(std::env::var("STORYFORGE_DATA_DIR").unwrap_or_else(|_| "data".into()));
    let address: SocketAddr = std::env::var("STORYFORGE_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".into())
        .parse()?;
    if !address.ip().is_loopback() {
        return Err(
            "工作台包含模型密钥，请使用回环地址启动；远程访问应通过带认证的 SSH 隧道或网关".into(),
        );
    }
    let state = AppState::open(&data).map_err(|e| e.1)?;
    jobs::recover(&state)?;
    jobs::start_worker(state.clone());
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!("1516短剧工厂已启动: http://{}", listener.local_addr()?);
    axum::serve(listener, app(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
