//! The FTP page: site manager and quick connect, one tab per connection
//! with a local / remote two-pane browser, the transfer queue, editing of
//! remote files, folder comparison and the local test FTP server.
//!
//! Nothing here waits for the network: every tab has a browsing worker and
//! a transfer worker (see `crate::ftp::session` and `crate::ftp::queue`).

use super::bidi;
use super::shared::Shared;
use super::theme::{pal, regular, semibold, Icon};
use super::widgets;
use crate::ftp::client::ConnectParams;
use crate::ftp::known_hosts::{KeyKind, KnownHosts, TrustRequest};
use crate::ftp::queue::{self, Direction, Job, Policy, Purpose, SharedQueue, State, TrustSource, Waker};
use crate::ftp::server::{FtpServer, ServerConfig};
use crate::ftp::session::{Cmd, Event, Session};
use crate::ftp::sites::{Site, SiteStore};
use crate::ftp::{self, demo, fmt_duration, fmt_time, rjoin, rparent, Diff, Entry, Protocol};
use crate::paths::fmt_bytes;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, DragAndDrop, Frame, Id, LayerId,
    Layout, Margin, Modifiers, Order, Rect, RichText, Sense, Stroke, Ui,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const ROW: f32 = 26.0;
const QROW: f32 = 34.0;

// --------------------------------------------------------------------------------------
// Panes
// --------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Size,
    Date,
}

struct Pane {
    remote: bool,
    /// Local: a Windows path, "" = the drive list. Remote: an absolute path.
    path: String,
    path_edit: String,
    entries: Vec<Entry>,
    selected: BTreeSet<String>,
    anchor: Option<String>,
    sort: Col,
    asc: bool,
    loading: bool,
    error: Option<String>,
}

impl Pane {
    fn new(remote: bool) -> Pane {
        Pane {
            remote,
            path: String::new(),
            path_edit: String::new(),
            entries: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            sort: Col::Name,
            asc: true,
            loading: remote,
            error: None,
        }
    }

    fn set_listing(&mut self, path: String, entries: Vec<Entry>) {
        if path != self.path {
            self.selected.clear();
            self.anchor = None;
        }
        self.path_edit = path.clone();
        self.path = path;
        self.selected.retain(|s| entries.iter().any(|e| &e.name == s));
        self.entries = entries;
        self.loading = false;
        self.error = None;
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    fn local_path(&self, name: &str) -> PathBuf {
        Path::new(&self.path).join(name)
    }

    fn remote_path(&self, name: &str) -> String {
        rjoin(&self.path, name)
    }

    /// Indices of the entries shown: filtered, folders first, sorted.
    fn visible(&self, filter: &str) -> Vec<usize> {
        let f = filter.trim().to_lowercase();
        let mut v: Vec<usize> = (0..self.entries.len())
            .filter(|&i| f.is_empty() || self.entries[i].name.to_lowercase().contains(&f))
            .collect();
        v.sort_by(|&a, &b| {
            let (x, y) = (&self.entries[a], &self.entries[b]);
            let ord = match self.sort {
                Col::Name => x.name.to_lowercase().cmp(&y.name.to_lowercase()),
                Col::Size => x.size.cmp(&y.size),
                Col::Date => x.mtime.cmp(&y.mtime),
            };
            let ord = if self.asc { ord } else { ord.reverse() };
            y.is_dir.cmp(&x.is_dir).then(ord)
        });
        v
    }

    fn selection(&self) -> Vec<String> {
        self.selected.iter().cloned().collect()
    }

    /// The folder above, or None at the top.
    fn parent(&self) -> Option<String> {
        if self.remote {
            (self.path != "/" && !self.path.is_empty()).then(|| rparent(&self.path))
        } else if self.path.is_empty() {
            None
        } else {
            Some(
                Path::new(&self.path)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        }
    }
}

/// What the user did in a pane; applied after drawing.
enum Act {
    Go(String),
    Up,
    Refresh,
    Open(String),
    Transfer(Vec<String>),
    NewFolder,
    Rename(String),
    Delete(Vec<String>),
    Edit(String),
    Explorer(Option<String>),
    CopyPath(String),
    Dropped(Arc<DragFiles>),
}

/// The drag-and-drop payload between the panes of a tab.
struct DragFiles {
    tab: u64,
    remote: bool,
    names: Vec<String>,
}

// --------------------------------------------------------------------------------------
// Tabs
// --------------------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
enum Status {
    Connecting,
    Connected(String),
    Trust,
    Disconnected(String),
}

struct Tab {
    id: u64,
    title: String,
    params: ConnectParams,
    start_remote: String,
    session: Option<Session>,
    once: Arc<Mutex<Option<String>>>,
    status: Status,
    trust: Option<TrustRequest>,
    local: Pane,
    remote: Pane,
    compare: bool,
    /// "Upload / Download newer" also compares the subfolders.
    subfolders: bool,
    /// Set while a recursive compare runs (stops it).
    sync_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Finished jobs seen, to refresh the panes after transfers.
    done_seen: usize,
    demo: bool,
}

impl Tab {
    fn send(&self, cmd: Cmd) {
        if let Some(s) = &self.session {
            s.send(cmd);
        }
    }

    fn connected(&self) -> bool {
        matches!(self.status, Status::Connected(_))
    }

    fn list_remote(&mut self, path: String) {
        if self.demo {
            let entries = demo::remote_listing(&path);
            self.remote.set_listing(path, entries);
            return;
        }
        self.remote.loading = true;
        self.send(Cmd::List(path));
    }

    fn reconnect(&mut self) {
        let start = if self.remote.path.is_empty() {
            self.start_remote.clone()
        } else {
            self.remote.path.clone()
        };
        self.status = Status::Connecting;
        self.remote.loading = true;
        self.send(Cmd::Connect { start_dir: start });
    }
}

fn load_local(p: &mut Pane, demo: bool) {
    if demo {
        let entries = demo::local_listing(&p.path);
        p.set_listing(p.path.clone(), entries);
        return;
    }
    if p.path.is_empty() {
        let drives = ftp::drives()
            .into_iter()
            .map(|d| Entry {
                name: d.to_string_lossy().into_owned(),
                is_dir: true,
                ..Entry::default()
            })
            .collect();
        p.set_listing(String::new(), drives);
        return;
    }
    match ftp::list_local(Path::new(&p.path)) {
        Ok(entries) => p.set_listing(p.path.clone(), entries),
        Err(e) => {
            p.error = Some(format!("{}: {e}", p.path));
            p.loading = false;
        }
    }
}

// --------------------------------------------------------------------------------------
// Dialog state
// --------------------------------------------------------------------------------------

enum Dialog {
    Delete { tab: u64, remote: bool, names: Vec<String> },
    Name { tab: u64, remote: bool, old: Option<String>, text: String },
    Password { site: String, text: String, remember: bool },
    DeleteSite(String),
}

struct SiteEditor {
    site: Site,
    password: String,
    passphrase: String,
    port: String,
    is_new: bool,
    error: Option<String>,
}

struct QuickConnect {
    protocol: Protocol,
    host: String,
    port: String,
    user: String,
    password: String,
}

/// An edited remote file: downloaded, opened in the editor, uploaded on save.
struct Watch {
    tab: u64,
    dir: PathBuf,
    local: PathBuf,
    remote: String,
    fetch: u64,
    opened: bool,
    mtime: Option<SystemTime>,
    save: Option<u64>,
    /// The last change did not reach the server (yet).
    unsaved: bool,
}

impl Watch {
    /// Deletes the local copy, unless it holds changes the server does not
    /// have. Returns the copy that was kept.
    fn clean_up(&self) -> Option<PathBuf> {
        let now = std::fs::metadata(&self.local).and_then(|m| m.modified()).ok();
        if self.opened && (self.unsaved || (now.is_some() && now != self.mtime)) {
            return Some(self.local.clone());
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        None
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct ServerPrefs {
    root: String,
    user: String,
    /// Sealed with DPAPI.
    password: String,
    lan: bool,
}

struct ServerPanel {
    open: bool,
    root: String,
    user: String,
    password: String,
    port: String,
    lan: bool,
    running: Option<FtpServer>,
    error: Option<String>,
    demo_running: bool,
}

// --------------------------------------------------------------------------------------
// The view
// --------------------------------------------------------------------------------------

pub struct FtpView {
    demo: bool,
    app_dir: PathBuf,
    sites: SiteStore,
    known: Arc<Mutex<KnownHosts>>,
    queue: SharedQueue,
    tabs: Vec<Tab>,
    /// None = the site list.
    active: Option<usize>,
    next_tab: u64,
    waker: Option<Waker>,
    quick: QuickConnect,
    editor: Option<SiteEditor>,
    dialog: Option<Dialog>,
    conflict_all: bool,
    server: ServerPanel,
    watches: Vec<Watch>,
    last_watch: Instant,
    queue_open: bool,
    /// Text to put on the clipboard at the next frame.
    copy: Option<String>,
}

impl FtpView {
    pub fn new(sh: &Shared) -> FtpView {
        let demo = sh.demo;
        let (sites, known, queue) = if demo {
            (
                SiteStore::in_memory(demo::sites()),
                KnownHosts::in_memory(),
                Arc::new(queue::Shared {
                    queue: Mutex::new(demo::queue(1)),
                    wake: Default::default(),
                }),
            )
        } else {
            let sites = SiteStore::load_or_new(&SiteStore::file(&sh.app_dir));
            (sites, KnownHosts::load(&KnownHosts::file(&sh.app_dir)), queue::new_shared())
        };
        let prefs: ServerPrefs = if demo {
            ServerPrefs::default()
        } else {
            crate::util::load_json(&server_prefs_file(&sh.app_dir))
        };
        let password = crate::sys::unseal(&prefs.password).unwrap_or_default();
        let mut v = FtpView {
            demo,
            app_dir: sh.app_dir.clone(),
            sites,
            known: Arc::new(Mutex::new(known)),
            queue,
            tabs: Vec::new(),
            active: None,
            next_tab: 1,
            waker: None,
            quick: QuickConnect {
                protocol: Protocol::Sftp,
                host: String::new(),
                port: "22".into(),
                user: String::new(),
                password: String::new(),
            },
            editor: None,
            dialog: None,
            conflict_all: false,
            server: ServerPanel {
                open: false,
                root: if prefs.root.is_empty() {
                    sh.layout().www.to_string_lossy().into_owned()
                } else {
                    prefs.root
                },
                user: if prefs.user.is_empty() { "tester".into() } else { prefs.user },
                password: if password.is_empty() { crate::sys::random_token(12) } else { password },
                port: sh.settings.ports.ftp_server.to_string(),
                lan: prefs.lan,
                running: None,
                error: None,
                demo_running: demo,
            },
            watches: Vec::new(),
            last_watch: Instant::now(),
            queue_open: true,
            copy: None,
        };
        if demo {
            // A connected tab with transfers in progress, for the screenshots.
            let site = v.sites.sites[0].clone();
            v.open_demo_tab(&site);
        }
        v
    }

    /// Number shown next to "FTP" in the side bar (running transfers).
    pub fn badge(&self) -> Option<usize> {
        let n = self.queue.lock().active();
        (n > 0).then_some(n)
    }

    pub fn ui(&mut self, ui: &mut Ui, sh: &mut Shared) {
        self.ensure_waker(ui.ctx());
        self.poll(sh);
        self.explorer_drop(ui.ctx(), sh);
        if let Some(text) = self.copy.take() {
            ui.ctx().copy_text(text);
        }

        let running = self.server.running.is_some() || (self.demo && self.server.demo_running);
        widgets::page_header(ui, "FTP", "FTP, FTPS and SFTP: sites, two-pane browser and transfers.", |ui| {
            if widgets::primary_button(ui, &Icon::ADD.with("New site"), true).clicked() {
                self.edit_site(None);
            }
            let label = if running { "Test server · running" } else { "Local test server" };
            if widgets::ghost_button(ui, &Icon::SERVER.with(label)).clicked() {
                self.server.open = true;
            }
        });

        self.tab_strip(ui, sh);
        ui.add_space(8.0);
        match self.active {
            Some(i) if i < self.tabs.len() => self.session_ui(ui, sh, i),
            _ => {
                self.active = None;
                self.home_ui(ui, sh);
            }
        }
    }

    /// Modal dialogs; called once per frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        self.ensure_waker(ctx);
        // Also while another page is open or the window is hidden: a file
        // saved in the editor is uploaded at once.
        self.poll(sh);
        self.watch_edits(sh);
        self.trust_dialog(ctx, sh);
        self.conflict_dialog(ctx);
        self.site_dialog(ctx, sh);
        self.small_dialogs(ctx, sh);
        self.server_dialog(ctx, sh);
    }

    /// Called when ServeForge exits: close connections, stop transfers.
    pub fn shutdown(&mut self) {
        for t in &mut self.tabs {
            if let Some(mut s) = t.session.take() {
                s.shutdown();
            }
            if !t.demo {
                // The queue ends with the program: no partial files stay behind.
                self.queue.lock().cancel_tab(t.id);
            }
        }
        if let Some(mut s) = self.server.running.take() {
            s.stop();
        }
        for w in self.watches.drain(..) {
            w.clean_up();
        }
    }

    fn ensure_waker(&mut self, ctx: &egui::Context) {
        if self.waker.is_none() {
            let ctx = ctx.clone();
            self.waker = Some(Arc::new(move || crate::tray::wake_ui(&ctx)));
        }
    }

    fn waker(&self) -> Waker {
        self.waker.clone().unwrap_or_else(|| Arc::new(|| {}))
    }

    // ----------------------------------------------------------------------------------
    // Tabs and sessions
    // ----------------------------------------------------------------------------------

    fn open_tab(&mut self, sh: &mut Shared, title: String, params: ConnectParams, remote_dir: String, local_dir: String) {
        if self.demo {
            sh.toast("Demo mode: no connection is made.", false);
            let site = self.sites.sites[0].clone();
            self.open_demo_tab(&site);
            return;
        }
        let id = self.next_tab;
        self.next_tab += 1;
        let once = Arc::new(Mutex::new(None));
        let trust = TrustSource {
            known: self.known.clone(),
            once: once.clone(),
        };
        let session = Session::spawn(id, params.clone(), trust, self.queue.clone(), self.waker());
        session.send(Cmd::Connect {
            start_dir: remote_dir.clone(),
        });
        let mut local = Pane::new(false);
        local.path = if !local_dir.trim().is_empty() && Path::new(local_dir.trim()).is_dir() {
            local_dir.trim().to_string()
        } else {
            std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())
        };
        load_local(&mut local, false);
        self.tabs.push(Tab {
            id,
            title,
            params,
            start_remote: remote_dir,
            session: Some(session),
            once,
            status: Status::Connecting,
            trust: None,
            local,
            remote: Pane::new(true),
            compare: false,
            subfolders: true,
            sync_cancel: None,
            done_seen: 0,
            demo: false,
        });
        self.active = Some(self.tabs.len() - 1);
    }

    fn open_demo_tab(&mut self, site: &Site) {
        let id = self.next_tab;
        self.next_tab += 1;
        let mut local = Pane::new(false);
        local.path = site.local_dir.clone();
        load_local(&mut local, true);
        let mut remote = Pane::new(true);
        remote.set_listing(site.remote_dir.clone(), demo::remote_listing(&site.remote_dir));
        remote.selected.insert("checkout.php".into());
        local.selected.insert("index.php".into());
        self.tabs.push(Tab {
            id,
            title: site.title(),
            params: site.params(Some("")).unwrap_or_default(),
            start_remote: site.remote_dir.clone(),
            session: None,
            once: Arc::new(Mutex::new(None)),
            status: Status::Connected("FTPS (explicit TLS)".into()),
            trust: None,
            local,
            remote,
            compare: false,
            subfolders: true,
            sync_cancel: None,
            done_seen: 0,
            demo: true,
        });
        self.active = Some(self.tabs.len() - 1);
    }

    fn connect_site(&mut self, sh: &mut Shared, id: &str, password: Option<&str>) {
        let Some(site) = self.sites.get(id).cloned() else { return };
        if password.is_none() && !self.demo && site.needs_password() {
            self.dialog = Some(Dialog::Password {
                site: id.to_string(),
                text: String::new(),
                remember: false,
            });
            return;
        }
        match site.params(password) {
            Ok(p) => self.open_tab(sh, site.title(), p, site.remote_dir.clone(), site.local_dir.clone()),
            Err(e) => sh.toast(format!("{}: {e}", site.title()), true),
        }
    }

    /// Whether files are being transferred or wait for it.
    pub fn is_transferring(&self) -> bool {
        self.queue.lock().active() > 0
    }

    fn close_tab(&mut self, sh: &mut Shared, i: usize) {
        let mut t = self.tabs.remove(i);
        if let Some(mut s) = t.session.take() {
            s.shutdown();
        }
        if !t.demo {
            self.queue.lock().cancel_tab(t.id);
        }
        self.watches.retain(|w| {
            if w.tab == t.id {
                if let Some(kept) = w.clean_up() {
                    sh.toast(format!("Your changes to {} were not uploaded. The file is kept: {}", ftp::rname(&w.remote), kept.display()), true);
                }
                false
            } else {
                true
            }
        });
        self.active = match self.active {
            Some(a) if a > i => Some(a - 1),
            Some(a) if a == i => {
                if self.tabs.is_empty() {
                    None
                } else {
                    Some(i.min(self.tabs.len() - 1))
                }
            }
            a => a,
        };
    }

    /// Worker events, and pane refreshes after transfers.
    fn poll(&mut self, sh: &mut Shared) {
        let finished: HashMap<u64, (usize, bool)> = {
            let q = self.queue.lock();
            let mut m: HashMap<u64, (usize, bool)> = HashMap::new();
            for j in &q.jobs {
                let e = m.entry(j.tab).or_default();
                if j.state == State::Done {
                    e.0 += 1;
                }
                if matches!(j.state, State::Queued | State::Running) {
                    e.1 = true;
                }
            }
            m
        };
        for t in &mut self.tabs {
            let events = t.session.as_ref().map(|s| s.poll()).unwrap_or_default();
            for ev in events {
                match ev {
                    Event::Connecting => t.status = Status::Connecting,
                    Event::Connected { description } => {
                        t.status = Status::Connected(description);
                        t.trust = None;
                    }
                    Event::Listing { path, entries } => t.remote.set_listing(path, entries),
                    Event::Changed(_) => {
                        let p = t.remote.path.clone();
                        t.list_remote(p);
                    }
                    Event::SyncPlan { upload, plan } => {
                        t.sync_cancel = None;
                        if plan.items.is_empty() {
                            sh.toast(
                                format!("Nothing is newer on this side ({} folder(s) compared).", plan.folders),
                                false,
                            );
                            continue;
                        }
                        let dir = if upload { Direction::Upload } else { Direction::Download };
                        let n = plan.items.len();
                        {
                            let mut q = self.queue.lock();
                            for it in plan.items {
                                let id = q.add(t.id, dir, it.local, it.remote, it.is_dir, it.size);
                                // Newer files replace the older copies without asking.
                                if let Some(j) = q.jobs.iter_mut().find(|j| j.id == id) {
                                    j.policy = Some(Policy::Overwrite);
                                }
                            }
                        }
                        self.queue.notify();
                        self.queue_open = true;
                        let mut msg = format!("{n} item(s) from {} folder(s) queued.", plan.folders);
                        if plan.truncated {
                            msg += " Very deep or very large folders were not compared completely.";
                        }
                        sh.toast(msg, plan.truncated);
                    }
                    Event::Failed(msg) => {
                        t.remote.loading = false;
                        t.sync_cancel = None;
                        sh.toast(msg, true);
                    }
                    Event::NeedTrust(req) => {
                        t.status = Status::Trust;
                        t.trust = Some(req);
                    }
                    Event::Disconnected(msg) => {
                        t.status = Status::Disconnected(msg);
                        t.remote.loading = false;
                        t.sync_cancel = None;
                    }
                }
            }
            if t.demo {
                continue;
            }
            let (done, busy) = finished.get(&t.id).copied().unwrap_or_default();
            if done != t.done_seen && !busy {
                t.done_seen = done;
                load_local(&mut t.local, false);
                if t.connected() {
                    let p = t.remote.path.clone();
                    t.list_remote(p);
                }
            }
        }
    }

    fn enqueue(&mut self, ti: usize, dir: Direction, names: &[String]) -> usize {
        let t = &self.tabs[ti];
        if t.demo {
            return 0;
        }
        let mut q = self.queue.lock();
        let mut n = 0;
        for name in names {
            let (src, local, remote) = match dir {
                Direction::Upload => (t.local.entry(name), t.local.local_path(name), t.remote.remote_path(name)),
                Direction::Download => (t.remote.entry(name), t.local.local_path(&ftp::local_name(name)), t.remote.remote_path(name)),
            };
            let Some(e) = src else { continue };
            q.add(t.id, dir, local, remote, e.is_dir, e.size);
            n += 1;
        }
        drop(q);
        self.queue.notify();
        n
    }

    fn transfer(&mut self, sh: &mut Shared, ti: usize, from_remote: bool, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        let t = &self.tabs[ti];
        if t.demo {
            sh.toast("Demo mode: nothing is transferred.", false);
            return;
        }
        if !t.connected() {
            sh.toast("Connect first.", true);
            return;
        }
        if t.local.path.is_empty() {
            sh.toast("Open a folder on the left first (not the drive list).", true);
            return;
        }
        let dir = if from_remote { Direction::Download } else { Direction::Upload };
        let n = self.enqueue(ti, dir, &names);
        if n > 0 {
            self.queue_open = true;
        }
    }

    // ----------------------------------------------------------------------------------
    // Edit remote files
    // ----------------------------------------------------------------------------------

    fn start_edit(&mut self, sh: &mut Shared, ti: usize, name: &str) {
        let t = &self.tabs[ti];
        if t.demo {
            sh.toast("Demo mode: files are not opened.", false);
            return;
        }
        let Some(e) = t.remote.entry(name) else { return };
        if e.is_dir {
            return;
        }
        let dir = ftp::ftp_dir(&self.app_dir)
            .join("edit")
            .join(format!("{}-{}", t.id, crate::sys::random_token(6)));
        let local = dir.join(ftp::local_name(name));
        let remote = t.remote.remote_path(name);
        let fetch = {
            let mut q = self.queue.lock();
            let id = q.add(t.id, Direction::Download, local.clone(), remote.clone(), false, e.size);
            if let Some(j) = q.get_mut(id) {
                j.purpose = Purpose::EditOpen;
                j.policy = Some(Policy::Overwrite);
            }
            id
        };
        self.queue.notify();
        self.watches.push(Watch {
            tab: t.id,
            dir,
            local,
            remote,
            fetch,
            opened: false,
            mtime: None,
            save: None,
            unsaved: false,
        });
    }

    fn watch_edits(&mut self, sh: &mut Shared) {
        if self.watches.is_empty() || self.last_watch.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_watch = Instant::now();
        let mut drop_ids = Vec::new();
        for (i, w) in self.watches.iter_mut().enumerate() {
            let fetch_state = self.queue.lock().get(w.fetch).map(|j| j.state.clone());
            if !w.opened {
                match fetch_state {
                    Some(State::Done) => {
                        w.opened = true;
                        w.mtime = std::fs::metadata(&w.local).and_then(|m| m.modified()).ok();
                        if let Err(e) = crate::sys::open_in_editor(&sh.settings.editor, &w.local) {
                            sh.toast(e, true);
                        } else {
                            sh.toast(
                                format!("Editing {}: changes are uploaded when you save.", ftp::rname(&w.remote)),
                                false,
                            );
                        }
                    }
                    Some(State::Failed(msg)) => {
                        sh.toast(format!("Could not open {}: {msg}", w.remote), true);
                        drop_ids.push(i);
                    }
                    None | Some(State::Cancelled) => drop_ids.push(i),
                    _ => {}
                }
                continue;
            }
            if let Some(id) = w.save {
                let st = self.queue.lock().get(id).map(|j| j.state.clone());
                match st {
                    Some(State::Done) => {
                        sh.toast(format!("Saved {} to the server.", ftp::rname(&w.remote)), false);
                        w.save = None;
                        w.unsaved = false;
                    }
                    Some(State::Failed(msg)) => {
                        sh.toast(format!("Could not upload {}: {msg} Save it again to retry.", ftp::rname(&w.remote)), true);
                        w.save = None;
                    }
                    Some(State::Cancelled) | None => w.save = None,
                    _ => continue,
                }
            }
            let now = std::fs::metadata(&w.local).and_then(|m| m.modified()).ok();
            if now.is_some() && now != w.mtime {
                w.mtime = now;
                w.unsaved = true;
                let size = std::fs::metadata(&w.local).map(|m| m.len()).unwrap_or(0);
                let mut q = self.queue.lock();
                let id = q.add(w.tab, Direction::Upload, w.local.clone(), w.remote.clone(), false, size);
                if let Some(j) = q.get_mut(id) {
                    j.purpose = Purpose::EditSave;
                    j.policy = Some(Policy::Overwrite);
                }
                w.save = Some(id);
                drop(q);
                self.queue.notify();
            }
        }
        for i in drop_ids.into_iter().rev() {
            let w = self.watches.remove(i);
            let _ = std::fs::remove_dir_all(&w.dir);
        }
    }

    /// Files dropped from Explorer: upload to the remote folder of the open tab.
    fn explorer_drop(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if dropped.is_empty() {
            return;
        }
        let Some(ti) = self.active.filter(|&i| i < self.tabs.len()) else {
            sh.toast("Open a connection, then drop files on it to upload them.", true);
            return;
        };
        let t = &self.tabs[ti];
        if t.demo {
            sh.toast("Demo mode: nothing is uploaded.", false);
            return;
        }
        if !t.connected() {
            sh.toast("Connect first, then drop the files again.", true);
            return;
        }
        let mut q = self.queue.lock();
        let mut n = 0;
        for p in dropped {
            let Ok(md) = std::fs::metadata(&p) else { continue };
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            q.add(t.id, Direction::Upload, p.clone(), t.remote.remote_path(&name), md.is_dir(), md.len());
            n += 1;
        }
        drop(q);
        self.queue.notify();
        self.queue_open = true;
        sh.toast(format!("Uploading {n} item(s) to {}.", t.remote.path), false);
    }

    // ----------------------------------------------------------------------------------
    // Tab strip
    // ----------------------------------------------------------------------------------

    fn tab_strip(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        let mut close = None;
        let mut pick = None;
        egui::ScrollArea::horizontal()
            .id_salt("ftp-tabs")
            .auto_shrink([false, true])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if tab_button(ui, Icon::SERVER, "Sites", None, self.active.is_none(), None, false).0 {
                        pick = Some(None);
                    }
                    for (i, t) in self.tabs.iter().enumerate() {
                        let (icon, color) = match &t.status {
                            Status::Connected(_) if t.params.protocol.encrypted() => (Icon::LOCK, p.accent),
                            Status::Connected(_) => (Icon::GLOBE, p.warn),
                            Status::Disconnected(_) => (Icon::ERROR, p.danger),
                            Status::Trust => (Icon::KEY, p.warn),
                            Status::Connecting => (Icon::SYNC, p.muted),
                        };
                        let (clicked, closed) =
                            tab_button(ui, icon, &t.title, Some(color), self.active == Some(i), Some(t.id), true);
                        if clicked {
                            pick = Some(Some(i));
                        }
                        if closed {
                            close = Some(i);
                        }
                    }
                });
            });
        if let Some(a) = pick {
            self.active = a;
        }
        if let Some(i) = close {
            self.close_tab(sh, i);
        }
    }

    // ----------------------------------------------------------------------------------
    // Home: quick connect and sites
    // ----------------------------------------------------------------------------------

    fn home_ui(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Quick connect").font(semibold(15.0)));
                ui.add_space(8.0);
                let labels: Vec<&str> = Protocol::ALL.iter().map(|p| p.label()).collect();
                if let Some(i) = widgets::segmented(ui, &labels, self.quick.protocol.index()) {
                    let old = self.quick.protocol;
                    self.quick.protocol = Protocol::ALL[i];
                    if self.quick.port.trim().is_empty() || self.quick.port.trim() == old.default_port().to_string() {
                        self.quick.port = self.quick.protocol.default_port().to_string();
                    }
                }
            });
            ui.add_space(4.0);
            let mut go = false;
            ui.horizontal(|ui| {
                let w = ((ui.available_width() - 400.0) / 3.0).clamp(80.0, 260.0);
                go |= enter(&widgets::text_box(ui, &mut self.quick.host, w + 40.0, "Host (example.com)"));
                go |= enter(&widgets::text_box(ui, &mut self.quick.port, 48.0, "Port"));
                go |= enter(&widgets::text_box(ui, &mut self.quick.user, w - 20.0, "User"));
                go |= enter(&password_box(ui, &mut self.quick.password, w - 20.0, "Password"));
                if widgets::primary_button(ui, "Connect", !self.quick.host.trim().is_empty()).clicked() {
                    go = true;
                }
                if widgets::ghost_button(ui, "Save…").on_hover_text("Save as a site").clicked() {
                    let site = Site {
                        id: Site::new_id(),
                        protocol: self.quick.protocol,
                        host: self.quick.host.trim().into(),
                        port: self.quick.port.trim().parse().unwrap_or(self.quick.protocol.default_port()),
                        user: self.quick.user.trim().into(),
                        passive: true,
                        ..Site::default()
                    };
                    self.editor = Some(SiteEditor {
                        port: site.port.to_string(),
                        site,
                        password: self.quick.password.clone(),
                        passphrase: String::new(),
                        is_new: true,
                        error: None,
                    });
                }
            });
            if go && !self.quick.host.trim().is_empty() {
                let q = &self.quick;
                let params = ConnectParams {
                    protocol: q.protocol,
                    host: q.host.trim().to_string(),
                    port: q.port.trim().parse().unwrap_or(q.protocol.default_port()),
                    user: q.user.trim().to_string(),
                    password: q.password.clone(),
                    passive: true,
                    timeout_secs: 20,
                    ..ConnectParams::default()
                };
                let title = if q.user.trim().is_empty() {
                    q.host.trim().to_string()
                } else {
                    format!("{}@{}", q.user.trim(), q.host.trim())
                };
                self.open_tab(sh, title, params, String::new(), String::new());
            }
            if self.quick.protocol == Protocol::Ftp {
                ui.add_space(2.0);
                ui.label(
                    RichText::new("Plain FTP sends the password and the files unencrypted. Prefer SFTP or FTPS.")
                        .size(12.5)
                        .color(p.warn),
                );
            }
        });
        ui.add_space(10.0);

        let filter = sh.search.trim().to_lowercase();
        let mut order: Vec<usize> = (0..self.sites.sites.len())
            .filter(|&i| {
                let s = &self.sites.sites[i];
                filter.is_empty()
                    || [&s.name, &s.host, &s.user, &s.group, &s.notes]
                        .iter()
                        .any(|f| f.to_lowercase().contains(&filter))
            })
            .collect();
        order.sort_by_key(|&i| {
            let s = &self.sites.sites[i];
            (s.group.trim().is_empty(), s.group.to_lowercase(), s.title().to_lowercase())
        });
        if self.sites.sites.is_empty() {
            widgets::empty_state(
                ui,
                Icon::SERVER,
                p.accent,
                "No saved sites yet",
                "Save the servers you use often: host, user, protocol and start folders. Passwords are encrypted for your Windows account.",
            );
            ui.vertical_centered(|ui| {
                if widgets::primary_button(ui, &Icon::ADD.with("New site"), true).clicked() {
                    self.edit_site(None);
                }
            });
            return;
        }
        if order.is_empty() {
            widgets::empty_state(ui, Icon::SEARCH, p.muted, "No site matches the search", "Clear the search box to see every site.");
            return;
        }
        let mut action: Option<(u8, String)> = None;
        widgets::table_card(ui, |ui| {
            let hdr = widgets::table_header(ui);
            let w = hdr.width();
            let cols = [34.0, w * 0.33, w * 0.13, w * 0.24, w * 0.12];
            let xs: Vec<f32> = cols.iter().scan(hdr.left(), |x, c| {
                let at = *x;
                *x += c;
                Some(at)
            }).collect();
            for (k, label) in ["", "Site", "Protocol", "Address", "User"].iter().enumerate().skip(1) {
                widgets::header_cell(ui, widgets::cell(hdr, xs[k], cols[k]), label, None, false, false);
            }
            egui::ScrollArea::vertical().id_salt("ftp-sites").auto_shrink([false, false]).show(ui, |ui| {
                let mut last_group: Option<String> = None;
                for &i in &order {
                    let s = &self.sites.sites[i];
                    if last_group.as_deref() != Some(s.group.as_str()) {
                        last_group = Some(s.group.clone());
                        let any_group = order.iter().any(|&k| !self.sites.sites[k].group.trim().is_empty());
                        if any_group {
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
                            let g = if s.group.is_empty() { "Other" } else { s.group.as_str() };
                            ui.painter().text(
                                pos2(r.left() + 12.0, r.bottom() - 10.0),
                                Align2::LEFT_CENTER,
                                g.to_uppercase(),
                                semibold(12.0),
                                p.faint,
                            );
                        }
                    }
                    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), widgets::ROW_H), Sense::click());
                    widgets::row_background(ui, row, false, resp.hovered(), widgets::RowTint::None);
                    let lock = if s.protocol.encrypted() { (Icon::LOCK, p.accent) } else { (Icon::GLOBE, p.warn) };
                    ui.painter().text(
                        pos2(row.left() + 18.0, row.center().y),
                        Align2::CENTER_CENTER,
                        lock.0.glyph(),
                        regular(13.0),
                        lock.1,
                    );
                    let second = if s.notes.trim().is_empty() {
                        s.remote_dir.clone()
                    } else {
                        s.notes.lines().next().unwrap_or("").to_string()
                    };
                    let title = s.title();
                    let name_cell = widgets::cell(row, xs[1], cols[1]);
                    if bidi::needs_native(&title) {
                        bidi::paint(ui, name_cell, &title, 14.0, true, p.text, false);
                    } else {
                        widgets::two_lines(ui, name_cell, (&title, semibold(14.0), p.text), (&second, p.muted));
                    }
                    let pc = widgets::cell(row, xs[2], cols[2]);
                    widgets::paint_badge(
                        ui,
                        pc,
                        s.protocol.label(),
                        if s.protocol.encrypted() { p.accent } else { p.warn },
                    );
                    widgets::text_in(ui, widgets::cell(row, xs[3], cols[3]), &s.address(), regular(13.5), p.text);
                    widgets::text_in(ui, widgets::cell(row, xs[4], cols[4]), &s.user, regular(13.5), p.muted);
                    // Actions on the right.
                    let mut x = row.right() - 8.0;
                    let buttons: [(u8, Icon, &str); 4] = [
                        (3, Icon::DELETE, "Delete"),
                        (2, Icon::COPY, "Duplicate"),
                        (1, Icon::EDIT, "Edit"),
                        (0, Icon::PLUG, "Connect"),
                    ];
                    for (code, icon, tip) in buttons {
                        let r = Rect::from_min_size(pos2(x - 30.0, row.center().y - 15.0), vec2(30.0, 30.0));
                        x -= 32.0;
                        let b = ui.put(r, flat_icon(icon, if code == 0 { p.accent } else { p.muted })).on_hover_text(tip);
                        if b.clicked() {
                            action = Some((code, s.id.clone()));
                        }
                    }
                    if resp.double_clicked() {
                        action = Some((0, s.id.clone()));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Connect").clicked() {
                            action = Some((0, s.id.clone()));
                            ui.close_menu();
                        }
                        if ui.button("Edit…").clicked() {
                            action = Some((1, s.id.clone()));
                            ui.close_menu();
                        }
                        if ui.button("Duplicate").clicked() {
                            action = Some((2, s.id.clone()));
                            ui.close_menu();
                        }
                        if ui.button("Delete…").clicked() {
                            action = Some((3, s.id.clone()));
                            ui.close_menu();
                        }
                    });
                }
            });
        });
        if let Some((code, id)) = action {
            match code {
                0 => self.connect_site(sh, &id, None),
                1 => self.edit_site(Some(&id)),
                2 => {
                    self.sites.duplicate(&id);
                    self.save_sites(sh);
                }
                _ => self.dialog = Some(Dialog::DeleteSite(id)),
            }
        }
    }

    fn save_sites(&mut self, sh: &mut Shared) {
        if let Err(e) = self.sites.save() {
            sh.toast(e, true);
        }
    }

    fn edit_site(&mut self, id: Option<&str>) {
        let (site, is_new) = match id.and_then(|i| self.sites.get(i)) {
            Some(s) => (s.clone(), false),
            None => (
                Site {
                    id: Site::new_id(),
                    protocol: Protocol::Sftp,
                    port: 22,
                    ..Site::default()
                },
                true,
            ),
        };
        let (password, passphrase) = if self.demo {
            (String::new(), String::new())
        } else {
            (site.password_plain().unwrap_or_default(), site.passphrase_plain().unwrap_or_default())
        };
        self.editor = Some(SiteEditor {
            port: site.port.to_string(),
            site,
            password,
            passphrase,
            is_new,
            error: None,
        });
    }

    // ----------------------------------------------------------------------------------
    // A connection tab
    // ----------------------------------------------------------------------------------

    fn session_ui(&mut self, ui: &mut Ui, sh: &mut Shared, ti: usize) {
        let p = pal(ui);
        // Status line.
        let mut reconnect = false;
        let mut disconnect = false;
        let mut sync: Option<bool> = None;
        {
            let t = &mut self.tabs[ti];
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::left_to_right(Align::Center), |ui| {
                let proto = t.params.protocol;
                if proto.encrypted() {
                    widgets::badge(ui, &Icon::LOCK.with(proto.label()), p.accent);
                } else {
                    widgets::badge(ui, &Icon::WARNING.with("Not encrypted"), p.warn)
                        .on_hover_text("Plain FTP: the password and the files travel unencrypted.");
                }
                match &t.status {
                    Status::Connecting => {
                        ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                        ui.label(RichText::new(format!("Connecting to {}…", t.params.host)).color(p.muted));
                    }
                    Status::Connected(d) => {
                        ui.label(RichText::new(format!("{} · {}@{}", d, t.params.user_or_anonymous(), t.params.host)).color(p.muted));
                    }
                    Status::Trust => {
                        ui.label(RichText::new("Waiting for your decision about the server's identity").color(p.warn));
                    }
                    Status::Disconnected(_) => {
                        ui.label(RichText::new("Not connected").color(p.danger));
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if t.connected() {
                        if widgets::small_button(ui, "Disconnect").clicked() {
                            disconnect = true;
                        }
                    } else if !matches!(t.status, Status::Connecting) && widgets::small_button(ui, &Icon::RESTART.with("Reconnect")).clicked() {
                        reconnect = true;
                    }
                    if t.compare {
                        if let Some(cancel) = &t.sync_cancel {
                            if widgets::small_button(ui, "Stop").clicked() {
                                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                            ui.add(egui::Spinner::new().size(14.0));
                            ui.label(RichText::new("Comparing subfolders…").color(p.muted));
                        } else {
                            if widgets::small_button(ui, &Icon::DOWNLOAD.with("Download newer")).clicked() {
                                sync = Some(false);
                            }
                            if widgets::small_button(ui, &Icon::UPLOAD.with("Upload newer")).clicked() {
                                sync = Some(true);
                            }
                            if widgets::chip(ui, "Subfolders", None, t.subfolders)
                                .on_hover_text("Upload / Download newer also compares every subfolder (up to 16 levels deep)")
                                .clicked()
                            {
                                t.subfolders = !t.subfolders;
                            }
                        }
                    }
                    if widgets::chip(ui, &Icon::COMPARE.with("Compare"), None, t.compare)
                        .on_hover_text("Mark files that differ between the two folders")
                        .clicked()
                    {
                        t.compare = !t.compare;
                    }
                });
            });
            if let Status::Disconnected(msg) = &t.status {
                ui.add_space(4.0);
                widgets::note_card(ui, Icon::ERROR, p.danger, "The connection is closed", msg);
            }
        }
        if reconnect {
            self.tabs[ti].reconnect();
        }
        if disconnect {
            let waker = self.waker();
            let t = &mut self.tabs[ti];
            if let Some(mut s) = t.session.take() {
                s.shutdown();
            }
            // A fresh session (worker threads) for a later reconnect.
            let trust = TrustSource { known: self.known.clone(), once: t.once.clone() };
            if !t.demo {
                t.session = Some(Session::spawn(t.id, t.params.clone(), trust, self.queue.clone(), waker));
            }
            t.status = Status::Disconnected("You disconnected.".into());
        }
        if let Some(up) = sync {
            self.sync_newer(sh, ti, up);
        }
        ui.add_space(6.0);

        let queue_h = if self.queue_open { 188.0 } else { 40.0 };
        let panes_h = (ui.available_height() - queue_h - 10.0).max(160.0);
        let (local_marks, remote_marks) = {
            let t = &self.tabs[ti];
            if t.compare {
                (
                    Some(ftp::compare_listings(&t.local.entries, &t.remote.entries, 120)),
                    Some(ftp::compare_listings(&t.remote.entries, &t.local.entries, 120)),
                )
            } else {
                (None, None)
            }
        };
        let mut local_acts = Vec::new();
        let mut remote_acts = Vec::new();
        ui.allocate_ui_with_layout(vec2(ui.available_width(), panes_h), Layout::left_to_right(Align::Min), |ui| {
            let w = (ui.available_width() - 10.0) / 2.0;
            let t = &mut self.tabs[ti];
            let connected = t.connected();
            let local_title = "This PC".to_string();
            ui.allocate_ui_with_layout(vec2(w, panes_h), Layout::top_down(Align::Min), |ui| {
                local_acts = pane_ui(ui, &mut t.local, t.id, &local_title, &sh.search, local_marks.as_ref(), true, panes_h);
            });
            ui.add_space(2.0);
            let host = t.params.host.clone();
            ui.allocate_ui_with_layout(vec2(w, panes_h), Layout::top_down(Align::Min), |ui| {
                remote_acts = pane_ui(ui, &mut t.remote, t.id, &host, &sh.search, remote_marks.as_ref(), connected, panes_h);
            });
        });
        for a in local_acts {
            self.apply(sh, ti, false, a);
        }
        for a in remote_acts {
            self.apply(sh, ti, true, a);
        }
        drag_ghost(ui.ctx());
        ui.add_space(8.0);
        self.queue_ui(ui, sh);
    }

    /// Upload (or download) the files that are newer or missing on the other side.
    fn sync_newer(&mut self, sh: &mut Shared, ti: usize, upload: bool) {
        let t = &mut self.tabs[ti];
        if t.subfolders && !t.demo {
            if !t.connected() {
                sh.toast("Connect first.", true);
                return;
            }
            if t.local.path.is_empty() {
                sh.toast("Open a folder on the left first (not the drive list).", true);
                return;
            }
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            t.sync_cancel = Some(cancel.clone());
            t.send(Cmd::PlanSync {
                local: PathBuf::from(&t.local.path),
                remote: t.remote.path.clone(),
                upload,
                cancel,
            });
            return;
        }
        let t = &self.tabs[ti];
        let (from, to) = if upload { (&t.local, &t.remote) } else { (&t.remote, &t.local) };
        let marks = ftp::compare_listings(&from.entries, &to.entries, 120);
        let names: Vec<String> = marks
            .into_iter()
            .filter(|(_, d)| matches!(d, Diff::Only | Diff::Newer))
            .map(|(n, _)| n)
            .collect();
        if names.is_empty() {
            sh.toast("Nothing is newer on this side.", false);
            return;
        }
        let dir = if upload { Direction::Upload } else { Direction::Download };
        if !t.connected() || t.demo {
            sh.toast("Connect first.", true);
            return;
        }
        let n = self.enqueue(ti, dir, &names);
        // Newer files replace the older copies without asking.
        let tab = self.tabs[ti].id;
        {
            let mut q = self.queue.lock();
            let len = q.jobs.len();
            for j in q.jobs[len - n..].iter_mut().filter(|j| j.tab == tab) {
                j.policy = Some(Policy::Overwrite);
            }
        }
        sh.toast(format!("{n} file(s) queued."), false);
        self.queue_open = true;
    }

    fn apply(&mut self, sh: &mut Shared, ti: usize, remote: bool, act: Act) {
        let demo = self.tabs[ti].demo;
        match act {
            Act::Go(path) => {
                let t = &mut self.tabs[ti];
                if remote {
                    let path = if path.trim().is_empty() { "/".to_string() } else { path.trim().to_string() };
                    t.list_remote(path);
                } else {
                    t.local.path = path.trim().to_string();
                    load_local(&mut t.local, demo);
                }
            }
            Act::Up => {
                let t = &mut self.tabs[ti];
                let pane = if remote { &t.remote } else { &t.local };
                if let Some(parent) = pane.parent() {
                    self.apply(sh, ti, remote, Act::Go(parent));
                }
            }
            Act::Refresh => {
                let t = &mut self.tabs[ti];
                if remote {
                    let p = t.remote.path.clone();
                    t.list_remote(p);
                } else {
                    load_local(&mut t.local, demo);
                }
            }
            Act::Open(name) => {
                let t = &self.tabs[ti];
                let pane = if remote { &t.remote } else { &t.local };
                let Some(e) = pane.entry(&name) else { return };
                if e.is_dir {
                    let path = if remote {
                        pane.remote_path(&name)
                    } else {
                        pane.local_path(&name).to_string_lossy().into_owned()
                    };
                    self.apply(sh, ti, remote, Act::Go(path));
                } else {
                    self.transfer(sh, ti, remote, vec![name]);
                }
            }
            Act::Transfer(names) => self.transfer(sh, ti, remote, names),
            Act::Dropped(payload) => {
                if payload.tab == self.tabs[ti].id && payload.remote != remote {
                    self.transfer(sh, ti, payload.remote, payload.names.clone());
                }
            }
            Act::NewFolder => {
                if demo {
                    sh.toast("Demo mode: nothing is changed.", false);
                    return;
                }
                self.dialog = Some(Dialog::Name {
                    tab: self.tabs[ti].id,
                    remote,
                    old: None,
                    text: String::new(),
                });
            }
            Act::Rename(name) => {
                if demo {
                    sh.toast("Demo mode: nothing is changed.", false);
                    return;
                }
                self.dialog = Some(Dialog::Name {
                    tab: self.tabs[ti].id,
                    remote,
                    old: Some(name.clone()),
                    text: name,
                });
            }
            Act::Delete(names) => {
                if demo {
                    sh.toast("Demo mode: nothing is changed.", false);
                    return;
                }
                if !names.is_empty() {
                    self.dialog = Some(Dialog::Delete {
                        tab: self.tabs[ti].id,
                        remote,
                        names,
                    });
                }
            }
            Act::Edit(name) => self.start_edit(sh, ti, &name),
            Act::Explorer(name) => {
                if demo {
                    return;
                }
                let t = &self.tabs[ti];
                let path = match name {
                    Some(n) => t.local.local_path(&n),
                    None => PathBuf::from(&t.local.path),
                };
                let target = if path.is_dir() { path } else { path.parent().map(Path::to_path_buf).unwrap_or_default() };
                if let Err(e) = crate::sys::open_folder(&target) {
                    sh.toast(e, true);
                }
            }
            Act::CopyPath(name) => {
                let t = &self.tabs[ti];
                let text = if remote {
                    t.remote.remote_path(&name)
                } else {
                    t.local.local_path(&name).to_string_lossy().into_owned()
                };
                sh.toast(format!("Copied {text}"), false);
                self.copy = Some(text);
            }
        }
    }

    // ----------------------------------------------------------------------------------
    // Transfer queue panel
    // ----------------------------------------------------------------------------------

    fn queue_ui(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        let (jobs, summary) = {
            let q = self.queue.lock();
            let jobs: Vec<Job> = q
                .jobs
                .iter()
                .filter(|j| !(j.is_dir && j.state == State::Done))
                .cloned()
                .collect();
            (jobs, q.summary(None))
        };
        let titles: HashMap<u64, String> = self.tabs.iter().map(|t| (t.id, t.title.clone())).collect();
        let mut act: Option<(u8, u64)> = None;
        let mut all: Option<u8> = None;
        let height = ui.available_height();
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.queue_open {
                    ui.set_height((height - 14.0).max(40.0));
                }
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 28.0), Layout::left_to_right(Align::Center), |ui| {
                    let chevron = if self.queue_open { Icon::CHEVRON_DOWN } else { Icon::CHEVRON_RIGHT };
                    if ui.add(flat_icon(chevron, p.muted)).clicked() {
                        self.queue_open = !self.queue_open;
                    }
                    ui.label(RichText::new("Transfers").font(semibold(14.0)));
                    let mut line = format!("{} of {} files", summary.files_done, summary.files);
                    if summary.bytes > 0 {
                        line.push_str(&format!(" · {} of {}", fmt_bytes(summary.bytes_done), fmt_bytes(summary.bytes)));
                    }
                    if summary.running > 0 && summary.speed > 1.0 {
                        line.push_str(&format!(" · {}/s", fmt_bytes(summary.speed as u64)));
                        let left = summary.bytes.saturating_sub(summary.bytes_done) as f64 / summary.speed;
                        line.push_str(&format!(" · {} left", fmt_duration(left as u64)));
                    }
                    if summary.failed > 0 {
                        line.push_str(&format!(" · {} failed", summary.failed));
                    }
                    ui.label(RichText::new(line).color(p.muted).size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::small_button_enabled(ui, "Clear finished", !jobs.is_empty()).clicked() {
                            all = Some(2);
                        }
                        if widgets::small_button_enabled(ui, &Icon::PLAY.with("Resume all"), jobs.iter().any(|j| j.state == State::Paused)).clicked() {
                            all = Some(1);
                        }
                        if widgets::small_button_enabled(ui, &Icon::PAUSE.with("Pause all"), summary.running + summary.waiting > 0).clicked() {
                            all = Some(0);
                        }
                    });
                });
                if !self.queue_open {
                    return;
                }
                if jobs.is_empty() {
                    ui.add_space(14.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("No transfers. Double-click a file, drag it to the other side, or drop files from Explorer.").color(p.faint));
                    });
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("ftp-queue")
                    .auto_shrink([false, false])
                    .show_rows(ui, QROW, jobs.len(), |ui, range| {
                        for j in &jobs[range] {
                            if let Some(a) = queue_row(ui, j, titles.get(&j.tab).map(String::as_str).unwrap_or("Closed tab")) {
                                act = Some((a, j.id));
                            }
                        }
                    });
            });
        if self.demo && (act.is_some() || all.is_some()) {
            sh.toast("Demo mode: the transfers are invented.", false);
            return;
        }
        let mut q = self.queue.lock();
        if let Some((a, id)) = act {
            match a {
                0 => q.pause(id),
                1 => q.resume(id),
                2 => q.cancel(id),
                3 => q.retry(id),
                4 => {
                    if let Some(j) = q.get(id) {
                        let dir = j.local.parent().map(Path::to_path_buf).unwrap_or_default();
                        if let Err(e) = crate::sys::open_folder(&dir) {
                            sh.toast(e, true);
                        }
                    }
                }
                _ => {}
            }
        }
        match all {
            Some(0) => {
                let ids: Vec<u64> = q.jobs.iter().map(|j| j.id).collect();
                ids.into_iter().for_each(|id| q.pause(id));
            }
            Some(1) => {
                let ids: Vec<u64> = q.jobs.iter().map(|j| j.id).collect();
                ids.into_iter().for_each(|id| q.resume(id));
            }
            Some(2) => q.clear_finished(),
            _ => {}
        }
        drop(q);
        self.queue.notify();
    }

    // ----------------------------------------------------------------------------------
    // Dialogs
    // ----------------------------------------------------------------------------------

    fn trust_dialog(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        let Some(ti) = self.tabs.iter().position(|t| t.trust.is_some()) else { return };
        let req = self.tabs[ti].trust.clone().expect("trust");
        let p = super::theme::pal_ctx(ctx);
        let mut choice: Option<u8> = None; // 0 cancel, 1 once, 2 remember / replace
        let what = match req.kind {
            KeyKind::Ssh => "host key",
            KeyKind::Tls => "certificate",
        };
        let dismissed = widgets::modal(ctx, "ftp-trust", 540.0, |ui| {
            if let Some(old) = &req.previous {
                widgets::modal_title(ui, &format!("Warning: the server's {what} has changed"));
                widgets::note_card(
                    ui,
                    Icon::WARNING,
                    p.danger,
                    "Someone may be intercepting this connection",
                    &format!(
                        "{}:{} identified itself differently from last time. This happens when a server is reinstalled, but it is also what a man-in-the-middle attack looks like. Do not continue unless you know why it changed.",
                        req.host, req.port
                    ),
                );
                ui.add_space(6.0);
                fingerprint_box(ui, "Remembered", &old.key_type, &old.fingerprint, p.muted);
                fingerprint_box(ui, "Presented now", &req.key_type, &req.fingerprint, p.danger);
            } else {
                widgets::modal_title(ui, "Is this the right server?");
                let text = match req.kind {
                    KeyKind::Ssh => format!(
                        "ServeForge has not connected to {}:{} before. Compare this fingerprint with the one your hosting provider shows before you trust it.",
                        req.host, req.port
                    ),
                    KeyKind::Tls => format!(
                        "Windows does not trust the certificate of {}:{}. This is normal for a test server with a self-signed certificate. Compare the fingerprint before you trust it.{}",
                        req.host,
                        req.port,
                        if req.reason.is_empty() { String::new() } else { format!("\n\n{}", req.reason) }
                    ),
                };
                widgets::para(ui, &text);
                ui.add_space(6.0);
                fingerprint_box(ui, "Fingerprint", &req.key_type, &req.fingerprint, p.text);
            }
            ui.add_space(10.0);
            widgets::button_row(ui, |ui| {
                if req.previous.is_some() {
                    if widgets::primary_button(ui, "Cancel", true).clicked() {
                        choice = Some(0);
                    }
                    if widgets::danger_button(ui, &format!("Replace the stored {what}"), true).clicked() {
                        choice = Some(2);
                    }
                } else {
                    if widgets::ghost_button(ui, "Cancel").clicked() {
                        choice = Some(0);
                    }
                    if widgets::ghost_button(ui, "Trust once").clicked() {
                        choice = Some(1);
                    }
                    if widgets::primary_button(ui, "Trust and remember", true).clicked() {
                        choice = Some(2);
                    }
                }
            });
        });
        if dismissed && choice.is_none() {
            choice = Some(0);
        }
        let Some(choice) = choice else { return };
        let t = &mut self.tabs[ti];
        t.trust = None;
        match choice {
            1 | 2 => {
                if let Ok(mut o) = t.once.lock() {
                    *o = Some(req.fingerprint.clone());
                }
                if choice == 2 {
                    let mut k = self.known.lock().unwrap_or_else(|e| e.into_inner());
                    k.remember(&req.host, req.port, req.kind, &req.key_type, &req.fingerprint);
                    if let Err(e) = k.save() {
                        sh.toast(e, true);
                    }
                }
                t.reconnect();
            }
            _ => t.status = Status::Disconnected("The server's identity was not accepted.".into()),
        }
    }

    fn conflict_dialog(&mut self, ctx: &egui::Context) {
        if self.demo {
            return;
        }
        let Some(job) = self.queue.lock().first_conflict().cloned() else { return };
        let State::Conflict(existing) = job.state else { return };
        let mut choice: Option<Policy> = None;
        let mut cancel = false;
        let p = super::theme::pal_ctx(ctx);
        widgets::modal(ctx, "ftp-conflict", 520.0, |ui| {
            widgets::modal_title(ui, "The file already exists");
            let target = match job.dir {
                Direction::Upload => format!("on the server ({})", rparent(&job.remote)),
                Direction::Download => format!(
                    "in {}",
                    job.local.parent().map(|p| p.display().to_string()).unwrap_or_default()
                ),
            };
            widgets::para(ui, &format!("{} already exists {target}.", job.name()));
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Existing file: {}", fmt_bytes(existing))).color(p.text));
            ui.label(RichText::new(format!("New file: {}", fmt_bytes(job.size))).color(p.text));
            if existing < job.size {
                ui.label(RichText::new("The existing file is smaller: it may be an interrupted transfer that can be resumed.").size(12.5).color(p.muted));
            }
            ui.add_space(6.0);
            widgets::checkbox(ui, &mut self.conflict_all, "Do the same for every file in the queue");
            ui.add_space(8.0);
            widgets::button_row(ui, |ui| {
                if widgets::primary_button(ui, "Overwrite", true).clicked() {
                    choice = Some(Policy::Overwrite);
                }
                if widgets::ghost_button_enabled(ui, "Resume", existing < job.size).clicked() {
                    choice = Some(Policy::Resume);
                }
                if widgets::ghost_button(ui, "Keep both").on_hover_text("The new file gets a name like \"name (1).ext\"").clicked() {
                    choice = Some(Policy::Rename);
                }
                if widgets::ghost_button(ui, "Skip").clicked() {
                    choice = Some(Policy::Skip);
                }
                if widgets::ghost_button(ui, "Cancel transfer").clicked() {
                    cancel = true;
                }
            });
        });
        let mut q = self.queue.lock();
        if cancel {
            q.cancel(job.id);
        } else if let Some(pol) = choice {
            q.resolve(job.id, pol, self.conflict_all);
        } else {
            return;
        }
        drop(q);
        self.conflict_all = false;
        self.queue.notify();
    }

    fn site_dialog(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        let Some(ed) = &mut self.editor else { return };
        let p = super::theme::pal_ctx(ctx);
        let mut close = false;
        let mut save = false;
        let mut connect = false;
        let dismissed = widgets::modal(ctx, "ftp-site", 600.0, |ui| {
            widgets::modal_title(ui, if ed.is_new { "New site" } else { "Edit site" });
            ui.add_space(4.0);
            let lw = 130.0;
            let fw = 600.0 - lw - 40.0;
            form_row(ui, lw, "Name", |ui| {
                widgets::text_box(ui, &mut ed.site.name, fw * 0.6, "Staging – shop");
                widgets::text_box(ui, &mut ed.site.group, fw * 0.4 - 40.0, "Group (optional)");
            });
            form_row(ui, lw, "Protocol", |ui| {
                let labels: Vec<&str> = Protocol::ALL.iter().map(|p| p.label()).collect();
                if let Some(i) = widgets::segmented(ui, &labels, ed.site.protocol.index()) {
                    let old = ed.site.protocol;
                    ed.site.protocol = Protocol::ALL[i];
                    if ed.port.trim().is_empty() || ed.port.trim() == old.default_port().to_string() {
                        ed.port = ed.site.protocol.default_port().to_string();
                    }
                }
            });
            form_row(ui, lw, "Host and port", |ui| {
                widgets::text_box(ui, &mut ed.site.host, fw - 90.0, "example.com");
                widgets::text_box(ui, &mut ed.port, 52.0, "Port");
            });
            form_row(ui, lw, "User", |ui| {
                widgets::text_box(ui, &mut ed.site.user, fw - 20.0, "Empty = anonymous");
            });
            form_row(ui, lw, "Password", |ui| {
                password_box(ui, &mut ed.password, fw * 0.55, "Password");
                widgets::checkbox(ui, &mut ed.site.remember_password, "Remember");
            });
            if ed.site.protocol == Protocol::Sftp {
                form_row(ui, lw, "Private key", |ui| {
                    widgets::text_box(ui, &mut ed.site.key_file, fw - 110.0, "Optional: a key file (Ed25519, or RSA in PEM)");
                    if widgets::small_button_enabled(ui, "Browse…", !sh.screenshot).clicked() {
                        if let Some(f) = rfd::FileDialog::new().set_title("Private key").pick_file() {
                            ed.site.key_file = f.to_string_lossy().into_owned();
                        }
                    }
                });
                if !ed.site.key_file.trim().is_empty() {
                    form_row(ui, lw, "Key passphrase", |ui| {
                        password_box(ui, &mut ed.passphrase, fw * 0.55, "If the key has one");
                    });
                }
            } else {
                form_row(ui, lw, "Data connection", |ui| {
                    if let Some(i) = widgets::segmented(ui, &["Passive", "Active"], if ed.site.passive { 0 } else { 1 }) {
                        ed.site.passive = i == 0;
                    }
                });
            }
            form_row(ui, lw, "Remote folder", |ui| {
                widgets::text_box(ui, &mut ed.site.remote_dir, fw - 20.0, "Empty = the login folder");
            });
            form_row(ui, lw, "Local folder", |ui| {
                widgets::text_box(ui, &mut ed.site.local_dir, fw - 110.0, "Empty = your user folder");
                if widgets::small_button_enabled(ui, "Browse…", !sh.screenshot).clicked() {
                    if let Some(f) = rfd::FileDialog::new().set_title("Local folder").pick_folder() {
                        ed.site.local_dir = f.to_string_lossy().into_owned();
                    }
                }
            });
            form_row(ui, lw, "Notes", |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut ed.site.notes)
                        .desired_rows(2)
                        .desired_width(fw - 20.0)
                        .hint_text("Anything worth remembering (not encrypted)"),
                );
            });
            if ed.site.protocol == Protocol::Ftp {
                ui.label(RichText::new("Plain FTP sends the password and files unencrypted. Use FTPS or SFTP when the server offers it.").size(12.5).color(p.warn));
            }
            if let Some(e) = &ed.error {
                ui.label(RichText::new(e).color(p.danger));
            }
            ui.add_space(8.0);
            widgets::button_row(ui, |ui| {
                if widgets::primary_button(ui, "Save and connect", true).clicked() {
                    save = true;
                    connect = true;
                }
                if widgets::ghost_button(ui, "Save").clicked() {
                    save = true;
                }
                if widgets::ghost_button(ui, "Cancel").clicked() {
                    close = true;
                }
            });
        });
        if save {
            ed.site.host = ed.site.host.trim().to_string();
            if ed.site.host.is_empty() {
                ed.error = Some("Enter the host name.".into());
                return;
            }
            let Ok(port) = ed.port.trim().parse::<u16>() else {
                ed.error = Some("The port must be a number between 1 and 65535.".into());
                return;
            };
            ed.site.port = if port == 0 { ed.site.protocol.default_port() } else { port };
            if !self.demo {
                if let Err(e) = ed.site.set_password(&ed.password).and_then(|_| ed.site.set_passphrase(&ed.passphrase)) {
                    ed.error = Some(e);
                    return;
                }
            }
            let site = ed.site.clone();
            let password = ed.password.clone();
            let id = site.id.clone();
            self.sites.upsert(site);
            self.editor = None;
            self.save_sites(sh);
            if connect {
                self.connect_site(sh, &id, Some(&password));
            }
            return;
        }
        if close || dismissed {
            self.editor = None;
        }
    }

    fn small_dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        let Some(dialog) = &mut self.dialog else { return };
        let p = super::theme::pal_ctx(ctx);
        let mut close = false;
        let mut confirm = false;
        let dismissed = match dialog {
            Dialog::Delete { names, remote, .. } => widgets::modal(ctx, "ftp-delete", 460.0, |ui| {
                let title = if names.len() == 1 {
                    format!("Delete {}?", names[0])
                } else {
                    format!("Delete {} items?", names.len())
                };
                widgets::modal_title(ui, &title);
                if names.len() > 1 {
                    let mut list = names.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
                    if names.len() > 6 {
                        list.push_str(", …");
                    }
                    widgets::para(ui, &list);
                }
                widgets::para(
                    ui,
                    if *remote {
                        "They are deleted on the server; folders with everything inside. This cannot be undone."
                    } else {
                        "They are deleted from this PC (not moved to the Recycle Bin); folders with everything inside."
                    },
                );
                ui.add_space(8.0);
                widgets::button_row(ui, |ui| {
                    if widgets::danger_button(ui, "Delete", true).clicked() {
                        confirm = true;
                    }
                    if widgets::ghost_button(ui, "Cancel").clicked() {
                        close = true;
                    }
                });
            }),
            Dialog::Name { old, text, .. } => widgets::modal(ctx, "ftp-name", 420.0, |ui| {
                widgets::modal_title(ui, if old.is_some() { "Rename" } else { "New folder" });
                let r = widgets::text_box(ui, text, 360.0, "Name");
                if !r.has_focus() && text.is_empty() {
                    r.request_focus();
                }
                if enter(&r) {
                    confirm = true;
                }
                ui.add_space(8.0);
                widgets::button_row(ui, |ui| {
                    let label = if old.is_some() { "Rename" } else { "Create" };
                    if widgets::primary_button(ui, label, !text.trim().is_empty()).clicked() {
                        confirm = true;
                    }
                    if widgets::ghost_button(ui, "Cancel").clicked() {
                        close = true;
                    }
                });
            }),
            Dialog::Password { site, text, remember } => {
                let title = self.sites.get(site).map(|s| s.title()).unwrap_or_default();
                widgets::modal(ctx, "ftp-password", 420.0, |ui| {
                    widgets::modal_title(ui, &format!("Password for {title}"));
                    let r = password_box(ui, text, 360.0, "Password");
                    if enter(&r) {
                        confirm = true;
                    }
                    ui.add_space(4.0);
                    widgets::checkbox(ui, remember, "Remember (encrypted for your Windows account)");
                    ui.add_space(8.0);
                    widgets::button_row(ui, |ui| {
                        if widgets::primary_button(ui, "Connect", true).clicked() {
                            confirm = true;
                        }
                        if widgets::ghost_button(ui, "Cancel").clicked() {
                            close = true;
                        }
                    });
                })
            }
            Dialog::DeleteSite(id) => {
                let title = self.sites.get(id).map(|s| s.title()).unwrap_or_default();
                widgets::modal(ctx, "ftp-delete-site", 420.0, |ui| {
                    widgets::modal_title(ui, &format!("Delete the site {title}?"));
                    ui.label(RichText::new("Its saved password is deleted too. Files are not touched.").color(p.muted));
                    ui.add_space(8.0);
                    widgets::button_row(ui, |ui| {
                        if widgets::danger_button(ui, "Delete", true).clicked() {
                            confirm = true;
                        }
                        if widgets::ghost_button(ui, "Cancel").clicked() {
                            close = true;
                        }
                    });
                })
            }
        };
        if confirm {
            let d = self.dialog.take().expect("dialog");
            self.run_dialog(sh, d);
        } else if close || dismissed {
            self.dialog = None;
        }
    }

    fn run_dialog(&mut self, sh: &mut Shared, d: Dialog) {
        match d {
            Dialog::Delete { tab, remote, names } => {
                let Some(ti) = self.tabs.iter().position(|t| t.id == tab) else { return };
                let t = &mut self.tabs[ti];
                if remote {
                    let items = names
                        .iter()
                        .filter_map(|n| t.remote.entry(n).map(|e| (t.remote.remote_path(n), e.is_dir && !e.is_link)))
                        .collect();
                    t.remote.loading = true;
                    t.send(Cmd::Delete(items));
                } else {
                    for n in &names {
                        let path = t.local.local_path(n);
                        let r = if path.is_dir() {
                            std::fs::remove_dir_all(&path)
                        } else {
                            std::fs::remove_file(&path)
                        };
                        if let Err(e) = r {
                            sh.toast(format!("Could not delete {}: {e}", path.display()), true);
                        }
                    }
                    load_local(&mut t.local, false);
                }
            }
            Dialog::Name { tab, remote, old, text } => {
                let name = text.trim().to_string();
                if name.is_empty() || name.contains(['/', '\\']) {
                    sh.toast("Names cannot contain / or \\.", true);
                    return;
                }
                let Some(ti) = self.tabs.iter().position(|t| t.id == tab) else { return };
                let t = &mut self.tabs[ti];
                if remote {
                    let new = t.remote.remote_path(&name);
                    match old {
                        Some(o) => t.send(Cmd::Rename(t.remote.remote_path(&o), new)),
                        None => t.send(Cmd::Mkdir(new)),
                    }
                } else {
                    let new = t.local.local_path(&name);
                    let r = match old {
                        // Windows would replace the other file without asking.
                        Some(o) if new.exists() && o.to_lowercase() != name.to_lowercase() => {
                            Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "there is already a file or folder with this name"))
                        }
                        Some(o) => std::fs::rename(t.local.local_path(&o), &new),
                        None => std::fs::create_dir(&new),
                    };
                    if let Err(e) = r {
                        sh.toast(format!("{}: {e}", new.display()), true);
                    }
                    load_local(&mut t.local, false);
                }
            }
            Dialog::Password { site, text, remember } => {
                if remember {
                    if let Some(mut s) = self.sites.get(&site).cloned() {
                        s.remember_password = true;
                        if s.set_password(&text).is_ok() {
                            self.sites.upsert(s);
                            self.save_sites(sh);
                        }
                    }
                }
                self.connect_site(sh, &site, Some(&text));
            }
            Dialog::DeleteSite(id) => {
                self.sites.remove(&id);
                self.save_sites(sh);
            }
        }
    }

    fn server_dialog(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        if !self.server.open {
            return;
        }
        let p = super::theme::pal_ctx(ctx);
        let mut start = false;
        let mut stop = false;
        let mut connect = false;
        let mut close = false;
        let demo = self.demo;
        let s = &mut self.server;
        let running = s.running.is_some() || (demo && s.demo_running);
        let dismissed = widgets::modal(ctx, "ftp-server", 600.0, |ui| {
            widgets::modal_title(ui, "Local test server");
            widgets::para(ui, "A small FTP server that shares one folder with one user, for testing uploads and deploy scripts. It runs while ServeForge is open. It speaks plain FTP: keep it on this PC unless you trust your network.");
            ui.add_space(6.0);
            let lw = 110.0;
            let fw = 600.0 - lw - 40.0;
            ui.add_enabled_ui(!running, |ui| {
                form_row(ui, lw, "Folder", |ui| {
                    widgets::text_box(ui, &mut s.root, fw - 110.0, "The folder to share");
                    if widgets::small_button_enabled(ui, "Browse…", !sh.screenshot && !running).clicked() {
                        if let Some(f) = rfd::FileDialog::new().set_title("Folder to share").pick_folder() {
                            s.root = f.to_string_lossy().into_owned();
                        }
                    }
                });
                form_row(ui, lw, "Port", |ui| {
                    widgets::text_box(ui, &mut s.port, 60.0, "2121");
                });
                form_row(ui, lw, "User", |ui| {
                    widgets::text_box(ui, &mut s.user, 160.0, "User");
                });
                form_row(ui, lw, "Password", |ui| {
                    widgets::text_box(ui, &mut s.password, 160.0, "Password");
                    if widgets::small_button(ui, "New").on_hover_text("Make a new random password").clicked() {
                        s.password = crate::sys::random_token(12);
                    }
                });
                form_row(ui, lw, "Network", |ui| {
                    widgets::checkbox(ui, &mut s.lan, "Allow other devices on the local network");
                });
            });
            ui.add_space(6.0);
            if running {
                let port = s.running.as_ref().map(|r| r.addr().port()).unwrap_or(2121);
                let mut hosts = vec!["127.0.0.1".to_string()];
                if s.lan && !demo {
                    hosts.extend(crate::sys::lan_addresses().into_iter().map(|a| a.to_string()));
                }
                let clients = s.running.as_ref().map(|r| r.clients()).unwrap_or(0);
                widgets::note_card(
                    ui,
                    Icon::CHECK,
                    p.accent,
                    &format!("Running · {clients} connected"),
                    &hosts
                        .iter()
                        .map(|h| format!("ftp://{}@{h}:{port}", s.user))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                if let Some(r) = &s.running {
                    let lines = r.log_lines();
                    if !lines.is_empty() {
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical().id_salt("ftp-server-log").max_height(110.0).stick_to_bottom(true).show(ui, |ui| {
                            for l in lines.iter().rev().take(60).rev() {
                                ui.label(RichText::new(l).monospace().size(11.5).color(p.muted));
                            }
                        });
                    }
                }
            }
            if let Some(e) = &s.error {
                ui.label(RichText::new(e).color(p.danger));
            }
            ui.add_space(8.0);
            widgets::button_row(ui, |ui| {
                if running {
                    if widgets::danger_button(ui, "Stop", true).clicked() {
                        stop = true;
                    }
                    if widgets::ghost_button(ui, "Open in a tab").clicked() {
                        connect = true;
                    }
                } else if widgets::primary_button(ui, "Start", true).clicked() {
                    start = true;
                }
                if widgets::ghost_button(ui, "Close").clicked() {
                    close = true;
                }
            });
        });
        if close || dismissed {
            s.open = false;
        }
        if stop {
            if let Some(mut r) = s.running.take() {
                r.stop();
            }
            s.demo_running = false;
        }
        if start {
            s.error = None;
            if demo {
                s.demo_running = true;
                return;
            }
            let Ok(port) = s.port.trim().parse::<u16>() else {
                s.error = Some("The port must be a number.".into());
                return;
            };
            let cfg = ServerConfig {
                root: PathBuf::from(s.root.trim()),
                user: s.user.trim().to_string(),
                password: s.password.clone(),
                bind: if s.lan { [0, 0, 0, 0].into() } else { [127, 0, 0, 1].into() },
                port,
            };
            match FtpServer::start(cfg) {
                Ok(r) => {
                    s.running = Some(r);
                    if sh.settings.ports.ftp_server != port {
                        sh.settings.ports.ftp_server = port;
                        sh.touch_settings();
                    }
                    let prefs = ServerPrefs {
                        root: s.root.trim().to_string(),
                        user: s.user.trim().to_string(),
                        password: crate::sys::seal(&s.password).unwrap_or_default(),
                        lan: s.lan,
                    };
                    if let Ok(json) = serde_json::to_vec_pretty(&prefs) {
                        if let Err(e) = crate::ftp::sites::write_atomic(&server_prefs_file(&self.app_dir), &json) {
                            sh.toast(e, true);
                        }
                    }
                }
                Err(e) => s.error = Some(e),
            }
        }
        if connect {
            let s = &self.server;
            let port = s.running.as_ref().map(|r| r.addr().port()).unwrap_or(2121);
            let params = ConnectParams {
                protocol: Protocol::Ftp,
                host: "127.0.0.1".into(),
                port,
                user: s.user.trim().to_string(),
                password: s.password.clone(),
                passive: true,
                timeout_secs: 10,
                ..ConnectParams::default()
            };
            self.server.open = false;
            self.open_tab(sh, "Local test server".into(), params, "/".into(), String::new());
        }
    }
}

fn server_prefs_file(app_dir: &Path) -> PathBuf {
    ftp::ftp_dir(app_dir).join("server.json")
}

// --------------------------------------------------------------------------------------
// Drawing helpers
// --------------------------------------------------------------------------------------

fn enter(r: &egui::Response) -> bool {
    r.lost_focus() && r.ctx.input(|i| i.key_pressed(egui::Key::Enter))
}

/// A password text box in the brand style.
fn password_box(ui: &mut Ui, text: &mut String, width: f32, hint: &str) -> egui::Response {
    let p = pal(ui);
    Frame::new()
        .fill(if p.dark { p.bg } else { p.card })
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(text)
                    .password(true)
                    .hint_text(RichText::new(hint).color(p.faint))
                    .frame(false)
                    .desired_width(width)
                    .font(regular(14.5)),
            )
        })
        .inner
}

/// A label column and a row of controls.
fn form_row(ui: &mut Ui, label_w: f32, label: &str, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(label_w, 30.0), Sense::hover());
        ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, label, regular(13.5), p.muted);
        add(ui);
    });
}

fn flat_icon(icon: Icon, color: Color32) -> egui::Button<'static> {
    let label = if icon.glyph().is_empty() { "•" } else { icon.glyph() };
    egui::Button::new(RichText::new(label).size(13.5).color(color))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(vec2(26.0, 26.0))
}

fn fingerprint_box(ui: &mut Ui, label: &str, key_type: &str, fp: &str, color: Color32) {
    let p = pal(ui);
    Frame::new()
        .fill(p.hover)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("{label} · {key_type}")).size(12.0).color(p.faint));
            ui.add(egui::Label::new(RichText::new(fp).monospace().size(13.5).color(color)).selectable(true).wrap());
        });
    ui.add_space(4.0);
}

/// One tab of the strip. Returns (clicked, close clicked).
fn tab_button(ui: &mut Ui, icon: Icon, title: &str, icon_color: Option<Color32>, active: bool, id: Option<u64>, closable: bool) -> (bool, bool) {
    let p = pal(ui);
    let font = if active { semibold(13.5) } else { regular(13.5) };
    let shown: String = if title.chars().count() > 28 {
        format!("{}…", title.chars().take(27).collect::<String>())
    } else {
        title.to_string()
    };
    let galley = ui.painter().layout_no_wrap(shown.clone(), font.clone(), p.text);
    let w = galley.size().x + 44.0 + if closable { 24.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    let fill = if active {
        p.card
    } else if resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
    if active {
        ui.painter().rect_stroke(rect, CornerRadius::same(9), Stroke::new(1.0_f32, p.border), egui::StrokeKind::Inside);
        let bar = Rect::from_min_size(pos2(rect.left() + 12.0, rect.bottom() - 3.0), vec2(rect.width() - 24.0, 2.5));
        ui.painter().rect_filled(bar, CornerRadius::same(1), p.accent);
    }
    ui.painter().text(
        pos2(rect.left() + 18.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon.glyph(),
        regular(13.0),
        icon_color.unwrap_or(if active { p.accent } else { p.muted }),
    );
    let text_rect = Rect::from_min_max(pos2(rect.left() + 32.0, rect.top()), pos2(rect.right() - if closable { 26.0 } else { 8.0 }, rect.bottom()));
    if bidi::needs_native(title) {
        bidi::paint(ui, text_rect, title, 13.5, active, if active { p.text } else { p.muted }, false);
    } else {
        widgets::text_in(ui, text_rect, &shown, font, if active { p.text } else { p.muted });
    }
    let mut closed = false;
    if closable {
        let cr = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(20.0, 20.0));
        let cresp = ui.interact(cr, ui.id().with(("ftp-tab-close", id)), Sense::click()).on_hover_text("Close");
        if cresp.hovered() {
            ui.painter().rect_filled(cr, CornerRadius::same(5), p.border);
        }
        ui.painter().text(cr.center(), Align2::CENTER_CENTER, Icon::CLOSE.glyph(), regular(10.0), p.muted);
        closed = cresp.clicked() || resp.middle_clicked();
    }
    (resp.clicked() && !closed, closed)
}

/// Selection with the usual Windows modifiers.
fn click_select(pane: &mut Pane, order: &[String], name: &str, m: Modifiers) {
    if m.shift {
        if let (Some(a), Some(b)) = (
            pane.anchor.as_ref().and_then(|a| order.iter().position(|n| n == a)),
            order.iter().position(|n| n == name),
        ) {
            if !m.command {
                pane.selected.clear();
            }
            let (lo, hi) = (a.min(b), a.max(b));
            pane.selected.extend(order[lo..=hi].iter().cloned());
            return;
        }
    }
    if m.command || m.ctrl {
        if !pane.selected.remove(name) {
            pane.selected.insert(name.to_string());
        }
    } else {
        pane.selected.clear();
        pane.selected.insert(name.to_string());
    }
    pane.anchor = Some(name.to_string());
}

/// One file pane (with its own id scope). Returns what the user asked for.
fn pane_ui(
    ui: &mut Ui,
    pane: &mut Pane,
    tab: u64,
    title: &str,
    filter: &str,
    marks: Option<&HashMap<String, Diff>>,
    enabled: bool,
    height: f32,
) -> Vec<Act> {
    ui.push_id(("ftp-pane", tab, pane.remote), |ui| pane_inner(ui, pane, tab, title, filter, marks, enabled, height))
        .inner
}

fn pane_inner(
    ui: &mut Ui,
    pane: &mut Pane,
    tab: u64,
    title: &str,
    filter: &str,
    marks: Option<&HashMap<String, Diff>>,
    enabled: bool,
    height: f32,
) -> Vec<Act> {
    let p = pal(ui);
    let mut acts = Vec::new();
    let ctx = ui.ctx().clone();
    let frame = Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(8, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(height - 16.0);
            ui.spacing_mut().item_spacing.y = 4.0;
            // Title and toolbar.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let icon = if pane.remote { Icon::GLOBE } else { Icon::DRIVE };
                ui.label(RichText::new(icon.glyph()).size(13.0).color(p.accent));
                ui.add_space(4.0);
                let (r, _) = ui.allocate_exact_size(vec2((ui.available_width() - 100.0).max(60.0), 22.0), Sense::hover());
                let shown = if pane.remote { title.to_string() } else { "This PC".into() };
                widgets::text_in(ui, r, &shown, semibold(13.5), p.text);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(enabled, |ui| {
                        if ui.add(flat_icon(Icon::NEW_FOLDER, p.muted)).on_hover_text("New folder").clicked() {
                            acts.push(Act::NewFolder);
                        }
                        if ui.add(flat_icon(Icon::REFRESH, p.muted)).on_hover_text("Refresh").clicked() {
                            acts.push(Act::Refresh);
                        }
                        if ui.add(flat_icon(Icon::UP, p.muted)).on_hover_text("Up one folder").clicked() {
                            acts.push(Act::Up);
                        }
                    });
                });
            });
            let r = widgets::text_box(ui, &mut pane.path_edit, ui.available_width() - 24.0, if pane.remote { "/" } else { "This PC" });
            if enter(&r) {
                acts.push(Act::Go(pane.path_edit.clone()));
            }
            // Header.
            let hdr = widgets::table_header(ui);
            let date_w = 128.0;
            let size_w = 78.0;
            let name_x = hdr.left() + 8.0;
            let name_w = (hdr.width() - date_w - size_w - 16.0).max(60.0);
            let size_x = name_x + name_w;
            let date_x = size_x + size_w;
            for (col, label, x, w, right) in [
                (Col::Name, "Name", name_x + 22.0, name_w - 22.0, false),
                (Col::Size, "Size", size_x, size_w, true),
                (Col::Date, "Modified", date_x + 12.0, date_w - 4.0, false),
            ] {
                let cell = Rect::from_min_max(pos2(x, hdr.top()), pos2(x + w - 8.0, hdr.bottom()));
                let sorted = (pane.sort == col).then_some(pane.asc);
                if widgets::header_cell(ui, cell, label, sorted, true, right) {
                    if pane.sort == col {
                        pane.asc = !pane.asc;
                    } else {
                        pane.sort = col;
                        pane.asc = true;
                    }
                }
            }
            let order_idx = pane.visible(filter);
            let order: Vec<String> = order_idx.iter().map(|&i| pane.entries[i].name.clone()).collect();
            if let Some(err) = pane.error.clone() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(Icon::ERROR.glyph()).size(22.0).color(p.danger));
                    ui.add(egui::Label::new(RichText::new(err).color(p.muted)).wrap());
                });
                return;
            }
            if !enabled && pane.entries.is_empty() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    if pane.loading {
                        ui.add(egui::Spinner::new().size(22.0).color(p.accent));
                    } else {
                        ui.label(RichText::new("Not connected").color(p.faint));
                    }
                });
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt(("ftp-pane", tab, pane.remote))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for &i in &order_idx {
                        let e = pane.entries[i].clone();
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click_and_drag());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let name = e.name.clone();
                        let sel = pane.selected.contains(&name);
                        widgets::row_background(ui, rect, sel, resp.hovered(), widgets::RowTint::None);
                        let mark = marks.and_then(|m| m.get(&name)).copied();
                        if let Some(m) = mark {
                            let c = match m {
                                Diff::Only => p.accent,
                                Diff::Newer => p.warn,
                                Diff::Older => p.faint,
                                Diff::Size => p.info,
                            };
                            let bar = Rect::from_min_size(pos2(rect.left() + 1.0, rect.center().y - 8.0), vec2(3.0, 16.0));
                            ui.painter().rect_filled(bar, CornerRadius::same(2), c);
                        }
                        let (icon, ic) = if e.is_dir {
                            (if pane.remote || !pane.path.is_empty() { Icon::FOLDER } else { Icon::DRIVE }, p.warn)
                        } else {
                            (Icon::DOCUMENT, p.faint)
                        };
                        ui.painter().text(pos2(name_x + 8.0, rect.center().y), Align2::CENTER_CENTER, icon.glyph(), regular(13.0), ic);
                        let nr = Rect::from_min_max(pos2(name_x + 22.0, rect.top()), pos2(size_x - 6.0, rect.bottom()));
                        let color = match mark {
                            Some(Diff::Only) => p.accent,
                            Some(Diff::Newer) => p.warn,
                            _ if e.name.starts_with('.') => p.muted,
                            _ => p.text,
                        };
                        if bidi::needs_native(&name) {
                            bidi::paint(ui, nr, &name, 13.5, false, color, false);
                        } else {
                            widgets::text_in(ui, nr, &name, regular(13.5), color);
                        }
                        if !e.is_dir {
                            let sr = Rect::from_min_max(pos2(size_x, rect.top()), pos2(size_x + size_w - 8.0, rect.bottom()));
                            widgets::text_in_right(ui, sr, &fmt_bytes(e.size), regular(12.5), p.muted);
                        }
                        if let Some(t) = e.mtime {
                            let dr = Rect::from_min_max(pos2(date_x + 12.0, rect.top()), pos2(rect.right() - 4.0, rect.bottom()));
                            widgets::text_in(ui, dr, &fmt_time(t), regular(12.5), p.muted);
                        }
                        let tip = match mark {
                            Some(Diff::Only) => Some("Only on this side"),
                            Some(Diff::Newer) => Some("Newer on this side"),
                            Some(Diff::Older) => Some("Older on this side"),
                            Some(Diff::Size) => Some("Same date, different size"),
                            None => None,
                        };
                        let resp = match tip {
                            Some(t) => resp.on_hover_text(t),
                            None => resp,
                        };
                        if resp.clicked() {
                            let m = ui.input(|i| i.modifiers);
                            click_select(pane, &order, &name, m);
                        }
                        if resp.secondary_clicked() && !sel {
                            pane.selected.clear();
                            pane.selected.insert(name.clone());
                            pane.anchor = Some(name.clone());
                        }
                        if resp.double_clicked() && enabled {
                            acts.push(Act::Open(name.clone()));
                        }
                        if resp.drag_started() && enabled && !(e.is_dir && !pane.remote && pane.path.is_empty()) {
                            if !sel {
                                pane.selected.clear();
                                pane.selected.insert(name.clone());
                            }
                            DragAndDrop::set_payload(
                                &ctx,
                                DragFiles {
                                    tab,
                                    remote: pane.remote,
                                    names: pane.selection(),
                                },
                            );
                        }
                        let selection = if sel { pane.selection() } else { vec![name.clone()] };
                        let is_dir = e.is_dir;
                        let drive_list = !pane.remote && pane.path.is_empty();
                        resp.context_menu(|ui| {
                            if !enabled {
                                ui.label("Not connected");
                                return;
                            }
                            let n = selection.len();
                            let (verb, icon) = if pane.remote { ("Download", Icon::DOWNLOAD) } else { ("Upload", Icon::UPLOAD) };
                            if !drive_list && ui.button(icon.with(&if n > 1 { format!("{verb} {n} items") } else { verb.to_string() })).clicked() {
                                acts.push(Act::Transfer(selection.clone()));
                                ui.close_menu();
                            }
                            if is_dir && n == 1 && ui.button(Icon::FOLDER_OPEN.with("Open")).clicked() {
                                acts.push(Act::Open(name.clone()));
                                ui.close_menu();
                            }
                            if pane.remote && !is_dir && n == 1 && ui.button(Icon::EDIT.with("Edit")).clicked() {
                                acts.push(Act::Edit(name.clone()));
                                ui.close_menu();
                            }
                            if drive_list {
                                return;
                            }
                            ui.separator();
                            if n == 1 && ui.button(Icon::RENAME.with("Rename…")).clicked() {
                                acts.push(Act::Rename(name.clone()));
                                ui.close_menu();
                            }
                            if ui.button(Icon::DELETE.with("Delete…")).clicked() {
                                acts.push(Act::Delete(selection.clone()));
                                ui.close_menu();
                            }
                            if ui.button(Icon::COPY.with("Copy path")).clicked() {
                                acts.push(Act::CopyPath(name.clone()));
                                ui.close_menu();
                            }
                            if !pane.remote && ui.button(Icon::FOLDER_OPEN.with("Show in Explorer")).clicked() {
                                acts.push(Act::Explorer(Some(name.clone())));
                                ui.close_menu();
                            }
                        });
                    }
                    // The empty space below the rows: clear selection, folder menu.
                    let rest = ui.available_height().max(ROW * 2.0);
                    let (_, bg) = ui.allocate_exact_size(vec2(ui.available_width(), rest), Sense::click());
                    if bg.clicked() {
                        pane.selected.clear();
                    }
                    if order.is_empty() && !pane.loading {
                        let msg = if filter.trim().is_empty() { "This folder is empty" } else { "Nothing matches the search" };
                        ui.painter().text(bg.rect.center_top() + vec2(0.0, 30.0), Align2::CENTER_CENTER, msg, regular(13.0), p.faint);
                    }
                    bg.context_menu(|ui| {
                        if !enabled || (!pane.remote && pane.path.is_empty()) {
                            ui.close_menu();
                            return;
                        }
                        if ui.button(Icon::NEW_FOLDER.with("New folder…")).clicked() {
                            acts.push(Act::NewFolder);
                            ui.close_menu();
                        }
                        if ui.button(Icon::REFRESH.with("Refresh")).clicked() {
                            acts.push(Act::Refresh);
                            ui.close_menu();
                        }
                        if !pane.remote && ui.button(Icon::FOLDER_OPEN.with("Open in Explorer")).clicked() {
                            acts.push(Act::Explorer(None));
                            ui.close_menu();
                        }
                    });
                });
            if pane.loading {
                let r = ui.max_rect();
                ui.put(
                    Rect::from_center_size(pos2(r.right() - 22.0, r.top() + 14.0), vec2(16.0, 16.0)),
                    egui::Spinner::new().size(14.0).color(p.accent),
                );
            }
            // Keyboard shortcuts while the pointer is over the pane.
            if ui.rect_contains_pointer(ui.max_rect()) && enabled && !ctx.wants_keyboard_input() {
                let (del, f2, all, back) = ctx.input(|i| {
                    (
                        i.key_pressed(egui::Key::Delete),
                        i.key_pressed(egui::Key::F2),
                        i.modifiers.command && i.key_pressed(egui::Key::A),
                        i.key_pressed(egui::Key::Backspace),
                    )
                });
                if del && !pane.selected.is_empty() {
                    acts.push(Act::Delete(pane.selection()));
                }
                if f2 && pane.selected.len() == 1 {
                    acts.push(Act::Rename(pane.selection().remove(0)));
                }
                if all {
                    pane.selected = order.iter().cloned().collect();
                }
                if back {
                    acts.push(Act::Up);
                }
            }
        });
    // Drops from the other pane.
    let rect = frame.response.rect;
    if let Some(payload) = DragAndDrop::payload::<DragFiles>(&ctx) {
        if payload.tab == tab && payload.remote != pane.remote && enabled && ui.rect_contains_pointer(rect) {
            ui.painter().rect_stroke(rect, CornerRadius::same(12), Stroke::new(2.0_f32, p.accent), egui::StrokeKind::Inside);
            if ctx.input(|i| i.pointer.any_released()) {
                if let Some(pl) = DragAndDrop::take_payload::<DragFiles>(&ctx) {
                    acts.push(Act::Dropped(pl));
                }
            }
        }
    }
    acts
}

/// The label that follows the pointer while files are dragged.
fn drag_ghost(ctx: &egui::Context) {
    let Some(payload) = DragAndDrop::payload::<DragFiles>(ctx) else { return };
    let Some(pos) = ctx.pointer_latest_pos() else { return };
    let p = super::theme::pal_ctx(ctx);
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("ftp-drag-ghost")));
    let text = match payload.names.len() {
        1 => payload.names[0].clone(),
        n => format!("{n} items"),
    };
    let verb = if payload.remote { Icon::DOWNLOAD } else { Icon::UPLOAD };
    let galley = painter.layout_no_wrap(verb.with(&text), regular(13.0), p.on_accent);
    let r = Rect::from_min_size(pos + vec2(14.0, 10.0), galley.size() + vec2(20.0, 10.0));
    painter.rect_filled(r, CornerRadius::same(8), p.accent);
    painter.galley(r.min + vec2(10.0, 5.0), galley, p.on_accent);
}

/// One row of the transfer queue. Returns an action: 0 pause, 1 resume,
/// 2 cancel, 3 retry, 4 show folder.
fn queue_row(ui: &mut Ui, j: &Job, tab_title: &str) -> Option<u8> {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), QROW), Sense::hover());
    widgets::row_background(ui, rect, false, resp.hovered(), widgets::RowTint::None);
    let (icon, ic) = match j.dir {
        Direction::Upload => (Icon::UPLOAD, p.accent),
        Direction::Download => (Icon::DOWNLOAD, p.info),
    };
    ui.painter().text(pos2(rect.left() + 16.0, rect.center().y), Align2::CENTER_CENTER, icon.glyph(), regular(14.0), ic);
    let w = rect.width();
    let name_w = (w * 0.34).max(160.0);
    let x0 = rect.left() + 34.0;
    let name = if j.is_dir { format!("{} (folder)", j.name()) } else { j.name() };
    let second = match j.dir {
        Direction::Upload => format!("→ {}", j.remote),
        Direction::Download => format!("→ {}", j.local.display()),
    };
    let nr = Rect::from_min_max(pos2(x0, rect.top()), pos2(x0 + name_w - 10.0, rect.bottom()));
    if bidi::needs_native(&name) {
        bidi::paint(ui, nr, &name, 13.5, false, p.text, false);
    } else {
        widgets::two_lines(ui, nr, (&name, regular(13.5), p.text), (&second, p.faint));
    }
    let tab_x = x0 + name_w;
    let tab_w = (w * 0.13).max(80.0);
    widgets::text_in(ui, Rect::from_min_max(pos2(tab_x, rect.top()), pos2(tab_x + tab_w - 10.0, rect.bottom())), tab_title, regular(12.5), p.muted);
    // Progress bar.
    let bar_x = tab_x + tab_w;
    let bar_w = (w * 0.17).max(90.0);
    let track = Rect::from_min_size(pos2(bar_x, rect.center().y - 3.0), vec2(bar_w - 14.0, 6.0));
    ui.painter().rect_filled(track, CornerRadius::same(3), p.hover);
    let frac = j.fraction();
    let fill_color = match &j.state {
        State::Failed(_) => p.danger,
        State::Paused | State::Conflict(_) => p.warn,
        State::Done => p.accent,
        _ => p.info,
    };
    if frac > 0.0 {
        let fill = Rect::from_min_size(track.min, vec2(track.width() * frac, track.height()));
        ui.painter().rect_filled(fill, CornerRadius::same(3), fill_color);
    }
    // Status.
    let st_x = bar_x + bar_w;
    let actions_w = 70.0;
    let st = Rect::from_min_max(pos2(st_x, rect.top()), pos2(rect.right() - actions_w - 6.0, rect.bottom()));
    let sizes = if j.size > 0 {
        format!("{} of {}", fmt_bytes(j.done.min(j.size)), fmt_bytes(j.size))
    } else {
        String::new()
    };
    let (line1, c1) = match &j.state {
        State::Queued if j.next_try.is_some() => (format!("Retry {} of {}…", j.attempts + 1, queue::MAX_ATTEMPTS), p.warn),
        State::Queued => ("Waiting".to_string(), p.muted),
        State::Running => {
            let mut s = if j.speed > 1.0 { format!("{}/s", fmt_bytes(j.speed as u64)) } else { "Starting…".into() };
            if let Some(eta) = j.eta() {
                s.push_str(&format!(" · {} left", fmt_duration(eta)));
            }
            (s, p.text)
        }
        State::Paused => ("Paused".to_string(), p.warn),
        State::Conflict(_) => ("Already exists: waiting for you".to_string(), p.warn),
        State::Done => (
            match j.purpose {
                Purpose::EditOpen => "Opened in the editor".into(),
                Purpose::EditSave => "Saved".into(),
                Purpose::Normal => "Done".into(),
            },
            p.accent,
        ),
        State::Failed(msg) => (msg.clone(), p.danger),
        State::Cancelled => ("Cancelled".to_string(), p.faint),
        State::Skipped => ("Skipped (already there)".to_string(), p.faint),
    };
    let line2 = if j.state == State::Queued && j.next_try.is_some() { j.note.clone() } else { sizes };
    let cut = widgets::two_lines(ui, st, (&line1, regular(12.5), c1), (&line2, p.faint));
    if cut || matches!(j.state, State::Failed(_)) {
        let _ = ui.interact(st, ui.id().with(("ftp-q-tip", j.id)), Sense::hover()).on_hover_text(format!("{line1}\n{line2}"));
    }
    // Buttons.
    let mut act = None;
    let buttons: Vec<(u8, Icon, &str)> = match &j.state {
        State::Queued | State::Running => vec![(0, Icon::PAUSE, "Pause"), (2, Icon::CLOSE, "Cancel")],
        State::Paused | State::Conflict(_) => vec![(1, Icon::PLAY, "Resume"), (2, Icon::CLOSE, "Cancel")],
        State::Failed(_) | State::Cancelled | State::Skipped => vec![(3, Icon::REFRESH, "Retry")],
        State::Done if j.dir == Direction::Download && j.purpose == Purpose::Normal => vec![(4, Icon::FOLDER_OPEN, "Show in Explorer")],
        State::Done => vec![],
    };
    let mut x = rect.right() - 6.0;
    for (code, icon, tip) in buttons.into_iter().rev() {
        let r = Rect::from_min_size(pos2(x - 28.0, rect.center().y - 14.0), vec2(28.0, 28.0));
        x -= 30.0;
        if ui.put(r, flat_icon(icon, p.muted)).on_hover_text(tip).clicked() {
            act = Some(code);
        }
    }
    act
}
