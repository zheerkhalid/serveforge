//! One open tab: a browsing worker thread with a command channel (the UI
//! never waits for the network) plus the tab's transfer worker.

use super::client::{self, ConnectParams, Error, Remote};
use super::known_hosts::TrustRequest;
use super::queue::{SharedQueue, TransferWorker, TrustSource, Waker};
use super::Entry;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Requests from the UI.
#[derive(Debug)]
pub enum Cmd {
    /// (Re)connect; on success the start folder (or the login folder) is listed.
    Connect { start_dir: String },
    List(String),
    Mkdir(String),
    /// Deletes files and folders (folders with their content).
    Delete(Vec<(String, bool)>),
    Rename(String, String),
    Chmod(String, u32),
    /// Compares a local and a remote folder with their subfolders for
    /// "Upload / Download newer"; answered with [`Event::SyncPlan`].
    PlanSync {
        local: std::path::PathBuf,
        remote: String,
        upload: bool,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    Disconnect,
}

/// Answers from the worker.
#[derive(Debug)]
pub enum Event {
    Connecting,
    Connected { description: String },
    Listing { path: String, entries: Vec<Entry> },
    /// A change succeeded; the folder should be listed again.
    Changed(String),
    /// What a recursive compare found.
    SyncPlan { upload: bool, plan: super::SyncPlan },
    /// A request failed; the connection is still usable.
    Failed(String),
    /// The server's identity needs the user's decision.
    NeedTrust(TrustRequest),
    /// Not connected (any more): the reason.
    Disconnected(String),
}

pub struct Session {
    tx: Sender<Cmd>,
    rx: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
    transfers: TransferWorker,
    pub trust: TrustSource,
}

impl Session {
    pub fn spawn(tab: u64, params: ConnectParams, trust: TrustSource, queue: SharedQueue, waker: Waker) -> Session {
        let (tx, cmd_rx) = channel::<Cmd>();
        let (ev_tx, rx) = channel::<Event>();
        let t = trust.clone();
        let w = waker.clone();
        let p = params.clone();
        let thread = std::thread::Builder::new()
            .name(format!("ftp-browse-{tab}"))
            .spawn(move || browse_loop(p, t, cmd_rx, ev_tx, w))
            .ok();
        let transfers = TransferWorker::spawn(tab, params, trust.clone(), queue, waker);
        Session {
            tx,
            rx,
            thread,
            transfers,
            trust,
        }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn poll(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }

    /// Closes both connections and waits for the threads (briefly).
    pub fn shutdown(&mut self) {
        let _ = self.tx.send(Cmd::Disconnect);
        self.transfers.stop();
        if let Some(t) = self.thread.take() {
            // The browse thread may be blocked in a network call: give it a
            // moment, then let it finish on its own.
            let deadline = Instant::now() + Duration::from_millis(800);
            while !t.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn browse_loop(params: ConnectParams, trust: TrustSource, rx: Receiver<Cmd>, tx: Sender<Event>, waker: Waker) {
    let mut conn: Option<Box<dyn Remote>> = None;
    let mut last_used = Instant::now();
    let emit = |e: Event| {
        let _ = tx.send(e);
        waker();
    };
    loop {
        let cmd = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(c) => c,
            Err(RecvTimeoutError::Timeout) => {
                // Keep-alive so that servers do not close an idle session.
                if let Some(c) = conn.as_mut() {
                    if last_used.elapsed() >= Duration::from_secs(25) && c.noop().is_err() {
                        conn = None;
                        emit(Event::Disconnected("The server closed the idle connection.".into()));
                    }
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        last_used = Instant::now();
        match cmd {
            Cmd::Disconnect => break,
            Cmd::Connect { start_dir } => {
                if let Some(mut c) = conn.take() {
                    c.close();
                }
                emit(Event::Connecting);
                match client::connect(&params, &trust.snapshot()) {
                    Ok(mut c) => {
                        emit(Event::Connected {
                            description: c.describe(),
                        });
                        let start = if start_dir.trim().is_empty() {
                            c.pwd().unwrap_or_else(|_| "/".into())
                        } else {
                            start_dir.trim().to_string()
                        };
                        match c.list(&start) {
                            Ok(entries) => emit(Event::Listing { path: start, entries }),
                            Err(e) => {
                                emit(Event::Failed(format!("{start}: {e}")));
                                let home = c.pwd().unwrap_or_else(|_| "/".into());
                                if let Ok(entries) = c.list(&home) {
                                    emit(Event::Listing { path: home, entries });
                                }
                            }
                        }
                        conn = Some(c);
                    }
                    Err(Error::Trust(req)) => emit(Event::NeedTrust(*req)),
                    Err(e) => emit(Event::Disconnected(e.to_string())),
                }
            }
            other => {
                let Some(c) = conn.as_mut() else {
                    emit(Event::Disconnected("Not connected.".into()));
                    continue;
                };
                let mut result = run(c.as_mut(), &other);
                if matches!(result, Err(Error::Net(_))) {
                    // One silent reconnect, then the same request again.
                    conn = None;
                    match client::connect(&params, &trust.snapshot()) {
                        Ok(mut c) => {
                            result = run(c.as_mut(), &other);
                            conn = Some(c);
                        }
                        Err(e) => {
                            emit(Event::Disconnected(format!("The connection was lost: {e}")));
                            continue;
                        }
                    }
                }
                match result {
                    Ok(ev) => emit(ev),
                    Err(Error::Net(msg)) => {
                        conn = None;
                        emit(Event::Disconnected(format!("The connection was lost: {msg}")));
                    }
                    Err(e) => emit(Event::Failed(e.to_string())),
                }
            }
        }
    }
    if let Some(mut c) = conn.take() {
        c.close();
    }
}

fn run(c: &mut dyn Remote, cmd: &Cmd) -> client::Result<Event> {
    Ok(match cmd {
        Cmd::List(path) => Event::Listing {
            path: path.clone(),
            entries: c.list(path)?,
        },
        Cmd::Mkdir(path) => {
            c.mkdir(path)?;
            Event::Changed(path.clone())
        }
        Cmd::Delete(items) => {
            for (path, is_dir) in items {
                if *is_dir {
                    client::remove_tree(c, path)?;
                } else {
                    c.delete(path)?;
                }
            }
            Event::Changed(String::new())
        }
        Cmd::Rename(from, to) => {
            c.rename(from, to)?;
            Event::Changed(to.clone())
        }
        Cmd::Chmod(path, mode) => {
            c.chmod(path, *mode)?;
            Event::Changed(path.clone())
        }
        Cmd::PlanSync { local, remote, upload, cancel } => match super::plan_sync(c, local, remote, *upload, cancel) {
            Ok(plan) => Event::SyncPlan { upload: *upload, plan },
            Err(Error::Aborted) => Event::Failed("The comparison was stopped.".into()),
            Err(e) => return Err(e),
        },
        Cmd::Connect { .. } | Cmd::Disconnect => Event::Changed(String::new()),
    })
}
