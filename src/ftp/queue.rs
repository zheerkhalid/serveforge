//! The transfer queue: jobs with a small state machine, and one transfer
//! worker per tab with its own connection (so browsing stays responsive).
//!
//! States: `Queued -> Running -> Done`, with `Paused`, `Conflict` (the
//! target exists and the user must choose), `Failed` (after three automatic
//! retries with back-off for network errors), `Cancelled` and `Skipped`.
//! Partial files are resumed from their current size (REST / seek).

use super::client::{self, ConnectParams, Error, Remote};
use super::known_hosts::{KnownHosts, Trust};
use super::{free_name, rjoin, rname};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const MAX_ATTEMPTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// What to do when the target already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Ask,
    Overwrite,
    /// Continue a partial file (restart if the target is larger, skip if equal).
    Resume,
    Skip,
    /// Keep both: the new file gets a free name ("name (1).ext").
    Rename,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Queued,
    Running,
    Paused,
    /// The target exists (its size); waiting for the user.
    Conflict(u64),
    Done,
    Failed(String),
    Cancelled,
    Skipped,
}

/// Why a job exists: the edit-remote-file feature follows its own jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Normal,
    /// Download for editing; the editor opens when done.
    EditOpen,
    /// Upload of an edited file; a toast when done.
    EditSave,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: u64,
    pub tab: u64,
    pub dir: Direction,
    pub local: PathBuf,
    pub remote: String,
    pub is_dir: bool,
    pub size: u64,
    pub done: u64,
    pub state: State,
    pub attempts: u32,
    /// Decision for an existing target; None = the queue default.
    pub policy: Option<Policy>,
    pub next_try: Option<Instant>,
    /// Bytes per second (smoothed).
    pub speed: f64,
    pub purpose: Purpose,
    /// The last error of an automatic retry, shown while waiting.
    pub note: String,
    sample: Option<(Instant, u64)>,
}

impl Job {
    pub fn name(&self) -> String {
        match self.dir {
            Direction::Upload => self
                .local
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Direction::Download => rname(&self.remote).to_string(),
        }
    }

    pub fn finished(&self) -> bool {
        matches!(self.state, State::Done | State::Failed(_) | State::Cancelled | State::Skipped)
    }

    pub fn fraction(&self) -> f32 {
        if self.size == 0 {
            if self.state == State::Done { 1.0 } else { 0.0 }
        } else {
            (self.done as f64 / self.size as f64).clamp(0.0, 1.0) as f32
        }
    }

    /// Seconds left at the current speed.
    pub fn eta(&self) -> Option<u64> {
        (self.speed > 1.0 && self.state == State::Running)
            .then(|| (self.size.saturating_sub(self.done) as f64 / self.speed) as u64)
    }
}

/// What a worker does with a file, given the policy and both sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Transfer from this offset (0 = from the start, replacing the target).
    Start(u64),
    AlreadyComplete,
    Skip,
    Ask,
    Rename,
}

pub fn plan(policy: Policy, source: u64, target: Option<u64>) -> Plan {
    let Some(target) = target else { return Plan::Start(0) };
    match policy {
        Policy::Ask => Plan::Ask,
        Policy::Overwrite => Plan::Start(0),
        Policy::Skip => Plan::Skip,
        Policy::Rename => Plan::Rename,
        Policy::Resume => {
            if target < source {
                Plan::Start(target)
            } else if target == source {
                Plan::AlreadyComplete
            } else {
                Plan::Start(0)
            }
        }
    }
}

/// Wait before automatic retry `attempt` (1-based): 1 s, 2 s, 4 s.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.clamp(1, 6).saturating_sub(1))
}

/// Totals for the queue panel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    pub files: usize,
    pub files_done: usize,
    pub bytes: u64,
    pub bytes_done: u64,
    pub speed: f64,
    pub running: usize,
    pub waiting: usize,
    pub failed: usize,
}

#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    next_id: u64,
    /// "Apply to all" answer of the overwrite dialog.
    pub default_policy: Option<Policy>,
}

impl Queue {
    pub fn add(&mut self, tab: u64, dir: Direction, local: PathBuf, remote: String, is_dir: bool, size: u64) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.jobs.push(Job {
            id,
            tab,
            dir,
            local,
            remote,
            is_dir,
            size,
            done: 0,
            state: State::Queued,
            attempts: 0,
            policy: None,
            next_try: None,
            speed: 0.0,
            purpose: Purpose::Normal,
            note: String::new(),
            sample: None,
        });
        id
    }

    /// Adds jobs right after `parent` (the content of a folder).
    fn insert_after(&mut self, parent: u64, items: Vec<(PathBuf, String, u64)>) {
        let Some(pos) = self.jobs.iter().position(|j| j.id == parent) else { return };
        let p = self.jobs[pos].clone();
        let mut new = Vec::with_capacity(items.len());
        for (local, remote, size) in items {
            self.next_id += 1;
            new.push(Job {
                id: self.next_id,
                local,
                remote,
                is_dir: false,
                size,
                done: 0,
                state: State::Queued,
                attempts: 0,
                next_try: None,
                speed: 0.0,
                note: String::new(),
                sample: None,
                ..p.clone()
            });
        }
        self.jobs.splice(pos + 1..pos + 1, new);
    }

    pub fn get(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    /// The next job a tab's worker may start.
    pub fn next_for(&self, tab: u64, now: Instant) -> Option<u64> {
        self.jobs
            .iter()
            .find(|j| j.tab == tab && j.state == State::Queued && j.next_try.is_none_or(|t| t <= now))
            .map(|j| j.id)
    }

    pub fn start(&mut self, id: u64, now: Instant) {
        if let Some(j) = self.get_mut(id) {
            j.state = State::Running;
            j.next_try = None;
            j.sample = Some((now, j.done));
        }
    }

    /// Records progress; false when the job should stop (paused / cancelled).
    pub fn progress(&mut self, id: u64, done: u64, now: Instant) -> bool {
        let Some(j) = self.get_mut(id) else { return false };
        j.done = done;
        if j.size < done {
            j.size = done;
        }
        if let Some((t, d)) = j.sample {
            let dt = now.duration_since(t).as_secs_f64();
            if dt >= 0.5 {
                let inst = done.saturating_sub(d) as f64 / dt;
                j.speed = if j.speed <= 0.0 { inst } else { 0.6 * j.speed + 0.4 * inst };
                j.sample = Some((now, done));
            }
        }
        j.state == State::Running
    }

    pub fn finish(&mut self, id: u64) {
        if let Some(j) = self.get_mut(id) {
            j.state = State::Done;
            j.done = j.size.max(j.done);
            j.speed = 0.0;
            j.note.clear();
        }
    }

    pub fn skip(&mut self, id: u64) {
        if let Some(j) = self.get_mut(id) {
            j.state = State::Skipped;
            j.speed = 0.0;
        }
    }

    pub fn conflict(&mut self, id: u64, existing: u64) {
        if let Some(j) = self.get_mut(id) {
            j.state = State::Conflict(existing);
            j.speed = 0.0;
        }
    }

    /// A failure: network errors are retried (with back-off and resume),
    /// an abort keeps the state the user chose, the rest fails.
    pub fn fail(&mut self, id: u64, err: &Error, now: Instant) {
        let Some(j) = self.get_mut(id) else { return };
        j.speed = 0.0;
        match err {
            Error::Aborted => {
                if j.state == State::Running {
                    j.state = State::Paused;
                }
            }
            Error::Net(msg) if j.attempts + 1 < MAX_ATTEMPTS => {
                j.attempts += 1;
                j.state = State::Queued;
                j.next_try = Some(now + backoff(j.attempts));
                j.note = msg.clone();
                if j.done > 0 {
                    j.policy = Some(Policy::Resume);
                }
            }
            Error::Trust(_) => {
                j.state = State::Failed("The server's identity was not accepted.".into());
            }
            e => {
                j.attempts += 1;
                j.state = State::Failed(e.to_string());
            }
        }
    }

    pub fn resolve(&mut self, id: u64, policy: Policy, all: bool) {
        if all {
            self.default_policy = Some(policy);
            for j in self.jobs.iter_mut().filter(|j| matches!(j.state, State::Conflict(_))) {
                j.policy = Some(policy);
                j.state = State::Queued;
            }
        }
        if let Some(j) = self.get_mut(id) {
            j.policy = Some(policy);
            if matches!(j.state, State::Conflict(_)) {
                j.state = State::Queued;
            }
        }
    }

    pub fn pause(&mut self, id: u64) {
        if let Some(j) = self.get_mut(id) {
            if matches!(j.state, State::Queued | State::Running) {
                j.state = State::Paused;
                j.speed = 0.0;
            }
        }
    }

    pub fn resume(&mut self, id: u64) {
        if let Some(j) = self.get_mut(id) {
            if j.state == State::Paused {
                j.state = State::Queued;
                j.next_try = None;
                if j.done > 0 {
                    j.policy = Some(Policy::Resume);
                }
            }
        }
    }

    pub fn cancel(&mut self, id: u64) {
        if let Some(j) = self.get_mut(id) {
            if !j.finished() {
                j.state = State::Cancelled;
                j.speed = 0.0;
            }
        }
    }

    pub fn retry(&mut self, id: u64) {
        if let Some(j) = self.get_mut(id) {
            if matches!(j.state, State::Failed(_) | State::Cancelled | State::Skipped) {
                j.state = State::Queued;
                j.attempts = 0;
                j.next_try = None;
                j.note.clear();
                if j.done > 0 {
                    j.policy = Some(Policy::Resume);
                }
            }
        }
    }

    pub fn cancel_tab(&mut self, tab: u64) {
        let ids: Vec<u64> = self.jobs.iter().filter(|j| j.tab == tab).map(|j| j.id).collect();
        for id in ids {
            self.cancel(id);
        }
    }

    pub fn clear_finished(&mut self) {
        self.jobs.retain(|j| !matches!(j.state, State::Done | State::Skipped | State::Cancelled));
        if !self.jobs.iter().any(|j| matches!(j.state, State::Conflict(_) | State::Queued)) {
            self.default_policy = None;
        }
    }

    /// The first job waiting for an overwrite decision.
    pub fn first_conflict(&self) -> Option<&Job> {
        self.jobs.iter().find(|j| matches!(j.state, State::Conflict(_)))
    }

    pub fn summary(&self, tab: Option<u64>) -> Summary {
        let mut s = Summary::default();
        for j in self.jobs.iter().filter(|j| !j.is_dir && tab.is_none_or(|t| j.tab == t)) {
            if j.state == State::Cancelled || j.state == State::Skipped {
                continue;
            }
            s.files += 1;
            s.bytes += j.size;
            s.bytes_done += j.done.min(j.size);
            match &j.state {
                State::Done => s.files_done += 1,
                State::Running => {
                    s.running += 1;
                    s.speed += j.speed;
                }
                State::Queued | State::Paused | State::Conflict(_) => s.waiting += 1,
                State::Failed(_) => s.failed += 1,
                _ => {}
            }
        }
        s
    }

    /// Running plus waiting jobs (the side bar badge).
    pub fn active(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.state, State::Queued | State::Running | State::Conflict(_)))
            .count()
    }
}

/// The queue shared by the UI and every worker.
#[derive(Default)]
pub struct Shared {
    pub queue: Mutex<Queue>,
    pub wake: Condvar,
}

pub type SharedQueue = Arc<Shared>;

pub fn new_shared() -> SharedQueue {
    Arc::new(Shared::default())
}

impl Shared {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Call after changing jobs so that idle workers look again.
    pub fn notify(&self) {
        self.wake.notify_all();
    }
}

/// Repaints the window from worker threads.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// How workers get the trust decisions of their tab.
#[derive(Clone)]
pub struct TrustSource {
    pub known: Arc<Mutex<KnownHosts>>,
    /// The fingerprint accepted with "Trust once" in this tab.
    pub once: Arc<Mutex<Option<String>>>,
}

impl TrustSource {
    pub fn snapshot(&self) -> Trust {
        Trust {
            known: self.known.lock().map(|k| k.clone()).unwrap_or_default(),
            once: self.once.lock().ok().and_then(|o| o.clone()),
        }
    }
}

/// The transfer thread of one tab.
pub struct TransferWorker {
    stop: Arc<AtomicBool>,
    queue: SharedQueue,
    thread: Option<JoinHandle<()>>,
}

impl TransferWorker {
    pub fn spawn(tab: u64, params: ConnectParams, trust: TrustSource, queue: SharedQueue, waker: Waker) -> TransferWorker {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let q = queue.clone();
        let thread = std::thread::Builder::new()
            .name(format!("ftp-transfer-{tab}"))
            .spawn(move || worker_loop(tab, params, trust, q, waker, s))
            .ok();
        TransferWorker { stop, queue, thread }
    }

    /// Asks the worker to stop. A transfer stops at its next block; a thread
    /// stuck in a network call is left to finish on its own (no UI freeze).
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.queue.notify();
        if let Some(t) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_millis(1500);
            while !t.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for TransferWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(tab: u64, params: ConnectParams, trust: TrustSource, queue: SharedQueue, waker: Waker, stop: Arc<AtomicBool>) {
    let mut conn: Option<Box<dyn Remote>> = None;
    let mut idle_since = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let job = {
            let mut q = queue.lock();
            match q.next_for(tab, Instant::now()) {
                Some(id) => {
                    q.start(id, Instant::now());
                    q.get(id).cloned()
                }
                None => {
                    let (_q, _) = queue
                        .wake
                        .wait_timeout(q, Duration::from_millis(400))
                        .unwrap_or_else(|e| e.into_inner());
                    // Close an idle transfer connection after a minute.
                    if conn.is_some() && idle_since.elapsed() > Duration::from_secs(60) {
                        if let Some(mut c) = conn.take() {
                            c.close();
                        }
                    }
                    continue;
                }
            }
        };
        let Some(job) = job else { continue };
        waker();
        if conn.is_none() {
            match client::connect(&params, &trust.snapshot()) {
                Ok(c) => conn = Some(c),
                Err(e) => {
                    queue.lock().fail(job.id, &e, Instant::now());
                    waker();
                    continue;
                }
            }
        }
        let c = conn.as_mut().expect("connection");
        let result = run_job(c.as_mut(), &job, &queue, &waker, &stop);
        {
            let mut q = queue.lock();
            match &result {
                Ok(Outcome::Done) => q.finish(job.id),
                Ok(Outcome::Skipped) => q.skip(job.id),
                Ok(Outcome::Conflict(n)) => q.conflict(job.id, *n),
                Err(e) => q.fail(job.id, e, Instant::now()),
            }
        }
        if matches!(result, Err(Error::Net(_) | Error::Aborted)) {
            // The connection may be half-way through a transfer: start afresh.
            if let Some(mut c) = conn.take() {
                c.close();
            }
        }
        idle_since = Instant::now();
        queue.notify();
        waker();
    }
    if let Some(mut c) = conn.take() {
        c.close();
    }
}

enum Outcome {
    Done,
    Skipped,
    Conflict(u64),
}

fn run_job(c: &mut dyn Remote, job: &Job, queue: &SharedQueue, waker: &Waker, stop: &AtomicBool) -> client::Result<Outcome> {
    if job.is_dir {
        expand_folder(c, job, queue)?;
        return Ok(Outcome::Done);
    }
    let policy = job
        .policy
        .or(queue.lock().default_policy)
        .unwrap_or(Policy::Ask);
    let mut last_wake = Instant::now();
    let id = job.id;
    let mut progress = |done: u64| -> bool {
        let go = queue.lock().progress(id, done, Instant::now());
        if last_wake.elapsed() > Duration::from_millis(100) {
            last_wake = Instant::now();
            waker();
        }
        go && !stop.load(Ordering::SeqCst)
    };
    match job.dir {
        Direction::Download => {
            let source = c
                .size(&job.remote)?
                .ok_or_else(|| Error::Remote(format!("{} no longer exists on the server.", job.remote)))?;
            if let Some(j) = queue.lock().get_mut(id) {
                j.size = source;
            }
            let mut local = job.local.clone();
            let target = std::fs::metadata(&local).ok().filter(|m| m.is_file()).map(|m| m.len());
            let offset = match plan(policy, source, target) {
                Plan::Start(o) => o,
                Plan::AlreadyComplete | Plan::Skip => return Ok(Outcome::Skipped),
                Plan::Ask => return Ok(Outcome::Conflict(target.unwrap_or(0))),
                Plan::Rename => {
                    let dir = local.parent().map(Path::to_path_buf).unwrap_or_default();
                    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    local = dir.join(free_name(&name, |n| dir.join(n).exists()));
                    if let Some(j) = queue.lock().get_mut(id) {
                        j.local = local.clone();
                    }
                    0
                }
            };
            if let Some(dir) = local.parent() {
                std::fs::create_dir_all(dir).map_err(|e| Error::Remote(format!("Could not create {}: {e}", dir.display())))?;
            }
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(offset == 0)
                .open(&local)
                .map_err(|e| Error::Remote(format!("Could not write {}: {e}", local.display())))?;
            if offset > 0 {
                use std::io::{Seek, SeekFrom};
                f.set_len(offset).and_then(|_| f.seek(SeekFrom::Start(offset)).map(|_| ()))
                    .map_err(|e| Error::Remote(format!("Could not write {}: {e}", local.display())))?;
            }
            progress(offset);
            let got = offset + c.download(&job.remote, offset, &mut f, &mut progress)?;
            // Some servers close the connection early and still say "done".
            check_complete(got, source)?;
            Ok(Outcome::Done)
        }
        Direction::Upload => {
            let source = std::fs::metadata(&job.local)
                .map_err(|e| Error::Remote(format!("Could not read {}: {e}", job.local.display())))?
                .len();
            if let Some(j) = queue.lock().get_mut(id) {
                j.size = source;
            }
            let mut remote = job.remote.clone();
            let target = c.size(&remote)?;
            let offset = match plan(policy, source, target) {
                Plan::Start(o) => o,
                Plan::AlreadyComplete | Plan::Skip => return Ok(Outcome::Skipped),
                Plan::Ask => return Ok(Outcome::Conflict(target.unwrap_or(0))),
                Plan::Rename => {
                    let dir = super::rparent(&remote);
                    let names: Vec<String> = c.list(&dir)?.into_iter().map(|e| e.name).collect();
                    remote = rjoin(&dir, &free_name(rname(&remote), |n| names.iter().any(|x| x == n)));
                    if let Some(j) = queue.lock().get_mut(id) {
                        j.remote = remote.clone();
                    }
                    0
                }
            };
            let mut f = std::fs::File::open(&job.local)
                .map_err(|e| Error::Remote(format!("Could not read {}: {e}", job.local.display())))?;
            if offset > 0 {
                use std::io::{Seek, SeekFrom};
                f.seek(SeekFrom::Start(offset))
                    .map_err(|e| Error::Remote(format!("Could not read {}: {e}", job.local.display())))?;
            }
            progress(offset);
            c.upload(&remote, offset, &mut f, &mut progress)?;
            Ok(Outcome::Done)
        }
    }
}

fn check_complete(got: u64, source: u64) -> client::Result<()> {
    if got < source {
        return Err(Error::Net(format!("The server ended the transfer early ({got} of {source} bytes).")));
    }
    Ok(())
}

/// Replaces a folder job by jobs for every file inside (folders are created now).
fn expand_folder(c: &mut dyn Remote, job: &Job, queue: &SharedQueue) -> client::Result<()> {
    let mut items = Vec::new();
    match job.dir {
        Direction::Upload => {
            let _ = c.mkdir(&job.remote);
            let mut stack = vec![(job.local.clone(), job.remote.clone())];
            while let Some((ldir, rdir)) = stack.pop() {
                let rd = std::fs::read_dir(&ldir)
                    .map_err(|e| Error::Remote(format!("Could not read {}: {e}", ldir.display())))?;
                let mut entries: Vec<_> = rd.flatten().collect();
                entries.sort_by_key(|e| e.file_name());
                for e in entries {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let rpath = rjoin(&rdir, &name);
                    let Ok(md) = std::fs::metadata(e.path()) else { continue };
                    if md.is_dir() {
                        // Not into links: they may lead back up, without end.
                        if e.file_type().is_ok_and(|t| t.is_symlink()) {
                            continue;
                        }
                        // An error here usually means "exists"; a real problem shows on upload.
                        let _ = c.mkdir(&rpath);
                        stack.push((e.path(), rpath));
                    } else {
                        items.push((e.path(), rpath, md.len()));
                    }
                }
            }
        }
        Direction::Download => {
            std::fs::create_dir_all(&job.local)
                .map_err(|e| Error::Remote(format!("Could not create {}: {e}", job.local.display())))?;
            for (rel, e) in client::walk_remote(c, &job.remote)? {
                let local = rel.split('/').fold(job.local.clone(), |p, part| p.join(super::local_name(part)));
                if e.is_dir {
                    let _ = std::fs::create_dir_all(&local);
                } else {
                    items.push((local, rjoin(&job.remote, &rel), e.size));
                }
            }
        }
    }
    queue.lock().insert_after(job.id, items);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_plans() {
        assert_eq!(plan(Policy::Ask, 100, None), Plan::Start(0));
        assert_eq!(plan(Policy::Ask, 100, Some(10)), Plan::Ask);
        assert_eq!(plan(Policy::Resume, 100, Some(40)), Plan::Start(40));
        assert_eq!(plan(Policy::Resume, 100, Some(100)), Plan::AlreadyComplete);
        assert_eq!(plan(Policy::Resume, 100, Some(150)), Plan::Start(0));
        assert_eq!(plan(Policy::Overwrite, 100, Some(40)), Plan::Start(0));
        assert_eq!(plan(Policy::Skip, 100, Some(40)), Plan::Skip);
        assert_eq!(plan(Policy::Rename, 100, Some(40)), Plan::Rename);
        assert_eq!(backoff(1), Duration::from_secs(1));
        assert_eq!(backoff(2), Duration::from_secs(2));
        assert_eq!(backoff(3), Duration::from_secs(4));
    }

    #[test]
    fn a_transfer_that_ended_early_is_tried_again() {
        assert!(check_complete(100, 100).is_ok() && check_complete(120, 100).is_ok());
        let mut q = Queue::default();
        let now = Instant::now();
        let a = q.add(1, Direction::Download, "C:\\a.zip".into(), "/a.zip".into(), false, 100);
        q.start(a, now);
        q.progress(a, 40, now);
        q.fail(a, &check_complete(40, 100).unwrap_err(), now);
        let j = q.get(a).unwrap();
        assert_eq!((&j.state, j.policy), (&State::Queued, Some(Policy::Resume)));
    }

    #[test]
    fn state_machine() {
        let mut q = Queue::default();
        let now = Instant::now();
        let a = q.add(1, Direction::Upload, "C:\\a.txt".into(), "/a.txt".into(), false, 1000);
        let b = q.add(1, Direction::Download, "C:\\b.txt".into(), "/b.txt".into(), false, 500);
        let other = q.add(2, Direction::Upload, "C:\\c.txt".into(), "/c.txt".into(), false, 10);
        assert_eq!(q.next_for(1, now), Some(a));
        assert_eq!(q.next_for(2, now), Some(other));
        q.start(a, now);
        assert_eq!(q.next_for(1, now), Some(b));
        assert!(q.progress(a, 300, now + Duration::from_secs(1)));
        assert!(q.get(a).unwrap().speed > 0.0);

        // Pause while running -> the worker's next progress call says stop.
        q.pause(a);
        assert!(!q.progress(a, 400, now));
        q.fail(a, &Error::Aborted, now);
        assert_eq!(q.get(a).unwrap().state, State::Paused);
        q.resume(a);
        assert_eq!(q.get(a).unwrap().state, State::Queued);
        assert_eq!(q.get(a).unwrap().policy, Some(Policy::Resume));

        // Network errors: retried twice with back-off, then failed.
        q.start(a, now);
        q.fail(a, &Error::Net("reset".into()), now);
        assert_eq!(q.get(a).unwrap().state, State::Queued);
        assert_eq!(q.next_for(1, now), Some(b), "a waits for its back-off");
        assert_eq!(q.next_for(1, now + Duration::from_secs(2)), Some(a));
        q.start(a, now);
        q.fail(a, &Error::Net("reset".into()), now);
        q.start(a, now);
        q.fail(a, &Error::Net("reset".into()), now);
        assert!(matches!(q.get(a).unwrap().state, State::Failed(_)));
        q.retry(a);
        assert_eq!(q.get(a).unwrap().state, State::Queued);
        assert_eq!(q.get(a).unwrap().attempts, 0);

        // Remote errors fail at once.
        q.start(b, now);
        q.fail(b, &Error::Remote("550 no".into()), now);
        assert!(matches!(q.get(b).unwrap().state, State::Failed(_)));

        // Conflicts and "apply to all".
        q.retry(b);
        q.conflict(a, 10);
        q.conflict(b, 20);
        assert_eq!(q.first_conflict().unwrap().id, a);
        q.resolve(a, Policy::Overwrite, true);
        assert_eq!(q.default_policy, Some(Policy::Overwrite));
        assert_eq!(q.get(b).unwrap().state, State::Queued);
        assert_eq!(q.get(b).unwrap().policy, Some(Policy::Overwrite));

        q.start(a, now);
        q.progress(a, 1000, now);
        q.finish(a);
        let s = q.summary(Some(1));
        assert_eq!((s.files, s.files_done, s.bytes), (2, 1, 1500));
        assert_eq!(q.active(), 2);
        q.cancel_tab(2);
        assert_eq!(q.get(other).unwrap().state, State::Cancelled);
        q.clear_finished();
        assert_eq!(q.jobs.len(), 1);
    }

    #[test]
    fn folder_children_follow_parent() {
        let mut q = Queue::default();
        let d = q.add(1, Direction::Upload, "C:\\site".into(), "/www".into(), true, 0);
        let after = q.add(1, Direction::Upload, "C:\\z.txt".into(), "/z.txt".into(), false, 1);
        q.insert_after(d, vec![("C:\\site\\a".into(), "/www/a".into(), 5), ("C:\\site\\b".into(), "/www/b".into(), 6)]);
        let order: Vec<u64> = q.jobs.iter().map(|j| j.id).collect();
        assert_eq!(order[0], d);
        assert_eq!(*order.last().unwrap(), after);
        assert_eq!(q.jobs[1].remote, "/www/a");
        assert!(!q.jobs[1].is_dir);
    }
}
