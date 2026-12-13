//! Removing GPS data from JPEG photos before they leave the device (DESIGN.md §6.4, M5).
//!
//! The GPS IFD of the EXIF block is emptied **in place**: its entries and the values they point
//! to are zeroed and its entry count set to 0. Nothing moves, so the file keeps its size and
//! every other offset stays valid; resuming at a byte offset works on the stripped bytes as on
//! the original. Only the head of the file is touched (EXIF lives in the first APP1 segment,
//! at most 64 KiB), so a sender patches [`HEAD`] bytes and streams the rest unchanged.

use std::io::Read;

/// EXIF is always inside this many bytes from the start of a JPEG.
pub const HEAD: usize = 256 * 1024;

const GPS_IFD_TAG: u16 = 0x8825;

/// kv: this device removes GPS data from the photos it shares ("1"/"0").
pub const PREF_KEY: &str = "privacy.strip_gps";
/// kv: JSON list of zones whose owner asks every member to remove GPS data.
pub const ZONES_KEY: &str = "privacy.strip_gps_zones";

/// Whether a file of this MIME type is stripped (JPEG only; HEIC and video are left alone).
pub fn applies_to(mime: &str) -> bool {
    matches!(mime, "image/jpeg" | "image/jpg" | "image/pjpeg")
}

/// Empty the GPS IFD of the JPEG whose first bytes are `head`. Returns whether anything was
/// removed; data that isn't a well-formed JPEG/EXIF head is left as it is.
pub fn strip_jpeg_head(head: &mut [u8]) -> bool {
    if head.len() < 4 || head[0] != 0xFF || head[1] != 0xD8 {
        return false;
    }
    let mut pos = 2;
    while pos + 4 <= head.len() {
        if head[pos] != 0xFF {
            return false;
        }
        let marker = head[pos + 1];
        if marker == 0xFF {
            pos += 1; // fill byte
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            return false; // image data starts: no EXIF before it
        }
        let len = u16::from_be_bytes([head[pos + 2], head[pos + 3]]) as usize;
        let (start, end) = (pos + 4, pos + 2 + len);
        if len < 2 || end > head.len() {
            return false;
        }
        if marker == 0xE1 && head[start..end].starts_with(b"Exif\0\0") {
            return strip_tiff(&mut head[start + 6..end]);
        }
        pos = end;
    }
    false
}

/// `tiff`: the TIFF structure inside the EXIF segment (byte-order mark first).
fn strip_tiff(tiff: &mut [u8]) -> bool {
    let le = match tiff.get(0..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return false,
    };
    let u16_at = |b: &[u8], i: usize| b.get(i..i + 2).map(|x| if le { u16::from_le_bytes([x[0], x[1]]) } else { u16::from_be_bytes([x[0], x[1]]) });
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|x| if le { u32::from_le_bytes([x[0], x[1], x[2], x[3]]) } else { u32::from_be_bytes([x[0], x[1], x[2], x[3]]) });

    let Some(ifd0) = u32_at(tiff, 4).map(|v| v as usize) else { return false };
    let Some(n0) = u16_at(tiff, ifd0) else { return false };
    let mut gps = None;
    for i in 0..n0 as usize {
        let e = ifd0 + 2 + i * 12;
        if u16_at(tiff, e) == Some(GPS_IFD_TAG) {
            gps = u32_at(tiff, e + 8).map(|v| v as usize);
        }
    }
    let Some(gps) = gps else { return false };
    let Some(n) = u16_at(tiff, gps) else { return false };
    let entries = gps + 2;
    if entries + n as usize * 12 + 4 > tiff.len() {
        return false;
    }
    for i in 0..n as usize {
        let e = entries + i * 12;
        let (Some(typ), Some(count)) = (u16_at(tiff, e + 2), u32_at(tiff, e + 4)) else { continue };
        let size = type_size(typ).saturating_mul(count as usize);
        if size > 4
            && let Some(off) = u32_at(tiff, e + 8).map(|v| v as usize)
            && let Some(data) = tiff.get_mut(off..off.saturating_add(size))
        {
            data.fill(0);
        }
    }
    // No entries, no next IFD.
    tiff[gps..entries + n as usize * 12 + 4].fill(0);
    true
}

fn type_size(t: u16) -> usize {
    match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => 0,
    }
}

/// BLAKE3 and length of the stripped variant of a JPEG read from `r`.
pub fn hash_stripped(mut r: impl Read) -> std::io::Result<([u8; 32], u64)> {
    let mut head = Vec::with_capacity(HEAD);
    (&mut r).take(HEAD as u64).read_to_end(&mut head)?;
    strip_jpeg_head(&mut head);
    let mut h = blake3::Hasher::new();
    h.update(&head);
    let mut total = head.len() as u64;
    let mut buf = vec![0u8; 64 * 1024];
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG head with an EXIF block: IFD0 holds Orientation and the GPS IFD pointer; the GPS
    /// IFD holds a latitude ref (inline) and a latitude (3 rationals, stored out of line).
    fn jpeg(le: bool) -> Vec<u8> {
        let w16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let w32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut t = Vec::new();
        t.extend_from_slice(if le { b"II" } else { b"MM" });
        t.extend_from_slice(&w16(42));
        t.extend_from_slice(&w32(8)); // IFD0 at 8
        // IFD0: 2 entries
        t.extend_from_slice(&w16(2));
        t.extend_from_slice(&w16(0x0112)); // Orientation, SHORT, 1, value 6
        t.extend_from_slice(&w16(3));
        t.extend_from_slice(&w32(1));
        t.extend_from_slice(&w16(6));
        t.extend_from_slice(&[0, 0]);
        let gps_off = 8 + 2 + 2 * 12 + 4;
        t.extend_from_slice(&w16(GPS_IFD_TAG));
        t.extend_from_slice(&w16(4));
        t.extend_from_slice(&w32(1));
        t.extend_from_slice(&w32(gps_off as u32));
        t.extend_from_slice(&w32(0)); // no IFD1
        assert_eq!(t.len(), gps_off);
        // GPS IFD: 2 entries
        let data_off = gps_off + 2 + 2 * 12 + 4;
        t.extend_from_slice(&w16(2));
        t.extend_from_slice(&w16(1)); // GPSLatitudeRef, ASCII, 2, "N\0"
        t.extend_from_slice(&w16(2));
        t.extend_from_slice(&w32(2));
        t.extend_from_slice(b"N\0\0\0");
        t.extend_from_slice(&w16(2)); // GPSLatitude, RATIONAL, 3 → 24 bytes out of line
        t.extend_from_slice(&w16(5));
        t.extend_from_slice(&w32(3));
        t.extend_from_slice(&w32(data_off as u32));
        t.extend_from_slice(&w32(0));
        for v in [52u32, 1, 31, 1, 1234, 100] {
            t.extend_from_slice(&w32(v));
        }
        let mut seg = b"Exif\0\0".to_vec();
        seg.extend_from_slice(&t);
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2]; // a tiny APP0 first
        j.extend_from_slice(&[0xFF, 0xE1]);
        j.extend_from_slice(&((seg.len() + 2) as u16).to_be_bytes());
        j.extend_from_slice(&seg);
        j.extend_from_slice(&[0xFF, 0xDA, 0, 2, 0x11, 0x22, 0x33, 0xFF, 0xD9]);
        j
    }

    #[test]
    fn strips_gps_in_place_both_byte_orders() {
        for le in [true, false] {
            let orig = jpeg(le);
            let mut j = orig.clone();
            assert!(strip_jpeg_head(&mut j));
            assert_eq!(j.len(), orig.len());
            let w = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            // The latitude (52) and the "N" are gone; orientation (6) and the image data stay.
            assert!(!j.windows(4).any(|x| x == w(52)), "latitude left (le={le})");
            assert!(!j.windows(2).any(|x| x == b"N\0"), "latitude ref left");
            assert!(j.windows(2).any(|x| x == if le { [6, 0] } else { [0, 6] }), "orientation kept");
            assert!(j.ends_with(&[0x11, 0x22, 0x33, 0xFF, 0xD9]));
            // Stripping again changes nothing and still reports a (now empty) GPS IFD.
            let once = j.clone();
            strip_jpeg_head(&mut j);
            assert_eq!(j, once);
        }
    }

    #[test]
    fn leaves_other_data_alone() {
        for mut junk in [vec![], vec![0xFF, 0xD8], b"not a jpeg at all".to_vec(), vec![0xFF, 0xD8, 0xFF, 0xDA, 0, 2]] {
            let before = junk.clone();
            assert!(!strip_jpeg_head(&mut junk));
            assert_eq!(junk, before);
        }
        // A truncated EXIF segment is left alone instead of read past its end.
        let mut j = jpeg(true);
        j.truncate(40);
        let before = j.clone();
        assert!(!strip_jpeg_head(&mut j));
        assert_eq!(j, before);
    }

    #[test]
    fn hash_matches_the_stripped_bytes() {
        let mut j = jpeg(true);
        j.extend(std::iter::repeat_n(7u8, 300_000)); // longer than HEAD
        let (h, n) = hash_stripped(&j[..]).unwrap();
        let mut s = j.clone();
        strip_jpeg_head(&mut s[..HEAD]);
        assert_eq!((h, n), (*blake3::hash(&s).as_bytes(), j.len() as u64));
    }
}
