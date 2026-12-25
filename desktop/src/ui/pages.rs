//! The overview, the settings, and what surrounds every page.

use std::time::Duration;

use gpui::{AnyElement, Context, Div, FontWeight, SharedString, div, prelude::*, px};
use sharezone_accountless::hub::{Phase, Prefs, Transfer};
use sharezone_core::RequestPolicy;
use sharezone_desktop::engine::{Engine, KeyStorage, Role, Theme, WatchState};
use sharezone_desktop::platform;

use super::input::Submit;
use super::theme::*;
use super::widgets::*;
use super::zone::people_text;
use super::{Root, Screen, Sure, UiMsg, tray};

impl Root {
    pub(super) fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let item = |id: SharedString, text: String, active: bool| {
            div()
                .id(gpui::ElementId::Name(id))
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .when(active, |d| d.bg(rgb(CARD)).text_color(rgb(ACCENT)).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |d| d.text_color(rgb(TEXT)).hover(|s| s.bg(rgb(SIDEBAR_HOVER))))
                .child(text)
        };
        let mut zones = div().flex().flex_col().gap_0p5();
        for z in &self.zones {
            let id = z.id;
            zones = zones.child(
                item(format!("zone-{id}").into(), z.settings.name.clone(), self.screen == Screen::Zone(id))
                    .on_click(click(cx, move |this, cx| this.navigate(Screen::Zone(id), cx))),
            );
        }
        div()
            .w(px(220.))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(SIDEBAR))
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("brand")
                    .cursor_pointer()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ACCENT))
                    .child("ShareZone")
                    .on_click(click(cx, |this, cx| this.navigate(Screen::Home, cx))),
            )
            .child(item("nav-home".into(), "Overview".into(), self.screen == Screen::Home).on_click(click(cx, |this, cx| this.navigate(Screen::Home, cx))))
            .child(label("ZONES"))
            .child(zones)
            .child(div().flex_1())
            .child(item("nav-settings".into(), "Settings".into(), self.screen == Screen::Settings).on_click(click(cx, |this, cx| this.navigate(Screen::Settings, cx))))
            .into_any_element()
    }

    fn render_health(&mut self, cx: &mut Context<Self>) -> Div {
        let s = &self.status;
        let mut c = card().child(title("Status"));
        c = c.child(match &s.key_storage {
            Some(KeyStorage::Keyring) => health(true, format!("Your keys are protected by {}", platform::KEY_STORE)),
            Some(KeyStorage::Plain(r)) => health(false, format!("Your keys are not protected by {} ({r})", platform::KEY_STORE)),
            None => health(false, "Your keys: unknown"),
        });
        for f in &s.folders {
            let name = f.path.display().to_string();
            c = c.child(match &f.state {
                WatchState::Watching => health(true, format!("Watching {name}")),
                WatchState::Polling(r) => health(false, format!("{name}: checked every 5 minutes ({r})")),
                WatchState::Missing => health(false, format!("{name}: not available (unmounted or missing); its files are kept")),
            });
        }
        c = c.child(if self.tray_ok { health(true, "Runs in the tray when the window is closed") } else { health(false, "No tray available: closing the window quits ShareZone") });
        for (_, why) in &self.broken {
            c = c.child(health(false, format!("A zone can't be opened: {why}")));
        }
        for z in self.zones.iter().filter(|z| z.is_in) {
            let words = z.words_missing.then(|| "your recovery phrase doesn't bring you back into this zone. Make a new one in the settings.".to_string());
            for why in z.notice.clone().into_iter().chain(words) {
                c = c.child(health(false, format!("“{}”: {why}", z.settings.name)));
            }
        }
        let away: Vec<_> = self.zones.iter().filter(|z| z.problem.is_some()).collect();
        c = match away.first() {
            Some(z) => {
                let since = away.iter().filter_map(|z| z.last_contact).min().map(|t| format!(", last reached {}", ago(t))).unwrap_or_default();
                let which = if away.len() == self.zones.len() { String::new() } else { format!(" for “{}”", z.settings.name) };
                c.child(health(false, format!("The server{which} can't be reached{since}. What you share meanwhile is told later.")))
            }
            None if self.zones.is_empty() => c,
            None if s.syncing || self.zones.iter().any(|z| z.last_contact.is_none()) => c.child(health(true, "Connecting…")),
            None => c.child(health(true, "Connected: news and questions arrive right away")),
        };
        let paused = s.paused_until;
        c.child(
            div()
                .flex()
                .gap_2()
                .pt_1()
                .child(button("sync-now", "Sync now", false).on_click(click(cx, |this, cx| this.handle(UiMsg::SyncNow, cx))))
                .when(paused.is_none(), |d| d.child(button("pause", "Pause sharing for 1 hour", false).on_click(click(cx, |this, cx| this.handle(UiMsg::Pause(Some(Duration::from_secs(3600))), cx)))))
                .when_some(paused, |d, until| {
                    let left = if until == i64::MAX { "until resumed".to_string() } else { format!("{} more min", ((until - sharezone_core::store::now_ms()) / 60_000).max(1)) };
                    d.child(div().text_sm().text_color(rgb(WARN)).py_1p5().child(format!("Sharing paused ({left})"))).child(button("resume", "Resume", true).on_click(click(cx, |this, cx| this.handle(UiMsg::Resume, cx))))
                }),
        )
    }

    pub(super) fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap_4().child(heading("Overview"));
        if let Some(paths) = self.pending_share.clone() {
            let mut choice = row();
            for z in self.zones.iter().filter(|z| z.can_share()) {
                let (id, p) = (z.id, paths.clone());
                choice = choice.child(button(format!("share-{id}"), z.settings.name.clone(), true).on_click(click(cx, move |this, cx| {
                    this.pending_share = None;
                    this.share(id, p.clone(), cx);
                })));
            }
            choice = choice.child(button("share-cancel", "Cancel", false).on_click(click(cx, |this, _| this.pending_share = None)));
            col = col.child(card().child(title(format!("Share {} with which zone?", files(paths.len())))).child(choice));
        }
        let mut zones = div().flex().flex_wrap().gap_3();
        for z in &self.zones {
            let id = z.id;
            let away = z.people.iter().filter(|p| !p.me).filter(|p| p.devices.keys().any(|d| z.here.contains(d))).count();
            let text = if !z.is_in {
                if z.leaving { "You have left".to_string() } else { "You're no longer in it".into() }
            } else if away > 0 {
                format!("{}, {away} active now", people_text(z.people.len()))
            } else {
                people_text(z.people.len())
            };
            zones = zones.child(
                card()
                    .id(SharedString::from(format!("card-{id}")))
                    .w(px(220.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(rgb(ACCENT)))
                    .child(title(z.settings.name.clone()).overflow_hidden().text_ellipsis().whitespace_nowrap())
                    .child(label(text))
                    .on_click(click(cx, move |this, cx| this.navigate(Screen::Zone(id), cx))),
            );
        }
        if self.zones.is_empty() {
            zones = zones.child(label("You're not in a zone yet. Make one and invite others, or open a link that someone sent you."));
        }
        let link = card()
            .flex_1()
            .min_w(px(280.))
            .key_context("OpenLink")
            .on_action(cx.listener(|this, _: &Submit, _, cx| {
                this.submit_link(cx);
                cx.notify();
            }))
            .child(title("Open a link"))
            .child(label("From someone's invitation"))
            .child(self.in_link.clone())
            .when(self.needs_words, |d| d.child(field("Recovery phrase", &self.in_words)))
            .child(row().justify_end().child(button("open-link", "Open", true).on_click(click(cx, |this, cx| this.submit_link(cx)))));
        let new = card()
            .flex_1()
            .min_w(px(280.))
            .key_context("CreateZone")
            .on_action(cx.listener(|this, _: &Submit, _, cx| this.create_zone(cx)))
            .child(title("New zone"))
            .child(field("Name", &self.in_zone))
            .child(field("Server that passes messages on (it can't read them)", &self.in_server))
            .child(label("You or someone you know runs it."))
            .child(row().justify_end().child(button("server-help", "How to set one up", false).on_click(|_, _, cx| cx.open_url(super::SERVER_HELP))).child(button("create-zone", "Create", true).on_click(click(cx, |this, cx| this.create_zone(cx)))));
        col.child(zones).child(div().flex().flex_wrap().gap_3().child(new).child(link)).child(self.render_health(cx)).into_any_element()
    }

    fn create_zone(&mut self, cx: &mut Context<Self>) {
        let (name, server) = (self.in_zone.read(cx).text(), self.in_server.read(cx).text());
        if name.trim().is_empty() {
            return self.error("Give the zone a name.");
        }
        if server.trim().is_empty() {
            return self.error("Enter the address of a server. You or someone you know runs it.");
        }
        let used = sharezone_accountless::hub::server_url(&server);
        self.ask(cx, |hub| async move { hub.create(&server, &name).await }, move |this, id, cx| {
            Engine::save_server(&this.paths, &used);
            this.in_zone.update(cx, |i, cx| i.set_text("", cx));
            this.on_news(cx);
            this.navigate(Screen::Zone(id), cx);
        });
    }

    fn answer_words(&mut self, id: String, yes: bool, cx: &mut Context<Self>) {
        // As with [`Root::was_seen`].
        if !self.words_questions.iter().any(|(q, t)| q.id == id && t.elapsed() > Duration::from_millis(800)) {
            return;
        }
        self.ask(cx, |hub| async move { hub.answer_words(&id, yes).await }, move |this, _, cx| {
            this.info(if yes { "The new recovery phrase is used from now on." } else { "It doesn't work, and the device that made it is no longer in these zones." });
            this.on_news(cx);
        });
    }

    /// Requests that wait for this computer's user.
    pub(super) fn render_asks(&self, cx: &mut Context<Self>) -> Option<Div> {
        let asks: Vec<&Transfer> = self.transfers.iter().filter(|t| t.phase == Phase::Question).collect();
        if asks.is_empty() && self.words_questions.is_empty() {
            return None;
        }
        let mut col = div().flex().flex_col().gap_2().mb_4();
        for (q, _) in &self.words_questions {
            let zones: Vec<String> = q.zones.iter().map(|z| format!("“{z}”")).collect();
            let answer = |yes: bool| {
                let id = q.id.clone();
                click(cx, move |this, cx| this.answer_words(id.clone(), yes, cx))
            };
            col = col.child(
                card()
                    .child(title("A new recovery phrase"))
                    .child(div().text_sm().child(format!("It was made on your device “{}”, for {}. Was that you? If not, someone has that device, and it is removed from these zones.", q.made_on, zones.join(", "))))
                    .child(
                        row()
                            .child(button(format!("words-yes-{}", q.id), "It was me", true).on_click(answer(true)))
                            .child(button(format!("words-no-{}", q.id), "It wasn't me", false).on_click(answer(false))),
                    ),
            );
        }
        for t in asks {
            let id = t.id;
            col = col.child(
                card()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_sm().child(format!("{} wants {}", t.who, t.name)))
                    .child(button(format!("send-{id}"), "Send", true).on_click(click(cx, move |this, _| this.decide(id, true))))
                    .child(button(format!("decline-{id}"), "Decline", false).on_click(click(cx, move |this, _| this.decide(id, false)))),
            );
        }
        Some(col)
    }

    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.engine.clone() else { return div().into_any_element() };
        let s = e.settings();
        let mut folders = card().child(div().font_weight(FontWeight::SEMIBOLD).child("Watched folders")).child(label(
            "New photos, videos and screenshots in these folders (and everything new in Downloads) are shared with the zones you turned sharing on for. Files that were already there are not.",
        ));
        for f in &s.folders {
            let fid = f.id.clone();
            folders = folders.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_sm().child(f.path.display().to_string()))
                    .child(label(match f.role {
                        Role::Media => "photos & videos",
                        Role::Downloads => "all files",
                    }))
                    .child(button(format!("rm-{fid}"), "Remove", false).on_click(click(cx, move |this, _| {
                        if let Some(e) = &this.engine {
                            let mut s = e.settings();
                            s.folders.retain(|f| f.id != fid);
                            e.set_settings(s);
                        }
                    }))),
            );
        }
        folders = folders.child(div().flex().child(button("add-folder", "Add folder…", false).on_click(click(cx, |this, cx| this.add_folder(cx)))));

        let autostart = s.autostart;
        let notifications = s.notifications;
        let mut look = div().flex().items_center().gap_2().child(label("Colors:"));
        for (t, id, text) in [(Theme::System, "theme-system", "Same as the system"), (Theme::Light, "theme-light", "Light"), (Theme::Dark, "theme-dark", "Dark")] {
            look = look.child(button(id, text, s.theme == t).on_click(click(cx, move |this, _| {
                if let Some(e) = &this.engine {
                    let mut s = e.settings();
                    s.theme = t;
                    e.set_settings(s);
                }
            })));
        }
        let general = card()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("General"))
            .child(look)
            .child(toggle("autostart", "Start ShareZone in the tray when I log in", autostart).on_click(click(cx, move |this, _| {
                if let Some(e) = this.engine.clone() {
                    let mut s = e.settings();
                    s.autostart = !autostart;
                    if this.paths.media_root.is_some() {
                        this.info("This is a separate profile (SHAREZONE_HOME): it is never started at login.");
                    } else if let Err(x) = platform::set_autostart(s.autostart) {
                        this.error(format!("Couldn't change autostart: {x}"));
                    }
                    e.set_settings(s);
                }
            })))
            .child(toggle("notifications", "Notify me when someone wants a file or opens my link", notifications).on_click(click(cx, move |this, _| {
                if let Some(e) = &this.engine {
                    let mut s = e.settings();
                    s.notifications = !notifications;
                    e.set_settings(s);
                }
            })));

        let prefs = e.hub.prefs();
        let mut policy = row().child(label("When another device asks for a file:"));
        for (p, text) in [(RequestPolicy::OwnAuto, "Ask only for other people"), (RequestPolicy::AlwaysAsk, "Always ask"), (RequestPolicy::AlwaysAuto, "Never ask")] {
            policy = policy.child(button(format!("policy-{}", p.as_str()), text, prefs.policy == p).on_click(click(cx, move |this, cx| this.set_prefs(Prefs { policy: p, ..prefs }, cx))));
        }
        let switch = |id: &'static str, text: &'static str, on: bool, then: Prefs| toggle(id, text, on).on_click(click(cx, move |this, cx| this.set_prefs(then, cx)));
        let sending = card()
            .child(title("Sending and receiving"))
            .child(policy)
            .child(switch("wifi-only", "Don't send files on a metered connection", prefs.wifi_only, Prefs { wifi_only: !prefs.wifi_only, ..prefs }))
            .child(switch("low-battery", "Don't send files when the battery is low", prefs.pause_on_low_battery, Prefs { pause_on_low_battery: !prefs.pause_on_low_battery, ..prefs }))
            .child(switch("strip-gps", "Remove location data from JPEG photos shared from now on", prefs.strip_gps, Prefs { strip_gps: !prefs.strip_gps, ..prefs }))
            .child(switch("relay-only", "Hide my IP address from the people in my zones (slower: everything goes through the server, still encrypted)", prefs.relay_only, Prefs { relay_only: !prefs.relay_only, ..prefs }))
            .child(label(format!("Others can get files from this computer while ShareZone runs (in the tray too). Files you download are saved in {}.", e.paths.received().display())));

        let me = e.hub.me();
        let [zones, index] = self.paths.dbs();
        let over = matches!(self.sure, Some(Sure::StartOver | Sure::StartOverAnyway));
        let anyway = self.sure == Some(Sure::StartOverAnyway);
        let you = card()
            .child(title("You"))
            .children(me.map(|m| div().text_sm().child(format!("{}, on “{}”", m.name, m.device))))
            .child(label("There is no account: your zones exist only on the devices in them. Your recovery phrase isn't stored anywhere, so keep what you wrote down."))
            .child(row().child(button("new-words", "I lost my recovery phrase…", false).on_click(click(cx, |this, _| {
                this.written = false;
                this.new_words = Some(sharezone_accountless::phrase::new());
            }))))
            .child(label(format!("Data: {} and {} · Log: {}", zones.display(), index.display(), self.paths.log().display())))
            .child(if over {
                let alone: Vec<String> = self.zones.iter().filter(|z| z.is_in && z.people.first().is_some_and(|p| p.me && p.devices.len() == 1)).map(|z| z.settings.name.clone()).collect();
                let text = if anyway {
                    "The server can't be reached, so the others go on seeing this computer in your zones until you or they remove it. Better try again later.".to_string()
                } else if alone.is_empty() {
                    "This computer leaves all zones and forgets everything about them. Your other devices stay in.".into()
                } else {
                    format!("This computer leaves all zones and forgets everything about them. It is your only device in {}: you'd be out of it, too. Your files stay.", alone.join(", "))
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_color(rgb(ERROR)).child(text))
                    .child(
                        row()
                            .child(button("over-yes", if anyway { "Forget everything anyway" } else { "Leave and forget everything" }, true).on_click(click(cx, move |this, cx| this.start_over(anyway, cx))))
                            .child(button("over-no", "Cancel", false).on_click(click(cx, |this, _| this.sure = None))),
                    )
            } else {
                row().child(button("over", "Remove ShareZone's data from this computer…", false).on_click(click(cx, |this, _| this.sure = Some(Sure::StartOver))))
            });
        let you = self.new_words.clone().map_or(you, |w| self.render_phrase(card().gap_3(), w, true, cx));
        div().flex().flex_col().gap_4().child(heading("Settings")).child(folders).child(sending).child(general).child(you).into_any_element()
    }

    /// Leave everything, delete this computer's data and start anew in a fresh process (this
    /// one still works with the old data). If the others can't be told, only with `anyway`.
    fn start_over(&mut self, anyway: bool, cx: &mut Context<Self>) {
        self.run(cx, {
            let hub = self.hub();
            async move { Ok(match hub { Some(h) => h.leave_all().await, None => Ok(()) }) }
        }, move |this, told, cx| {
            if let Err(e) = told {
                tracing::warn!("leaving the zones: {e}");
                if !anyway {
                    this.sure = Some(Sure::StartOverAnyway);
                    return;
                }
            }
            // Until the next first start there is nothing to run at login.
            if this.paths.media_root.is_none() {
                let _ = platform::set_autostart(false);
            }
            Engine::wipe(&this.paths);
            platform::release_instance(&this.paths.socket());
            tray::remove();
            if let Ok(exe) = platform::exe() {
                let keep: Vec<_> = std::env::args_os().skip(1).filter(|a| a == "--no-keyring").collect();
                let _ = std::process::Command::new(exe).args(keep).arg("--after").arg(std::process::id().to_string()).spawn();
            }
            cx.quit();
        });
    }
}
