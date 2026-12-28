//! Undo only QuickShot's own verified input into a previously empty UIA field.
//! COM objects and the temporary comparison value stay on the UIA thread.
use super::*;
use crate::executor::InputGuard;
use windows::core::BSTR;

const LIFETIME: Duration = Duration::from_secs(300);
static GENERATION: AtomicU64 = AtomicU64::new(1);
pub(super) type Task = Box<dyn FnOnce(&mut Automation) + Send>;

pub(super) struct Receipt {
    generation: u64,
    at: Instant,
    field: FocusedEditable,
    value: String,
}
impl Receipt {
    pub(super) fn remaining(&self) -> Duration {
        if self.generation == GENERATION.load(Ordering::Acquire) {
            LIFETIME.saturating_sub(self.at.elapsed())
        } else {
            Duration::ZERO
        }
    }
}

pub(crate) fn forget() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Some(tx) = QUEUE.get() {
        let _ = tx.try_send(Request::Text(Box::new(|a| a.last_text = None)));
    }
}

fn on_ui<T: Send + 'static>(
    f: impl FnOnce(&mut Automation) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let start = Instant::now();
    submit(move |tx| {
        Request::Text(Box::new(move |a| {
            if start.elapsed() < TIMEOUT {
                let _ = tx.send(f(a));
            }
        }))
    })
    .recv_timeout(TIMEOUT)
    .map_err(|_| "Field check timed out. Inspect the field before retrying.")?
}

unsafe fn field(
    a: &Automation,
    target: &FocusedEditable,
) -> Result<IUIAutomationValuePattern, String> {
    a.verify_focus(target)?;
    let (_, el) = a
        .saved_focus
        .as_ref()
        .ok_or("Text field is no longer available")?;
    let role = el.CurrentControlType().map_err(|_| "Unknown field type")?;
    if !(role == UIA_ComboBoxControlTypeId
        || role == UIA_EditControlTypeId
        || role == UIA_DocumentControlTypeId)
        || el.CurrentIsPassword().map_or(true, |b| b.as_bool())
    {
        return Err("Only non-password text controls support verified removal".into());
    }
    let v = el
        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        .map_err(|_| "This control does not support reading and replacing its text safely")?;
    if v.CurrentIsReadOnly().map_or(true, |b| b.as_bool()) {
        return Err("Field is read-only".into());
    }
    Ok(v)
}

// Never serialize previous content. Only a write into an empty field
// produces a receipt usable by clear_last_text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadPattern {
    Value,
    Text,
}
pub(crate) struct Baseline {
    generation: u64,
    before: Vec<u16>,
    source: ReadPattern,
}
impl Drop for Baseline {
    fn drop(&mut self) {
        for v in &mut self.before {
            unsafe { std::ptr::write_volatile(v, 0) }
        }
    }
}

fn exact_insert(before: &[u16], after: &[u16], inserted: &[u16]) -> bool {
    if inserted.is_empty() || after.len() != before.len() + inserted.len() {
        return false;
    }
    // All valid insertion offsets lie between the unchanged suffix and prefix.
    let prefix = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let suffix = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (before.len() - suffix..=prefix).any(|at| &after[at..at + inserted.len()] == inserted)
}

#[test]
fn only_exact_insertions_count() {
    assert!(exact_insert(&[1, 2, 3], &[1, 2, 4, 3], &[4]));
    assert!(exact_insert(&[1, 2, 3], &[1, 2, 1, 2, 3], &[1, 2]));
    assert!(exact_insert(&[], &[1], &[1]));
    assert!(!exact_insert(&[1, 2], &[1, 2], &[1]));
    assert!(!exact_insert(&[1, 2], &[1, 4, 3], &[4]));
    assert!(!exact_insert(&[1, 2], &[1, 5, 2], &[4]));
}

unsafe fn read_value(
    a: &Automation,
    target: &FocusedEditable,
    source: ReadPattern,
) -> Option<Vec<u16>> {
    a.verify_focus(target).ok()?;
    let (_, el) = a.saved_focus.as_ref()?;
    if el.CurrentIsPassword().map_or(true, |v| v.as_bool()) {
        return None;
    }
    let b = match source {
        ReadPattern::Value => {
            let p = el
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .ok()?;
            if p.CurrentIsReadOnly().map_or(true, |v| v.as_bool()) {
                return None;
            }
            p.CurrentValue().ok()?
        }
        ReadPattern::Text => {
            let p = el
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok()?;
            p.DocumentRange().ok()?.GetText(16385).ok()?
        }
    };
    (b.len() <= 16384).then(|| b.as_wide().to_vec())
}

pub(crate) fn begin(target: &FocusedEditable, text: &str, enter: bool) -> Option<Baseline> {
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    if enter
        || text.is_empty()
        || text.len() > 4096
        || target.window.process.eq_ignore_ascii_case("excel.exe")
    {
        return None;
    }
    let target = target.clone();
    on_ui(move |a| unsafe {
        a.last_text = None;
        Ok([ReadPattern::Value, ReadPattern::Text]
            .into_iter()
            .find_map(|source| {
                read_value(a, &target, source).map(|before| Baseline {
                    generation,
                    before,
                    source,
                })
            }))
    })
    .ok()
    .flatten()
}

pub(crate) fn record(
    baseline: Baseline,
    target: &FocusedEditable,
    text: &str,
    guard: &InputGuard,
) -> bool {
    let target = target.clone();
    let text = text.to_owned();
    let guard = guard.clone();
    let generation = baseline.generation;
    on_ui(move |a| unsafe {
        let expected = text.encode_utf16().collect::<Vec<_>>();
        for i in 0..3 {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(15));
            }
            if guard.stopped() || GENERATION.load(Ordering::Acquire) != generation {
                break;
            }
            if read_value(a, &target, baseline.source)
                .is_some_and(|s| exact_insert(&baseline.before, &s, &expected))
            {
                if a.verify_focus(&target).is_err() {
                    continue;
                }
                if guard.stopped() || GENERATION.load(Ordering::Acquire) != generation {
                    break;
                }
                if baseline.source != ReadPattern::Value
                    || !baseline.before.is_empty()
                    || target.role == "CustomSurface"
                    || field(a, &target).is_err()
                {
                    return Ok(true);
                }
                a.last_text = Some(Receipt {
                    generation,
                    field: target,
                    at: Instant::now(),
                    value: text,
                });
                return Ok(true);
            }
        }
        Ok(false)
    })
    .unwrap_or(false)
}

pub(crate) fn review(
    win: &WindowIdentity,
    guard: &InputGuard,
    approved: Option<u64>,
) -> Result<(u64, usize), String> {
    let win = win.clone();
    let guard = guard.clone();
    let start = Instant::now();
    on_ui(move |a| unsafe {
        let r=a.last_text.as_ref().filter(|r|!r.remaining().is_zero() && r.field.window.window_id==win.window_id)
            .ok_or("No recent verified entry in an initially empty text field in this window. Nothing removed.")?;
        if approved.is_some_and(|id| id != r.generation) || guard.stopped() {
            return Err("Text removal cancelled or superseded".into());
        }
        let v = field(a, &r.field)?;
        let result = (r.generation, r.value.chars().count());
        let matches = || {
            v.CurrentValue()
                .is_ok_and(|s| s.as_wide().iter().copied().eq(r.value.encode_utf16()))
        };
        if !matches() {
            return Err("Field contents changed. Nothing removed.".into());
        }
        if approved.is_some() {
            a.verify_focus(&r.field)?;
            if !matches()
                || guard.stopped()
                || start.elapsed() >= TIMEOUT
                || r.remaining().is_zero()
            {
                return Err("Field changed or confirmation expired. Nothing removed.".into());
            }
            verify_window_foreground(&win)?;
            if guard.stopped() || r.remaining().is_zero() {
                return Err("Removal cancelled".into());
            }
            let saved = a.last_text.take().ok_or("No verified text")?;
            v.SetValue(&BSTR::new())
                .map_err(|_| "Could not confirm text removal. Check the field.")?;
            if !v.CurrentValue().is_ok_and(|s| s.is_empty())
                || a.verify_focus(&saved.field).is_err()
            {
                return Err(
                    "Could not verify the cleared field. Inspect it before retrying.".into(),
                );
            }
        }
        Ok(result)
    })
}
