use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, Thread};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateCursor, DestroyCursor, SetSystemCursor, SystemParametersInfoW, SPI_SETCURSORS,
    SYSTEM_CURSOR_ID, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Standard Windows system cursor IDs replaced while the AI owns the cursor.
const SYSTEM_CURSOR_IDS: [u32; 14] = [
    32512, // OCR_NORMAL
    32513, // OCR_IBEAM
    32514, // OCR_WAIT
    32515, // OCR_CROSS
    32516, // OCR_UP
    32642, // OCR_SIZENWSE
    32643, // OCR_SIZENESW
    32644, // OCR_SIZEWE
    32645, // OCR_SIZENS
    32646, // OCR_SIZEALL
    32648, // OCR_NO
    32649, // OCR_HAND
    32650, // OCR_APPSTARTING
    32651, // OCR_HELP
];

static OS_CURSOR_CLOAKED: AtomicBool = AtomicBool::new(false);
// Separate from the overlay's consumable mouse event. Only a successful Windows
// restore may clear a pending restore request.
static RESTORE_REQUESTED: AtomicBool = AtomicBool::new(false);
static PHYSICAL_MOUSE_TOUCHED: AtomicBool = AtomicBool::new(false);
static OVERLAY_READY: AtomicBool = AtomicBool::new(false);
static WATCHDOG_ALIVE: AtomicBool = AtomicBool::new(false);
static UNCLOAK_THREAD: OnceLock<Thread> = OnceLock::new();
static CLOAK_LOCK: Mutex<()> = Mutex::new(());

fn parse_watchdog_from_args<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        if s == "--cursor-watchdog" {
            return iter.next().and_then(|v| v.as_ref().trim().parse::<u32>().ok());
        }
        if let Some(rest) = s.strip_prefix("--cursor-watchdog=") {
            return rest.trim().parse::<u32>().ok();
        }
    }
    None
}

/// Checks CLI arguments for `--cursor-watchdog <parent_pid>`.
pub fn parse_watchdog_arg() -> Option<u32> {
    parse_watchdog_from_args(std::env::args().skip(1))
}

/// Blocks at 0% CPU until `parent_pid` exits, then unconditionally reloads system cursors.
pub fn run_watchdog_for_parent(parent_pid: u32) {
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
            let _ = WaitForSingleObject(handle, INFINITE);
            let _ = CloseHandle(handle);
        }
        for _ in 0..5 {
            if reload_scheme() { break; }
            thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

fn reload_scheme() -> bool {
    unsafe {
        SystemParametersInfoW(SPI_SETCURSORS, 0, None,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
    }
}

pub fn overlay_ready(ready:bool) {
    OVERLAY_READY.store(ready,Ordering::Release);
    if !ready { restore_os_cursor_sync(); return; }
    if cfg!(test) || UNCLOAK_THREAD.get().is_some(){return}
    if let Ok(handle)=thread::Builder::new().name("quickshot-cursor-guard".into()).spawn(|| {
        let mut child: Option<std::process::Child>=None;
        loop {
            if RESTORE_REQUESTED.load(Ordering::Acquire) {restore_os_cursor_sync();}
            if !matches!(child.as_mut().map(|c|c.try_wait()),Some(Ok(None))){
                WATCHDOG_ALIVE.store(false,Ordering::Release);
                restore_os_cursor_sync();
                child=std::env::current_exe().ok().and_then(|exe| Command::new(exe)
                    .args(["--cursor-watchdog",&std::process::id().to_string()])
                    .creation_flags(CREATE_NO_WINDOW).spawn().ok());
            } else {WATCHDOG_ALIVE.store(true,Ordering::Release);}
            let ms=if RESTORE_REQUESTED.load(Ordering::Acquire){80}else if child.is_none(){1500}else{250};
            thread::park_timeout(std::time::Duration::from_millis(ms));
        }
    }) {let _=UNCLOAK_THREAD.set(handle.thread().clone());}
}

/// Replaces the 14 standard Windows hardware cursors with a transparent 32×32 cursor
/// in session memory (never writes to the Registry).
pub fn cloak_os_cursor() {
    if !OVERLAY_READY.load(Ordering::Acquire){return}
    let _guard = CLOAK_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    if OS_CURSOR_CLOAKED.load(Ordering::Acquire)
        || RESTORE_REQUESTED.load(Ordering::Acquire)
        || PHYSICAL_MOUSE_TOUCHED.load(Ordering::Acquire)
        || crate::safety::is_takeover_triggered()
        || !OVERLAY_READY.load(Ordering::Acquire)
        || !WATCHDOG_ALIVE.load(Ordering::Acquire)
    {
        return;
    }

    // Monochrome 32×32 transparent mask: AND = 1 (0xFF), XOR = 0 (0x00).
    let and_plane = [0xFFu8; 128];
    let xor_plane = [0x00u8; 128];

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        // Publish before the first replacement so the hook can request restoration
        // even while this thread is still installing the transparent handles.
        OS_CURSOR_CLOAKED.store(true, Ordering::Release);
        let mut any_set = false;
        for &id in &SYSTEM_CURSOR_IDS {
            if RESTORE_REQUESTED.load(Ordering::Acquire) || PHYSICAL_MOUSE_TOUCHED.load(Ordering::Acquire)
                || !OVERLAY_READY.load(Ordering::Acquire) || crate::safety::is_takeover_triggered() {
                request_restore();
                break;
            }
            if let Ok(hcur) = CreateCursor(
                hinst,
                0,
                0,
                32,
                32,
                and_plane.as_ptr() as *const core::ffi::c_void,
                xor_plane.as_ptr() as *const core::ffi::c_void,
            ) {
                // SetSystemCursor destroys `hcur` on success; only destroy it on failure.
                if SetSystemCursor(hcur, SYSTEM_CURSOR_ID(id)).is_ok() {
                    any_set = true;
                } else {
                    let _ = DestroyCursor(hcur);
                }
            }
        }
        if !any_set {
            OS_CURSOR_CLOAKED.store(false, Ordering::Release);
        }
    }
}

fn request_restore() {
    RESTORE_REQUESTED.store(true, Ordering::Release);
    if let Some(worker) = UNCLOAK_THREAD.get() { worker.unpark(); }
}

pub fn restore_os_cursor_sync() {
    let _guard = CLOAK_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    if OS_CURSOR_CLOAKED.load(Ordering::Acquire) && !reload_scheme() {
        request_restore();
        return;
    }
    OS_CURSOR_CLOAKED.store(false, Ordering::Release);
    RESTORE_REQUESTED.store(false, Ordering::Release);
}

#[cfg(test)]
/// Clears the latched physical-mouse-touched flag right when an AI cursor session begins.
pub fn clear_physical_mouse_touched() {
    PHYSICAL_MOUSE_TOUCHED.store(false, Ordering::Release);
}

/// Atomically consumes whether physical mouse input or takeover was detected.
pub fn take_physical_mouse_touched() -> bool {
    PHYSICAL_MOUSE_TOUCHED.swap(false, Ordering::AcqRel)
}

/// Lock-free notification invoked from `WH_MOUSE_LL` / Double-Escape hooks.
/// Wake the restore thread without waiting on Windows in the hook.
pub fn notify_physical_mouse_input() {
    PHYSICAL_MOUSE_TOUCHED.store(true, Ordering::Release);
    if OS_CURSOR_CLOAKED.load(Ordering::Acquire) {
        request_restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_watchdog_cli_forms() {
        assert_eq!(parse_watchdog_from_args(["--cursor-watchdog", "1234"]), Some(1234));
        assert_eq!(parse_watchdog_from_args(["--cursor-watchdog=5678"]), Some(5678));
        assert_eq!(parse_watchdog_from_args(["--other", "--cursor-watchdog", "42"]), Some(42));
        assert_eq!(parse_watchdog_from_args(["--cursor-watchdog", "nope"]), None);
        assert_eq!(parse_watchdog_from_args(["--screenshot", "out.png"]), None);
    }

    #[test]
    fn physical_mouse_latch_sets_and_clears() {
        clear_physical_mouse_touched();
        assert!(!take_physical_mouse_touched());
        notify_physical_mouse_input();
        assert!(take_physical_mouse_touched());
        assert!(!take_physical_mouse_touched());
    }
}
