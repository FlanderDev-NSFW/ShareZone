//! Entry metadata: the plaintext inside an entry's encrypted `meta_ct` (DESIGN.md §5.4).

use serde::{Deserialize, Serialize};
use sharezone_proto::limits::MAX_META_CT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// Serialize, shortening the name if needed so the ciphertext fits the server's limit.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut m = self.clone();
        m.name = shorten_name(&m.name, MAX_NAME_CHARS);
        m.mime = m.mime.chars().take(127).collect();
        let v = serde_json::to_vec(&m).expect("meta serializes");
        debug_assert!(v.len() + sharezone_crypto::blob::OVERHEAD <= MAX_META_CT);
        v
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        serde_json::from_slice(b).ok()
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
        let m = EntryMeta {
            name: format!("{}.jpg", "ä".repeat(2000)),
            size: 1,
            mime: "image/jpeg".into(),
            kind: EntryKind::Photo,
            blake3: "00".repeat(32),
            taken_at: Some(1),
        };
        let b = m.to_bytes();
        assert!(b.len() + sharezone_crypto::blob::OVERHEAD <= MAX_META_CT);
        let back = EntryMeta::from_bytes(&b).unwrap();
        assert!(back.name.ends_with(".jpg"));
        assert_eq!(back.name.chars().count(), MAX_NAME_CHARS);
    }
}
