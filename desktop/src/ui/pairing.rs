//! The first start, and everything about links: opening one, making one, comparing the code.

use std::sync::Arc;

use gpui::{AnyElement, ClipboardItem, Context, Div, FontWeight, div, img, prelude::*, px};
use sharezone_accountless::hub::{DEVICE_VALID, Hub, PERSON_VALID, Pairing, Stage};
use sharezone_accountless::join::{Kind, Link, Purpose};
use sharezone_accountless::phrase;
use sharezone_proto::ZoneId;
use zeroize::Zeroizing;

use super::input::{Submit, TextInput};
use super::theme::*;
use super::widgets::*;
use super::{Root, Screen, Start};
use sharezone_desktop::engine::Engine;

impl Root {
    fn typed(&self, input: &gpui::Entity<TextInput>, cx: &Context<Self>) -> String {
        input.read(cx).text().trim().to_string()
    }

    // ------------------------------------------------------------------------- first start

    /// "Continue", on any of the ways to begin.
    fn begin(&mut self, cx: &mut Context<Self>) {
        self.message = None;
        let Some(hub) = self.hub() else { return };
        let (name, device) = (self.typed(&self.in_name, cx), self.typed(&self.in_device, cx));
        let named = !matches!(self.start, Start::OtherDevice);
        if (named && name.is_empty()) || device.is_empty() {
            return self.error("Please fill in the names.");
        }
        match &self.start {
            Start::New => {
                self.written = false;
                self.start = Start::Phrase(phrase::new());
            }
            Start::Phrase(words) => match hub.introduce(&name, &device, words) {
                Ok(()) => self.enter(cx),
                Err(e) => self.error(sharezone_accountless::hub::explain(&e)),
            },
            Start::OtherDevice => {
                let link = self.typed(&self.in_link, cx);
                match link.parse::<Link>().map(|l| l.purpose) {
                    Ok(Purpose::Device) => self.open_link(link, Some(device), None, cx),
                    Ok(_) => self.error("This link isn't for one of your own devices. On your other device, choose “Invite”, then “A device of mine”."),
                    Err(_) => self.error("This isn't a complete ShareZone link."),
                }
            }
            Start::LostDevices => {
                let (link, words) = (self.typed(&self.in_link, cx), self.typed(&self.in_words, cx));
                if !matches!(link.parse::<Link>(), Ok(l) if l.purpose == Purpose::Recover) {
                    return self.error("Ask someone in your zone for a link: “Invite”, then “Someone who lost their devices”.");
                }
                match hub.introduce(&name, &device, &words) {
                    Ok(()) => {
                        self.in_words.update(cx, |i, cx| i.set_text("", cx));
                        self.enter(cx);
                        self.open_link(link, None, None, cx);
                    }
                    Err(e) => self.error(sharezone_accountless::hub::explain(&e)),
                }
            }
        }
    }

    pub(super) fn render_broken(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let c = card().w(px(460.)).gap_3().child(heading("ShareZone can't open its data")).child(label("Nothing is lost. The reason is shown above."));
        let c = c.child(row().child(button("open-again", "Try again", true).on_click(click(cx, |this, cx| this.open_again(cx)))));
        div().size_full().flex().items_center().justify_center().child(c).into_any_element()
    }

    /// The words, to be written down. `again`: instead of ones that are lost.
    pub(super) fn render_phrase(&self, c: Div, words: Zeroizing<String>, again: bool, cx: &mut Context<Self>) -> Div {
        let mut list = div().grid().grid_cols(3).gap_2().p_3().rounded_md().bg(rgb(BG));
        for (i, w) in words.split_whitespace().enumerate() {
            list = list.child(row().gap_1().child(label(format!("{}.", i + 1)).w(px(20.))).child(div().font_family(self.mono_font.clone()).child(w.to_string())));
        }
        c
            .child(heading("Your recovery phrase"))
            .child(div().text_sm().child("Write these twelve words down and keep them somewhere safe. If you ever lose all your devices, they bring you back into your zones."))
            .child(list)
            .child(label("They are shown only now, and nobody can look them up for you. Whoever has them can take your place, so don't send them to anyone."))
            .when(again, |c| c.child(label("The old ones go on working for whoever has them.")))
            .child(toggle("written", "I've written them down", self.written).on_click(click(cx, |this, _| this.written = !this.written)))
            .child(
                row()
                    .justify_end()
                    .child(button("phrase-back", if again { "Cancel" } else { "Back" }, false).on_click(click(cx, move |this, _| if again { this.new_words = None } else { this.start = Start::New })))
                    .child(button("phrase-copy", "Copy", false).on_click(click(cx, move |this, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(words.to_string()));
                        this.info("Copied. Paste them into your password manager, for example.");
                    })))
                    .child(button("phrase-go", "Continue", self.written).when(!self.written, |b| b.opacity(0.5)).on_click(click(cx, move |this, cx| {
                        if this.written {
                            if again { this.use_new_words(cx) } else { this.begin(cx) }
                        }
                    }))),
            )
    }

    fn use_new_words(&mut self, cx: &mut Context<Self>) {
        let Some(words) = self.new_words.take() else { return };
        self.ask(cx, |hub| async move { hub.new_words(&words).await }, |this, failed: Vec<String>, _| match failed.is_empty() {
            true => this.info("Your new recovery phrase works in all your zones. Your other devices ask whether it was you: say yes there."),
            false => this.error(format!("The new recovery phrase doesn't work in {} yet. Try again.", failed.join(", "))),
        });
    }

    pub(super) fn render_welcome(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let page = |c: Div| div().id("welcome").size_full().overflow_y_scroll().child(div().min_h_full().flex().items_center().justify_center().p_6().child(c)).into_any_element();
        // A link was opened: that goes first.
        if let Some(p) = self.render_pairings(cx) {
            return page(p.w(px(520.)));
        }
        let c = card().w(px(520.)).gap_3().key_context("Setup").on_action(cx.listener(|this, _: &Submit, _, cx| {
            if !matches!(this.start, Start::Phrase(_)) {
                this.begin(cx);
            }
            cx.notify();
        }));
        if let Start::Phrase(words) = &self.start {
            return page(self.render_phrase(c, words.clone(), false, cx));
        }
        let (new, other, lost) = (matches!(self.start, Start::New), matches!(self.start, Start::OtherDevice), matches!(self.start, Start::LostDevices));
        let c = c
            .child(heading("Welcome to ShareZone"))
            .child(label("Share new photos, screenshots and downloads with the people in your zones, end-to-end encrypted and without an account."))
            .child(
                row()
                    .gap_1()
                    .child(tab("start-new", "I'm new here", new).on_click(click(cx, |this, _| this.start = Start::New)))
                    .child(tab("start-other", "I use it on another device", other).on_click(click(cx, |this, _| this.start = Start::OtherDevice)))
                    .child(tab("start-lost", "I lost my devices", lost).on_click(click(cx, |this, _| this.start = Start::LostDevices))),
            )
            .when(other, |c| c.child(div().text_sm().child("On your other device, open any zone, choose “Invite”, then “A device of mine”. All your zones come along.")))
            .when(lost, |c| c.child(div().text_sm().child("You need your recovery phrase, and a link from anyone in your zone: “Invite”, then “Someone who lost their devices”.")))
            .when(!other, |c| c.child(field("Your name", &self.in_name)))
            .child(field("This computer's name", &self.in_device))
            .when(lost, |c| c.child(field("Recovery phrase", &self.in_words)))
            .when(!new, |c| c.child(field("Link", &self.in_link)))
            .when(new, |c| c.child(label("Only the people in your zones see these names.")))
            .child(row().justify_end().child(button("start-go", "Continue", true).on_click(click(cx, |this, cx| this.begin(cx)))));
        page(c)
    }

    // ------------------------------------------------------------------------- links

    fn open_link(&mut self, link: String, device: Option<String>, words: Option<String>, cx: &mut Context<Self>) {
        self.ask(cx, |hub| async move { hub.join(&link, device.as_deref(), words.as_deref()).await }, |this, _, cx| {
            this.needs_words = false;
            for i in [&this.in_link, &this.in_words] {
                i.update(cx, |i, cx| i.set_text("", cx));
            }
        });
    }

    /// The card on the overview.
    pub(super) fn submit_link(&mut self, cx: &mut Context<Self>) {
        self.message = None;
        let (link, words) = (self.typed(&self.in_link, cx), self.typed(&self.in_words, cx));
        let Ok(parsed) = link.parse::<Link>() else {
            return self.error("This isn't a complete ShareZone link.");
        };
        let missing = parsed.purpose == Purpose::Recover && words.is_empty() && self.hub().is_some_and(|h| !h.knows_phrase());
        if missing {
            self.needs_words = true;
            return self.info("This link brings back someone who lost their devices. It needs your recovery phrase, too.");
        }
        self.open_link(link, None, Some(words).filter(|w| !w.is_empty()), cx);
    }

    pub(super) fn invite(&mut self, zone: ZoneId, kind: Kind, cx: &mut Context<Self>) {
        let valid = if matches!(kind, Kind::Person(_)) { PERSON_VALID } else { DEVICE_VALID };
        self.panel = None;
        self.ask(cx, |hub| async move { hub.invite(zone, kind, valid).await }, |_, _, _| {});
    }

    pub(super) fn on_pairings(&mut self, hub: &Arc<Hub>, cx: &mut Context<Self>) {
        self.pairings = hub.pairings();
        self.qrs.retain(|id, _| self.pairings.iter().any(|p| p.id == *id));
        for p in self.pairings.clone() {
            if p.zone.is_some() && !self.qrs.contains_key(&p.id)
                && let Some(q) = qr_image(&p.link)
            {
                self.qrs.insert(p.id, q);
            }
            let Stage::Done(zone) = p.stage else { continue };
            hub.cancel_pairing(p.id); // off the list
            self.pairings.retain(|o| o.id != p.id);
            self.on_news(cx);
            let name = self.zone(&zone).map(|z| z.settings.name.clone()).unwrap_or_default();
            // One's own zones are there: new ones probably belong on the same server.
            if p.zone.is_none()
                && p.purpose != Purpose::Person
                && Engine::saved_server(&self.paths).is_none()
                && let Ok(l) = p.link.parse::<Link>()
            {
                Engine::save_server(&self.paths, &l.server);
                self.in_server.update(cx, |i, cx| i.set_text(&l.server, cx));
            }
            if p.zone.is_some() {
                self.info(match p.purpose {
                    Purpose::Device => "Your other device has all your zones now.".to_string(),
                    _ => format!("{} is in “{name}” now.", p.who.as_deref().unwrap_or("The other side")),
                });
            } else if p.purpose == Purpose::Device {
                self.navigate(Screen::Home, cx);
                self.info("This computer has all your zones now.");
            } else {
                self.navigate(Screen::Zone(zone), cx);
                self.info(format!("You're in “{name}” now."));
            }
        }
    }

    pub(super) fn render_pairings(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.pairings.is_empty() {
            return None;
        }
        Some(div().flex().flex_col().gap_2().mb_4().children(self.pairings.iter().map(|p| self.pairing_card(p, cx))))
    }

    fn pairing_card(&self, p: &Pairing, cx: &mut Context<Self>) -> Div {
        let id = p.id;
        let zone = p.zone.and_then(|z| self.zone(&z)).map(|z| z.settings.name.clone()).unwrap_or_default();
        let from_here = p.zone.is_some();
        let cancel = |text: &'static str| {
            button(format!("pair-no-{id}"), text, false).on_click(click(cx, move |this, _| {
                if let Some(h) = this.hub() {
                    h.cancel_pairing(id);
                }
            }))
        };
        let big = |code: &str| {
            let spaced = format!("{} {}", &code[..code.len() / 2], &code[code.len() / 2..]);
            div().text_2xl().font_family(self.mono_font.clone()).font_weight(FontWeight::SEMIBOLD).child(spaced)
        };
        let c = card().border_color(rgb(ACCENT)).gap_3();
        match &p.stage {
            Stage::Waiting if from_here => {
                let (head, text) = match p.purpose {
                    Purpose::Person => (format!("Invite someone to “{zone}”"), "Send them this link, or let them scan the code. When they open it, you both see a number to compare."),
                    Purpose::Device => ("Add a device of yours".to_string(), "Open this link on your other device, or scan the code with it. It gets all your zones."),
                    Purpose::Recover => (format!("Bring someone back into “{zone}”"), "Send them this link. They open it on their new device, together with their recovery phrase. Their lost devices are removed."),
                };
                let share = match p.purpose {
                    Purpose::Person => format!("Join my zone “{zone}” in ShareZone: install the app and open this link in it:\n{}", p.link),
                    _ => p.link.clone(),
                };
                let left = (p.until - sharezone_core::store::now_ms()).max(0) / 60_000;
                let left = if left > 90 { format!("{} hours", (left + 30) / 60) } else { format!("{left} minutes") };
                c.child(
                    div().flex().gap_4().children(self.qrs.get(&id).map(|q| img(q.clone()).size(px(190.)).flex_shrink_0().rounded_md())).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(title(head))
                            .child(div().text_sm().child(text))
                            .child(label(format!("Works once, for {left}, and only while ShareZone runs here.")))
                            .child(
                                row()
                                    .child(button(format!("pair-copy-{id}"), "Copy link", true).on_click(click(cx, move |this, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(share.clone()));
                                        this.info("Copied.");
                                    })))
                                    .child(cancel("Cancel")),
                            ),
                    ),
                )
            }
            Stage::Waiting => c.child(title("Opening the link…")).child(label("The other side has to have ShareZone running.")).child(row().child(cancel("Cancel"))),
            Stage::Compare { who, device, code } if from_here => {
                let mine = p.purpose == Purpose::Device;
                let (head, text) = match p.purpose {
                    Purpose::Device => (format!("Is this your device “{device}”?"), "It has to show exactly this number:".to_string()),
                    // Who it is comes out only with the phrase.
                    Purpose::Recover => ("Is this the person you made the link for?".to_string(), format!("Someone opened it on “{device}”. Ask them, in person or on the phone, which number they see. It has to be exactly:")),
                    Purpose::Person => (format!("Is this really {who}?"), format!("They opened your link on “{device}”. Ask {who}, in person or on the phone, which number they see. It has to be exactly:")),
                };
                c.child(title(head)).child(div().text_sm().child(text)).child(big(code)).child(
                    row()
                        .child(button(format!("pair-yes-{id}"), if mine { "It's the same: let it in" } else { "It's the same: let them in" }, true).on_click(click(cx, move |this, _| {
                            if let Some(h) = this.hub().filter(|_| this.was_seen(id)) {
                                h.confirm_pairing(id);
                            }
                        })))
                        .child(cancel("It's different")),
                )
            }
            Stage::Compare { code, .. } => c
                .child(title("Compare this number"))
                .child(div().text_sm().child(match p.purpose {
                    Purpose::Device => "Your other device has to show exactly the same. Confirm it there.",
                    _ => "Tell it to the person who sent you the link, in person or on the phone. They let you in if they see the same.",
                }))
                .child(big(code))
                .child(row().child(label(if p.purpose == Purpose::Device { "Waiting for your other device…" } else { "Waiting for them…" })).child(cancel("Cancel"))),
            Stage::Working | Stage::Done(_) => c.child(title(if from_here { "Letting the other side in…" } else { "Getting the zone…" })),
            Stage::Failed(why) => c.border_color(rgb(ERROR)).child(title("That didn't work")).child(div().text_sm().text_color(rgb(ERROR)).child(why.clone())).child(row().child(cancel("OK"))),
        }
    }
}
