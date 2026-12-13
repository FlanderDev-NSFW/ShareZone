//! BLAKE3 file hashing: the hash in an entry's metadata lets the receiver check it got exactly
//! the advertised bytes, and the local index de-duplicates copies by it.

use std::io::Read;

pub type Hash = [u8; 32];

/// Hash a stream; returns the hash and the number of bytes read.
pub fn blake3_reader(mut r: impl Read) -> std::io::Result<(Hash, u64)> {
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((*h.finalize().as_bytes(), total))
}

pub fn blake3(data: &[u8]) -> Hash {
    *blake3::hash(data).as_bytes()
}

#[cfg(test)]
mod tests {
    #[test]
    fn reader_matches_oneshot() {
        let data = vec![7u8; 200_000];
        let (h, n) = super::blake3_reader(&data[..]).unwrap();
        assert_eq!((h, n), (super::blake3(&data), 200_000));
    }
}
