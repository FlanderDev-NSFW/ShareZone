//! The app icon, drawn in code: the tray uses it, and the build script makes the Windows icon
//! file from it (this file is compiled into both).

/// The app icon, drawn: a teal disc with a white "share" glyph (three linked nodes). Amber
/// when something needs attention.
pub fn icon_rgba(size: u32, attention: bool) -> Vec<u8> {
    let s = size as f32;
    let bg = if attention { [0xc9, 0x7a, 0x00] } else { [0x2e, 0x7d, 0x6b] };
    let nodes = [(0.66, 0.28), (0.32, 0.5), (0.66, 0.72)];
    let seg = |px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // 3×3 supersampling for smooth edges.
            let (mut disc, mut glyph) = (0.0f32, 0.0f32);
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = (x as f32 + (sx as f32 + 0.5) / 3.0) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / 3.0) / s;
                    let in_disc = ((px - 0.5).powi(2) + (py - 0.5).powi(2)).sqrt() <= 0.48;
                    let near_node = nodes.iter().any(|(nx, ny)| ((px - nx).powi(2) + (py - ny).powi(2)).sqrt() <= 0.1);
                    let near_line = seg(px, py, nodes[1], nodes[0]) <= 0.035 || seg(px, py, nodes[1], nodes[2]) <= 0.035;
                    if in_disc {
                        disc += 1.0;
                        if near_node || near_line {
                            glyph += 1.0;
                        }
                    }
                }
            }
            let (a, g) = (disc / 9.0, if disc > 0.0 { glyph / disc } else { 0.0 });
            let mix = |c: u8| (c as f32 * (1.0 - g) + 255.0 * g).round() as u8;
            out.extend_from_slice(&[mix(bg[0]), mix(bg[1]), mix(bg[2]), (a * 255.0).round() as u8]);
        }
    }
    out
}
