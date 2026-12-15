//! The notification area (Shell_NotifyIcon): a hidden window on its own thread owns the icon
//! and shows the menu; state changes reach it as posted messages.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use sharezone_desktop::icon::icon_rgba;
use tokio::sync::{mpsc, watch};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, HMENU, MF_SEPARATOR,
    MF_STRING, MSG, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetMenuDefaultItem, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenu,
    WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::TrayState;
use crate::ui::UiMsg;

/// The icon's mouse events, and "the state changed".
const WM_ICON: u32 = WM_APP + 1;
const WM_STATE: u32 = WM_APP + 2;

struct Tray {
    tx: mpsc::UnboundedSender<UiMsg>,
    state: watch::Receiver<TrayState>,
    /// Explorer restarted: its icons have to be added again.
    taskbar_created: u32,
    icon: HICON,
}

/// The tray's window, for [`remove`].
static WINDOW: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Start the tray on its own thread. There always is a notification area, even when Explorer
/// isn't up yet at login: the icon is added when it announces itself.
pub fn spawn(tx: mpsc::UnboundedSender<UiMsg>, state: watch::Receiver<TrayState>) -> bool {
    let (ok_tx, ok_rx) = std::sync::mpsc::channel();
    let r = std::thread::Builder::new().name("tray".into()).spawn(move || match unsafe { create(tx, state.clone()) } {
        Ok(hwnd) => {
            let _ = ok_tx.send(true);
            let target = hwnd.0 as isize;
            let mut state = state;
            std::thread::spawn(move || {
                futures_lite::future::block_on(async move {
                    while state.changed().await.is_ok() {
                        state.borrow_and_update();
                        let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_STATE, WPARAM(0), LPARAM(0)) };
                    }
                })
            });
            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
        }
        Err(e) => {
            tracing::warn!("no tray: {e}");
            let _ = ok_tx.send(false);
        }
    });
    r.is_ok() && ok_rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
}

unsafe fn create(tx: mpsc::UnboundedSender<UiMsg>, state: watch::Receiver<TrayState>) -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("ShareZoneTray");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() });
        // A normal window that is never shown: message-only windows don't get "TaskbarCreated".
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("ShareZone tray"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(instance.into()), None)?;
        TRAY.set(Some(Tray { tx, state, taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")), icon: HICON::default() }));
        WINDOW.store(hwnd.0 as isize, Ordering::Release);
        update(hwnd, true);
        Ok(hwnd)
    }
}

/// Take the icon away before the process ends; Windows would show it until the mouse passes.
pub fn remove() {
    let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut _);
    let data = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() };
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
}

/// Add the icon, or bring it up to date with the state.
fn update(hwnd: HWND, add: bool) {
    TRAY.with_borrow_mut(|t| {
        let Some(t) = t else { return };
        let state = t.state.borrow().clone();
        let old = std::mem::replace(&mut t.icon, icon(state.attention()));
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_ICON,
            hIcon: t.icon,
            ..Default::default()
        };
        // At most 127 UTF-16 units and a terminator.
        for (d, s) in data.szTip[..127].iter_mut().zip(format!("ShareZone: {}", state.description()).encode_utf16()) {
            *d = s;
        }
        unsafe {
            if add || !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
                let _ = Shell_NotifyIconW(NIM_ADD, &data);
            }
            let _ = DestroyIcon(old);
        }
    });
}

fn icon(attention: bool) -> HICON {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
    let mut px = icon_rgba(size as u32, attention);
    for p in px.chunks_exact_mut(4) {
        p.swap(0, 2); // RGBA → BGRA
    }
    // With an alpha channel the mask isn't used, but it has to be there (rows of whole words).
    let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
    unsafe { CreateIcon(None, size, size, 1, 32, mask.as_ptr(), px.as_ptr()) }.unwrap_or_default()
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let created = TRAY.with_borrow(|t| t.as_ref().map_or(0, |t| t.taskbar_created));
    match msg {
        WM_ICON => match lparam.0 as u32 {
            WM_LBUTTONUP => send(UiMsg::Show),
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd),
            _ => {}
        },
        WM_STATE => update(hwnd, false),
        m if m == created && created != 0 => update(hwnd, true),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

fn send(m: UiMsg) {
    TRAY.with_borrow(|t| {
        if let Some(t) = t {
            let _ = t.tx.send(m);
        }
    });
}

fn menu(hwnd: HWND) {
    // The menu runs its own message loop: nothing may stay borrowed while it is open.
    let Some(state) = TRAY.with_borrow(|t| t.as_ref().map(|t| t.state.borrow().clone())) else { return };
    const OPEN: usize = 1;
    const SYNC: usize = 2;
    const PAUSE: usize = 3;
    const RESUME: usize = 4;
    const QUIT: usize = 5;
    let add = |m: HMENU, id: usize, text: &str| {
        let _ = unsafe { AppendMenuW(m, MF_STRING, id, &HSTRING::from(text)) };
    };
    let picked = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        add(m, OPEN, "Open ShareZone");
        let _ = SetMenuDefaultItem(m, OPEN as u32, 0);
        if state.active {
            add(m, SYNC, "Sync now");
            if state.paused {
                add(m, RESUME, "Resume sharing");
            } else {
                add(m, PAUSE, "Pause sharing for 1 hour");
            }
        }
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        add(m, QUIT, "Quit");
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without these two the menu doesn't close when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN, at.x, at.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        picked.0 as usize
    };
    match picked {
        OPEN => send(UiMsg::Show),
        SYNC => send(UiMsg::SyncNow),
        PAUSE => send(UiMsg::Pause(Some(Duration::from_secs(3600)))),
        RESUME => send(UiMsg::Resume),
        QUIT => send(UiMsg::Quit),
        _ => {}
    }
}
