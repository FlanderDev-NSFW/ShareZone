//! What a zone's list says about a file.

use serde::{Deserialize, Serialize};

/// One that a later version adds counts as [`EntryKind::Other`] here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", from = "String")]
pub enum EntryKind {
    Photo,
    Video,
    Screenshot,
    ScreenRecording,
    Download,
    Other,
}

impl EntryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Photo => "photo",
            Self::Video => "video",
            Self::Screenshot => "screenshot",
            Self::ScreenRecording => "screen_recording",
            Self::Download => "download",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "photo" => Self::Photo,
            "video" => Self::Video,
            "screenshot" => Self::Screenshot,
            "screen_recording" => Self::ScreenRecording,
            "download" => Self::Download,
            _ => Self::Other,
        }
    }
}

impl From<String> for EntryKind {
    fn from(s: String) -> Self {
        Self::parse(&s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryMeta {
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub kind: EntryKind,
    /// BLAKE3 of the file bytes, hex.
    pub blake3: String,
    /// When the photo/video was taken or the file created (Unix ms), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<i64>,
}

/// Longest file name kept in metadata (in chars); longer names are shortened, keeping the extension.
pub const MAX_NAME_CHARS: usize = 255;

impl EntryMeta {
    /// So that it always fits into a list.
    pub fn shortened(mut self) -> Self {
        self.name = shorten_name(&self.name, MAX_NAME_CHARS);
        self.mime = self.mime.chars().take(127).collect();
        self
    }
}

fn shorten_name(name: &str, max: usize) -> String {
    let n = name.chars().count();
    if n <= max {
        return name.to_string();
    }
    let ext: String = match name.rfind('.') {
        Some(i) if name.len() - i <= 16 => name[i..].to_string(),
        _ => String::new(),
    };
    let keep = max - ext.chars().count() - 1;
    format!("{}…{ext}", name.chars().take(keep).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_fit() {
        let m = EntryMeta { name: format!("{}.jpg", "ä".repeat(2000)), size: 1, mime: "x".repeat(300), kind: EntryKind::Photo, blake3: "00".repeat(32), taken_at: Some(1) };
        let m = m.shortened();
        assert!(m.name.ends_with(".jpg"));
        assert_eq!((m.name.chars().count(), m.mime.len()), (MAX_NAME_CHARS, 127));
        assert_eq!(m.clone().shortened(), m);
    }

    #[test]
    fn kinds() {
        for k in ["photo", "video", "screenshot", "screen_recording", "download", "other"] {
            let read: EntryKind = serde_json::from_str(&format!("\"{k}\"")).unwrap();
            assert_eq!((read.as_str(), serde_json::to_string(&read).unwrap()), (k, format!("\"{k}\"")));
        }
        assert_eq!(serde_json::from_str::<EntryKind>("\"hologram\"").unwrap(), EntryKind::Other);
    }
}
