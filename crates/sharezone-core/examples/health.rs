//! Check that the core reaches a server over HTTPS (ring + bundled roots):
//! `cargo run -p sharezone-core --example health -- https://sharezone.flander.dev`
#[tokio::main]
async fn main() {
    let server = std::env::args().nth(1).unwrap_or_else(|| "https://sharezone.flander.dev".into());
    let api = sharezone_core::api::Api::new(&server).expect("client");
    match api.health().await {
        Ok(h) => println!("{server}: ok={} version={} protocol={}", h.ok, h.version, h.protocol),
        Err(e) => {
            eprintln!("{server}: {e}");
            std::process::exit(1);
        }
    }
}
