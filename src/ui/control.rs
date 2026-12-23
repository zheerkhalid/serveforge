//! The bridge between the pages and the stack: the current plan, service
//! states (polled on a background thread), start/stop/install jobs, crash
//! restarts and scheduled backups. The user-interface thread never waits for
//! a process, a port or the network.

use crate::catalog::Catalog;
use crate::packages::{self, Job};
use crate::paths::Layout;
use crate::services::{self, Ctx, Service, StartError, State};
use crate::settings::Settings;
use crate::stack::{self, Plan, Secrets};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the pages show about one service.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub running: bool,
    pub degraded: bool,
    pub pids: Vec<u32>,
    pub since: i64,
    pub memory: u64,
    /// Percent of the whole machine.
    pub cpu: f32,
    /// Every port answers.
    pub healthy: bool,
}

pub enum Event {
    Started(String, Result<Vec<u32>, StartError>),
    Stopped(String, Result<(), String>),
    /// What every service was doing, and when looking at them began.
    Statuses(Instant, HashMap<String, Status>),
    /// Scheduled backups ended: whether anything was saved.
    BackupDone(bool),
    Note(String, bool),
    /// Something changed on disk (install finished, site created...): rebuild the plan.
    Changed,
}

/// A failed start that the user may fix with one click.
#[derive(Clone, Debug)]
pub struct Problem {
    pub service: String,
    pub error: StartError,
}

pub struct Controller {
    pub demo: bool,
    pub app_dir: PathBuf,
    pub own_exe: PathBuf,
    pub catalog: Catalog,
    pub plan: Plan,
    pub services: Vec<Service>,
    pub status: HashMap<String, Status>,
    /// Services with a job in progress, and what it is ("Starting").
    pub busy: HashMap<String, String>,
    pub installs: Vec<(String, String, Job)>,
    pub problems: Vec<Problem>,
    /// Services the user wants running (for crash restarts).
    want: HashSet<String>,
    restarts: HashMap<String, Vec<Instant>>,
    shared_services: Arc<Mutex<(Layout, Vec<Service>)>>,
    /// The current plan, for stopping databases when Windows ends the session.
    shared_plan: Arc<Mutex<Plan>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    last_plan: Instant,
    pub notes: Vec<(String, bool)>,
    pub backup_running: bool,
    /// After a scheduled backup that saved nothing: not again before this.
    backup_wait: Option<Instant>,
    /// When services were last started or stopped: a status that is older
    /// says nothing about them.
    touched: HashMap<String, Instant>,
}

impl Controller {
    pub fn new(app_dir: PathBuf, settings: &Settings, demo: bool, ctx: &eframe::egui::Context) -> Controller {
        let catalog = if demo { Catalog::builtin() } else { Catalog::load(&app_dir) };
        let plan = if demo { super::demo::plan() } else { Plan::build(&Layout::from_settings(settings, &app_dir), settings) };
        let layout = plan.layout.clone();
        let own_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ServeForge.exe"));
        let services = if demo { super::demo::services(&plan, &own_exe) } else { services::services(&plan, &own_exe) };
        let status = if demo { super::demo::statuses(&services) } else { HashMap::new() };
        let (tx, rx) = channel();
        let shared_services = Arc::new(Mutex::new((layout, services.clone())));
        let shared_plan = Arc::new(Mutex::new(plan.clone()));
        let c = Controller {
            demo,
            app_dir,
            own_exe,
            catalog,
            plan,
            services,
            status,
            busy: HashMap::new(),
            installs: Vec::new(),
            problems: Vec::new(),
            want: HashSet::new(),
            restarts: HashMap::new(),
            shared_services,
            shared_plan,
            tx,
            rx,
            last_plan: Instant::now(),
            notes: Vec::new(),
            backup_running: false,
            backup_wait: None,
            touched: HashMap::new(),
        };
        if !demo {
            c.start_poller(ctx.clone());
        }
        c
    }

    pub fn layout(&self) -> &Layout {
        &self.plan.layout
    }

    /// Installed versions of a component (invented ones in the demo).
    pub fn installed(&self, id: &str) -> Vec<String> {
        if self.demo {
            super::demo::installed(id)
        } else {
            packages::installed_versions(&self.plan.layout, id)
        }
    }

    fn start_poller(&self, ctx: eframe::egui::Context) {
        let shared = self.shared_services.clone();
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("serveforge-status".into())
            .spawn(move || {
                let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
                let mut last: HashMap<String, (u64, Instant)> = HashMap::new();
                loop {
                    let (layout, list) = match shared.lock() {
                        Ok(g) => (g.0.clone(), g.1.clone()),
                        Err(_) => return,
                    };
                    let looked = Instant::now();
                    let mut out = HashMap::new();
                    for s in &list {
                        let st = services::state(&layout, &s.id);
                        let mut status = Status::default();
                        if let State::Running { pids, since } | State::Degraded { pids, since } = &st {
                            status.running = true;
                            status.degraded = matches!(st, State::Degraded { .. });
                            status.pids = pids.clone();
                            status.since = *since;
                            let (mem, cpu_time) = services::usage(pids);
                            status.memory = mem;
                            let now = Instant::now();
                            if let Some((prev, at)) = last.get(&s.id) {
                                let dt = now.duration_since(*at).as_secs_f64();
                                if dt > 0.0 && cpu_time >= *prev {
                                    status.cpu = (((cpu_time - prev) as f64 / 1e7) / dt / cpus * 100.0) as f32;
                                }
                            }
                            last.insert(s.id.clone(), (cpu_time, now));
                            status.healthy = s.ports.iter().all(|p| services::port_open(*p));
                        } else {
                            last.remove(&s.id);
                        }
                        out.insert(s.id.clone(), status);
                    }
                    if tx.send(Event::Statuses(looked, out)).is_err() {
                        return;
                    }
                    crate::tray::wake_ui(&ctx);
                    std::thread::sleep(Duration::from_millis(1500));
                }
            })
            .ok();
    }

    /// What runs when Windows ends the session: stop the databases ServeForge
    /// started, cleanly, before Windows ends them. Nothing in the demo.
    pub fn session_end_handler(&self) -> Option<Box<dyn Fn() + Send>> {
        if self.demo {
            return None;
        }
        let plan = self.shared_plan.clone();
        let exe = self.own_exe.clone();
        Some(Box::new(move || {
            let plan = match plan.lock() {
                Ok(g) => g.clone(),
                Err(_) => return,
            };
            services::stop_databases_for_session_end(&plan, &exe);
        }))
    }

    /// Rebuilds the plan (sites, versions, ports) after settings or files changed.
    pub fn refresh_plan(&mut self, settings: &Settings) {
        let layout = Layout::from_settings(settings, &self.app_dir);
        if !self.demo {
            self.plan = Plan::build(&layout, settings);
            self.services = services::services(&self.plan, &self.own_exe);
            if let Ok(mut g) = self.shared_services.lock() {
                *g = (layout, self.services.clone());
            }
            if let Ok(mut g) = self.shared_plan.lock() {
                *g = self.plan.clone();
            }
        }
        self.last_plan = Instant::now();
    }

    /// Picks up finished jobs and statuses; restarts crashed services; runs due backups.
    pub fn pump(&mut self, settings: &mut Settings, ctx: &eframe::egui::Context) -> bool {
        let mut settings_changed = false;
        if !self.demo && self.last_plan.elapsed() > Duration::from_secs(4) {
            self.refresh_plan(settings);
        }
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Started(id, r) => {
                    self.busy.remove(&id);
                    self.touched.insert(id.clone(), Instant::now());
                    self.problems.retain(|p| p.service != id);
                    match r {
                        Ok(_) => {
                            self.want.insert(id.clone());
                        }
                        Err(e) => {
                            self.want.remove(&id);
                            let label = self.label(&id);
                            self.notes.push((format!("{label}: {e}"), true));
                            self.problems.push(Problem { service: id, error: e });
                        }
                    }
                }
                Event::Stopped(id, r) => {
                    self.busy.remove(&id);
                    self.touched.insert(id.clone(), Instant::now());
                    if let Err(e) = r {
                        self.notes.push((e, true));
                    }
                }
                Event::Statuses(looked, map) => {
                    for (id, s) in map {
                        if is_news(self.touched.get(&id), looked) {
                            self.status.insert(id, s);
                        }
                    }
                    self.status.retain(|id, _| self.services.iter().any(|s| &s.id == id));
                }
                Event::BackupDone(saved) => {
                    self.backup_running = false;
                    if saved {
                        settings.backups.last_run = crate::sys::now_unix();
                        settings_changed = true;
                    } else {
                        self.backup_wait = Instant::now().checked_add(Duration::from_secs(3600));
                    }
                }
                Event::Note(t, e) => self.notes.push((t, e)),
                Event::Changed => self.refresh_plan(settings),
            }
        }
        // Finished installs.
        let mut finished = false;
        let mut failures = Vec::new();
        self.installs.retain(|(id, v, job)| {
            if job.is_finished() {
                finished = true;
                match job.get().stage {
                    packages::Stage::Done => {
                        if !settings.active.contains_key(id) {
                            settings.active.insert(id.clone(), v.clone());
                            settings_changed = true;
                        }
                    }
                    packages::Stage::Failed(e) => {
                        failures.push(format!("{id} {v} could not be installed: {e}"));
                    }
                    _ => {}
                }
                false
            } else {
                true
            }
        });
        for f in failures {
            self.notes.push((f, true));
        }
        if finished {
            self.refresh_plan(settings);
        }
        if !self.installs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if !self.demo && settings.restart_crashed && !services::session_ending() {
            self.restart_crashed();
        }
        if !self.demo {
            settings_changed |= self.run_due_backups(settings);
        }
        settings_changed
    }

    fn restart_crashed(&mut self) {
        let crashed: Vec<String> = self
            .want
            .iter()
            .filter(|id| !self.busy.contains_key(*id))
            .filter(|id| self.status.get(*id).map(|s| !s.running || s.degraded).unwrap_or(false))
            .cloned()
            .collect();
        for id in crashed {
            let times = self.restarts.entry(id.clone()).or_default();
            times.retain(|t| t.elapsed() < Duration::from_secs(120));
            if times.len() >= 3 {
                self.want.remove(&id);
                let label = self.label(&id);
                self.notes.push((format!("{label} stopped by itself three times in two minutes; it is left stopped. See its log."), true));
                continue;
            }
            times.push(Instant::now());
            let label = self.label(&id);
            self.notes.push((format!("{label} stopped unexpectedly; starting it again."), true));
            self.status.remove(&id);
            self.restart(&[id]);
        }
    }

    pub fn label(&self, id: &str) -> String {
        self.services.iter().find(|s| s.id == id).map(|s| s.label.clone()).unwrap_or_else(|| id.to_string())
    }

    pub fn status_of(&self, id: &str) -> Status {
        self.status.get(id).cloned().unwrap_or_default()
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.status.get(id).map(|s| s.running).unwrap_or(false)
    }

    /// The ids of a group ("web" = web servers + PHP pools).
    pub fn group_ids(&self, groups: &[String]) -> Vec<String> {
        services::in_groups(&self.services, groups).into_iter().map(|s| s.id.clone()).collect()
    }

    fn spawn_job(&mut self, ids: Vec<String>, stop: bool, start: bool, settings_secrets: Option<Secrets>) {
        let list: Vec<Service> = self.services.iter().filter(|s| ids.contains(&s.id)).cloned().collect();
        for s in &list {
            self.busy.insert(
                s.id.clone(),
                match (stop, start) {
                    (true, true) => "Restarting".into(),
                    (true, false) => "Stopping".into(),
                    _ => "Starting".into(),
                },
            );
            if stop && !start {
                self.want.remove(&s.id);
            }
        }
        let plan = self.plan.clone();
        let tx = self.tx.clone();
        let own_exe = self.own_exe.clone();
        let secrets = settings_secrets.unwrap_or_default();
        std::thread::spawn(move || {
            let ctx = Ctx { plan: &plan, secrets: &secrets, own_exe };
            let refs: Vec<&Service> = list.iter().collect();
            if stop {
                for (id, r) in services::stop_many(&ctx, &refs) {
                    if !start {
                        let _ = tx.send(Event::Stopped(id, r));
                    }
                }
            }
            if start {
                let rep = stack::write_configs(&plan, &secrets);
                for e in rep.errors {
                    let _ = tx.send(Event::Note(e, true));
                }
                for (id, r) in services::start_many(&ctx, &refs) {
                    let _ = tx.send(Event::Started(id, r));
                }
            }
        });
    }

    fn secrets(&self) -> Secrets {
        Secrets::load(&self.plan.layout, &self.plan.settings)
    }

    /// Starts services; web servers bring their PHP pools (and the other web server when needed).
    pub fn start(&mut self, ids: &[String]) {
        if self.demo {
            self.notes.push(("The demo does not start anything.".into(), false));
            return;
        }
        let mut ids: Vec<String> = ids.iter().filter(|i| !self.busy.contains_key(*i)).cloned().collect();
        if ids.iter().any(|i| self.services.iter().any(|s| &s.id == i && s.group == "web")) {
            for s in &self.services {
                if s.group == "web" && !ids.contains(&s.id) {
                    ids.push(s.id.clone());
                }
            }
        }
        ids.sort_by_key(|i| self.services.iter().position(|s| &s.id == i));
        let secrets = self.secrets();
        self.spawn_job(ids, false, true, Some(secrets));
    }

    pub fn stop(&mut self, ids: &[String]) {
        if self.demo {
            self.notes.push(("The demo does not stop anything.".into(), false));
            return;
        }
        let ids: Vec<String> = ids.iter().filter(|i| !self.busy.contains_key(*i)).cloned().collect();
        let secrets = self.secrets();
        self.spawn_job(ids, true, false, Some(secrets));
    }

    pub fn restart(&mut self, ids: &[String]) {
        if self.demo {
            return;
        }
        let ids: Vec<String> = ids.iter().filter(|i| !self.busy.contains_key(*i)).cloned().collect();
        let secrets = self.secrets();
        self.spawn_job(ids, true, true, Some(secrets));
    }

    pub fn start_all(&mut self, settings: &Settings) {
        let ids = self.group_ids(&settings.autostart);
        self.start(&ids);
    }

    pub fn stop_all(&mut self) {
        let ids: Vec<String> = self.services.iter().filter(|s| self.is_running(&s.id)).map(|s| s.id.clone()).collect();
        self.stop(&ids);
    }

    pub fn any_running(&self) -> bool {
        self.status.values().any(|s| s.running)
    }

    /// Writes the configuration again and reloads running web servers (after site changes).
    pub fn apply_changes(&mut self, settings: &Settings) {
        self.refresh_plan(settings);
        if self.demo {
            return;
        }
        let plan = self.plan.clone();
        let secrets = self.secrets();
        let tx = self.tx.clone();
        let own_exe = self.own_exe.clone();
        let list = self.services.clone();
        let running: Vec<String> = list.iter().filter(|s| self.is_running(&s.id)).map(|s| s.id.clone()).collect();
        std::thread::spawn(move || {
            let rep = stack::write_configs(&plan, &secrets);
            for e in rep.errors {
                let _ = tx.send(Event::Note(e, true));
            }
            let ctx = Ctx { plan: &plan, secrets: &secrets, own_exe };
            // New PHP versions need their pools before the web server reloads.
            let web_running = running.iter().any(|id| list.iter().any(|s| &s.id == id && matches!(s.kind, services::Kind::Web { .. })));
            if web_running {
                for s in list.iter().filter(|s| s.group == "web" && !running.contains(&s.id)) {
                    let _ = tx.send(Event::Started(s.id.clone(), services::start(&ctx, s)));
                }
            }
            for s in list.iter().filter(|s| matches!(s.kind, services::Kind::Web { .. }) && running.contains(&s.id)) {
                match services::reload(&ctx, s) {
                    Ok(_) => {}
                    Err(e) => {
                        let _ = tx.send(Event::Note(e, true));
                    }
                }
            }
            let _ = tx.send(Event::Changed);
        });
    }

    pub fn install(&mut self, id: &str, version: &str) {
        if self.demo {
            self.notes.push(("The demo does not download anything.".into(), false));
            return;
        }
        if self.installs.iter().any(|(i, v, _)| i == id && v == version) {
            return;
        }
        match packages::spawn_install(self.plan.layout.clone(), &self.catalog, id, version) {
            Ok(job) => self.installs.push((id.to_string(), version.to_string(), job)),
            Err(e) => self.notes.push((e, true)),
        }
    }

    pub fn install_progress(&self, id: &str, version: &str) -> Option<packages::Progress> {
        self.installs.iter().find(|(i, v, _)| i == id && v == version).map(|(_, _, j)| j.get())
    }

    pub fn cancel_install(&mut self, id: &str, version: &str) {
        for (i, v, j) in &self.installs {
            if i == id && v == version {
                j.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Runs the scheduled database backups when they are due (on a thread).
    fn run_due_backups(&mut self, settings: &mut Settings) -> bool {
        let b = &settings.backups;
        if !b.enabled || self.backup_running || self.backup_wait.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        let now = crate::sys::now_unix();
        if now - b.last_run < b.every_hours as i64 * 3600 {
            return false;
        }
        let engines: Vec<crate::db::Engine> = [crate::db::Engine::MariaDb, crate::db::Engine::MySql, crate::db::Engine::Postgres]
            .into_iter()
            .filter(|e| self.is_running(e.id()))
            .collect();
        if engines.is_empty() {
            return false;
        }
        self.backup_running = true;
        let layout = self.plan.layout.clone();
        let s = settings.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let stamp = crate::util::stamp_now();
            let (mut n, mut whole) = (0, true);
            for e in engines {
                if let Some(conn) = crate::db::Conn::new(&layout, &s, e) {
                    match crate::db::backup_all(&layout, &conn, s.backups.keep, &stamp) {
                        Ok((files, failed)) => {
                            n += files.len();
                            whole &= failed.is_empty();
                            for f in failed {
                                let _ = tx.send(Event::Note(format!("{} database not backed up: {f}", e.label()), true));
                            }
                        }
                        Err(err) => {
                            whole = false;
                            let _ = tx.send(Event::Note(format!("Backup of {} failed: {err}", e.label()), true));
                        }
                    }
                }
            }
            if n > 0 || whole {
                let _ = tx.send(Event::Note(format!("Scheduled backup finished: {n} database(s)."), false));
            }
            // Something was saved (or there is nothing to save): due again
            // after the chosen time. Otherwise it is tried again in an hour.
            let _ = tx.send(Event::BackupDone(n > 0 || whole));
            let _ = tx.send(Event::Changed);
        });
        false
    }

    /// Sends a message to the controller's own queue (for helper threads of the pages).
    pub fn sender(&self) -> Sender<Event> {
        self.tx.clone()
    }
}

/// Does a status looked up at `looked` say anything about a service that was
/// last started or stopped at `touched`? An older one shows it as stopped,
/// which was taken for a crash.
fn is_news(touched: Option<&Instant>, looked: Instant) -> bool {
    touched.is_none_or(|t| looked >= *t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_from_before_a_start_is_no_crash() {
        let before = Instant::now();
        let started = before + Duration::from_millis(5);
        assert!(!is_news(Some(&started), before));
        assert!(is_news(Some(&started), started + Duration::from_millis(1)));
        assert!(is_news(None, before));
    }
}
