//! A result computed on a background thread, polled by the user interface.

use std::sync::{Arc, Mutex};

/// Work running on its own thread. Poll with [`Task::take`] every frame.
pub struct Task<T> {
    slot: Arc<Mutex<Option<T>>>,
    taken: bool,
}

impl<T: Send + 'static> Task<T> {
    /// Runs `work` on a new thread and asks egui to repaint when it is done.
    pub fn spawn(ctx: &eframe::egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Task<T> {
        let slot = Arc::new(Mutex::new(None));
        let s2 = slot.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = work();
            if let Ok(mut g) = s2.lock() {
                *g = Some(r);
            }
            ctx.request_repaint();
        });
        Task { slot, taken: false }
    }

    /// A task that is already finished (demo data, errors found before starting).
    pub fn ready(value: T) -> Task<T> {
        Task {
            slot: Arc::new(Mutex::new(Some(value))),
            taken: false,
        }
    }

    /// The result, once; `None` while running and after it was taken.
    pub fn take(&mut self) -> Option<T> {
        if self.taken {
            return None;
        }
        let v = self.slot.lock().ok()?.take();
        if v.is_some() {
            self.taken = true;
        }
        v
    }

    pub fn is_running(&self) -> bool {
        !self.taken && self.slot.lock().map(|g| g.is_none()).unwrap_or(false)
    }
}

/// Polls an optional task; returns the value and clears the option when done.
pub fn poll<T: Send + 'static>(task: &mut Option<Task<T>>) -> Option<T> {
    let v = task.as_mut()?.take();
    if v.is_some() {
        *task = None;
    }
    v
}
