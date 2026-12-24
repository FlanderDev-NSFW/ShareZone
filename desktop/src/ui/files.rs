//! The files of a zone (DESIGN.md §12.3): the list, and the gallery that opens over it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, PinchEvent, Pixels,
    Point, RenderImage, ScrollDelta, ScrollEvent, SharedString, Stateful, Window, div, img, point, prelude::*, px, relative,
};
use sharezone_core::meta::{EntryKind, EntryMeta};
use sharezone_core::transfer::{Direction, Phase};
use sharezone_core::CachedEntry;
use sharezone_desktop::engine::thumbs;
use sharezone_proto::EntryId;

use super::theme::{self, *};
use super::{Root, ago, button, label};

/// Rows shown at first, and added by "Show more".
pub const PAGE: usize = 100;
/// Longest side of a picture in the gallery: sharp on a 4K screen and when zoomed in a bit,
/// at up to ~28 MB of graphics memory each (three are kept).
const VIEW_EDGE: u32 = 3072;
const MAX_ZOOM: f32 = 8.;
/// How far a drag or a touchpad swipe goes before it turns the page.
const SWIPE: f32 = 80.;

const TOP: f32 = 56.;
const BOTTOM: f32 = 132.;
const INFO: f32 = 300.;

pub struct Gallery {
    entry: EntryId,
    /// Where it was, for when the entry disappears.
    index: usize,
    info: bool,
    /// 1 = fits the window.
    zoom: f32,
    pan: Point<Pixels>,
    /// Mouse position of the last drag step.
    drag: Option<Point<Pixels>>,
    swipe: f32,
    /// A touchpad goes on scrolling after a swipe: the rest of that movement is ignored.
    turned: Option<Instant>,
}

/// The file itself, decoded for the gallery.
pub enum View {
    Loading,
    Ready(Arc<RenderImage>),
    /// Not something that can be shown here.
    None,
}

pub fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} kB", b / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

fn kind_text(m: &EntryMeta) -> String {
    match m.kind {
        EntryKind::Photo => "Photo".into(),
        EntryKind::Video => "Video".into(),
        EntryKind::Screenshot => "Screenshot".into(),
        EntryKind::ScreenRecording => "Screen recording".into(),
        _ => match m.name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && (1..=5).contains(&ext.chars().count()) => format!("{} file", ext.to_uppercase()),
            _ => "File".into(),
        },
    }
}

fn left_text(expires_at: i64) -> String {
    let h = (expires_at - sharezone_core::store::now_ms()).max(0) / 3_600_000;
    match h {
        0 => "expires within the hour".into(),
        1..48 => format!("expires in {h} h"),
        _ => format!("expires in {} days", h / 24),
    }
}

fn date_text(ms: i64) -> String {
    let zone = jiff::tz::TimeZone::system();
    jiff::Timestamp::from_millisecond(ms).map(|t| t.to_zoned(zone).strftime("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

/// The index after moving by `by` in a list of `len`, stopping at the ends.
fn step(index: usize, by: isize, len: usize) -> usize {
    index.saturating_add_signed(by).min(len.saturating_sub(1))
}

/// How far a picture `size` big can be moved in a `stage` before its edge comes into view.
fn clamp_pan(pan: Point<Pixels>, size: (f32, f32), stage: (f32, f32)) -> Point<Pixels> {
    let room = |s: f32, st: f32| ((s - st) / 2.).max(0.);
    let (x, y) = (room(size.0, stage.0), room(size.1, stage.1));
    point(pan.x.clamp(px(-x), px(x)), pan.y.clamp(px(-y), px(y)))
}

impl Root {
    fn visible(&self) -> impl Iterator<Item = &CachedEntry> {
        self.entries.iter().filter(|e| e.problem.is_none() && e.meta.is_some())
    }

    fn from_text(&self, e: &CachedEntry) -> String {
        if self.engine.as_ref().is_some_and(|x| x.core.device_id() == e.source_device) {
            return "this computer".into();
        }
        self.device_names.get(&e.source_device).filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| "another device".into())
    }

    fn mine(&self, e: &CachedEntry) -> bool {
        self.engine.as_ref().is_some_and(|x| x.core.device_id() == e.source_device)
    }

    /// What can be done with a file right now: download, stop, open, try again.
    fn entry_buttons(&self, place: &str, e: &CachedEntry, cx: &mut Context<Self>) -> Div {
        let (zone, entry) = (e.zone_id, e.entry_id);
        let row = div().flex().items_center().gap_2().flex_shrink_0();
        let id = |what: &str| SharedString::from(format!("{place}-{what}-{entry}"));
        if let Some(path) = self.local.get(&entry) {
            let (open, show) = (path.clone(), path.clone());
            return row
                .child(button(id("open"), "Open", false).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_with_system(&open))))
                .child(button(id("show"), "Show in folder", false).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.reveal_path(&show))));
        }
        if self.mine(e) {
            return row.child(label("no longer on this computer"));
        }
        let t = self.transfers.iter().filter(|t| t.entry_id == entry && t.direction == Direction::Receive).max_by_key(|t| t.updated_at);
        match t.map(|t| (&t.phase, t)) {
            Some((phase @ (Phase::Requesting | Phase::Waiting(_) | Phase::Transferring), t)) => {
                let (text, part) = match phase {
                    Phase::Waiting(w) => (w.clone(), None),
                    Phase::Transferring if t.total > 0 => (format!("{} of {}", size_text(t.done), size_text(t.total)), Some(t.done as f32 / t.total as f32)),
                    _ => ("Asking the other device…".into(), None),
                };
                let request = t.request_id;
                row.child(
                    div().w(px(150.)).flex().flex_col().gap_1().child(label(text)).when_some(part, |d, p| {
                        d.child(div().h(px(4.)).w_full().rounded(px(2.)).bg(rgb(BORDER)).child(div().h_full().w(relative(p.clamp(0., 1.))).rounded(px(2.)).bg(rgb(ACCENT_FILL))))
                    }),
                )
                .child(button(id("stop"), "Stop", false).on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                    if let Some(e) = &this.engine {
                        e.cancel_transfer(request);
                    }
                })))
            }
            Some((Phase::Failed(why), _)) if why != "cancelled" => row
                .child(div().text_xs().text_color(rgb(ERROR)).child("Failed"))
                .child(button(id("get"), "Try again", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.download(zone, entry, cx)))),
            _ => row.child(button(id("get"), "Download", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.download(zone, entry, cx)))),
        }
    }

    pub(super) fn render_files(&self, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap_2();
        let total = self.visible().count();
        for e in self.visible().take(self.shown) {
            let meta = e.meta.as_ref().expect("filtered");
            let entry = e.entry_id;
            let picture = div().size(px(72.)).flex_shrink_0().rounded_md().overflow_hidden().map(|d| match self.thumbs.get(&entry) {
                Some(i) => d.child(img(i.clone()).size_full().aspect_square().rounded_md().object_fit(ObjectFit::Cover)),
                None => d.bg(rgb(BLANK)).flex().items_center().justify_center().text_xs().text_color(rgb(MUTED)).child(kind_text(meta)),
            });
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_2()
                    .pr_3()
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_lg()
                    .child(
                        div()
                            .id(SharedString::from(format!("view-{entry}")))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_gallery(entry, window, cx)))
                            .child(picture)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).overflow_hidden().text_ellipsis().whitespace_nowrap().child(meta.name.clone()))
                                    .child(label(format!("{} · {} · {}", kind_text(meta), size_text(meta.size), date_text(meta.taken_at.unwrap_or(e.created_at)))))
                                    .child(label(format!("From {} · {} · {}", self.from_text(e), ago(e.created_at), left_text(e.expires_at)))),
                            ),
                    )
                    .child(self.entry_buttons("row", e, cx)),
            );
        }
        list.when(total > self.shown, |d| {
            d.child(div().flex().justify_center().child(button("show-more", format!("Show more ({} left)", total - self.shown), false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.shown += PAGE;
                cx.notify();
            }))))
        })
    }

    // ------------------------------------------------------------------------- gallery

    fn open_gallery(&mut self, entry: EntryId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.visible().position(|e| e.entry_id == entry) else { return };
        let info = self.gallery.as_ref().is_some_and(|g| g.info);
        self.gallery = Some(Gallery { entry, index, info, zoom: 1., pan: Point::default(), drag: None, swipe: 0., turned: None });
        window.focus(&self.gallery_focus, cx);
        cx.notify();
    }

    pub fn close_gallery(&mut self, cx: &mut Context<Self>) {
        self.gallery = None;
        for (_, v) in std::mem::take(&mut self.views) {
            if let View::Ready(i) = v {
                cx.drop_image(i, None);
            }
        }
        cx.notify();
    }

    fn turn(&mut self, by: isize, cx: &mut Context<Self>) {
        let ids: Vec<EntryId> = self.visible().map(|e| e.entry_id).collect();
        let Some(g) = &mut self.gallery else { return };
        let i = step(g.index, by, ids.len());
        g.pan = Point::default();
        g.drag = None;
        if i != g.index {
            g.index = i;
            g.entry = ids[i];
            g.zoom = 1.;
        }
        cx.notify();
    }

    fn zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let Some(g) = &mut self.gallery else { return };
        let z = zoom.clamp(1., MAX_ZOOM);
        g.pan = if z == 1. { Point::default() } else { point(g.pan.x * (z / g.zoom), g.pan.y * (z / g.zoom)) };
        g.zoom = z;
        cx.notify();
    }

    /// Follow the list: an entry can expire or be withdrawn while it's open.
    fn follow_list(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<EntryId> = self.visible().map(|e| e.entry_id).collect();
        let Some(g) = &mut self.gallery else { return };
        match ids.iter().position(|i| *i == g.entry) {
            Some(i) => g.index = i,
            None if ids.is_empty() => self.close_gallery(cx),
            None => {
                g.index = g.index.min(ids.len() - 1);
                g.entry = ids[g.index];
                (g.zoom, g.pan) = (1., Point::default());
            }
        }
    }

    /// Decode the open file and its neighbors, if they are on this computer; forget the rest.
    fn load_views(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.gallery.as_ref().map(|g| g.index) else { return };
        let near: Vec<(EntryId, String)> = self
            .visible()
            .enumerate()
            .filter(|(i, _)| i.abs_diff(index) <= 1)
            .map(|(_, e)| (e.entry_id, e.meta.as_ref().map(|m| m.mime.clone()).unwrap_or_default()))
            .collect();
        let far: Vec<EntryId> = self.views.keys().filter(|k| !near.iter().any(|(n, _)| n == *k)).copied().collect();
        for k in far {
            if let Some(View::Ready(i)) = self.views.remove(&k) {
                cx.drop_image(i, None);
            }
        }
        for (entry, mime) in near {
            let Some(path) = self.local.get(&entry).cloned().filter(|_| !self.views.contains_key(&entry)) else { continue };
            if !mime.starts_with("image/") && !mime.starts_with("video/") {
                continue;
            }
            self.views.insert(entry, View::Loading);
            let task = cx.background_executor().spawn(async move {
                let mut v = thumbs::view(&path, &mime, VIEW_EDGE)?;
                for p in v.chunks_exact_mut(4) {
                    p.swap(0, 2); // GPUI wants BGRA
                }
                Some(Arc::new(RenderImage::new(vec![image::Frame::new(v)])))
            });
            cx.spawn(async move |this, cx| {
                let view = task.await;
                let _ = this.update(cx, |this, cx| {
                    // Closed or turned away meanwhile: it was never drawn, just let it go.
                    if let Some(v) = this.views.get_mut(&entry) {
                        *v = view.map_or(View::None, View::Ready);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn gallery_key(&mut self, k: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = &self.gallery else { return };
        let (zoom, entry) = (g.zoom, g.entry);
        let m = &k.keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        match k.keystroke.key.as_str() {
            "escape" if zoom > 1. => self.zoom(1., cx),
            "escape" => self.close_gallery(cx),
            "left" | "pageup" => self.turn(-1, cx),
            "right" | "pagedown" | "space" => self.turn(1, cx),
            "home" => self.turn(isize::MIN, cx),
            "end" => self.turn(isize::MAX, cx),
            "+" | "=" => self.zoom(zoom * 1.5, cx),
            "-" => self.zoom(zoom / 1.5, cx),
            "0" => self.zoom(1., cx),
            "i" => self.toggle_info(cx),
            "enter" | "d" if !k.is_held => {
                let e = self.visible().find(|e| e.entry_id == entry).cloned();
                match (self.local.get(&entry), e) {
                    (Some(p), _) if k.keystroke.key == "enter" => cx.open_with_system(p),
                    (None, Some(e)) if !self.mine(&e) && !self.receiving(&entry) => self.download(e.zone_id, entry, cx),
                    _ => {}
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn receiving(&self, entry: &EntryId) -> bool {
        self.transfers.iter().any(|t| {
            t.entry_id == *entry && t.direction == Direction::Receive && matches!(t.phase, Phase::Requesting | Phase::Waiting(_) | Phase::Transferring)
        })
    }

    fn toggle_info(&mut self, cx: &mut Context<Self>) {
        if let Some(g) = &mut self.gallery {
            g.info = !g.info;
        }
        cx.notify();
    }

    fn gallery_scroll(&mut self, s: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = &mut self.gallery else { return };
        cx.stop_propagation();
        let (delta, wheel) = match s.delta {
            ScrollDelta::Lines(l) => (point(px(l.x * 40.), px(l.y * 40.)), true),
            ScrollDelta::Pixels(p) => (p, false),
        };
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if s.modifiers.control {
            let z = g.zoom * (1. + dy / 200.).clamp(0.5, 2.);
            return self.zoom(z, cx);
        }
        if g.zoom > 1. {
            g.pan += delta;
            return cx.notify();
        }
        let along = if dx.abs() > dy.abs() { dx } else if wheel { dy } else { return };
        // One page per movement; a pause ends it.
        let quiet = Duration::from_millis(if wheel { 80 } else { 250 });
        if let Some(t) = g.turned
            && t.elapsed() < quiet
        {
            if !wheel {
                g.turned = Some(Instant::now());
            }
            return;
        }
        g.swipe = if g.swipe.signum() == along.signum() { g.swipe + along } else { along };
        if wheel || g.swipe.abs() >= SWIPE {
            let by = if g.swipe > 0. { -1 } else { 1 };
            g.swipe = 0.;
            g.turned = Some(Instant::now());
            self.turn(by, cx);
        }
    }

    fn gallery_mouse_down(&mut self, m: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = &mut self.gallery else { return };
        if m.click_count == 2 {
            let z = if g.zoom > 1. { 1. } else { 2.5 };
            g.drag = None;
            return self.zoom(z, cx);
        }
        g.drag = Some(m.position);
    }

    fn gallery_mouse_move(&mut self, m: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = &mut self.gallery else { return };
        let Some(from) = g.drag else { return };
        if m.pressed_button != Some(MouseButton::Left) {
            return self.gallery_mouse_up(cx); // let go outside the window
        }
        let d = m.position - from;
        g.pan += if g.zoom > 1. { d } else { point(d.x, px(0.)) };
        g.drag = Some(m.position);
        cx.notify();
    }

    fn gallery_mouse_up(&mut self, cx: &mut Context<Self>) {
        let Some(g) = &mut self.gallery else { return };
        if g.drag.take().is_none() || g.zoom > 1. {
            return;
        }
        let x = f32::from(g.pan.x);
        self.turn(if x >= SWIPE { -1 } else if x <= -SWIPE { 1 } else { 0 }, cx);
    }

    /// The gallery is dark in both themes: nothing competes with the picture.
    pub(super) fn render_gallery(&mut self, banner: Option<Stateful<Div>>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.follow_list(cx);
        self.load_views(cx);
        self.gallery.as_ref()?;
        let was = theme::set_dark(true);
        let el = self.gallery_element(banner, window, cx);
        theme::set_dark(was);
        el
    }

    fn gallery_element(&mut self, banner: Option<Stateful<Div>>, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let win = window.viewport_size();
        let g = self.gallery.as_mut()?;
        let (entry, index, info, zoom) = (g.entry, g.index, g.info, g.zoom);
        let stage = ((f32::from(win.width) - if info { INFO } else { 0. }).max(50.), (f32::from(win.height) - TOP - BOTTOM).max(50.));

        // Picture: the file itself, or its small preview until it is here.
        let fit = |w: f32, h: f32, most: f32| {
            let k = (stage.0 / w).min(stage.1 / h).min(most);
            (w * k * zoom, h * k * zoom)
        };
        let scale = window.scale_factor();
        let view = self.views.get(&entry);
        let (size, picture): ((f32, f32), Option<AnyElement>) = match (view, self.thumbs.get(&entry)) {
            (Some(View::Ready(i)), _) => {
                let s = i.size(0);
                let size = fit(i32::from(s.width) as f32 / scale, i32::from(s.height) as f32 / scale, 1.);
                (size, Some(img(i.clone()).size_full().into_any_element()))
            }
            (v, Some(t)) => {
                let side = if matches!(v, Some(View::Loading)) { f32::MAX } else { 520. };
                let size = (stage.0.min(side) * zoom, stage.1.min(side) * zoom);
                // Without a ratio, GPUI takes the picture's own and lets it grow out of the box.
                (size, Some(img(t.clone()).size_full().aspect_ratio(size.0 / size.1).object_fit(ObjectFit::Contain).into_any_element()))
            }
            _ => ((stage.0.min(320.), stage.1.min(240.)), None),
        };
        let g = self.gallery.as_mut()?;
        if zoom > 1. {
            g.pan = clamp_pan(g.pan, size, stage);
        }
        let pan = g.pan;

        let e = self.visible().nth(index)?.clone();
        let meta = e.meta.clone()?;
        let total = self.visible().count();
        let is_video = meta.mime.starts_with("video/");
        let hint = match (self.views.get(&entry), self.local.contains_key(&entry)) {
            (Some(View::Loading), _) => Some("Loading…"),
            (Some(View::Ready(_)), _) if is_video => Some("A frame of the video. Open plays it."),
            (Some(View::Ready(_)), _) => None,
            (_, true) => Some("Can't be shown here. Open uses the app for this kind of file."),
            _ if picture.is_some() => Some("Small preview. Download the file to see it in full."),
            _ => Some("No preview. Download the file to open it."),
        };

        let corner = |id: &'static str, text: &'static str| {
            div().id(id).px_3().py_1p5().rounded_md().text_sm().cursor_pointer().text_color(rgb(TEXT)).hover(|s| s.bg(rgb(HOVER))).child(text)
        };
        let top = div()
            .h(px(TOP))
            .flex_shrink_0()
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).overflow_hidden().text_ellipsis().whitespace_nowrap().child(meta.name.clone()))
                    .child(label(format!("{} of {total} · {} · {}", index + 1, kind_text(&meta), size_text(meta.size)))),
            )
            .when(zoom > 1., |d| {
                d.child(corner("g-fit", "Fit").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom(1., cx)))).child(label(format!("{:.0} %", zoom * 100.)))
            })
            .child(corner("g-out", "−").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.zoom(zoom / 1.5, cx))))
            .child(corner("g-in", "+").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.zoom(zoom * 1.5, cx))))
            .child(corner("g-info", if info { "Hide info" } else { "Info" }).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_info(cx))))
            .child(corner("g-close", "✕").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_gallery(cx))));

        let arrow = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .absolute()
                .top(px(stage.1 / 2. - 24.))
                .size(px(48.))
                .rounded(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .text_2xl()
                .cursor_pointer()
                .bg(gpui::rgba(0x24282dcc))
                .hover(|s| s.bg(rgb(HOVER)))
                // Not the start of a drag.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(text)
        };
        let body = div()
            .id("g-stage")
            .relative()
            .w(px(stage.0))
            .h(px(stage.1))
            .flex_shrink_0()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::gallery_mouse_down))
            .on_mouse_move(cx.listener(Self::gallery_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.gallery_mouse_up(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.gallery_mouse_up(cx)))
            .on_scroll(cx.listener(Self::gallery_scroll))
            .on_pinch(cx.listener(|this, p: &PinchEvent, _, cx| {
                if let Some(z) = this.gallery.as_ref().map(|g| g.zoom * (1. + p.delta)) {
                    this.zoom(z, cx);
                }
            }))
            .child(
                div()
                    .absolute()
                    .left(px((stage.0 - size.0) / 2.) + pan.x)
                    .top(px((stage.1 - size.1) / 2.) + pan.y)
                    .w(px(size.0))
                    .h(px(size.1))
                    .map(|d| match picture {
                        Some(p) => d.child(p),
                        None => d.rounded_lg().bg(rgb(BLANK)).flex().items_center().justify_center().text_lg().text_color(rgb(MUTED)).child(kind_text(&meta)),
                    }),
            )
            .when(index > 0, |d| d.child(arrow("g-prev", "‹").left_4().on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.turn(-1, cx)))))
            .when(index + 1 < total, |d| d.child(arrow("g-next", "›").right_4().on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.turn(1, cx)))));

        // The files around this one.
        let fits = ((stage.0 / 60.) as usize).clamp(3, 21);
        let first = index.saturating_sub(fits / 2).min(total.saturating_sub(fits));
        let strip = div().flex().justify_center().gap_1().children(self.visible().skip(first).take(fits).map(|e| {
            let id = e.entry_id;
            div()
                .id(SharedString::from(format!("strip-{id}")))
                .size(px(52.))
                .flex_shrink_0()
                .rounded_md()
                .border_2()
                .border_color(if id == entry { rgb(ACCENT) } else { gpui::rgba(0x00000000) })
                .overflow_hidden()
                .cursor_pointer()
                .bg(rgb(BLANK))
                .map(|d| match self.thumbs.get(&id) {
                    Some(i) => d.child(img(i.clone()).size_full().aspect_square().object_fit(ObjectFit::Cover)),
                    None => d.flex().items_center().justify_center().text_center().text_xs().text_color(rgb(MUTED)).children(e.meta.as_ref().map(kind_text)),
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_gallery(id, window, cx)))
        }));
        let bottom = div()
            .h(px(BOTTOM))
            .flex_shrink_0()
            .px_4()
            .flex()
            .flex_col()
            .justify_center()
            .gap_2()
            .child(div().flex().items_center().gap_3().child(div().flex_1().min_w_0().children(hint.map(label))).child(self.entry_buttons("gallery", &e, cx)))
            .child(strip);

        let side = info.then(|| {
            let line = |k: &'static str, v: String| div().flex().flex_col().gap_0p5().child(label(k)).child(div().text_sm().child(v));
            div()
                .id("g-side")
                .w(px(INFO))
                .h(px(stage.1))
                .flex_shrink_0()
                .overflow_y_scroll()
                .p_4()
                .bg(rgb(CARD))
                .flex()
                .flex_col()
                .gap_3()
                .child(line("Name", meta.name.clone()))
                .child(line("Kind", format!("{} · {}", kind_text(&meta), meta.mime)))
                .child(line("Size", size_text(meta.size)))
                .when_some(meta.taken_at, |d, t| d.child(line("Taken", date_text(t))))
                .child(line("Shared", format!("{} ({}) from {}", date_text(e.created_at), ago(e.created_at), self.from_text(&e))))
                .child(line("Expires", date_text(e.expires_at)))
                .when_some(self.local.get(&entry), |d, p| d.child(line("On this computer", p.display().to_string())))
                .child(div().mt_2().child(label("Keys: ← → turn · + − 0 zoom · Enter open · D download · I info · Esc close")))
        });

        Some(
            div()
                .id("gallery")
                .track_focus(&self.gallery_focus)
                .on_key_down(cx.listener(Self::gallery_key))
                .occlude()
                .absolute()
                .inset_0()
                .bg(gpui::rgb(0x0c0d0f))
                .text_color(rgb(TEXT))
                .flex()
                .flex_col()
                .child(top)
                .child(div().flex().child(body).children(side))
                .child(bottom)
                .children(banner.map(|b| div().absolute().bottom(px(BOTTOM + 12.)).left_0().right_0().flex().justify_center().child(b)))
                .into_any_element(),
        )
    }
}

/// Where entries' files are on this computer: downloaded ones, and this computer's own.
pub fn local_paths(core: &sharezone_core::Core, entries: &[CachedEntry]) -> HashMap<EntryId, PathBuf> {
    let me = core.device_id();
    entries
        .iter()
        .filter_map(|e| {
            let found = if e.source_device == me { core.store().own_file(&e.entry_id) } else { core.store().download_path(&e.entry_id) };
            Some((e.entry_id, PathBuf::from(found.ok().flatten()?)))
        })
        .filter(|(_, p)| p.exists())
        .collect()
}

pub fn device_names(devices: Vec<sharezone_proto::ZoneDevice>) -> HashMap<String, String> {
    devices.into_iter().map(|d| (d.device.id, d.device.name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_stops_at_the_ends() {
        assert_eq!((step(0, -1, 3), step(0, 1, 3), step(2, 1, 3)), (0, 1, 2));
        assert_eq!((step(1, isize::MIN, 3), step(1, isize::MAX, 3), step(0, 1, 0)), (0, 2, 0));
    }

    #[test]
    fn panning_keeps_the_picture_in_view() {
        let p = clamp_pan(point(px(900.), px(-30.)), (1000., 300.), (600., 400.));
        assert_eq!((p.x, p.y), (px(200.), px(0.)), "wider than the stage: up to its edge; lower: stays centered");
    }

    #[test]
    fn dates_read_well() {
        let d = date_text(1_700_000_000_000); // 2023-11-14 22:13 UTC
        assert!((d.starts_with("2023-11-14 ") || d.starts_with("2023-11-15 ")) && d.len() == 16, "{d}");
        assert_eq!(date_text(i64::MAX), "", "nonsense from another device");
    }

    #[test]
    fn sizes_and_kinds_read_well() {
        assert_eq!((size_text(999), size_text(20_400), size_text(2_345_678)), ("999 B".into(), "20 kB".into(), "2.3 MB".into()));
        let m = |name: &str, kind| kind_text(&EntryMeta { name: name.into(), size: 1, mime: String::new(), kind, blake3: String::new(), taken_at: None });
        assert_eq!((m("a.pdf", EntryKind::Download), m("README", EntryKind::Other), m(".x", EntryKind::Other)), ("PDF file".into(), "File".into(), "File".into()));
    }
}
