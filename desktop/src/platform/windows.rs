//! Windows: a named pipe for the single instance, the Run key, toast notifications, Credential
//! Manager, power and network state, file ids and shell thumbnails (DESIGN.md §12.6).

use std::ffi::c_void;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SHARING_VIOLATION, HANDLE, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, ReleaseDC};
use windows::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FileIdInfo, GetFileInformationByHandleEx, PIPE_ACCESS_INBOUND, SECURITY_IDENTIFICATION,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT};
use windows::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, GetSystemPowerStatus, PowerRegisterSuspendResumeNotification, PowerUnregisterSuspendResumeNotification, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY, SetCurrentProcessExplicitAppUserModelID};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};
use zeroize::Zeroizing;

use super::{APP_ID, Request};

/// What keeps the key that wraps the device key, in the middle of a sentence.
pub const KEY_STORE: &str = "Windows Credential Manager";

fn is_win32(e: &std::io::Error, code: WIN32_ERROR) -> bool {
    e.raw_os_error() == Some(code.0 as i32)
}

// ------------------------------------------------------------------------- one instance

/// The pipe for a profile: named after its folder, which is different for every user.
fn pipe_name(socket: &Path) -> String {
    let h = blake3::hash(socket.to_string_lossy().to_lowercase().as_bytes()).to_hex();
    format!(r"\\.\pipe\sharezone-{}", &h[..32])
}

/// One end of the pipe, waiting for a client. Only this user (and administrators) can write to
/// it: that is the default access of a pipe.
fn create_pipe(name: &HSTRING, first: bool) -> windows::core::Result<OwnedHandle> {
    let mode = if first { PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE } else { PIPE_ACCESS_INBOUND };
    let h = unsafe { CreateNamedPipeW(name, mode, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 0, 64 * 1024, 0, None) };
    if h.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// Become the one running instance, or hand `req` to the one that runs and return `None`.
/// The listener's requests arrive on `on_request`, from a background thread.
pub fn single_instance(socket: &Path, req: &Request, on_request: impl Fn(Request) + Send + 'static) -> std::io::Result<Option<InstanceGuard>> {
    let name = pipe_name(socket);
    let end = Instant::now() + Duration::from_secs(10);
    let mut pipe = loop {
        match OpenOptions::new().write(true).security_qos_flags(SECURITY_IDENTIFICATION.0).open(&name) {
            Ok(mut f) => {
                // The running instance may come to the front on our behalf.
                let mut pid = 0;
                unsafe {
                    if GetNamedPipeServerProcessId(HANDLE(f.as_raw_handle()), &mut pid).is_ok() {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                }
                f.write_all(req.encode().as_bytes())?;
                f.sync_all()?; // until it was read
                return Ok(None);
            }
            Err(e) if is_win32(&e, ERROR_FILE_NOT_FOUND) => match create_pipe(&HSTRING::from(&name), true) {
                Ok(p) => break p,
                // Another process got there first: hand over to it.
                Err(e) if Instant::now() >= end => return Err(e.into()),
                Err(_) => {}
            },
            Err(e) if is_win32(&e, ERROR_PIPE_BUSY) && Instant::now() < end => {}
            Err(e) => return Err(e),
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    std::thread::Builder::new().name("instance".into()).spawn(move || {
        let name = HSTRING::from(name);
        loop {
            let connected = match unsafe { ConnectNamedPipe(HANDLE(pipe.as_raw_handle()), None) } {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            };
            // The next end exists before this one is read and closed, so a launch in between
            // never finds the pipe missing (and takes itself for the first instance).
            let next = loop {
                match create_pipe(&name, false) {
                    Ok(p) => break p,
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            };
            let current = File::from(std::mem::replace(&mut pipe, next));
            if connected {
                let lines: Vec<String> = BufReader::new(current).lines().map_while(Result::ok).take(10_000).collect();
                if let Some(r) = Request::decode(lines) {
                    on_request(r);
                }
            }
        }
    })?;
    Ok(Some(InstanceGuard))
}

/// The pipe goes away with the process.
pub struct InstanceGuard;

/// Nothing to do: the next process waits for this one to end ([`wait_for_exit`]).
pub fn release_instance(_socket: &Path) {}

/// Wait for another process to end (restarting after signing out): until then it owns the
/// pipe and has the database open.
pub fn wait_for_exit(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 20_000);
            let _ = CloseHandle(h);
        }
    }
}

// ------------------------------------------------------------------------- autostart, identity

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("ShareZone");

fn set_reg(key: PCWSTR, value: PCWSTR, data: &str) -> std::io::Result<()> {
    let data: Vec<u16> = data.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, value, REG_SZ.0, Some(data.as_ptr().cast()), (data.len() * 2) as u32) }.ok().map_err(Into::into)
}

/// Start in the tray at login (the user's Run key, also shown in Task Manager → Startup apps).
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    if on {
        return set_reg(RUN_KEY, RUN_VALUE, &format!("\"{}\" --background", std::env::current_exe()?.display()));
    }
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        r => r.ok().map_err(Into::into),
    }
}

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

/// The name that notifications are shown under. Windows only shows toasts of a program it
/// knows by an id; for one without a store package this key is enough.
pub fn register_app() {
    let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    if let Err(e) = set_reg(PCWSTR(key.as_ptr()), w!("DisplayName"), "ShareZone") {
        tracing::warn!("registering for notifications failed: {e}");
    }
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID)) };
}

// ------------------------------------------------------------------------- notifications

/// A toast; failures (notifications off) are ignored.
pub fn notify(summary: &str, body: &str) {
    if let Err(e) = notify_rust::Notification::new().app_id(APP_ID).summary(summary).body(body).show() {
        tracing::debug!("notification failed: {e}");
    }
}

/// A toast with Send and Decline; blocks until one is clicked (`None`: dismissed, or clicked
/// elsewhere). It moves to the notification center after a while, where it still works.
pub fn ask(summary: &str, body: &str) -> Option<bool> {
    let handle = notify_rust::Notification::new()
        .app_id(APP_ID)
        .summary(summary)
        .body(body)
        .action("send", "Send")
        .action("decline", "Decline")
        .timeout(notify_rust::Timeout::Never)
        .show()
        .ok()?;
    let mut choice = None;
    handle.wait_for_action(|a| {
        choice = match a {
            "send" => Some(true),
            "decline" => Some(false),
            _ => None,
        }
    });
    choice
}

// ------------------------------------------------------------------------- key store

fn credential_name(server_host: &str) -> HSTRING {
    HSTRING::from(format!("ShareZone/device-seed-wrap/{server_host}"))
}

/// Fetch (or create) the 32-byte wrapping key for `server_host` from Credential Manager, which
/// encrypts it with the user's login and keeps it on this computer.
pub async fn stored_key(server_host: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let name = credential_name(server_host);
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    match unsafe { CredReadW(&name, CRED_TYPE_GENERIC, None, &mut cred) } {
        Ok(()) => unsafe {
            let c = &*cred;
            let blob = if c.CredentialBlob.is_null() { &[][..] } else { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize) };
            let key = blob.try_into().map(Zeroizing::new).map_err(|_| "stored key has the wrong length".to_string());
            CredFree(cred as *const c_void);
            return key;
        },
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => {}
        Err(e) => return Err(format!("reading the key failed: {e}")),
    }
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(key.as_mut()).map_err(|e| e.to_string())?;
    let mut user: Vec<u16> = "ShareZone device key".encode_utf16().chain([0]).collect();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_ptr() as *mut u16),
        CredentialBlobSize: key.len() as u32,
        CredentialBlob: key.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("storing the key failed: {e}"))?;
    Ok(key)
}

/// Delete the wrapping key for `server_host`. Returns how many items were removed.
pub async fn forget_key(server_host: &str) -> Result<usize, String> {
    match unsafe { CredDeleteW(&credential_name(server_host), CRED_TYPE_GENERIC, None) } {
        Ok(()) => Ok(1),
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(0),
        Err(e) => Err(e.to_string()),
    }
}

// ------------------------------------------------------------------------- network and power

/// Metered network (Settings → Network → "Metered connection"). Unknown counts as "no".
pub async fn metered() -> bool {
    let probe = tokio::task::spawn_blocking(|| {
        let cost = NetworkInformation::GetInternetConnectionProfile()?.GetConnectionCost()?.NetworkCostType()?;
        windows::core::Result::Ok(matches!(cost, NetworkCostType::Fixed | NetworkCostType::Variable))
    });
    matches!(tokio::time::timeout(Duration::from_secs(2), probe).await, Ok(Ok(Ok(true))))
}

/// On battery with 15 % or less (255 = unknown).
pub fn low_battery() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok() && s.ACLineStatus == 0 && s.BatteryLifePercent <= 15
}

unsafe extern "system" fn on_power_event(tx: *const c_void, event: u32, _setting: *const c_void) -> u32 {
    let tx = unsafe { &*(tx as *const mpsc::UnboundedSender<bool>) };
    match event {
        PBT_APMSUSPEND => drop(tx.send(true)),
        PBT_APMRESUMEAUTOMATIC => drop(tx.send(false)),
        _ => {}
    }
    0
}

/// Sends `true` before the machine suspends and `false` after it resumes.
pub async fn watch_sleep(tx: mpsc::UnboundedSender<bool>) {
    let closed = tx.clone();
    let tx = Box::new(tx);
    // Scoped: the raw pointers must not live across the await below.
    let registered = {
        let params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(on_power_event), Context: &*tx as *const _ as *mut c_void };
        let mut handle = std::ptr::null_mut();
        let r = unsafe { PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, HANDLE(&params as *const _ as *mut c_void), &mut handle) };
        r.ok().map(|_| handle as usize)
    };
    match registered {
        Ok(handle) => {
            closed.closed().await;
            let _ = unsafe { PowerUnregisterSuspendResumeNotification(windows::Win32::System::Power::HPOWERNOTIFY(handle as isize)) };
        }
        Err(e) => tracing::info!("no suspend notifications: {e}"),
    }
}

// ------------------------------------------------------------------------- files

fn id_info(path: &Path) -> Option<FILE_ID_INFO> {
    // No access rights: enough for the id, never blocked by another program's lock, and it
    // doesn't fetch files that are only in the cloud.
    let f = OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(path).ok()?;
    let mut info = FILE_ID_INFO::default();
    unsafe { GetFileInformationByHandleEx(HANDLE(f.as_raw_handle()), FileIdInfo, (&raw mut info).cast(), size_of::<FILE_ID_INFO>() as u32) }.ok()?;
    Some(info)
}

/// The volume a folder is on: changes when its disk is removed or replaced.
pub fn volume_of(path: &Path) -> Option<u64> {
    id_info(path).map(|i| i.VolumeSerialNumber)
}

/// `(volume, file number)`: stays the same across renames.
pub fn file_id(path: &Path, _m: &Metadata) -> Option<(u64, u128)> {
    id_info(path).map(|i| (i.VolumeSerialNumber, u128::from_le_bytes(i.FileId.Identifier)))
}

/// Hidden or system files and folders (`desktop.ini`, `Thumbs.db`).
pub fn hidden(m: &Metadata) -> bool {
    m.file_attributes() & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0
}

/// Only a placeholder (OneDrive "available online"): reading it would download it. It counts
/// as a file once its content is on the disk.
pub fn cloud_only(m: &Metadata) -> bool {
    m.file_attributes() & (FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0) != 0
}

/// Whether a program still has the file open for writing: a copy gets its final size at the
/// start, so size and time alone don't show that it's unfinished.
pub fn being_written(path: &Path) -> bool {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0).open(path).is_err_and(|e| is_locked(&e))
}

/// A read that failed only because another program has the file locked.
pub fn is_locked(e: &std::io::Error) -> bool {
    is_win32(e, ERROR_SHARING_VIOLATION) || is_win32(e, ERROR_LOCK_VIOLATION)
}

/// The preview Explorer shows: videos, HEIC and whatever else has a handler installed.
pub fn system_thumbnail(path: &Path, edge: u32) -> Option<image::DynamicImage> {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let img = (|| {
            let item: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
            let size = windows::Win32::Foundation::SIZE { cx: edge as i32, cy: edge as i32 };
            let bmp = item.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK).ok()?;
            let img = bitmap_to_image(bmp);
            let _ = DeleteObject(bmp.into());
            img
        })();
        if com.is_ok() {
            CoUninitialize();
        }
        img
    }
}

unsafe fn bitmap_to_image(bmp: HBITMAP) -> Option<image::DynamicImage> {
    let mut b = BITMAP::default();
    if unsafe { GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some((&raw mut b).cast())) } == 0 {
        return None;
    }
    let (w, h) = (b.bmWidth, b.bmHeight);
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
        return None;
    }
    let mut info = BITMAPINFO {
        // Negative height: top row first.
        bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let lines = unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        n
    };
    if lines != h {
        return None;
    }
    let rgb = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    image::RgbImage::from_raw(w as u32, h as u32, rgb).map(Into::into)
}

/// A helper program, without a console window of its own.
pub fn helper(program: &str) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW.0);
    c
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "Windows PC".into())
}
