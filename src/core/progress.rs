//! Progress and cancellation shared between a background job and the UI.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use anyhow::{Result, bail};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub stage: String,
    pub done: u64,
    /// Zero when the total is unknown.
    pub total: u64,
    /// Whether `done` and `total` count bytes.
    pub bytes: bool,
}

impl Progress {
    pub fn percent(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f64 / self.total as f64 * 100.0).min(100.0) as f32)
    }
}

#[derive(Clone, Default)]
pub struct Job {
    progress: Arc<Mutex<Progress>>,
    cancelled: Arc<AtomicBool>,
    received: Arc<AtomicU64>,
}

impl Job {
    pub fn stage(&self, stage: impl Into<String>) {
        *self.progress.lock().unwrap() = Progress { stage: stage.into(), ..Default::default() };
    }

    pub fn advance(&self, done: u64, total: u64, bytes: bool) {
        let mut progress = self.progress.lock().unwrap();
        progress.done = done;
        progress.total = total;
        progress.bytes = bytes;
    }

    pub fn snapshot(&self) -> Progress {
        self.progress.lock().unwrap().clone()
    }

    /// Counts bytes that came out of a torrent.
    pub fn receive(&self, bytes: u64) {
        self.received.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            bail!("Операция отменена");
        }
        Ok(())
    }

    /// Sleeps in short steps so that cancelling takes effect quickly.
    pub fn sleep(&self, duration: std::time::Duration) -> Result<()> {
        let until = std::time::Instant::now() + duration;
        while std::time::Instant::now() < until {
            self.check()?;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(())
    }
}
