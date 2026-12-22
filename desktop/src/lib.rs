//! ShareZone for the Linux and Windows desktop (DESIGN.md §12). The library half holds
//! everything that doesn't draw: the engine (detection, index, sync) and the platform glue. The
//! GPUI window and the tray live in the binary.

pub mod engine;
pub mod icon;
pub mod platform;
pub mod update;
