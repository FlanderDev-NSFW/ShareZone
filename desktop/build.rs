//! Windows: the program's icon (drawn by `src/icon.rs`, like the tray's) and its version
//! details. GPUI adds the application manifest itself.

#[path = "src/icon.rs"]
mod icon;

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("sharezone.ico"), ico(&[16, 20, 24, 32, 40, 48, 64, 256])).unwrap();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = format!("{},0", version.replace('.', ","));
    // GPUI's window class looks for icon 1.
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "sharezone.ico"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "ShareZone"
      VALUE "FileDescription", "ShareZone"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "sharezone"
      VALUE "OriginalFilename", "sharezone.exe"
      VALUE "ProductName", "ShareZone"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    std::fs::write(out.join("sharezone.rc"), rc).unwrap();
    embed_resource::compile_for(out.join("sharezone.rc"), ["sharezone"], embed_resource::ParamsIncludeDirs([&out])).manifest_required().unwrap();
}

/// An icon file with 32-bit bitmaps (bottom row first, then an unused mask).
fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&s| {
            let rgba = icon::icon_rgba(s, false);
            let mut b = Vec::new();
            for v in [40, s, s * 2] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&32u16.to_le_bytes());
            b.extend_from_slice(&[0; 24]);
            for row in rgba.chunks_exact(s as usize * 4).rev() {
                b.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
            }
            b.resize(b.len() + (s.div_ceil(32) * 4 * s) as usize, 0);
            b
        })
        .collect();
    let mut out = Vec::new();
    for v in [0u16, 1, sizes.len() as u16] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&s, img) in sizes.iter().zip(&images) {
        let edge = if s >= 256 { 0 } else { s as u8 };
        out.extend_from_slice(&[edge, edge, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    images.iter().for_each(|i| out.extend_from_slice(i));
    out
}
