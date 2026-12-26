//! Bind Office automation to the visible worksheet child, never the global Excel instance.
use crate::{executor::InputGuard, native::verify_window_foreground, protocol::WindowIdentity};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, OnceLock,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, BSTR, GUID, HSTRING, PCWSTR, VARIANT},
    Win32::{
        Foundation::{BOOL, HWND, LPARAM},
        System::Com::*,
        UI::{Accessibility::AccessibleObjectFromWindow, WindowsAndMessaging::*},
    },
};

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    let mut class = [0; 32];
    let n = GetClassNameW(hwnd, &mut class);
    if n == 6
        && String::from_utf16_lossy(&class[..6]) == "EXCEL7"
        && IsWindowVisible(hwnd).as_bool()
    {
        (*(data.0 as *mut Vec<HWND>)).push(hwnd);
    }
    BOOL(1)
}

// One lazy COM worker owns the last verified range. No sheet names
// or values are written to disk or sent to the remote adviser.
struct Receipt {
    epoch: u64,
    at: Instant,
    window_id: String,
    sheet: IDispatch,
    book: IDispatch,
    range: IDispatch,
    address: String,
    values: Vec<Vec<String>>,
    types: Vec<u16>,
}
// A pending operation is confined to this worker. Its cell values and COM
// references never enter the UI, the model, or the on-disk history.
struct PendingRange {
    at: Instant,
    epoch: u64,
    label: String,
    target: RangeSnapshot,
}
type Task = Box<dyn FnOnce(&mut Option<Receipt>, &mut Option<PendingRange>) + Send>;
static SESSION: AtomicU64 = AtomicU64::new(0);
static WORKER: OnceLock<mpsc::SyncSender<Task>> = OnceLock::new();
const TTL: Duration = Duration::from_secs(300);
const APPROVAL_TTL: Duration = Duration::from_secs(90);
pub(crate) fn forget() {
    SESSION.fetch_add(1, Ordering::AcqRel);
    if let Some(tx) = WORKER.get() {
        let _ = tx.try_send(Box::new(|r, pending| {
            *r = None;
            *pending = None;
        }));
    }
}
fn run<T: Send + 'static>(
    work: impl FnOnce(&mut Option<Receipt>) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    run_with_approval(move |last, _| work(last))
}
fn run_with_approval<T: Send + 'static>(
    work: impl FnOnce(&mut Option<Receipt>, &mut Option<PendingRange>) -> Result<T, String>
        + Send
        + 'static,
) -> Result<T, String> {
    let queue = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Task>(2);
        let _ = std::thread::Builder::new()
            .name("Excel automation".into())
            .spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    return;
                }
                let mut last: Option<Receipt> = None;
                let mut pending: Option<PendingRange> = None;
                loop {
                    let timeout = last
                        .as_ref()
                        .map(|r| TTL.saturating_sub(r.at.elapsed()))
                        .into_iter()
                        .chain(
                            pending
                                .as_ref()
                                .map(|p| APPROVAL_TTL.saturating_sub(p.at.elapsed())),
                        )
                        .min();
                    let received = if let Some(wait) = timeout {
                        rx.recv_timeout(wait)
                    } else {
                        rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    };
                    if last.as_ref().is_some_and(|r| {
                        r.at.elapsed() >= TTL || r.epoch != SESSION.load(Ordering::Acquire)
                    }) {
                        last = None;
                    }
                    if pending.as_ref().is_some_and(|p| {
                        p.at.elapsed() >= APPROVAL_TTL || p.epoch != SESSION.load(Ordering::Acquire)
                    }) {
                        pending = None;
                    }
                    match received {
                        Ok(f) => f(&mut last, &mut pending),
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    }
                }
                drop(last);
                drop(pending);
                CoUninitialize();
            });
        tx
    });
    let epoch = SESSION.load(Ordering::Acquire);
    let (tx, rx) = mpsc::channel();
    queue
        .try_send(Box::new(move |last, pending| {
            let result = if SESSION.load(Ordering::Acquire) == epoch {
                work(last, pending)
            } else {
                Err("Excel task cancelled".into())
            };
            let _ = tx.send(result);
        }))
        .map_err(|_| "Excel automation busy")?;
    rx.recv().map_err(|_| "Excel worker unavailable")?
}

unsafe fn method(obj: &IDispatch, name: &str) -> Result<(), String> {
    let mut id = 0;
    let iid = GUID::zeroed();
    let key = HSTRING::from(name);
    obj.GetIDsOfNames(&iid, &PCWSTR(key.as_ptr()), 1, 1033, &mut id)
        .map_err(|_| format!("Excel method unavailable: {name}"))?;
    obj.Invoke(
        id,
        &iid,
        1033,
        DISPATCH_METHOD,
        &DISPPARAMS::default(),
        None,
        None,
        None,
    )
    .map_err(|_| format!("Excel rejected {name}"))
}
unsafe fn identity(o: &IDispatch) -> Result<windows::core::IUnknown, String> {
    o.cast::<windows::core::IUnknown>()
        .map_err(|_| "Excel identity unavailable".into())
}
unsafe fn no(o: &IDispatch, k: &str) -> Result<bool, String> {
    let v = property(o, k, None)?;
    Ok(v.as_raw().Anonymous.Anonymous.vt == 11 && bool::try_from(&v).ok() == Some(false))
}
unsafe fn address(o: &IDispatch) -> Result<String, String> {
    let a = BSTR::try_from(&property(o, "Address", None)?)
        .map_err(|_| "Cell address unavailable")?
        .to_string();
    if a.is_empty()
        || a.len() > 40
        || !a
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'$' | b':'))
    {
        return Err("Invalid Excel address".into());
    }
    Ok(a.replace('$', ""))
}

unsafe fn property(
    obj: &IDispatch,
    name: &str,
    mut value: Option<VARIANT>,
) -> Result<VARIANT, String> {
    let mut id = 0;
    let key = HSTRING::from(name);
    let iid = GUID::zeroed();
    obj.GetIDsOfNames(&iid, &PCWSTR(key.as_ptr()), 1, 1033, &mut id)
        .map_err(|_| format!("Excel property unavailable: {name}"))?;
    let mut named = -3;
    let mut params = DISPPARAMS::default();
    let mut result = VARIANT::default();
    let (flags, out) = if let Some(v) = value.as_mut() {
        params.cArgs = 1;
        params.cNamedArgs = 1;
        params.rgvarg = v;
        params.rgdispidNamedArgs = &mut named;
        (DISPATCH_PROPERTYPUT, None)
    } else {
        (DISPATCH_PROPERTYGET, Some(&mut result as *mut VARIANT))
    };
    obj.Invoke(id, &iid, 1033, flags, &params, out, None, None)
        .map_err(|_| format!("Excel rejected {name}"))?;
    Ok(result)
}

unsafe fn object(obj: &IDispatch, key: &str) -> Result<IDispatch, String> {
    let v = property(obj, key, None)?;
    let raw = &v.as_raw().Anonymous.Anonymous;
    // VT_DISPATCH. Borrow while the owning VARIANT is alive and AddRef before dropping it.
    if raw.vt != 9 {
        return Err("Excel worksheet object unavailable".into());
    }
    IDispatch::from_raw_borrowed(&raw.Anonymous.pdispVal)
        .cloned()
        .ok_or("Missing worksheet object".into())
}

unsafe fn resize(active_cell: &IDispatch, rows: i32, cols: i32) -> Result<IDispatch, String> {
    if rows == 1 && cols == 1 {
        return Ok(active_cell.clone());
    }
    range_pair(active_cell, "Resize", rows, cols)
}

unsafe fn range_pair(
    active_cell: &IDispatch,
    method: &str,
    rows: i32,
    cols: i32,
) -> Result<IDispatch, String> {
    let mut id = 0;
    let key = HSTRING::from(method);
    let iid = GUID::zeroed();
    active_cell
        .GetIDsOfNames(&iid, &PCWSTR(key.as_ptr()), 1, 1033, &mut id)
        .map_err(|_| format!("Excel property unavailable: {method}"))?;
    // COM positional arguments are passed in reverse order: [cols, rows].
    let mut args = [VARIANT::from(cols), VARIANT::from(rows)];
    let params = DISPPARAMS {
        rgvarg: args.as_mut_ptr(),
        rgdispidNamedArgs: std::ptr::null_mut(),
        cArgs: 2,
        cNamedArgs: 0,
    };
    let mut result = VARIANT::default();
    active_cell
        .Invoke(
            id,
            &iid,
            1033,
            DISPATCH_PROPERTYGET | DISPATCH_METHOD,
            &params,
            Some(&mut result as *mut VARIANT),
            None,
            None,
        )
        .map_err(|_| format!("Excel rejected {method}"))?;
    let raw = &result.as_raw().Anonymous.Anonymous;
    if raw.vt != 9 {
        return Err("Excel offset cell unavailable".into());
    }
    IDispatch::from_raw_borrowed(&raw.Anonymous.pdispVal)
        .cloned()
        .ok_or("Missing offset cell object".into())
}

unsafe fn bind_sheet(hwnd: isize) -> Result<(IDispatch, IDispatch, IDispatch, IDispatch), String> {
    let mut sheets = Vec::<HWND>::new();
    let _ = EnumChildWindows(
        HWND(hwnd as _),
        Some(collect),
        LPARAM(&mut sheets as *mut _ as isize),
    );
    let [child] = sheets.as_slice() else {
        return Err("Focus one visible Excel worksheet".into());
    };
    let mut ptr = std::ptr::null_mut();
    AccessibleObjectFromWindow(*child, 0xfffffff0, &IDispatch::IID, &mut ptr)
        .map_err(|_| "Excel workbook automation is unavailable")?;
    if ptr.is_null() {
        return Err("Excel worksheet unavailable".into());
    }
    let window = IDispatch::from_raw(ptr);
    let cell = object(&window, "ActiveCell")?;
    let sheet = object(&cell, "Worksheet")?;
    let book = object(&sheet, "Parent")?;
    Ok((window, cell, sheet, book))
}

// Reuse the blank Value2 array returned by Excel. This preserves its exact
// dimensions, element type and COM ownership without creating a second array.
#[link(name = "oleaut32")]
extern "system" {
    fn SafeArrayGetDim(a: *mut std::ffi::c_void) -> u32;
    fn SafeArrayGetElemsize(a: *mut std::ffi::c_void) -> u32;
    fn SafeArrayGetLBound(a: *mut std::ffi::c_void, axis: u32, bound: *mut i32) -> i32;
    fn SafeArrayGetUBound(a: *mut std::ffi::c_void, axis: u32, bound: *mut i32) -> i32;
    fn SafeArrayAccessData(a: *mut std::ffi::c_void, data: *mut *mut VARIANT) -> i32;
    fn SafeArrayUnaccessData(a: *mut std::ffi::c_void) -> i32;
}

fn cell_value(text: &str) -> VARIANT {
    if text.is_empty() {
        return VARIANT::default();
    }
    if let Ok(n) = text.parse::<f64>() {
        if n.is_finite() && n.to_string() == text && text.len() <= 15 {
            return VARIANT::from(n);
        }
    }
    // Excel's literal prefix protects dates, IDs and numeric-looking strings.
    VARIANT::from(BSTR::from(format!("'{text}").as_str()))
}

unsafe fn inspect_range(
    value: &mut VARIANT,
    matrix: &[Vec<String>],
    prepare: bool,
) -> Result<Vec<u16>, String> {
    let rows = matrix.len();
    let cols = matrix[0].len();
    let mut types = Vec::with_capacity(rows * cols);
    let mut visit = |item: &mut VARIANT, text: &str| -> Result<(), String> {
        if prepare {
            if !item.is_empty() {
                return Err("Excel range must be entirely blank".into());
            }
            *item = cell_value(text);
        } else {
            let kind = item.as_raw().Anonymous.Anonymous.vt;
            types.push(kind);
            let matches = match kind {
                0 => text.is_empty(),
                8 => BSTR::try_from(&*item).is_ok_and(|v| v.to_string() == text),
                5 => f64::try_from(&*item).is_ok_and(|n| n.to_string() == text),
                _ => false,
            };
            if !matches {
                return Err(
                    "Excel readback mismatch. Inspect the worksheet before retrying.".into(),
                );
            }
        }
        Ok(())
    };
    if rows * cols == 1 {
        visit(value, &matrix[0][0])?;
        return Ok(types);
    }
    let raw = &value.as_raw().Anonymous.Anonymous;
    if raw.vt != 0x200c {
        return Err("Expected Excel array of variants".into());
    }
    let a = raw.Anonymous.parray.cast::<std::ffi::c_void>();
    if a.is_null()
        || SafeArrayGetDim(a) != 2
        || SafeArrayGetElemsize(a) as usize != std::mem::size_of::<VARIANT>()
    {
        return Err("Invalid Excel range layout".into());
    }
    for (axis, len) in [(1, rows), (2, cols)] {
        let (mut lo, mut hi) = (0, 0);
        if SafeArrayGetLBound(a, axis, &mut lo) < 0
            || SafeArrayGetUBound(a, axis, &mut hi) < 0
            || lo != 1
            || hi != len as i32
        {
            return Err("Unexpected Excel range dimensions".into());
        }
    }
    let mut data = std::ptr::null_mut();
    if SafeArrayAccessData(a, &mut data) < 0 {
        return Err("Excel array inaccessible".into());
    }
    struct Lock(*mut std::ffi::c_void);
    impl Drop for Lock {
        fn drop(&mut self) {
            unsafe {
                SafeArrayUnaccessData(self.0);
            }
        }
    }
    let _lock = Lock(a);
    if data.is_null() {
        return Err("Empty array pointer".into());
    }
    // Automation stores columns contiguously, with the first index varying fastest.
    for (r, row) in matrix.iter().enumerate() {
        for (c, text) in row.iter().enumerate() {
            visit(&mut *data.add(c * rows + r), text)?;
        }
    }
    Ok(types)
}

pub(super) fn write_table(
    win: WindowIdentity,
    center: (i32, i32),
    matrix: Vec<Vec<String>>,
    styled: bool,
    header: bool,
    check: impl Fn() -> Result<(), String> + Send + 'static,
) -> Result<String, String> {
    run(move |last| unsafe {
        check()?;
        let hwnd = win.hwnd;
        let matrix = matrix.as_slice();
        let rows = matrix.len();
        let cols = matrix.first().map_or(0, Vec::len);
        if cols == 0 || rows > 500 || cols > 16 || matrix.iter().any(|r| r.len() != cols) {
            return Err("Invalid Excel range".into());
        }
        let (window, cell, sheet, book) = bind_sheet(hwnd)?;
        single_sheet(&window)?;
        let coords = |o: &IDispatch| -> Result<(i32, i32), String> {
            Ok((
                i32::try_from(&property(o, "Row", None)?).map_err(|_| "Missing Excel row")?,
                i32::try_from(&property(o, "Column", None)?).map_err(|_| "Missing Excel column")?,
            ))
        };
        let hit = range_pair(&window, "RangeFromPoint", center.0, center.1)?;
        let expected = coords(&hit)?;
        if identity(&sheet)? != identity(&object(&hit, "Worksheet")?)? || coords(&cell)? != expected
        {
            return Err("Excel and accessibility cell addresses disagree".into());
        }
        let range = resize(&cell, rows as i32, cols as i32)?;
        if !no(&sheet, "ProtectContents")?
            || !no(&book, "ReadOnly")?
            || !no(&range, "MergeCells")?
            || !no(&range, "HasFormula")?
        {
            return Err("Protected, read-only, merged or formula range".into());
        }
        let current = object(&window, "ActiveCell")?;
        if identity(&sheet)? != identity(&object(&current, "Worksheet")?)?
            || coords(&current)? != expected
        {
            return Err("Excel selection changed".into());
        }
        check()?;
        let final_cell = object(&window, "ActiveCell")?;
        if coords(&final_cell)? != expected
            || identity(&sheet)? != identity(&object(&final_cell, "Worksheet")?)?
        {
            return Err("Excel selection changed before commit".into());
        }
        check()?;
        let location = address(&range)?;
        let epoch = SESSION.load(Ordering::Acquire);
        check()?;
        let mut payload = property(&range, "Value2", None)?;
        inspect_range(&mut payload, matrix, true)?;
        if !no(&range, "HasFormula")? || !no(&range, "MergeCells")? || address(&range)? != location
        {
            return Err("Excel range changed before commit".into());
        }
        single_sheet(&window)?;
        check()?;
        *last = None;
        property(&range, "Value2", Some(payload))
            .map_err(|_| "Excel write unconfirmed. Inspect the range before retrying.")?;
        let mut actual = property(&range, "Value2", None)
            .map_err(|_| "Excel readback failed. Inspect the range before retrying.")?;
        let types = inspect_range(&mut actual, matrix, false)?;
        if !no(&range, "HasFormula")? {
            return Err("Unexpected formula after write. Inspect the range.".into());
        }
        *last = Some(Receipt {
            epoch,
            at: Instant::now(),
            window_id: win.window_id,
            sheet: sheet.clone(),
            book,
            range: range.clone(),
            address: location.clone(),
            values: matrix.to_vec(),
            types,
        });
        if styled {
            let style = || -> Result<(), String> {
                let paint = |area: &IDispatch, part: &str, color: i32| -> Result<(), String> {
                    let obj = object(area, part)?;
                    check()?;
                    property(&obj, "Color", Some(VARIANT::from(color)))?;
                    if i32::try_from(&property(&obj, "Color", None)?).ok() != Some(color) {
                        return Err("Color not confirmed".into());
                    }
                    Ok(())
                };
                // Excel uses BGR color values. Restrict styling to the new range.
                paint(&range, "Interior", 0xfff4e5)?;
                paint(&range, "Font", 0x56351a)?;
                if header {
                    let top = resize(&cell, 1, cols as i32)?;
                    paint(&top, "Interior", 0x934421)?;
                    paint(&top, "Font", 0xffffff)?;
                    let font = object(&top, "Font")?;
                    check()?;
                    property(&font, "Bold", Some(VARIANT::from(true)))?;
                    if bool::try_from(&property(&font, "Bold", None)?).ok() != Some(true) {
                        return Err("Bold not confirmed".into());
                    }
                }
                Ok(())
            };
            if style().is_err() {
                return Ok(format!("Partial · Verified Excel values at {location}, formatting incomplete. Do not repeat the data write."));
            }
            return Ok(format!(
                "Verified {rows}x{cols} table and formatting in Excel at {location}"
            ));
        }
        Ok(format!(
            "Verified {rows}x{cols} table in Excel at {location}"
        ))
    })
}

fn guard_for(
    win: &WindowIdentity,
    guard: &InputGuard,
) -> impl Fn() -> Result<(), String> + 'static {
    let win = win.clone();
    let guard = guard.clone();
    let epoch = SESSION.load(Ordering::Acquire);
    let start = Instant::now();
    move || {
        if !win.process.eq_ignore_ascii_case("excel.exe")
            || guard.stopped()
            || epoch != SESSION.load(Ordering::Acquire)
            || start.elapsed() > Duration::from_secs(5)
        {
            return Err("Excel task stopped or expired".into());
        }
        verify_window_foreground(&win)
    }
}

unsafe fn matching_range(
    r: &Receipt,
    win: &WindowIdentity,
    sheet: &IDispatch,
    book: &IDispatch,
) -> Result<(), String> {
    if r.window_id != win.window_id
        || r.epoch != SESSION.load(Ordering::Acquire)
        || r.at.elapsed() >= TTL
        || identity(&r.sheet)? != identity(sheet)?
        || identity(&r.book)? != identity(book)?
        || identity(&object(&r.range, "Worksheet")?)? != identity(sheet)?
        || address(&r.range)? != r.address
    {
        return Err("Excel workbook, sheet or last range changed. No cells cleared.".into());
    }
    if !no(sheet, "ProtectContents")?
        || !no(book, "ReadOnly")?
        || !no(&r.range, "MergeCells")?
        || !no(&r.range, "HasFormula")?
    {
        return Err(
            "Excel range is protected, merged or contains formulas. No cells cleared.".into(),
        );
    }
    let mut data = property(&r.range, "Value2", None)?;
    if inspect_range(&mut data, &r.values, false).ok().as_ref() != Some(&r.types) {
        return Err("Excel values or types changed after the write. No cells cleared.".into());
    }
    Ok(())
}

pub(crate) fn last_contents(
    win: &WindowIdentity,
    guard: &InputGuard,
    approved: Option<String>,
) -> Result<String, String> {
    let check = guard_for(win, guard);
    let win = win.clone();
    run(move |last| unsafe {
        check()?;
        let r = last
            .as_ref()
            .ok_or("No recent verified QuickShot range. No cells cleared.")?;
        let (window, _, sheet, book) = bind_sheet(win.hwnd)?;
        single_sheet(&window)?;
        matching_range(r, &win, &sheet, &book)?;
        let sheet_name = BSTR::try_from(&property(&sheet, "Name", None)?)
            .map_err(|_| "Excel worksheet unavailable")?
            .to_string();
        let label = format!("{}!{}", sheet_name, r.address);
        check()?;
        let Some(approved) = approved else {
            return Ok(label);
        };
        if label != approved {
            return Err("Excel range changed after approval".into());
        }
        let (window, _, active_sheet, active_book) = bind_sheet(win.hwnd)?;
        matching_range(r, &win, &active_sheet, &active_book)?;
        single_sheet(&window)?;
        check()?;
        if r.at.elapsed() >= TTL {
            return Err("Excel record expired".into());
        }
        let r = last.take().ok_or("No recent verified range")?;
        method(&r.range, "ClearContents")
            .map_err(|_| "Excel clear not confirmed. Inspect the range.")?;
        let verify = || -> Result<(), String> {
            let mut data = property(&r.range, "Value2", None)?;
            let blank = vec![vec![String::new(); r.values[0].len()]; r.values.len()];
            let types = inspect_range(&mut data, &blank, false)?;
            if types.iter().any(|&t| t != 0) || !no(&r.range, "HasFormula")? {
                return Err("Range not empty".into());
            }
            check()
        };
        verify().map_err(|_| {
            "Clear sent, Excel readback unconfirmed. Inspect the range before retrying."
        })?;
        Ok(format!(
            "Verified {} is empty. Formatting was preserved.",
            r.address
        ))
    })
}

pub(crate) fn select_blank(win: &WindowIdentity, guard: &InputGuard) -> Result<String, String> {
    let check = guard_for(win, guard);
    let win = win.clone();
    run(move |_| unsafe {
        check()?;
        let (window, cell, sheet, book) = bind_sheet(win.hwnd)?;
        if !no(&sheet, "ProtectContents")? || !no(&book, "ReadOnly")? {
            return Err("Excel worksheet is protected or read-only".into());
        }
        let origin = address(&cell)?;
        for (dy, dx) in (1..=8).flat_map(|n| [(0, n), (0, -n), (n, 0), (-n, 0)]) {
            check()?;
            let Ok(dest) = range_pair(&cell, "Offset", dy, dx) else {
                continue;
            };
            if !property(&dest, "Value2", None)?.is_empty()
                || !no(&dest, "HasFormula")?
                || !no(&dest, "MergeCells")?
                || !no(&object(&dest, "EntireRow")?, "Hidden")?
                || !no(&object(&dest, "EntireColumn")?, "Hidden")?
            {
                continue;
            }
            let location = address(&dest)?;
            let current = object(&window, "ActiveCell")?;
            if address(&current)? != origin
                || identity(&object(&current, "Worksheet")?)? != identity(&sheet)?
            {
                return Err("Excel selection changed before selecting blank cell".into());
            }
            check()?;
            method(&dest, "Select")?;
            let active = object(&window, "ActiveCell")?;
            if address(&active)? != location
                || identity(&object(&active, "Worksheet")?)? != identity(&sheet)?
                || !property(&active, "Value2", None)?.is_empty()
                || !no(&active, "HasFormula")?
            {
                return Err("Could not confirm Excel selected a blank cell".into());
            }
            check()?;
            return Ok(format!(
                "Verified blank Excel cell {location} selected. No values changed."
            ));
        }
        Err("No nearby visible blank Excel cell found. Ask for a specific cell.".into())
    })
}

pub(crate) fn status(win: &WindowIdentity, guard: &InputGuard) -> Result<String, String> {
    let check = guard_for(win, guard);
    let win = win.clone();
    run(move |last| unsafe {
        check()?;
        let (window, cell, sheet, book) = bind_sheet(win.hwnd)?;
        let location = address(&cell)?;
        let blank = property(&cell, "Value2", None)?.is_empty() && no(&cell, "HasFormula")?;
        let single = object(&window, "Selection")
            .and_then(|sel| address(&sel))
            .is_ok_and(|a| a == location);
        let recent = last.as_ref().and_then(|r| {
            matching_range(r, &win, &sheet, &book)
                .ok()
                .map(|_| r.address.as_str())
        });
        check()?;
        Ok(format!(
            "Excel active cell {location}. Blank={blank}, single cell selected={single}. {}",
            recent
                .map(|a| format!("Last QuickShot values at {a} are still present."))
                .unwrap_or_else(|| "No unchanged recent QuickShot range verified.".into())
        ))
    })
}

fn parse_a1_cell(raw: &str) -> Option<(u32, u32)> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 12 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    if i == 0 || i > 3 || i == bytes.len() {
        return None;
    }
    let mut col: u32 = 0;
    for &b in &bytes[..i] {
        col = col * 26 + ((b.to_ascii_uppercase() - b'A') as u32 + 1);
    }
    if col == 0 || col > 16_384 {
        return None;
    }
    let row_str = &s[i..];
    if row_str.starts_with('0') || !row_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let row: u32 = row_str.parse().ok()?;
    if row == 0 || row > 1_048_576 {
        return None;
    }
    Some((col, row))
}

pub(crate) fn valid_address(raw: &str) -> bool {
    normalize_a1_range(raw).is_ok()
}

pub(crate) fn normalize_a1_range(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Invalid Excel range: provide an A1 cell or range like D1 or A1:A100".into());
    }
    if let Some((a, b)) = trimmed.split_once(':') {
        if b.contains(':') || parse_a1_cell(a).is_none() || parse_a1_cell(b).is_none() {
            return Err(format!("Invalid Excel range \"{trimmed}\""));
        }
        Ok(format!(
            "{}:{}",
            a.trim().to_ascii_uppercase(),
            b.trim().to_ascii_uppercase()
        ))
    } else if parse_a1_cell(trimmed).is_some() {
        Ok(trimmed.to_ascii_uppercase())
    } else {
        Err(format!("Invalid Excel range \"{trimmed}\""))
    }
}

unsafe fn range_by_a1(sheet: &IDispatch, a1: &str) -> Result<IDispatch, String> {
    let mut id = 0;
    let key = HSTRING::from("Range");
    let iid = GUID::zeroed();
    sheet
        .GetIDsOfNames(&iid, &PCWSTR(key.as_ptr()), 1, 1033, &mut id)
        .map_err(|_| "Excel Range property unavailable".to_string())?;
    let mut arg = VARIANT::from(BSTR::from(a1));
    let params = DISPPARAMS {
        rgvarg: &mut arg,
        rgdispidNamedArgs: std::ptr::null_mut(),
        cArgs: 1,
        cNamedArgs: 0,
    };
    let mut result = VARIANT::default();
    sheet
        .Invoke(
            id,
            &iid,
            1033,
            DISPATCH_PROPERTYGET,
            &params,
            Some(&mut result),
            None,
            None,
        )
        .map_err(|_| format!("Excel rejected range {a1}"))?;
    let raw = &result.as_raw().Anonymous.Anonymous;
    if raw.vt != 9 {
        return Err(format!("Excel range {a1} unavailable"));
    }
    IDispatch::from_raw_borrowed(&raw.Anonymous.pdispVal)
        .cloned()
        .ok_or_else(|| format!("Missing Excel range {a1}"))
}

// Match write_table's maximum cell count. Bound this before asking Excel for
// Value2, especially when the user selects entire rows or columns.
const MAX_EDIT_CELLS: usize = 500 * 16;
fn edit_size(addr: &str) -> Result<(usize, usize), String> {
    let (a, b) = addr.split_once(':').unwrap_or((addr, addr));
    let (x1, y1) = parse_a1_cell(a).ok_or("Select a bounded Excel rectangle")?;
    let (x2, y2) = parse_a1_cell(b).ok_or("Select a bounded Excel rectangle")?;
    let rows = y1.abs_diff(y2) as usize + 1;
    let cols = x1.abs_diff(x2) as usize + 1;
    if rows.saturating_mul(cols) > MAX_EDIT_CELLS {
        return Err(format!("Select at most {MAX_EDIT_CELLS} cells"));
    }
    Ok((rows, cols))
}

#[derive(PartialEq)]
enum Constant {
    Blank,
    Number(u64),
    Text(Vec<u16>),
    Boolean(bool),
}

fn constant(value: &VARIANT) -> Result<Constant, String> {
    match unsafe { value.as_raw().Anonymous.Anonymous.vt } {
        0 => Ok(Constant::Blank),
        5 => f64::try_from(value)
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| Constant::Number(n.to_bits()))
            .ok_or("Invalid numeric value".into()),
        8 => BSTR::try_from(value)
            .map(|v| Constant::Text(v.as_wide().to_vec()))
            .map_err(|_| "Excel text unavailable".into()),
        11 => bool::try_from(value)
            .map(Constant::Boolean)
            .map_err(|_| "Excel Boolean unavailable".into()),
        _ => Err("Use cells containing ordinary values only".into()),
    }
}

unsafe fn read_constants(range: &IDispatch, addr: &str) -> Result<Vec<Constant>, String> {
    let (rows, cols) = edit_size(addr)?;
    let data = property(range, "Value2", None)?;
    if rows * cols == 1 {
        return Ok(vec![constant(&data)?]);
    }
    let raw = &data.as_raw().Anonymous.Anonymous;
    // Never treat other SAFEARRAY element types or BYREF data as VARIANTs.
    if raw.vt != 0x200c {
        return Err("Excel did not return an array of values".into());
    }
    let arr = raw.Anonymous.parray.cast::<std::ffi::c_void>();
    if arr.is_null()
        || SafeArrayGetDim(arr) != 2
        || SafeArrayGetElemsize(arr) as usize != std::mem::size_of::<VARIANT>()
    {
        return Err("Unexpected Excel range array layout".into());
    }
    for (dim, count) in [(1, rows), (2, cols)] {
        let (mut lo, mut hi) = (0, 0);
        if SafeArrayGetLBound(arr, dim, &mut lo) != 0
            || SafeArrayGetUBound(arr, dim, &mut hi) != 0
            || lo != 1
            || hi != count as i32
        {
            return Err("Unexpected Excel range bounds".into());
        }
    }
    let mut ptr = std::ptr::null_mut();
    if SafeArrayAccessData(arr, &mut ptr) != 0 {
        return Err("Excel range data unavailable".into());
    }
    struct Unlock(*mut std::ffi::c_void);
    impl Drop for Unlock {
        fn drop(&mut self) {
            unsafe {
                SafeArrayUnaccessData(self.0);
            }
        }
    }
    let _unlock = Unlock(arr);
    if ptr.is_null() {
        return Err("Excel range data unavailable".into());
    }
    let mut values = Vec::with_capacity(rows * cols);
    let mut text_units = 0;
    for cell in std::slice::from_raw_parts(ptr, rows * cols) {
        let v = constant(cell)?;
        if let Constant::Text(t) = &v {
            text_units += t.len();
            if text_units > 1_000_000 {
                return Err("Too much text to verify. Select a smaller range.".into());
            }
        }
        values.push(v);
    }
    Ok(values)
}

fn check_constants(values: &[Constant], numbers_only: bool) -> Result<usize, String> {
    let mut count = 0;
    for cell in values {
        match cell {
            Constant::Blank => continue,
            Constant::Number(_) => (),
            _ if numbers_only => {
                return Err("Select only numbers, or specify an exact range.".into())
            }
            _ => (),
        }
        count += 1;
    }
    if count == 0 {
        return Err("Excel range is already empty".into());
    }
    Ok(count)
}

unsafe fn single_sheet(window: &IDispatch) -> Result<(), String> {
    let selected = object(window, "SelectedSheets")?;
    if i32::try_from(&property(&selected, "Count", None)?).ok() != Some(1) {
        return Err("Ungroup Excel sheets before editing".into());
    }
    Ok(())
}

#[derive(PartialEq)]
struct RangeSnapshot {
    window_id: String,
    workbook: windows::core::IUnknown,
    sheet: windows::core::IUnknown,
    workbook_name: String,
    sheet_name: String,
    address: String,
    selection: String,
    cut: bool,
    requested: String,
    values: Vec<Constant>,
}

unsafe fn display_name(obj: &IDispatch) -> Result<String, String> {
    let name = BSTR::try_from(&property(obj, "Name", None)?)
        .map_err(|_| "Excel name unavailable")?
        .to_string();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Excel name cannot be displayed safely".into());
    }
    Ok(name)
}

unsafe fn snapshot_range(
    win: &WindowIdentity,
    requested: &str,
    cut: bool,
) -> Result<(RangeSnapshot, IDispatch, IDispatch), String> {
    let (window, _, sheet, book) = bind_sheet(win.hwnd)?;
    single_sheet(&window)?;
    let selected = object(&window, "Selection")?;
    let selection = address(&selected)?;
    let target = if requested.is_empty() {
        selected.clone()
    } else {
        range_by_a1(&sheet, requested)?
    };
    let addr = address(&target)?;
    edit_size(&addr)?;
    let sheet_id = identity(&sheet)?;
    if identity(&object(&selected, "Worksheet")?)? != sheet_id
        || identity(&object(&target, "Worksheet")?)? != sheet_id
        || !no(&sheet, "ProtectContents")?
        || !no(&book, "ReadOnly")?
        || !no(&target, "MergeCells")?
        || !no(&target, "HasFormula")?
        || !no(&object(&target, "EntireRow")?, "Hidden")?
        || !no(&object(&target, "EntireColumn")?, "Hidden")?
    {
        return Err(
            "Use one visible, writable Excel range without merged cells or formulas.".into(),
        );
    }
    let snapshot = RangeSnapshot {
        window_id: win.window_id.clone(),
        workbook: identity(&book)?,
        sheet: sheet_id,
        workbook_name: display_name(&book)?,
        sheet_name: display_name(&sheet)?,
        address: addr.clone(),
        selection,
        requested: requested.to_owned(),
        cut,
        values: read_constants(&target, &addr)?,
    };
    Ok((snapshot, window, target))
}

unsafe fn verify_active_range(
    window: &IDispatch,
    range: &IDispatch,
    snapshot: &RangeSnapshot,
) -> Result<(), String> {
    single_sheet(window)?;
    let sel = object(window, "Selection")?;
    if identity(&object(&sel, "Worksheet")?)? != snapshot.sheet
        || address(&sel)? != snapshot.selection
        || address(range)? != snapshot.address
        || !no(range, "HasFormula")?
        || !no(range, "MergeCells")?
    {
        return Err("Excel sheet, selection or range changed. No cells edited.".into());
    }
    Ok(())
}

pub(crate) fn select_range(
    win: &WindowIdentity,
    range_spec: &str,
    guard: &InputGuard,
) -> Result<String, String> {
    let clean = normalize_a1_range(range_spec)?;
    let check = guard_for(win, guard);
    let win = win.clone();
    run(move |_| unsafe {
        check()?;
        let (window, _, sheet, _) = bind_sheet(win.hwnd)?;
        let target = range_by_a1(&sheet, &clean)?;
        let expected_addr = address(&target)?;
        check()?;
        method(&target, "Select")?;
        let sel = object(&window, "Selection")?;
        let actual_addr = address(&sel)?;
        if !actual_addr.eq_ignore_ascii_case(&expected_addr)
            || identity(&object(&sel, "Worksheet")?)? != identity(&sheet)?
        {
            return Err(format!(
                "Could not confirm Excel selection {expected_addr} (got {actual_addr})"
            ));
        }
        check()?;
        Ok(format!("Verified Excel selection {actual_addr}."))
    })
}

pub(crate) fn clear_range(
    win: &WindowIdentity,
    range_spec: &str,
    guard: &InputGuard,
    approved: Option<String>,
) -> Result<String, String> {
    edit_range(win, range_spec, guard, approved, false)
}

pub(crate) fn cut_range(
    win: &WindowIdentity,
    range_spec: &str,
    guard: &InputGuard,
    approved: Option<String>,
) -> Result<String, String> {
    edit_range(win, range_spec, guard, approved, true)
}

fn edit_range(
    win: &WindowIdentity,
    range_spec: &str,
    guard: &InputGuard,
    approved: Option<String>,
    cut: bool,
) -> Result<String, String> {
    static REQUEST: AtomicU64 = AtomicU64::new(1);
    let requested = if range_spec.is_empty() {
        String::new()
    } else {
        let clean = normalize_a1_range(range_spec)?;
        edit_size(&clean)?;
        clean
    };
    let check = guard_for(win, guard);
    let win = win.clone();
    run_with_approval(move |last, pending| unsafe {
        // Consume on every attempt, even an invalid or stale confirmation.
        let prior = pending.take();
        check()?;
        let (snapshot, window, target) = snapshot_range(&win, &requested, cut)?;
        let count = check_constants(&snapshot.values, requested.is_empty())?;
        let app = object(&window, "Application")?;
        let cut_active = || -> Result<bool, String> {
            // xlCut = 2. A stale cut cannot serve as evidence for a new cut.
            let mode = property(&app, "CutCopyMode", None)?;
            match mode.as_raw().Anonymous.Anonymous.vt {
                11 if bool::try_from(&mode).ok() == Some(false) => Ok(false),
                2 | 3 => Ok(i32::try_from(&mode).map_err(|_| "Excel cut mode unavailable")? == 2),
                _ => Err("Could not confirm Excel cut mode".into()),
            }
        };
        if cut && cut_active()? {
            return Err("Finish or cancel the pending Excel cut first.".into());
        }
        check()?;
        let Some(approved) = approved else {
            let label = format!(
                "[{}]{}!{} ({} nonempty cells, request #{})",
                snapshot.workbook_name,
                snapshot.sheet_name,
                snapshot.address,
                count,
                REQUEST.fetch_add(1, Ordering::Relaxed)
            );
            *pending = Some(PendingRange {
                at: Instant::now(),
                epoch: SESSION.load(Ordering::Acquire),
                label: label.clone(),
                target: snapshot,
            });
            return Ok(label);
        };
        let prior = prior.ok_or("Excel approval expired or already used")?;
        if prior.label != approved
            || prior.target != snapshot
            || prior.epoch != SESSION.load(Ordering::Acquire)
            || prior.at.elapsed() >= APPROVAL_TTL
        {
            return Err(
                "Excel workbook, selection or values changed. Request fresh approval.".into(),
            );
        }
        verify_active_range(&window, &target, &snapshot)?;
        check()?;
        let addr = &snapshot.address;
        if cut {
            method(&target, "Cut")
                .map_err(|_| "Excel cut unconfirmed. Inspect the source before retrying.")?;
            if !cut_active()?
                || address(&target)? != *addr
                || read_constants(&target, addr)? != snapshot.values
                || !no(&target, "HasFormula")?
            {
                return Err(
                    "Cut sent, but pending cut and intact source could not be verified.".into(),
                );
            }
            check()?;
            return Ok(format!(
                "Verified pending Excel cut at {addr}. Source values remain until pasted."
            ));
        }

        method(&target, "ClearContents")
            .map_err(|_| "Excel clear not confirmed. Inspect the range.")?;
        if address(&target)? != *addr
            || read_constants(&target, addr)?
                .iter()
                .any(|v| !matches!(v, Constant::Blank))
            || !no(&target, "HasFormula")?
        {
            return Err(
                "Clear sent, Excel readback unconfirmed. Inspect the range before retrying.".into(),
            );
        }
        if last.as_ref().is_some_and(|r| {
            r.window_id == win.window_id
                && r.address == *addr
                && identity(&r.sheet).ok().as_ref() == Some(&snapshot.sheet)
        }) {
            *last = None;
        }
        check()?;
        Ok(format!(
            "Verified Excel {addr} is empty. Formatting was preserved."
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_size_limits_both_selection_and_explicit_ranges() {
        assert_eq!(edit_size("D1").unwrap(), (1, 1));
        assert_eq!(edit_size("A100:A1").unwrap(), (100, 1));
        assert_eq!(edit_size("A1:P500").unwrap(), (500, 16));
        for rejected in [
            "A1:Q500",
            "A1:XFD1048576",
            "A:A",
            "1:1",
            "A1,B1",
            "Sheet1!A1",
        ] {
            assert!(edit_size(rejected).is_err(), "{rejected}");
        }
    }

    #[test]
    fn these_numbers_never_includes_text_or_boolean_cells() {
        let n = Constant::Number(0.0_f64.to_bits());
        assert_eq!(check_constants(&[n, Constant::Blank], true), Ok(1));
        assert!(check_constants(&[Constant::Blank], false).is_err());
        let mixed = [
            Constant::Number(1.0_f64.to_bits()),
            Constant::Text(vec![49]),
        ];
        assert!(check_constants(&mixed, true).is_err());
        assert!(check_constants(&[Constant::Boolean(true)], true).is_err());
        assert_eq!(check_constants(&mixed, false), Ok(2));
    }

    #[test]
    fn normalize_a1_range_validates_cells_and_rejects_bad_specs() {
        assert_eq!(normalize_a1_range("d1").unwrap(), "D1");
        assert_eq!(normalize_a1_range(" a1:a100 ").unwrap(), "A1:A100");
        assert_eq!(normalize_a1_range("XFD1048576").unwrap(), "XFD1048576");
        assert!(normalize_a1_range("").is_err());
        assert!(normalize_a1_range("A0").is_err());
        assert!(normalize_a1_range("A1:B2:C3").is_err());
        assert!(normalize_a1_range("Sheet1!A1").is_err());
        assert!(normalize_a1_range("=SUM(A1:A5)").is_err());
        assert!(normalize_a1_range("XFE1").is_err());
        assert!(normalize_a1_range("A1048577").is_err());
    }
}
