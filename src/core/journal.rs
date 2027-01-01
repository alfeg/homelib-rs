//! What happened while the program works, for the user to look through. Kept only until it is closed.

use std::{
    collections::VecDeque,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// Old entries give way to new ones.
const LIMIT: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Local time.
    pub time: String,
    pub failed: bool,
    /// The first line says what happened, the others give the details.
    pub text: String,
}

static ENTRIES: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static VERSION: AtomicU64 = AtomicU64::new(0);

pub fn note(text: impl Into<String>) {
    add(false, text.into());
}

pub fn error(text: impl Into<String>) {
    add(true, text.into());
}

fn add(failed: bool, text: String) {
    log::log!(if failed { log::Level::Warn } else { log::Level::Info }, "{text}");
    let time = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
    let mut entries = entries_mut();
    if entries.len() == LIMIT {
        entries.pop_front();
    }
    entries.push_back(Entry { time, failed, text });
    VERSION.fetch_add(1, Ordering::Relaxed);
}

fn entries_mut() -> MutexGuard<'static, VecDeque<Entry>> {
    ENTRIES.lock().unwrap()
}

/// Newest first.
pub fn entries() -> Vec<Entry> {
    entries_mut().iter().rev().cloned().collect()
}

/// Changes with every change of the entries.
pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

pub fn clear() {
    entries_mut().clear();
    VERSION.fetch_add(1, Ordering::Relaxed);
}

/// Everything as plain text, oldest first.
pub fn text() -> String {
    entries_mut()
        .iter()
        .map(|entry| {
            let mark = if entry.failed { "ОШИБКА " } else { "" };
            format!("{} {mark}{}\n", entry.time, entry.text.replace('\n', "\n    "))
        })
        .collect()
}
