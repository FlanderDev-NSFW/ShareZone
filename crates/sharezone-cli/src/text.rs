//! Words and pictures that the commands and the terminal UI share.

use std::path::Path;

use sharezone_accountless::{
    hub::{Pairing, Stage, WordsQuestion, ZoneView},
    join::Purpose,
};
use sharezone_core::{RequestPolicy, store::now_ms};
use sharezone_proto::{EntryId, ZoneId, ZoneRole};

/// Names and reasons come from others: nothing in them may steer the terminal, or turn around
/// what's written next to them.
pub fn clean(s: &str) -> String {
    let bad = |c: char| c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars().map(|c| if bad(c) { '\u{fffd}' } else { c }).collect()
}

pub fn role(r: ZoneRole) -> &'static str {
    match r {
        ZoneRole::Owner => "owner",
        ZoneRole::Member => "member",
        ZoneRole::Viewer => "can only look",
    }
}

pub fn people(n: usize) -> String {
    if n == 1 { "only you".into() } else { format!("{n} people") }
}

pub fn days(d: u32) -> String {
    if d == 1 { "1 day".into() } else { format!("{d} days") }
}

pub fn size(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 999.5 && i + 1 < units.len() {
        (v, i) = (v / 1000.0, i + 1);
    }
    if i == 0 || v >= 9.95 { format!("{v:.0} {}", units[i]) } else { format!("{v:.1} {}", units[i]) }
}

/// A time that's over, or one to come.
pub fn when(at: i64) -> String {
    let ms = now_ms() - at;
    let min = ms.abs() / 60_000;
    let t = match min {
        0 => return if ms >= 0 { "just now".into() } else { "less than a minute".into() },
        1..90 => format!("{min} min"),
        90..2880 => format!("{} hours", (min + 30) / 60),
        _ => format!("{} days", (min + 720) / 1440),
    };
    if ms >= 0 { format!("{t} ago") } else { t }
}

/// Enough to tell zones apart that are called the same.
pub fn zone_id(id: &ZoneId) -> String {
    id.simple().to_string()[..8].into()
}

/// The end: the beginning is the time, much the same for files shared together.
pub fn file_id(id: &EntryId) -> String {
    id.simple().to_string()[24..].into()
}

pub fn number(code: &str) -> String {
    let (a, b) = code.split_at(code.len() / 2);
    format!("{a} {b}")
}

/// With `~` for the home folder.
pub fn path(p: &Path) -> String {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    clean(&match home.and_then(|h| p.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    })
}

pub fn policy(p: RequestPolicy) -> &'static str {
    match p {
        RequestPolicy::OwnAuto => "your own devices get them without asking; for others you're asked",
        RequestPolicy::AlwaysAsk => "you're asked every time, also for your own devices",
        RequestPolicy::AlwaysAuto => "everyone in a zone gets its files without asking",
    }
}

/// What a zone is like for this device.
pub fn standing(z: &ZoneView) -> String {
    match (z.is_in, z.leaving, z.role) {
        (false, true, _) => "you have left; the others hear of it once the server can be reached".into(),
        (false, ..) => "you're no longer in it".into(),
        (_, _, Some(r)) => format!("{} · {}", role(r), people(z.people.len())),
        _ => people(z.people.len()),
    }
}

pub fn server_state(z: &ZoneView) -> String {
    match (&z.problem, z.last_contact) {
        (Some(_), Some(t)) => format!("the server can't be reached (last time {}); what you share meanwhile is told later", when(t)),
        (Some(_), None) => "the server can't be reached".into(),
        (None, Some(_)) => "connected".into(),
        (None, None) => "connecting".into(),
    }
}

/// What the user should know or do about a zone.
pub fn warnings(z: &ZoneView) -> Vec<String> {
    let words = z.words_missing.then(|| "Your recovery phrase doesn't bring you back into this zone. Make a new one: sharezone-cli phrase new, or in Settings.".to_string());
    z.notice.clone().into_iter().chain(words).filter(|_| z.is_in).collect()
}

pub fn words_question(q: &WordsQuestion) -> String {
    let zones: Vec<String> = q.zones.iter().map(|z| format!("“{}”", clean(z))).collect();
    format!("A new recovery phrase was made on your device “{}”, for {}. Was that you?", clean(&q.made_on), zones.join(", "))
}

/// For someone who comes from the version with accounts.
pub fn moved_on(folders: usize) -> Vec<String> {
    let mut v = vec![
        "This version works without accounts. Zones from before don't carry over: set this machine up once more.".to_string(),
        "Best make it a device of yours: on your phone or computer, choose “Invite”, then “A device of mine”, and here run: sharezone-cli join <link>".into(),
    ];
    if folders > 0 {
        let what = if folders == 1 { "The watched folder is".to_string() } else { format!("The {folders} watched folders are") };
        v.push(format!("{what} kept, but nothing in them is shared until you choose a zone: sharezone-cli folders take-over <zone>"));
    }
    v.push("The old data (state.db, seen.json) is neither used nor deleted.".into());
    v
}

/// What an invitation is for: a heading and what to do.
pub fn invitation(p: &Pairing, zone: &str) -> (String, &'static str) {
    match p.purpose {
        Purpose::Person => (format!("Invite someone to “{zone}”"), "Send them this link, or let them scan the code. When they open it, you both see a number to compare."),
        Purpose::Device => ("Add a device of yours".into(), "Open this link on your other device, or scan the code with it. It gets all your zones."),
        Purpose::Recover => (format!("Bring someone back into “{zone}”"), "Send them this link. They open it on their new device, together with their recovery phrase. Their lost devices are removed."),
    }
}

/// The question for the inviter, once someone has opened the link.
pub fn compare(p: &Pairing) -> Option<(String, String, &str)> {
    let Stage::Compare { who, device, code } = &p.stage else { return None };
    let (who, device) = (clean(who), clean(device));
    let (head, text) = match p.purpose {
        Purpose::Device => (format!("Is this your device “{device}”?"), "It has to show exactly this number:".to_string()),
        // Who it is comes out only with the phrase.
        Purpose::Recover => ("Is this the person you made the link for?".into(), format!("Someone opened it on “{device}”. Ask them, in person or on the phone, which number they see. It has to be exactly:")),
        Purpose::Person => (format!("Is this really {who}?"), format!("They opened your link on “{device}”. Ask {who}, in person or on the phone, which number they see. It has to be exactly:")),
    };
    Some((head, text, code))
}

/// The same for whoever opened it.
pub fn compare_there(p: &Pairing) -> &'static str {
    match p.purpose {
        Purpose::Device => "Your other device has to show exactly the same number. Confirm it there.",
        _ => "Tell this number to the person who sent you the link, in person or on the phone. They let you in if they see the same.",
    }
}

/// A QR code in half blocks: dark on light, whatever the terminal's colors are.
pub fn qr(link: &str) -> Vec<String> {
    let Ok(q) = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::L) else { return vec![] };
    let (w, quiet) = (q.width() as i32, 2);
    let colors = q.to_colors();
    let dark = |x: i32, y: i32| (0..w).contains(&x) && (0..w).contains(&y) && colors[(y * w + x) as usize] == qrcode::Color::Dark;
    let line = |y: i32| {
        let half = |x: i32| match (dark(x, y), dark(x, y + 1)) {
            (true, true) => '█',
            (true, false) => '▀',
            (false, true) => '▄',
            (false, false) => ' ',
        };
        (-quiet..w + quiet).map(half).collect()
    };
    (-quiet..w + quiet).step_by(2).map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_others_do_no_harm() {
        assert_eq!(clean("a\x1b[2Jb\n\u{202e}gpj.exe"), "a\u{fffd}[2Jb\u{fffd}\u{fffd}gpj.exe");
        assert_eq!(clean("Zoë 日本 🙂"), "Zoë 日本 🙂");
    }

    #[test]
    fn sizes_and_times() {
        assert_eq!([0, 999, 1000, 9_949, 12_345, 999_600, 5_000_000_000].map(size), ["0 B", "999 B", "1.0 KB", "9.9 KB", "12 KB", "1.0 MB", "5.0 GB"]);
        assert_eq!(when(now_ms() - 5 * 60_000 - 5), "5 min ago");
        assert_eq!(when(now_ms() + 24 * 3_600_000 + 5000), "24 hours");
    }

    #[test]
    fn a_link_fits_next_to_text() {
        let q = qr(&format!("sharezone:join:{}", "a".repeat(103)));
        assert!(q.len() <= 24 && q.iter().all(|l| l.chars().count() == q[0].chars().count()), "{}", q.len());
    }
}
