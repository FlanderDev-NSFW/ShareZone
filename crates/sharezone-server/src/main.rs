#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("SZ_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    anyhow::ensure!(std::env::args().len() == 1, "sharezone-server takes no arguments; its settings are environment variables (see the README)");
    let cfg = sharezone_server::Config::from_env()?;
    tracing::info!(?cfg, "sharezone-server {}", env!("CARGO_PKG_VERSION"));
    sharezone_server::run(cfg).await
}
