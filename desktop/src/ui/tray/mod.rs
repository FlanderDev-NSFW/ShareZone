//! The tray icon (DESIGN.md §12.1): StatusNotifierItem on Linux, the notification area on
//! Windows. `spawn` starts it on its own thread and says whether there is a tray at all.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{remove, spawn};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{remove, spawn};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrayState {
    pub active: bool,
    pub paused: bool,
    /// Questions and codes that need the user.
    pub waiting: usize,
    pub problem: Option<String>,
}

impl TrayState {
    /// The icon turns amber.
    fn attention(&self) -> bool {
        self.problem.is_some() || self.paused
    }

    fn description(&self) -> String {
        match (&self.problem, self.paused, self.waiting) {
            (Some(p), _, _) => p.clone(),
            (_, true, _) => "Sharing paused".into(),
            (_, _, 1) => "A question is waiting for you".to_string(),
            (_, _, n) if n > 0 => format!("{n} questions are waiting for you"),
            _ if self.active => "Sharing new files".into(),
            _ => "Not set up yet".into(),
        }
    }
}
