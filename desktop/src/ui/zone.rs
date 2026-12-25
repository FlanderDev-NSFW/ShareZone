//! The page of a zone: its files, people and settings.

use gpui::{AnyElement, Context, Div, ExternalPaths, div, prelude::*, px};
use sharezone_accountless::hub::ZoneView;
use sharezone_accountless::join::Kind;
use sharezone_accountless::zone::Person;
use sharezone_desktop::engine::Cmd;
use sharezone_proto::{ZoneId, ZoneRole};

use super::input::Submit;
use super::theme::*;
use super::widgets::*;
use super::{Panel, Root, Sure};

pub fn people_text(n: usize) -> String {
    if n == 1 { "only you".into() } else { format!("{n} people") }
}

fn days_text(d: u32) -> String {
    if d == 1 { "1 day".into() } else { format!("{d} days") }
}

fn role_text(r: ZoneRole) -> &'static str {
    match r {
        ZoneRole::Owner => "owner",
        ZoneRole::Member => "member",
        ZoneRole::Viewer => "can only look",
    }
}

fn names(all: &[String]) -> String {
    match all {
        [] => String::new(),
        [a] => a.clone(),
        [most @ .., last] => format!("{} or {last}", most.join(", ")),
    }
}

impl Root {
    fn rename_zone(&mut self, zone: ZoneId, cx: &mut Context<Self>) {
        let name = self.in_rename.read(cx).text().trim().to_string();
        if !name.is_empty() {
            self.ask(cx, |hub| async move { hub.change_settings(&zone, |s| s.name = name).await }, |this, _, cx| this.in_rename.update(cx, |i, cx| i.set_text("", cx)));
        }
    }

    pub(super) fn render_zone(&mut self, zone: ZoneId, cx: &mut Context<Self>) -> AnyElement {
        let Some(z) = self.zone(&zone).cloned() else {
            return label("This zone is gone.").into_any_element();
        };
        let can_post = z.can_share();
        let about = if z.is_in {
            format!("{} · {} · files stay listed for {}", people_text(z.people.len()), match z.role {
                Some(ZoneRole::Owner) => "you're an owner",
                Some(ZoneRole::Member) => "you're a member",
                _ => "you can look, but not share",
            }, days_text(z.settings.days))
        } else if z.leaving {
            "You have left".into()
        } else {
            "You're no longer in this zone".into()
        };
        let mut col = div().flex().flex_col().gap_4();
        let mut header = row().child(div().flex_1().min_w(px(200.)).child(heading(z.settings.name.clone())).child(label(about)));
        if can_post {
            header = header.child(button("add-files", "Add files…", true).on_click(click(cx, move |this, cx| this.pick_files(zone, cx))));
        }
        if z.is_in {
            for (p, id, text) in [(Panel::Invite, "invite", "Invite"), (Panel::People, "people", "People"), (Panel::Settings, "zone-settings", "Settings")] {
                header = header.child(tab(id, text, self.panel == Some(p)).on_click(click(cx, move |this, _| {
                    this.sure = None;
                    this.panel = if this.panel == Some(p) { None } else { Some(p) };
                })));
            }
        }
        col = col.child(header);
        if !z.is_in {
            let text = if z.leaving {
                "The others hear of it as soon as the server can be reached. Then the zone disappears from here."
            } else {
                "Someone removed you or this computer. Files you downloaded are still in your folder."
            };
            return col
                .child(card().child(div().text_sm().child(text)).child(row().child(button("forget", "Remove from this list", false).on_click(click(cx, move |this, cx| {
                    this.ask(cx, |hub| async move { hub.forget(&zone).await }, |_, _, _| {})
                })))))
                .into_any_element();
        }
        if let Some(p) = self.panel {
            col = col.child(match p {
                Panel::Invite => self.invite_panel(&z, cx),
                Panel::People => self.people_panel(&z, cx),
                Panel::Settings => self.settings_panel(&z, cx),
            });
        }
        if self.files.is_empty() {
            col = col.child(label(match (can_post, z.people.len()) {
                (true, 1) => "Nothing here yet, and nobody else either. Choose “Invite” to add people or your other devices. Drop files here to share them.",
                (true, _) => "Nothing here yet. New photos, videos, screenshots and downloads from everyone's devices show up here. Drop files here to share them.",
                _ => "Nothing here yet.",
            }));
        }
        col.child(self.render_files(cx))
            .when(can_post, |d| {
                d.on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| this.share(zone, paths.paths().to_vec(), cx)))
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(rgb(ACCENT_SOFT)))
            })
            .into_any_element()
    }

    fn invite_panel(&self, z: &ZoneView, cx: &mut Context<Self>) -> Div {
        let zone = z.id;
        let choice = |id: &'static str, text: &'static str, about: &'static str, kind: Kind| {
            row().flex_nowrap().child(div().w(px(260.)).flex_shrink_0().child(button(id, text, false).on_click(click(cx, move |this, cx| this.invite(zone, kind, cx))))).child(label(about))
        };
        let mut c = card().gap_3().child(title("Whom do you want to add?"));
        if z.owner() {
            c = c
                .child(choice("inv-member", "Someone who shares, too", "They see and share files.", Kind::Person(ZoneRole::Member)))
                .child(choice("inv-viewer", "Someone who only looks", "They see and get files, but can't share any.", Kind::Person(ZoneRole::Viewer)));
        } else {
            c = c.child(label("Only owners can invite other people."));
        }
        c.child(choice("inv-device", "A device of mine", "It gets all your zones, and files without asking.", Kind::Device))
            .child(choice("inv-recover", "Someone who lost their devices", "They were in this zone and have their recovery phrase.", Kind::Recover))
    }

    fn people_panel(&self, z: &ZoneView, cx: &mut Context<Self>) -> Div {
        let zone = z.id;
        let mut c = card().gap_3().child(title("People"));
        for p in &z.people {
            c = c.child(self.person(z, p, cx));
        }
        let others = z.people.len() > 1;
        let last_owner = z.owner() && others && z.people.iter().filter(|p| p.role == ZoneRole::Owner).count() == 1;
        if self.sure == Some(Sure::Leave) {
            let text = match (others, last_owner) {
                (false, _) => "Nobody else is in this zone: it's gone when you leave. Your files stay on your devices.",
                (_, true) => "You're the only owner. Without one, nobody can invite or remove people, or change settings, ever again. Better make someone else an owner first.",
                _ => "You leave with all your devices, and your files are no longer listed here. To come back, you need a new invitation.",
            };
            c = c.child(div().text_sm().text_color(rgb(ERROR)).child(text)).child(
                row()
                    .child(button("leave-yes", if last_owner { "Leave anyway" } else { "Leave" }, true).on_click(click(cx, move |this, cx| {
                        this.sure = None;
                        this.ask(cx, |hub| async move { hub.leave(&zone).await }, |_, _, _| {})
                    })))
                    .child(button("leave-no", "Cancel", false).on_click(click(cx, |this, _| this.sure = None))),
            );
        } else {
            c = c.child(row().child(button("leave", "Leave this zone…", false).on_click(click(cx, |this, _| this.sure = Some(Sure::Leave)))));
        }
        c
    }

    fn person(&self, z: &ZoneView, p: &Person, cx: &mut Context<Self>) -> Div {
        let (zone, id) = (z.id, p.member.clone());
        let mut line = row().child(div().flex_1().min_w(px(160.)).text_sm().child(format!("{} · {}{}", p.label(), role_text(p.role), if p.me { " (you)" } else { "" })));
        let removing = self.sure == Some(Sure::Remove(id.clone()));
        if p.can_remove && !p.me && !removing {
            for (r, text) in [(ZoneRole::Owner, "Make owner"), (ZoneRole::Member, "Make member"), (ZoneRole::Viewer, "Let only look")] {
                if r != p.role {
                    let m = id.clone();
                    line = line.child(button(format!("role-{m}-{}", r.as_str()), text, false).on_click(click(cx, move |this, cx| {
                        let m = m.clone();
                        this.ask(cx, |hub| async move { hub.set_role(&zone, &m, r).await }, |_, _, _| {})
                    })));
                }
            }
            let m = id.clone();
            line = line.child(button(format!("rm-{id}"), "Remove…", false).on_click(click(cx, move |this, _| this.sure = Some(Sure::Remove(m.clone())))));
        }
        let mut col = div().flex().flex_col().gap_1().child(line);
        if z.owner() && !p.can_remove && !p.me {
            col = col.child(label(if p.removers.is_empty() { "Started this zone, so nobody can remove them.".into() } else { format!("Only {} can remove them.", names(&p.removers)) }));
        }
        if removing {
            let name = p.label();
            col = col.child(div().text_sm().text_color(rgb(ERROR)).child(format!("Remove {name} with all their devices? They keep what they have already downloaded, but see nothing new."))).child(
                row()
                    .child(button("rm-yes", "Remove", true).on_click(click(cx, move |this, cx| {
                        let (m, name) = (id.clone(), name.clone());
                        this.sure = None;
                        this.ask(cx, |hub| async move { hub.remove_person(&zone, &m).await }, move |this, _, _| this.info(format!("{name} is no longer in this zone.")))
                    })))
                    .child(button("rm-no", "Cancel", false).on_click(click(cx, |this, _| this.sure = None))),
            );
        }
        for (d, name) in &p.devices {
            let this_one = *d == z.device;
            let here = this_one || z.here.contains(d);
            let dot = div().w(px(6.)).h(px(6.)).rounded(px(3.)).flex_shrink_0().bg(rgb(if here { ACCENT } else { TOGGLE_OFF }));
            let text = format!("{name}{}", if this_one { " (this computer)" } else if here { "" } else { ", not active right now" });
            let mut line = row().ml_3().child(dot).child(label(text));
            if p.me && !this_one {
                if self.sure == Some(Sure::RemoveDevice(d.clone())) {
                    let d = d.clone();
                    line = line
                        .child(div().text_xs().text_color(rgb(ERROR)).child("Remove it from this zone?"))
                        .child(button("dev-yes", "Remove", true).on_click(click(cx, move |this, cx| {
                            let d = d.clone();
                            this.sure = None;
                            this.ask(cx, |hub| async move { hub.remove_device(&zone, &d).await }, |this, _, _| this.info("Removed from this zone. If you lost it, do the same in your other zones."))
                        })))
                        .child(button("dev-no", "Cancel", false).on_click(click(cx, |this, _| this.sure = None)));
                } else {
                    let d = d.clone();
                    line = line.child(button(format!("dev-{d}"), "Remove…", false).on_click(click(cx, move |this, _| this.sure = Some(Sure::RemoveDevice(d.clone())))));
                }
            }
            col = col.child(line);
        }
        col
    }

    fn settings_panel(&self, z: &ZoneView, cx: &mut Context<Self>) -> Div {
        let (zone, strip) = (z.id, z.settings.strip_gps);
        let mut c = card().gap_3().child(title("On this computer"));
        if z.can_share() {
            c = c.child(toggle("publish", "Share new files from this computer", self.publish).on_click(click(cx, move |this, _| {
                if let Some(e) = &this.engine {
                    let _ = e.hub.store.set_zone_publish(&zone, !this.publish);
                    this.publish = !this.publish;
                    e.send(Cmd::SyncNow);
                }
            })));
        }
        c = c.child(toggle("auto-pull", "Download new files automatically (follows the metered and battery rules)", self.auto_pull).on_click(click(cx, move |this, _| {
            if let Some(e) = &this.engine {
                let _ = e.hub.store.set_auto_pull(&zone, !this.auto_pull);
                this.auto_pull = !this.auto_pull;
            }
        })));
        c = c.child(title("For everyone"));
        if !z.owner() {
            return c
                .child(label(format!("Files stay listed for {}. Owners can change that.", days_text(z.settings.days))))
                .when(strip, |c| c.child(label("Location data is removed from photos before they are shared.")));
        }
        let mut days = row().child(label("Files stay listed for"));
        for d in [1u32, 7, 30] {
            days = days.child(button(format!("days-{d}"), days_text(d), z.settings.days == d).on_click(click(cx, move |this, cx| {
                this.ask(cx, |hub| async move { hub.change_settings(&zone, |s| s.days = d).await }, |this, _, _| this.info("This counts for files shared from now on."))
            })));
        }
        c.child(
            row()
                .key_context("RenameZone")
                .on_action(cx.listener(move |this, _: &Submit, _, cx| this.rename_zone(zone, cx)))
                .child(div().w(px(260.)).child(self.in_rename.clone()))
                .child(button("rename", "Rename", false).on_click(click(cx, move |this, cx| this.rename_zone(zone, cx)))),
        )
        .child(days)
        .child(toggle("zone-strip-gps", "Remove location data from photos before anyone shares them here", strip).on_click(click(cx, move |this, cx| {
            this.ask(cx, |hub| async move { hub.change_settings(&zone, |s| s.strip_gps = !strip).await }, |_, _, _| {})
        })))
    }
}
