//! Keep the visual glide. Only a validated directory can be opened via the shell.
use crate::a11y;
use crate::executor::{glide_mouse_to, InputGuard};
use crate::native::{self, canonical_path_eq, current_explorer_directory, ResolvedFolderRequest};
use crate::overlay::OverlayHandle;
use crate::protocol::{norm_to_screen, SpeedMode, UiElement, WindowIdentity};
use std::path::{Path,PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
};

fn screen_dims() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

fn element_box_and_center(el: &UiElement, sw: i32, sh: i32) -> ((f32, f32, f32, f32), (i32, i32)) {
    let (nx, ny) = el.center();
    let px = norm_to_screen(nx, ny, sw, sh);
    let bx = el.x / 1000.0 * sw as f32;
    let by = el.y / 1000.0 * sh as f32;
    let bw = el.w / 1000.0 * sw as f32;
    let bh = el.h / 1000.0 * sh as f32;
    ((bx, by, bw, bh), px)
}

fn normalize_nav_label(name: &str) -> String {
    let mut s = name.trim().to_ascii_lowercase();
    for suffix in [" (pinned)", ", pinned", " - pinned", " (system)"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim().to_string();
        }
    }
    s
}

fn primary_item_label(name: &str) -> String {
    let first_line = name
        .lines()
        .next()
        .unwrap_or(name)
        .split(';')
        .next()
        .unwrap_or(name);
    first_line.trim().to_ascii_lowercase()
}

fn is_known_profile_root(dir: &Path) -> bool {
    let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return false;
    };
    ["Downloads", "Documents", "Desktop", "Pictures", "Music", "Videos"]
        .iter()
        .any(|name| canonical_path_eq(dir, &profile.join(name)))
}

fn can_use_sidebar(req: &ResolvedFolderRequest) -> bool {
    if !req.is_explicit_path {
        return true;
    }
    req.canonical_dir
        .as_deref()
        .is_some_and(is_known_profile_root)
}

fn match_sidebar_item<'a>(
    nav_items: &'a [UiElement],
    req: &ResolvedFolderRequest,
) -> Option<&'a UiElement> {
    if !can_use_sidebar(req) {
        return None;
    }
    let target = req.leaf_name.trim().to_ascii_lowercase();
    nav_items
        .iter()
        .find(|el| normalize_nav_label(&el.name) == target)
}

fn match_folder_item<'a>(
    folder_items: &'a [UiElement],
    req: &ResolvedFolderRequest,
    before_dir: Option<&Path>,
    allow_search_match: bool,
) -> Option<&'a UiElement> {
    if !allow_search_match && req.is_explicit_path {
        let parent_ok = match (req.canonical_dir.as_deref().and_then(Path::parent), before_dir) {
            (Some(parent), Some(cur)) => canonical_path_eq(parent, cur),
            (_, None) => true,
            _ => false,
        };
        if !parent_ok {
            return None;
        }
    }
    let target = req.leaf_name.trim().to_ascii_lowercase();
    let matches: Vec<&UiElement> = folder_items
        .iter()
        .filter(|el| primary_item_label(&el.name) == target)
        .collect();
    if matches.len() == 1 {
        return Some(matches[0]);
    }
    None
}

pub fn open_folder_animated(
    raw_query: &str,
    expected: Option<&WindowIdentity>,
    speed_mode: SpeedMode,
    overlay: &OverlayHandle,
    guard: &InputGuard,
) -> Result<(String, WindowIdentity, Instant), String> {
    let (sw, sh) = screen_dims();

    if guard.stopped() { return Err("Navigation cancelled".into()); }
    let mut windows = native::list_windows()?.into_iter().filter(|w|
        w.process.eq_ignore_ascii_case("explorer.exe") && native::is_explorer_window(HWND(w.hwnd as *mut _)));
    let first = windows.next();
    let chosen = if let Some(bound) = expected.filter(|w| native::is_file_manager(w)) {
        native::verify_window_alive(bound)?;
        Some(bound.clone())
    } else if windows.next().is_some() {
        native::foreground_identity().filter(|w| w.process.eq_ignore_ascii_case("explorer.exe")
            && native::is_explorer_window(HWND(w.hwnd as *mut _)))
    } else { first };
    let Some(win) = chosen else {
        // Multiple windows with no foreground Explorer must never be selected by Z order.
        native::checked_folder_path(raw_query)?;
        if guard.stopped() { return Err("Navigation cancelled".into()); }
        return native::open_folder(raw_query);
    };
    let before=current_explorer_directory(HWND(win.hwnd as *mut _));
    let req=native::resolve_explorer_folder_request(raw_query,before.as_deref())?;
    let dir=req.canonical_dir.as_ref().ok_or("No unique local folder. Supply its full path.")?;
    if guard.stopped() { return Err("Navigation cancelled".into()); }
    let win=native::activate_window(&win)?;
    if let Ok(layout)=a11y::scan_explorer_layout(win.hwnd) {
        if let Some(el)=match_sidebar_item(&layout.nav_items,&req)
            .or_else(||match_folder_item(&layout.folder_items,&req,before.as_deref(),false)) {
            let ((x,y,w,h),px)=element_box_and_center(el,sw,sh);
            native::verify_window_foreground(&win)?;
            overlay.add_target_box(x,y,w,h,Some(req.leaf_name.clone()),Some("cyan"),Duration::from_millis(900));
            glide_mouse_to(px,speed_mode,overlay,guard,sw,sh).map_err(|e|e.message)?;
        }
    }
    native::navigate_directory(&win,dir,guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::visual_glide_plan;

    fn item(id: usize, role: &str, name: &str) -> UiElement {
        UiElement {
            id,
            role: role.into(),
            name: name.into(),
            x: 10.0,
            y: 10.0,
            w: 100.0,
            h: 24.0,
        }
    }

    #[test]
    fn matches_sidebar_and_pinned_labels() {
        assert_eq!(normalize_nav_label("Downloads (Pinned)"), "downloads");
        assert_eq!(normalize_nav_label("Documents, pinned"), "documents");
        assert_eq!(primary_item_label("QuickShot; File folder"), "quickshot");

        let req = ResolvedFolderRequest {
            canonical_dir: None,
            leaf_name: "Downloads".into(),
            is_explicit_path: false,
        };
        let nav = vec![
            item(1, "TreeItem", "Home"),
            item(2, "TreeItem", "Downloads (Pinned)"),
        ];
        assert_eq!(match_sidebar_item(&nav, &req).unwrap().id, 2);

        let files = vec![
            item(3, "ListItem", "Desktop"),
            item(4, "ListItem", "Downloads\nSystem folder"),
        ];
        assert_eq!(
            match_folder_item(&files, &req, None, false).unwrap().id,
            4
        );
    }

    #[test]
    fn visual_glide_duration_is_smooth_and_bounded() {
        let (d_del, _) = visual_glide_plan((100, 100), (900, 500), SpeedMode::Deliberate);
        let (d_bal, _) = visual_glide_plan((100, 100), (900, 500), SpeedMode::Balanced);
        let (d_fast, _) = visual_glide_plan((100, 100), (900, 500), SpeedMode::Fast);
        assert!(d_del > d_bal && d_bal > d_fast);
        assert!(d_fast.as_millis() >= 170 && d_del.as_millis() <= 920);
    }
}
