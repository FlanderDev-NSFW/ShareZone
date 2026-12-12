//! Spike B: UniFFI 0.33 bindings exercised from Kotlin on Android.
//! - async Rust fn -> Kotlin suspend fun (tokio runtime)
//! - foreign trait (Kotlin implements a Rust trait) called back from tokio worker threads
//! - typed errors
//! - an iroh endpoint running *inside the app process* (relay via sharezone.flander.dev)

use std::{sync::Arc, time::{Duration, Instant}};

use iroh::{Endpoint, RelayMap, RelayMode, RelayUrl, endpoint::presets};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum SpikeError {
    #[error("{msg}")]
    Failed { msg: String },
}

impl SpikeError {
    fn new(e: impl std::fmt::Display) -> Self {
        SpikeError::Failed { msg: e.to_string() }
    }
}

/// Plain async call.
#[uniffi::export(async_runtime = "tokio")]
pub async fn hello(name: String, delay_ms: u64) -> String {
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    format!(
        "Hello {name} from Rust on {}/{} (thread {:?})",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::current().name()
    )
}

/// Implemented in Kotlin, called from Rust.
#[uniffi::export(with_foreign)]
pub trait ProgressListener: Send + Sync {
    fn on_progress(&self, done: u64, total: u64);
}

/// Calls back into Kotlin from tokio worker threads, returns the number of callbacks made.
#[uniffi::export(async_runtime = "tokio")]
pub async fn count_with_progress(total: u64, step_ms: u64, listener: Arc<dyn ProgressListener>) -> u64 {
    let mut n = 0;
    for i in 1..=total {
        tokio::time::sleep(Duration::from_millis(step_ms)).await;
        let l = listener.clone();
        // hop onto a fresh worker task so callbacks really come from non-JVM threads
        tokio::spawn(async move { l.on_progress(i, total) }).await.ok();
        n += 1;
    }
    n
}

#[uniffi::export]
pub fn always_fails(reason: String) -> Result<u32, SpikeError> {
    Err(SpikeError::Failed { msg: reason })
}

#[derive(uniffi::Record)]
pub struct IrohProbe {
    pub endpoint_id: String,
    pub home_relay: Option<String>,
    pub direct_addrs: Vec<String>,
    pub bind_ms: u64,
    pub online_ms: u64,
}

/// Bind an iroh endpoint using only our relay, wait until it is online (home relay connected).
#[uniffi::export(async_runtime = "tokio")]
pub async fn iroh_probe(relay_url: String, timeout_ms: u64) -> Result<IrohProbe, SpikeError> {
    let t0 = Instant::now();
    let url: RelayUrl = relay_url.parse().map_err(SpikeError::new)?;
    let ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(RelayMap::from_iter([url])))
        .bind()
        .await
        .map_err(SpikeError::new)?;
    let bind_ms = t0.elapsed().as_millis() as u64;
    let online = tokio::time::timeout(Duration::from_millis(timeout_ms), ep.online()).await.is_ok();
    let online_ms = t0.elapsed().as_millis() as u64;
    let addr = ep.addr();
    let probe = IrohProbe {
        endpoint_id: ep.id().to_string(),
        home_relay: if online { addr.relay_urls().next().map(|u| u.to_string()) } else { None },
        direct_addrs: addr.ip_addrs().map(|a| a.to_string()).collect(),
        bind_ms,
        online_ms,
    };
    ep.close().await;
    Ok(probe)
}

/// Lets netdev (used by iroh's netwatch) use JNI for interface details. Called once from Kotlin.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_sharezone_spike_RustContext_init(
    env: jni::JNIEnv,
    _class: jni::objects::JClass,
    context: jni::objects::JObject,
) {
    let vm = env.get_java_vm().expect("java vm");
    let global = env.new_global_ref(context).expect("global ref");
    let ctx_ptr = global.as_obj().as_raw() as *mut std::ffi::c_void;
    std::mem::forget(global); // keep the Application context alive for the process lifetime
    unsafe { ndk_context::initialize_android_context(vm.get_java_vm_pointer() as *mut _, ctx_ptr) };
}
