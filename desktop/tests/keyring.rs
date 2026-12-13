//! Against the session's real Secret Service, so it is ignored by default:
//! `cargo test -p sharezone-desktop --test keyring -- --ignored`. It creates an item for a
//! dummy server and deletes it again.

use std::collections::HashMap;

use sharezone_core::KeyWrapper;
use sharezone_desktop::engine::keys::SecretWrapper;

const HOST: &str = "keyring-test.sharezone.invalid";

#[test]
#[ignore]
fn wrapping_key_lives_in_the_keyring() {
    futures_lite::future::block_on(async {
        let first = SecretWrapper::from_keyring(HOST).await.expect("keyring available");
        let wrapped = first.wrap(b"seed".to_vec()).unwrap();
        // A second lookup finds the same key, as the next start of the app would.
        let again = SecretWrapper::from_keyring(HOST).await.unwrap();
        assert_eq!(again.unwrap(wrapped).unwrap(), b"seed");
        let kr = oo7::Keyring::new().await.unwrap();
        kr.delete(&HashMap::from([("application", "sharezone"), ("purpose", "device-seed-wrap"), ("server", HOST)])).await.unwrap();
        assert!(kr.search_items(&HashMap::from([("server", HOST)])).await.unwrap().is_empty());
    });
}

/// Cleanup helper: `SZ_FORGET_HOST=<host> cargo test … --test keyring forget_host -- --ignored`.
#[test]
#[ignore]
fn forget_host() {
    let host = std::env::var("SZ_FORGET_HOST").expect("SZ_FORGET_HOST");
    let n = futures_lite::future::block_on(sharezone_desktop::engine::keys::forget(&host)).unwrap();
    println!("removed {n} item(s)");
}
