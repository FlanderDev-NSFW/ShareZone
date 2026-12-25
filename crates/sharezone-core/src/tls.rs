//! HTTPS, the same on all platforms.

use std::sync::Arc;

/// HTTPS client config: ring crypto and the bundled Mozilla root store.
///
/// rustls deprecates its ring provider for lacking post-quantum key exchange, but iroh (the
/// transport) also uses ring and ring is what's proven on Android; aws-lc-rs would add a second
/// C crypto library to the APK. What is sent is sealed regardless; revisit when
/// moving to PQ TLS (DESIGN.md §11).
#[allow(deprecated)]
pub fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}
