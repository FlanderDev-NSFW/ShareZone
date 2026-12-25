//! The recovery phrase: twelve words, made on the first start and shown once
//! (docs/ACCOUNTLESS.md §6). Devices keep only the public key that follows from it.

use bip39::{Language, Mnemonic};
use hkdf::Hkdf;
use sha2::Sha256;
use sharezone_crypto::DeviceKey;
use zeroize::Zeroizing;

use crate::{Error, Result};

/// A new phrase, in words of the usual English list (BIP 39).
pub fn new() -> Zeroizing<String> {
    let entropy = Zeroizing::new(rand::random::<[u8; 16]>());
    let m = Mnemonic::from_entropy_in(Language::English, entropy.as_slice()).expect("16 bytes are twelve words");
    Zeroizing::new(m.words().collect::<Vec<_>>().join(" "))
}

/// The key pair of a phrase as someone typed it: capitals, line breaks, commas and numbers
/// before the words don't matter. A wrong word is noticed, mostly.
pub fn key(phrase: &str) -> Result<DeviceKey> {
    let words: Vec<String> = phrase.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    if words.len() != 12 {
        return Err(Error::Invalid("the recovery phrase has twelve words"));
    }
    let m = Mnemonic::parse_in_normalized(Language::English, &words.join(" ")).map_err(|_| Error::Invalid("recovery phrase: a word is wrong or in the wrong place"))?;
    let entropy = Zeroizing::new(m.to_entropy());
    let mut seed = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(b"sharezone/v2/phrase"), &entropy).expand(b"seed", seed.as_mut()).expect("32 bytes is a valid HKDF length");
    Ok(DeviceKey::from_seed(&seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_again_it_is_the_same() {
        let p = new();
        assert_eq!(p.split(' ').count(), 12);
        let numbered: String = p.split(' ').enumerate().map(|(i, w)| format!("{}. {},\n", i + 1, w.to_uppercase())).collect();
        assert_eq!(key(&p).unwrap().id(), key(&numbered).unwrap().id());
        assert_ne!(key(&p).unwrap().id(), key(&new()).unwrap().id());
        assert!(key(p.rsplit_once(' ').unwrap().0).is_err(), "a word is missing");
        assert!(key(&p.replacen(p.split(' ').next().unwrap(), "sharezone", 1)).is_err());
        // The words must go on giving the same key in later versions.
        assert_eq!(key("legal winner thank year wave sausage worth useful legal winner thank yellow").unwrap().id(), FIXED);
    }

    // Worked out with other programs.
    const FIXED: &str = "dbe76773cb830c475880774477643483551eb3a9261ca23f9d29b902be3e863e";
}
