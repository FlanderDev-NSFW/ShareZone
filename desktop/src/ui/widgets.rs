//! The parts every page is made of.

use std::sync::Arc;

use gpui::{App, ClickEvent, Context, Div, Entity, FontWeight, Image, ImageFormat, SharedString, Stateful, Window, div, prelude::*, px};

use super::Root;
use super::input::TextInput;
use super::theme::*;

/// Windows' own UI and monospace fonts.
#[cfg(windows)]
pub fn system_fonts() -> (SharedString, SharedString) {
    ("Segoe UI".into(), "Consolas".into())
}

/// The desktop's UI and monospace fonts (GNOME settings, else fontconfig): GPUI's own
/// ".SystemUIFont" alias doesn't resolve on Linux.
#[cfg(not(windows))]
pub fn system_fonts() -> (SharedString, SharedString) {
    let gsetting = |key: &str| {
        let out = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).output().ok()?;
        let v = String::from_utf8(out.stdout).ok()?;
        let v = v.trim().trim_matches('\'');
        // "Inter 10" → "Inter"; "Noto Sans Bold 11" keeps the family words only.
        let family: Vec<&str> = v.split_whitespace().take_while(|w| w.parse::<f32>().is_err() && !matches!(*w, "Bold" | "Italic" | "Medium" | "Light" | "Regular")).collect();
        (!family.is_empty()).then(|| family.join(" "))
    };
    let fc = |pattern: &str| {
        let out = std::process::Command::new("fc-match").args(["-f", "%{family[0]}", pattern]).output().ok()?;
        String::from_utf8(out.stdout).ok().filter(|s| !s.is_empty())
    };
    let ui = gsetting("font-name").or_else(|| fc("sans-serif")).unwrap_or_else(|| "DejaVu Sans".into());
    let mono = gsetting("monospace-font-name").or_else(|| fc("monospace")).unwrap_or_else(|| "DejaVu Sans Mono".into());
    (ui.into(), mono.into())
}

pub fn ago(ms: i64) -> String {
    let s = (sharezone_core::store::now_ms() - ms).max(0) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

pub fn image_of(bytes: &[u8]) -> Option<Arc<Image>> {
    let fmt = match bytes {
        [0xff, 0xd8, ..] => ImageFormat::Jpeg,
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageFormat::Webp,
        [b'G', b'I', b'F', ..] => ImageFormat::Gif,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(fmt, bytes.to_vec())))
}

pub fn qr_image(payload: &str) -> Option<Arc<Image>> {
    let code = qrcode::QrCode::new(payload.as_bytes()).ok()?;
    let (w, scale, quiet) = (code.width() as u32, 6u32, 4u32);
    let side = (w + 2 * quiet) * scale;
    let colors = code.to_colors();
    let img = image::GrayImage::from_fn(side, side, |x, y| {
        let (mx, my) = (x / scale, y / scale);
        let dark = mx >= quiet && my >= quiet && mx < w + quiet && my < w + quiet && colors[((my - quiet) * w + (mx - quiet)) as usize] == qrcode::Color::Dark;
        image::Luma([if dark { 0 } else { 255 }])
    });
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// A click that does something to the window's state.
pub fn click(cx: &Context<Root>, f: impl Fn(&mut Root, &mut Context<Root>) + 'static) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |this, _: &ClickEvent, _, cx| {
        f(this, cx);
        cx.notify();
    })
}

pub fn button(id: impl Into<SharedString>, label: impl Into<SharedString>, primary: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(gpui::ElementId::Name(id))
        .px_3()
        .py_1p5()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .flex_shrink_0()
        .when(primary, |d| d.bg(rgb(ACCENT_FILL)).text_color(rgb(ON_ACCENT)).hover(|s| s.bg(rgb(ACCENT_FILL_HOVER))))
        .when(!primary, |d| d.bg(rgb(CARD)).border_1().border_color(rgb(BORDER)).text_color(rgb(TEXT)).hover(|s| s.bg(rgb(HOVER))))
        .child(label.into())
}

pub fn card() -> Div {
    div().bg(rgb(CARD)).border_1().border_color(rgb(BORDER)).rounded_lg().p_4().flex().flex_col().gap_2()
}

pub fn label(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(rgb(MUTED)).child(text.into())
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(text.into())
}

pub fn toggle(id: impl Into<SharedString>, text: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(gpui::ElementId::Name(id))
        .flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .child(
            div()
                .flex_shrink_0()
                .w(px(36.))
                .h(px(20.))
                .rounded(px(10.))
                .p(px(2.))
                .flex()
                .when(on, |d| d.bg(rgb(ACCENT_FILL)).justify_end())
                .when(!on, |d| d.bg(rgb(TOGGLE_OFF)))
                .child(div().w(px(16.)).h(px(16.)).rounded(px(8.)).bg(rgb(ON_ACCENT))),
        )
        .child(div().flex_1().min_w_0().text_sm().text_color(rgb(TEXT)).child(text.into()))
}

/// A line of the health strip: ok (green), warning (amber).
pub fn health(ok: bool, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .child(div().w(px(8.)).h(px(8.)).rounded(px(4.)).flex_shrink_0().bg(rgb(if ok { ACCENT } else { WARN })))
        .child(div().text_color(rgb(if ok { TEXT } else { WARN })).child(text.into()))
}

pub fn field(name: &str, input: &Entity<TextInput>) -> Div {
    div().flex().flex_col().gap_1().child(label(name.to_string())).child(input.clone())
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}

/// One of several things to choose from.
pub fn tab(id: impl Into<SharedString>, text: impl Into<SharedString>, active: bool) -> Stateful<Div> {
    div()
        .id(gpui::ElementId::Name(id.into()))
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(ACCENT_SOFT)).text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD))
        .when(!active, |d| d.text_color(rgb(MUTED)).hover(|s| s.bg(rgb(HOVER))))
        .child(text.into())
}

/// Buttons and short texts next to each other.
pub fn row() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

pub fn files(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}
