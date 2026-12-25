//! What the platforms tell the zones, and what the user can choose about it.

/// Who may get files without asking (DESIGN.md §2 "Request policy").
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPolicy {
    /// The user's own devices get files without a prompt; other users' requests ask. Default.
    OwnAuto,
    AlwaysAsk,
    AlwaysAuto,
}

impl RequestPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OwnAuto => "own_auto",
            Self::AlwaysAsk => "always_ask",
            Self::AlwaysAuto => "always_auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "own_auto" => Self::OwnAuto,
            "always_ask" => Self::AlwaysAsk,
            "always_auto" => Self::AlwaysAuto,
            _ => return None,
        })
    }
}

/// The source device's situation when a request arrives (the platform knows it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Conditions {
    pub metered: bool,
    pub low_battery: bool,
}

/// Encrypts the device key seed at rest, e.g. with an Android Keystore key that never leaves
/// the secure hardware. Errors are reported as strings because they cross the FFI boundary.
pub trait KeyWrapper: Send + Sync {
    fn wrap(&self, plain: Vec<u8>) -> Result<Vec<u8>, String>;
    fn unwrap(&self, wrapped: Vec<u8>) -> Result<Vec<u8>, String>;
}
