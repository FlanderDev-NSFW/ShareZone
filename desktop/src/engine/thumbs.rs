//! Thumbnails: 256 px on the long side, EXIF orientation applied, JPEG at falling quality until
//! it fits 20 KB (DESIGN.md §12.2). JPEG rather than WebP: the `image` crate only encodes
//! lossless WebP, which can't get photos that small; every client decodes JPEG.

use std::io::Cursor;
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::platform::{self, helper};

const EDGE: u32 = 256;
const MAX_BYTES: usize = 20 * 1024;

pub fn make(path: &Path, mime: &str) -> Option<Vec<u8>> {
    let img = if mime.starts_with("image/") { decode(path).or_else(|| external(path)) } else if mime.starts_with("video/") { external(path) } else { None }?;
    encode(&img.thumbnail(EDGE, EDGE))
}

fn decode(path: &Path) -> Option<DynamicImage> {
    let mut dec = ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = dec.orientation().ok();
    let mut img = DynamicImage::from_decoder(dec).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Some(img)
}

/// HEIC/AVIF and videos: what the system itself can preview (Windows), else `ffmpegthumbnailer`
/// or `ffmpeg` if installed.
fn external(path: &Path) -> Option<DynamicImage> {
    if let Some(img) = platform::system_thumbnail(path, EDGE) {
        return Some(img);
    }
    let out = tempfile_path()?;
    let ok = helper("ffmpegthumbnailer")
        .args(["-s", "256", "-q", "8", "-c", "jpeg", "-i"])
        .arg(path)
        .arg("-o")
        .arg(&out)
        .output()
        .is_ok_and(|o| o.status.success())
        || helper("ffmpeg")
            .args(["-loglevel", "error", "-y", "-ss", "1", "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", "scale=256:256:force_original_aspect_ratio=decrease"])
            .arg(&out)
            .output()
            .is_ok_and(|o| o.status.success());
    let img = ok.then(|| image::open(&out).ok()).flatten();
    let _ = std::fs::remove_file(&out);
    img
}

fn tempfile_path() -> Option<std::path::PathBuf> {
    let mut r = [0u8; 8];
    getrandom::fill(&mut r).ok()?;
    Some(std::env::temp_dir().join(format!("sharezone-thumb-{:016x}.jpg", u64::from_le_bytes(r))))
}

fn encode(img: &DynamicImage) -> Option<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut last = None;
    for q in [80, 65, 50, 35, 25] {
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(Cursor::new(&mut buf), q).encode_image(&rgb).ok()?;
        if buf.len() <= MAX_BYTES {
            return Some(buf);
        }
        last = Some(buf);
    }
    last.filter(|b| b.len() <= 60 * 1024) // still under the server's cap after encryption
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_thumbnail_is_small_jpeg() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("big.png");
        let img = image::RgbImage::from_fn(1600, 1200, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8]));
        img.save(&p).unwrap();
        let t = make(&p, "image/png").unwrap();
        assert!(t.len() <= MAX_BYTES, "{} bytes", t.len());
        let back = image::load_from_memory(&t).unwrap();
        assert_eq!((back.width(), back.height()), (256, 192));
        assert!(make(&p, "text/plain").is_none());
    }
}
