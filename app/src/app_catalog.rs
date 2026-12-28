//! Universal, read-only Windows installed-app discovery and verified resolution.
//! Discovers apps strictly from trusted Windows registration locations:
//!   - System & per-user Start Menu `.lnk` shortcuts (resolved via `IShellLinkW`)
//!   - `shell:AppsFolder` (Microsoft Store / MSIX / UWP packages + registered Win32 apps)
//! Never accepts arbitrary executable paths or command lines from the caller or AI.
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, PCWSTR, PWSTR},
    Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STGM_READ,
        },
        UI::Shell::{
            BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellLinkW,
            SHGetKnownFolderItem, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT,
            SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
        },
    },
};

const CACHE_TTL: Duration = Duration::from_secs(30);

const BLOCKED_EXES: &[&str] = &[
    "wt.exe",
    "windowsterminal.exe",
    "mintty.exe",
    "python.exe",
    "pythonw.exe",
    "py.exe",
    "git-bash.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "bash.exe",
    "wsl.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "regedit.exe",
    "rundll32.exe",
    "msiexec.exe",
];

const REJECTED_NAME_WORDS: &[&str] = &[
    "uninstall",
    "uninstaller",
    "remove ",
    "repair ",
    "reset ",
    "updater",
    "update ",
    "setup",
    "installer",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppTarget {
    /// Registered local Win32 executable (verified `.exe` on a local drive).
    Exe {
        display_name: String,
        exe_path: PathBuf,
        process_name: String,
    },
    /// Microsoft Store / MSIX / UWP package AppUserModelID discovered from `FOLDERID_AppsFolder`.
    Packaged {
        display_name: String,
        app_id: String,
    },
}

impl AppTarget {
    pub fn display_name(&self) -> &str {
        match self {
            AppTarget::Exe { display_name, .. } | AppTarget::Packaged { display_name, .. } => {
                display_name
            }
        }
    }

    fn identity_key(&self) -> String {
        match self {
            AppTarget::Exe { exe_path, .. } => exe_path.to_string_lossy().to_ascii_lowercase(),
            AppTarget::Packaged { app_id, .. } => format!("aumid:{}", app_id.to_ascii_lowercase()),
        }
    }
}

struct CacheEntry {
    at: Instant,
    apps: Vec<AppTarget>,
}

static CATALOG_CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();

fn cache_slot() -> &'static Mutex<Option<CacheEntry>> {
    CATALOG_CACHE.get_or_init(|| Mutex::new(None))
}

fn normalize_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_end_matches(".lnk")
        .trim_matches(['"', '\''])
        .trim()
        .trim_end_matches(['.', '!', '?', ',', ';', ':'])
        .trim();
    trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_rejected_display_name(norm: &str) -> bool {
    norm.is_empty() || blocked_name(norm) || REJECTED_NAME_WORDS.iter().any(|w| norm.contains(w))
}

pub(crate) fn cached_process_name(query: &str) -> Option<String> {
    let lock = cache_slot().lock().ok()?;
    let apps = &lock.as_ref()?.apps;
    match match_catalog(query, apps).ok()?? {
        AppTarget::Exe { process_name, .. } => Some(process_name.to_lowercase()),
        AppTarget::Packaged { display_name, .. } => Some(display_name.to_lowercase()),
    }
}
pub(crate) fn blocked_name(raw:&str)->bool{
    let n=raw.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    ["windows terminal","windowsterminal","terminal","wt","mintty","git bash","git-bash","python","pythonw","py","cmd","command prompt","powershell","windows powershell","pwsh","bash","wsl"].iter().any(|v|n==*v||n.starts_with(&format!("{v} "))||n==format!("{v}.exe"))
}
pub(crate) fn is_safe_local_exe(path: &Path) -> Option<(PathBuf, String)> {
    if !path.is_absolute() {
        return None;
    }
    let raw = path.to_string_lossy();
    // Reject UNC network paths and odd device prefixes before canonicalizing.
    if raw.starts_with(r"\\")
        || raw.len() < 4
        || !raw.as_bytes()[0].is_ascii_alphabetic()
        || raw.as_bytes()[1] != b':'
        || !matches!(raw.as_bytes()[2], b'\\' | b'/')
    {
        return None;
    }
    let local=|path:&Path|{
        let Some(std::path::Component::Prefix(prefix))=path.components().next() else{return false};
        let std::path::Prefix::Disk(letter)=prefix.kind() else{return false};
        let root=[letter as u16,58,92,0];
        matches!(unsafe{windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr()))},2|3|6)
    };
    if !local(path) || !path.is_file() {
        return None;
    }
    let ext = path.extension().and_then(OsStr::to_str)?.to_ascii_lowercase();
    if ext != "exe" {
        return None;
    }
    let canon = fs::canonicalize(path).ok()?;
    let canon_str = canon.to_string_lossy();
    let clean = canon_str
        .strip_prefix(r"\\?\")
        .map(PathBuf::from)
        .unwrap_or(canon);
    if !local(&clean) || !clean.is_file() || clean.to_string_lossy().starts_with(r"\\") {
        return None;
    }
    let file_name = clean.file_name()?.to_str()?.to_ascii_lowercase();
    if blocked_name(&file_name)
        || !file_name.ends_with(".exe")
        || BLOCKED_EXES.contains(&file_name.as_str())
    {
        return None;
    }
    Some((clean, file_name))
}

fn is_safe_aumid(app_id: &str) -> bool {
    let s = app_id.trim();
    if s.is_empty() || s.len() > 200 {
        return false;
    }
    let low = s.to_ascii_lowercase();
    if low.contains("://") || s.contains('\\') || s.contains('/') {
        return false;
    }
    if ["windowsterminal", "mintty", "python", "gitbash", "powershell"]
        .iter()
        .any(|n| low.contains(n))
    {
        return false;
    }
    if s.contains('!') {
        return s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '!'));
    }
    // Non-bang Desktop AppUserModelIDs from `shell:AppsFolder` (e.g. `Brave`,
    // `Example.CodeIDE`, `electron.app.SampleEditor`). Reject raw doc/script/exe names.
    if [
        ".url", ".chm", ".msc", ".bat", ".cmd", ".ps1", ".vbs", ".js", ".msi", ".scr", ".lnk",
        ".exe", ".com",
    ]
    .iter()
    .any(|ext| low.ends_with(ext))
    {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn parse_braced_guid(s: &str) -> Option<windows::core::GUID> {
    let hex = s.strip_prefix('{')?.strip_suffix('}')?;
    let parts: Vec<&str> = hex.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return None;
    }
    let data1 = u32::from_str_radix(parts[0], 16).ok()?;
    let data2 = u16::from_str_radix(parts[1], 16).ok()?;
    let data3 = u16::from_str_radix(parts[2], 16).ok()?;
    if !s.is_ascii() {
        return None;
    }
    let tail_hex = format!("{}{}", parts[3], parts[4]);
    let mut data4 = [0u8; 8];
    for i in 0..8 {
        data4[i] = u8::from_str_radix(&tail_hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(windows::core::GUID::from_values(data1, data2, data3, data4))
}

unsafe fn expand_known_folder_path(raw: &str) -> Option<PathBuf> {
    let (prefix, rest) = raw.split_once('\\')?;
    if rest.is_empty()
        || rest.contains(':')
        || rest.split(['\\', '/']).any(|seg| seg == "..")
    {
        return None;
    }
    let guid = parse_braced_guid(prefix)?;
    let p = SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None).ok()?;
    let base = pwstr_to_string_and_free(p)?;
    Some(PathBuf::from(base).join(rest))
}

fn collect_lnk_files(root: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 4 || out.len() >= 1200 {
        return;
    }
    let Ok(rd) = fs::read_dir(root) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_lnk_files(&p, out, depth + 1);
        } else if p
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            out.push(p);
            if out.len() >= 1200 {
                return;
            }
        }
    }
}

unsafe fn resolve_shortcut_exe(lnk_path: &Path) -> Option<(PathBuf, String)> {
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let pf: IPersistFile = link.cast().ok()?;
    let wide: Vec<u16> = lnk_path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    pf.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
    let mut buf = [0u16; 1024];
    link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let target = String::from_utf16_lossy(&buf[..len]);
    is_safe_local_exe(Path::new(target.trim()))
}

unsafe fn pwstr_to_string_and_free(ptr: PWSTR) -> Option<String> {
    if ptr.0.is_null() {
        return None;
    }
    let s = ptr.to_string().ok();
    CoTaskMemFree(Some(ptr.0.cast()));
    s
}

unsafe fn collect_apps_folder(out: &mut Vec<AppTarget>) {
    let Ok(folder): windows::core::Result<IShellItem> =
        SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
    else {
        return;
    };
    let Ok(enumerator): windows::core::Result<IEnumShellItems> =
        folder.BindToHandler(None, &BHID_EnumItems)
    else {
        return;
    };
    let mut batch = [const { None::<IShellItem> }; 32];
    loop {
        let mut fetched = 0u32;
        if enumerator.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
            break;
        }
        for slot in &mut batch[..fetched as usize] {
            let Some(item) = slot.take() else {
                continue;
            };
            let display = item
                .GetDisplayName(SIGDN_NORMALDISPLAY)
                .ok()
                .and_then(|p| pwstr_to_string_and_free(p))
                .unwrap_or_default();
            let norm = normalize_name(&display);
            if is_rejected_display_name(&norm) {
                continue;
            }
            let parse = item
                .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                .ok()
                .and_then(|p| pwstr_to_string_and_free(p))
                .unwrap_or_default();
            let parse_trim = parse.trim();
            if parse_trim.starts_with('{') {
                if let Some(expanded) = expand_known_folder_path(parse_trim) {
                    if let Some((exe_path, process_name)) = is_safe_local_exe(&expanded) {
                        out.push(AppTarget::Exe {
                            display_name: display.trim().to_string(),
                            exe_path,
                            process_name,
                        });
                    }
                }
            } else if let Some((exe_path, process_name)) = is_safe_local_exe(Path::new(parse_trim))
            {
                out.push(AppTarget::Exe {
                    display_name: display.trim().to_string(),
                    exe_path,
                    process_name,
                });
            } else if is_safe_aumid(parse_trim) {
                out.push(AppTarget::Packaged {
                    display_name: display.trim().to_string(),
                    app_id: parse_trim.to_string(),
                });
            }
            if out.len() >= 1600 {
                return;
            }
        }
    }
}

fn scan_installed_apps() -> Vec<AppTarget> {
    let mut apps = Vec::new();
    let mut lnks = Vec::new();
    if let Some(pd) = std::env::var_os("ProgramData") {
        collect_lnk_files(
            &PathBuf::from(pd).join(r"Microsoft\Windows\Start Menu\Programs"),
            &mut lnks,
            0,
        );
    }
    if let Some(ad) = std::env::var_os("APPDATA") {
        collect_lnk_files(
            &PathBuf::from(ad).join(r"Microsoft\Windows\Start Menu\Programs"),
            &mut lnks,
            0,
        );
    }
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = init.is_ok() && init != RPC_E_CHANGED_MODE;
        for lnk in lnks {
            let Some(stem) = lnk.file_stem().and_then(OsStr::to_str) else {
                continue;
            };
            let norm = normalize_name(stem);
            if is_rejected_display_name(&norm) {
                continue;
            }
            if let Some((exe_path, process_name)) = resolve_shortcut_exe(&lnk) {
                apps.push(AppTarget::Exe {
                    display_name: stem.trim().to_string(),
                    exe_path,
                    process_name,
                });
            }
        }
        collect_apps_folder(&mut apps);
        if should_uninit {
            CoUninitialize();
        }
    }
    apps
}

fn cached_apps(force_refresh: bool) -> Vec<AppTarget> {
    if !force_refresh {
        if let Ok(guard) = cache_slot().lock() {
            if let Some(entry) = guard.as_ref() {
                if entry.at.elapsed() < CACHE_TTL {
                    return entry.apps.clone();
                }
            }
        }
    }
    let scanned = scan_installed_apps();
    if let Ok(mut guard) = cache_slot().lock() {
        *guard = Some(CacheEntry {
            at: Instant::now(),
            apps: scanned.clone(),
        });
    }
    scanned
}

/// Pure matcher exposed for unit testing. Returns:
/// - `Ok(Some(target))` for a single unambiguous installed app
/// - `Ok(None)` if nothing matches
/// - `Err(msg)` listing matching app names when ambiguous
pub(crate) fn match_catalog(query: &str, apps: &[AppTarget]) -> Result<Option<AppTarget>, String> {
    let q = normalize_name(query);
    if q.is_empty() || is_rejected_display_name(&q) {
        return Ok(None);
    }
    let dedup = |items: Vec<&AppTarget>| -> Vec<AppTarget> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in items {
            let key = item.identity_key();
            if seen.insert(key) {
                out.push(item.clone());
            }
        }
        out
    };

    // Pass 1: exact normalized display name (prefer Win32 Exe over Packaged if same name).
    let exact: Vec<&AppTarget> = apps
        .iter()
        .filter(|a| normalize_name(a.display_name()) == q)
        .collect();
    let exact_u = dedup(exact);
    if exact_u.len() == 1 {
        return Ok(exact_u.into_iter().next());
    }
    if exact_u.len() > 1 {
        let exe_only: Vec<AppTarget> = exact_u
            .iter()
            .filter(|a| matches!(a, AppTarget::Exe { .. }))
            .cloned()
            .collect();
        if exe_only.len() == 1 {
            return Ok(exe_only.into_iter().next());
        }
        let names = exact_u
            .iter()
            .take(5)
            .map(|a| a.display_name())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Multiple installed apps match \"{query}\": {names}. Specify the exact name."
        ));
    }

    // Pass 2: exact match after stripping a leading "Microsoft " prefix (e.g., "Excel" -> "Microsoft Excel").
    let stripped: Vec<&AppTarget> = apps
        .iter()
        .filter(|a| {
            let n = normalize_name(a.display_name());
            n.strip_prefix("microsoft ").is_some_and(|rest| rest == q)
        })
        .collect();
    let stripped_u = dedup(stripped);
    if stripped_u.len() > 1 {
        return Err("Multiple Microsoft applications match. Specify the exact name.".into());
    }
    if stripped_u.len() == 1 {
        return Ok(stripped_u.into_iter().next());
    }

    // Pass 3: unique display name starting with "<query> " (e.g., "Blender" -> "Blender 5.3").
    // Never match broad substrings to avoid launching the wrong app.
    let prefix_word = format!("{q} ");
    let pref: Vec<&AppTarget> = apps
        .iter()
        .filter(|a| normalize_name(a.display_name()).starts_with(&prefix_word))
        .collect();
    let pref_u = dedup(pref);
    if pref_u.len() == 1 {
        return Ok(pref_u.into_iter().next());
    }
    if pref_u.len() > 1 {
        let same_name = pref_u
            .iter()
            .all(|a| normalize_name(a.display_name()) == normalize_name(pref_u[0].display_name()));
        if same_name {
            let exe_only: Vec<AppTarget> = pref_u
                .iter()
                .filter(|a| matches!(a, AppTarget::Exe { .. }))
                .cloned()
                .collect();
            if exe_only.len() == 1 {
                return Ok(exe_only.into_iter().next());
            }
        }
        let names = pref_u
            .iter()
            .take(5)
            .map(|a| a.display_name())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Multiple installed apps match \"{query}\": {names}. Specify the exact name."
        ));
    }

    Ok(None)
}

/// Looks up an installed app from Start Menu shortcuts and `shell:AppsFolder`.
pub fn lookup(query: &str) -> Result<Option<AppTarget>, String> {
    let apps = cached_apps(false);
    if let Some(hit) = match_catalog(query, &apps)? {
        return Ok(Some(hit));
    }
    // Retry once on cache miss only if cache is older than 5s (newly installed app).
    let stale = cache_slot()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|e| e.at.elapsed() > Duration::from_secs(5)))
        .unwrap_or(false);
    if stale {
        let refreshed = cached_apps(true);
        return match_catalog(query, &refreshed);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe(name: &str, path: &str, proc_name: &str) -> AppTarget {
        AppTarget::Exe {
            display_name: name.into(),
            exe_path: PathBuf::from(path),
            process_name: proc_name.into(),
        }
    }

    #[test]
    fn matches_exact_microsoft_prefix_and_unique_versioned_app() {
        let apps = vec![
            exe("GridCraft", r"C:\Program Files\ArtCraft\GridCraft\gridcraft.exe", "gridcraft.exe"),
            exe("GridCraft (MCP Control)", r"C:\Other\gridcraft_mcp.exe", "gridcraft_mcp.exe"),
            exe("Microsoft Excel", r"C:\Program Files\Office\EXCEL.EXE", "excel.exe"),
            exe("Blender 5.3", r"C:\Program Files\Blender\blender.exe", "blender.exe"),
            exe("CADCraft", r"C:\Program Files\ArtCraft\CADCraft\cadcraft.exe", "cadcraft.exe"),
            exe("FilmCraft", r"C:\Program Files\ArtCraft\FilmCraft\filmcraft.exe", "filmcraft.exe"),
            AppTarget::Packaged {
                display_name: "WhatsApp".into(),
                app_id: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into(),
            },
        ];

        assert_eq!(
            match_catalog("GridCraft", &apps).unwrap().unwrap().display_name(),
            "GridCraft"
        );
        assert_eq!(
            match_catalog("excel", &apps).unwrap().unwrap().display_name(),
            "Microsoft Excel"
        );
        assert_eq!(
            match_catalog("blender", &apps).unwrap().unwrap().display_name(),
            "Blender 5.3"
        );
        assert_eq!(
            match_catalog("Blender!", &apps).unwrap().unwrap().display_name(),
            "Blender 5.3"
        );
        assert_eq!(
            match_catalog("WhatsApp.", &apps).unwrap().unwrap().display_name(),
            "WhatsApp"
        );
        assert!(match_catalog("craft", &apps).unwrap().is_none());
        assert!(match_catalog("Uninstall GridCraft", &apps).unwrap().is_none());
    }

    #[test]
    fn rejects_ambiguous_prefix_matches() {
        let apps = vec![
            exe("Blender 4.2", r"C:\B4\blender.exe", "blender.exe"),
            exe("Blender 5.3", r"C:\B5\blender.exe", "blender.exe"),
        ];
        let err = match_catalog("blender", &apps).unwrap_err();
        assert!(err.contains("Multiple installed apps match"));

        // Same versioned display name present as both Win32 shortcut and Packaged AppsFolder entry
        // should resolve cleanly to the Win32 Exe without false ambiguity.
        let dup_same = vec![
            exe("Blender 5.3", r"C:\B5\blender-launcher.exe", "blender-launcher.exe"),
            AppTarget::Packaged {
                display_name: "Blender 5.3".into(),
                app_id: "BlenderFoundation.Blender_5.3!App".into(),
            },
        ];
        assert!(matches!(
            match_catalog("blender", &dup_same).unwrap().unwrap(),
            AppTarget::Exe { .. }
        ));
    }

    #[test]
    fn validates_aumid_and_rejects_shell_chars() {
        assert!(is_safe_aumid("Microsoft.Paint_8wekyb3d8bbwe!App"));
        assert!(!is_safe_aumid("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"));
        assert!(is_safe_aumid("Brave"));
        assert!(is_safe_aumid("electron.app.SampleEditor"));
        assert!(is_safe_aumid("Example.CodeIDE"));
        assert!(!is_safe_aumid("Microsoft.App!App & calc"));
        assert!(!is_safe_aumid("https://treexy.com/support/"));
        assert!(!is_safe_aumid("googleplaygames://launch/?id=foo"));
        assert!(!is_safe_aumid("C:\\Windows\\cmd.exe"));
        assert!(!is_safe_aumid("Documentation.url"));
        assert!(!is_safe_aumid(""));
    }

    #[test]
    fn expands_program_files_known_folder_guid() {
        let g = parse_braced_guid("{6D809377-6AF0-444B-8957-A3773F02200E}").unwrap();
        assert_eq!(g, windows::Win32::UI::Shell::FOLDERID_ProgramFilesX64);
        assert!(parse_braced_guid("{not-a-guid}").is_none());
        let resolved = unsafe {
            expand_known_folder_path(
                r"{6D809377-6AF0-444B-8957-A3773F02200E}\ArtCraft\GridCraft\gridcraft.exe",
            )
        }
        .unwrap();
        assert!(resolved
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(r"\artcraft\gridcraft\gridcraft.exe"));
        assert!(unsafe {
            expand_known_folder_path(r"{6D809377-6AF0-444B-8957-A3773F02200E}\..\..\evil.exe")
        }
        .is_none());
    }
}

#[test]
fn launcher_blocks_interpreters(){
    for name in ["Windows Terminal","WindowsTerminal.exe","wt.exe","mintty.exe","python.exe","py.exe"]{
        assert!(blocked_name(name));
    }
}
