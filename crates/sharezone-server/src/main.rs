#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("SZ_LOG")
                .unwrap_or_else(|_| "info,tower_http=warn".into()),
        )
        .init();
    let cfg = sharezone_server::Config::from_env()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        // For someone who lost all devices. Works while the server runs; connected clients
        // hear of it at their next sync.
        ["reset-devices", user] => {
            // Don't create an empty database in the wrong place.
            anyhow::ensure!(cfg.db_path.exists(), "no database at {}", cfg.db_path.display());
            let gone = sharezone_server::routes::reset_user(&sharezone_server::AppState::new(cfg)?, user)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("revoked {} device(s) of {user}: {}", gone.len(), gone.join(", "));
            println!("{user} can now sign in again; others in their zones are asked to confirm the new device");
            return Ok(());
        }
        _ => anyhow::bail!("usage: sharezone-server [reset-devices <username>]"),
    }
    tracing::info!(?cfg, "sharezone-server {}", env!("CARGO_PKG_VERSION"));
    sharezone_server::run(cfg).await
}
