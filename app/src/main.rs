#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod a11y;
mod app_catalog;
mod app_search;
mod audio;
mod bridge;
mod browser_nav;
mod price_intent;
mod brain;
mod capture;
mod cdp;
mod creative;
mod cursor_cloak;
mod events;
mod executor;
mod explorer_nav;
mod gemini_live;
mod inference;
mod agent;
mod native;
mod overlay;
mod protocol;
mod safety;
mod task_state;
mod ui;

use eframe::egui::Vec2;
use overlay::OverlayHandle;
use std::path::PathBuf;
use ui::QuickShotApp;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn parse_screenshot_arg() -> Option<PathBuf> {
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--screenshot" {
            return args.get(i + 1).map(PathBuf::from);
        }
        if let Some(rest) = args[i].strip_prefix("--screenshot=") {
            if !rest.is_empty() {
                return Some(PathBuf::from(rest));
            }
        }
        i += 1;
    }
    None
}

fn main() -> eframe::Result<()> {
    if let Some(parent_pid) = cursor_cloak::parse_watchdog_arg() {
        cursor_cloak::run_watchdog_for_parent(parent_pid);
        return Ok(());
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        cursor_cloak::restore_os_cursor_sync();
        default_hook(info);
    }));

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let screenshot_path = parse_screenshot_arg();

    // Start low-level kill-switch / physical-mouse-takeover hooks and click-through overlay
    safety::start_hooks();
    let overlay = OverlayHandle::start();

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("QuickShot — Live workspace")
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!(
                    "../browser-extension/quickshot.png"
                ))
                .expect("embedded QuickShot icon"),
            )
            .with_inner_size(ui::WORKSPACE_SIZE)
            .with_min_inner_size(Vec2::new(420.0, 64.0)),
        ..Default::default()
    };

    eframe::run_native(
        "QuickShot",
        options,
        Box::new(move |cc| {
            let hud_hwnd = extract_hwnd(cc);
            Ok(Box::new(QuickShotApp::new(
                cc,
                overlay.clone(),
                hud_hwnd,
                screenshot_path.clone(),
            )))
        }),
    )
}

fn extract_hwnd(cc: &eframe::CreationContext<'_>) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}
