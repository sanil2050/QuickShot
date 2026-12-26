//! Per-installation ranking hints. No names, titles, screenshots, points or actions.
use super::memory::dir;
use std::{
    collections::BTreeMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Mutex, OnceLock},
};
type Scores = BTreeMap<String, i8>;
fn key(app: &str, kind: &str, label: &str) -> String {
    let mut hash = DefaultHasher::new();
    (app.to_lowercase(), kind, label.to_lowercase()).hash(&mut hash);
    format!("{:016x}", hash.finish())
}
fn scores() -> std::sync::MutexGuard<'static, Scores> {
    static DATA: OnceLock<Mutex<Scores>> = OnceLock::new();
    DATA.get_or_init(|| {
        Mutex::new(
            fs::read(dir().join("navigation-v1.json"))
                .ok()
                .filter(|b| b.len() < 65536)
                .and_then(|b| serde_json::from_slice::<Scores>(&b).ok())
                .filter(|s| s.len() <= 1024)
                .unwrap_or_default(),
        )
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}
fn adjust(old: i8, ok: bool) -> i8 {
    if ok {
        2
    } else {
        old.min(0).saturating_sub(1).max(-2)
    }
}
pub fn observe(app: &str, kind: &str, label: &str, ok: bool) {
    let k = key(app, kind, label);
    let mut data = scores();
    let old = data.get(&k).copied().unwrap_or_default();
    let next = adjust(old, ok);
    if next == old {
        return;
    }
    if data.len() >= 1024 && !data.contains_key(&k) {
        data.pop_first();
    }
    data.insert(k, next);
    let d = dir();
    if let Ok(bytes) = serde_json::to_vec(&*data) {
        let tmp = d.join("navigation-v1.tmp");
        let _ = fs::create_dir_all(&d)
            .and_then(|_| fs::write(&tmp, bytes))
            .and_then(|_| fs::rename(tmp, d.join("navigation-v1.json")));
    }
}
pub fn prefer_visual(app: &str) -> bool {
    scores()
        .get(&key(app, "scan", ""))
        .is_some_and(|n| *n <= -2)
}
pub fn learned(app: &str, path: &str) -> bool {
    scores().get(&key(app, "menu", path)) == Some(&2)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_misses_switch_and_success_recovers() {
        assert_eq!(adjust(adjust(2, false), false), -2);
        assert_eq!(adjust(-2, true), 2);
    }
    #[test]
    fn route_keys_private_and_scoped() {
        let a = key("a", "menu", "Private name");
        assert!(!a.contains("Private"));
        assert_ne!(a, key("b", "menu", "Private name"));
        assert_eq!(a, key("A", "menu", "PRIVATE NAME"));
    }
}
