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
static PHYSICAL_MOUSE_TOUCHED: AtomicBool = AtomicBool::new(false);
static WATCHDOG_SPAWNED: AtomicBool = AtomicBool::new(false);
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
        let _ = SystemParametersInfoW(
            SPI_SETCURSORS,
            0,
            None,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
}

fn ensure_uncloak_worker() {
    let _ = UNCLOAK_THREAD.get_or_init(|| {
        let handle = thread::Builder::new()
            .name("skydive-cursor-uncloak".into())
            .spawn(|| loop {
                thread::park();
                if PHYSICAL_MOUSE_TOUCHED.load(Ordering::Acquire)
                    && OS_CURSOR_CLOAKED.load(Ordering::Acquire)
                {
                    restore_os_cursor_sync();
                }
            })
            .expect("spawn cursor uncloak worker");
        handle.thread().clone()
    });
}

fn ensure_crash_watchdog_spawned() {
    if WATCHDOG_SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let pid = std::process::id().to_string();
        let _ = Command::new(exe)
            .args(["--cursor-watchdog", &pid])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

/// Replaces the 14 standard Windows hardware cursors with a transparent 32×32 cursor
/// in session memory (never writes to the Registry).
pub fn cloak_os_cursor() {
    ensure_uncloak_worker();
    ensure_crash_watchdog_spawned();

    let Ok(_guard) = CLOAK_LOCK.lock() else {
        return;
    };
    if OS_CURSOR_CLOAKED.load(Ordering::Acquire) {
        return;
    }

    // Monochrome 32×32 transparent mask: AND = 1 (0xFF), XOR = 0 (0x00).
    let and_plane = [0xFFu8; 128];
    let xor_plane = [0x00u8; 128];

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let mut any_set = false;
        for &id in &SYSTEM_CURSOR_IDS {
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
        if any_set {
            OS_CURSOR_CLOAKED.store(true, Ordering::Release);
        }
    }
}

/// Immediately reloads the user's real Windows system cursors if currently cloaked.
pub fn restore_os_cursor_sync() {
    if !OS_CURSOR_CLOAKED.load(Ordering::Acquire) {
        return;
    }
    let Ok(_guard) = CLOAK_LOCK.lock() else {
        return;
    };
    if OS_CURSOR_CLOAKED.swap(false, Ordering::AcqRel) {
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_SETCURSORS,
                0,
                None,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
    }
}

/// Clears the latched physical-mouse-touched flag right when an AI cursor session begins.
pub fn clear_physical_mouse_touched() {
    PHYSICAL_MOUSE_TOUCHED.store(false, Ordering::Release);
}

/// Atomically consumes whether physical mouse input or takeover was detected.
pub fn take_physical_mouse_touched() -> bool {
    PHYSICAL_MOUSE_TOUCHED.swap(false, Ordering::AcqRel)
}

/// Lock-free notification invoked from `WH_MOUSE_LL` / Double-Escape hooks.
/// Wakes the dedicated uncloak thread immediately so the OS cursor reappears in <2 ms.
pub fn notify_physical_mouse_input() {
    PHYSICAL_MOUSE_TOUCHED.store(true, Ordering::Release);
    if OS_CURSOR_CLOAKED.load(Ordering::Acquire) {
        if let Some(th) = UNCLOAK_THREAD.get() {
            th.unpark();
        }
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
