//! The databases page: pick an engine, browse databases, tables and rows,
//! create, delete, import and export databases, run one SQL statement,
//! manage users and the administrator password, and back up.
//!
//! Every query runs on a background thread ([`Task`]); the page only polls.

mod dialogs;
mod grid;

use super::components::kit;
use crate::db::{self, Conn, Engine, Table, Transfer};
use crate::paths::fmt_bytes;
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{poll, Task};
use crate::ui::theme::{pal, regular, semibold, Icon};
use crate::ui::{demo, widgets};
use eframe::egui::{self, pos2, vec2, Rect, RichText, Sense, Ui};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ENGINES: [Engine; 3] = [Engine::MariaDb, Engine::MySql, Engine::Postgres];
/// Rows per page in the browser.
pub const PAGE_ROWS: u32 = 100;
const LIST_ROW_H: f32 = 40.0;

type Res<T> = Result<T, String>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Browse,
    Sql,
    Backups,
    Access,
}

const VIEWS: [(View, &str); 4] = [
    (View::Browse, "Browse"),
    (View::Sql, "Run SQL"),
    (View::Backups, "Backups"),
    (View::Access, "Password & users"),
];

/// What the page does when a background action ends well.
enum After {
    Databases,
    DatabaseGone(String),
    Users,
    Password(Engine, String),
    Backups,
}

struct Action {
    label: String,
    after: After,
    task: Task<Res<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Import,
    Export,
}

/// An import or export in progress.
struct Moving {
    direction: Direction,
    engine: Engine,
    db: String,
    file: String,
    transfer: Transfer,
}

/// What a native file dialog was opened for.
enum Picking {
    ImportFile,
    ExportTo(String),
}

/// A backup file in the backups folder.
#[derive(Clone, Debug)]
pub struct BackupFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub db: Option<String>,
    pub when: Option<String>,
}

/// The browser state for the selected engine.
#[derive(Default)]
struct Browser {
    dbs: Option<Vec<(String, u64)>>,
    dbs_task: Option<Task<Res<Vec<(String, u64)>>>>,
    dbs_error: Option<String>,
    db: Option<String>,
    tables: Option<Vec<(String, u64)>>,
    tables_task: Option<Task<Res<Vec<(String, u64)>>>>,
    tables_error: Option<String>,
    table: Option<String>,
    page: u32,
    rows: Option<Table>,
    rows_task: Option<Task<Res<Table>>>,
    rows_error: Option<String>,
    widths: Vec<f32>,
    numeric: Vec<bool>,
}

enum Dialog {
    NewDb { name: String, error: Option<String> },
    DeleteDb { name: String, typed: String },
    Import { file: String, to_new: bool, new_name: String, existing: String, error: Option<String> },
    Users(dialogs::UsersForm),
    Restore { file: BackupFile, db: String, error: Option<String> },
    Password { new: String, again: String, error: Option<String> },
}

pub struct DatabasesPage {
    engine: Option<Engine>,
    view: View,
    browser: Browser,
    /// The engine was running last frame (to reload when it starts).
    was_running: bool,
    action: Option<Action>,
    moving: Option<Moving>,
    picking: Option<(Picking, Task<Option<PathBuf>>)>,
    dialog: Option<Dialog>,
    users: Option<Res<Vec<String>>>,
    users_task: Option<Task<Res<Vec<String>>>>,
    backups: Option<Vec<BackupFile>>,
    backups_task: Option<Task<Vec<BackupFile>>>,
    sql: String,
    sql_result: Option<Res<Table>>,
    sql_task: Option<Task<Res<Table>>>,
    sql_widths: Vec<f32>,
    sql_numeric: Vec<bool>,
}

impl DatabasesPage {
    pub fn new(_sh: &Shared) -> Self {
        DatabasesPage {
            engine: None,
            view: View::Browse,
            browser: Browser::default(),
            was_running: false,
            action: None,
            moving: None,
            picking: None,
            dialog: None,
            users: None,
            users_task: None,
            backups: None,
            backups_task: None,
            sql: String::new(),
            sql_result: None,
            sql_task: None,
            sql_widths: Vec::new(),
            sql_numeric: Vec::new(),
        }
    }

    // ----------------------------------------------------------------------------------
    // Engines
    // ----------------------------------------------------------------------------------

    fn installed_engines(ctl: &Controller) -> Vec<Engine> {
        ENGINES
            .into_iter()
            .filter(|e| {
                if ctl.demo {
                    !ctl.installed(e.component()).is_empty()
                } else {
                    ctl.services.iter().any(|s| s.id == e.id())
                }
            })
            .collect()
    }

    fn running(ctl: &Controller, e: Engine) -> bool {
        ctl.demo || ctl.is_running(e.id())
    }

    fn port(sh: &Shared, e: Engine) -> u16 {
        match e {
            Engine::MariaDb => sh.settings.ports.mysql,
            Engine::MySql => crate::services::mysql_port(&sh.settings),
            Engine::Postgres => sh.settings.ports.postgres,
        }
    }

    fn select_engine(&mut self, e: Engine) {
        if self.engine != Some(e) {
            self.engine = Some(e);
            self.reset_engine_data();
        }
    }

    fn reset_engine_data(&mut self) {
        self.browser = Browser::default();
        self.users = None;
        self.users_task = None;
        self.backups = None;
        self.backups_task = None;
        self.sql_result = None;
        self.sql_task = None;
    }

    // ----------------------------------------------------------------------------------
    // Background work
    // ----------------------------------------------------------------------------------

    /// Runs `f` with a connection on a background thread.
    fn spawn<T: Send + 'static>(
        ctx: &egui::Context,
        sh: &Shared,
        engine: Engine,
        f: impl FnOnce(&Conn) -> Res<T> + Send + 'static,
    ) -> Task<Res<T>> {
        let layout = sh.layout();
        let settings = sh.settings.clone();
        Task::spawn(ctx, move || {
            let conn = Conn::new(&layout, &settings, engine)
                .ok_or_else(|| format!("{} is not installed.", engine.label()))?;
            f(&conn)
        })
    }

    fn load_databases(&mut self, ctx: &egui::Context, sh: &Shared, engine: Engine) {
        self.browser.dbs_error = None;
        self.browser.dbs_task = Some(if sh.demo {
            Task::ready(Ok(demo::databases(engine)))
        } else {
            Self::spawn(ctx, sh, engine, |c| c.databases())
        });
    }

    fn load_tables(&mut self, ctx: &egui::Context, sh: &Shared, engine: Engine, db: &str) {
        self.browser.tables = None;
        self.browser.tables_error = None;
        self.browser.table = None;
        self.browser.rows = None;
        self.browser.rows_error = None;
        self.browser.rows_task = None;
        let name = db.to_string();
        self.browser.tables_task = Some(if sh.demo {
            Task::ready(Ok(demo::tables(db)))
        } else {
            Self::spawn(ctx, sh, engine, move |c| c.tables(&name))
        });
    }

    fn load_rows(&mut self, ctx: &egui::Context, sh: &Shared, engine: Engine) {
        let (Some(db), Some(table)) = (self.browser.db.clone(), self.browser.table.clone()) else {
            return;
        };
        self.browser.rows_error = None;
        let offset = self.browser.page * PAGE_ROWS;
        self.browser.rows_task = Some(if sh.demo {
            Task::ready(Ok(if offset == 0 { demo::rows(&table) } else { Table::default() }))
        } else {
            Self::spawn(ctx, sh, engine, move |c| c.rows(&db, &table, PAGE_ROWS, offset))
        });
    }

    fn load_users(&mut self, ctx: &egui::Context, sh: &Shared, engine: Engine) {
        self.users_task = Some(if sh.demo {
            Task::ready(Ok(demo_users(engine)))
        } else {
            Self::spawn(ctx, sh, engine, |c| c.users())
        });
    }

    fn load_backups(&mut self, ctx: &egui::Context, sh: &Shared, engine: Engine) {
        if sh.demo {
            self.backups_task = Some(Task::ready(demo_backups(engine)));
            return;
        }
        let dir = db::backup_dir(&sh.layout(), engine);
        self.backups_task = Some(Task::spawn(ctx, move || list_backups(&dir)));
    }

    /// Starts a change on the server (create, drop, users, password, backup).
    fn act(
        &mut self,
        ctx: &egui::Context,
        sh: &mut Shared,
        engine: Engine,
        label: &str,
        after: After,
        f: impl FnOnce(&Conn) -> Res<String> + Send + 'static,
    ) {
        if sh.demo {
            sh.toast("The demo does not change any database.", false);
            return;
        }
        if self.action.is_some() {
            sh.toast("Another database action is still running.", true);
            return;
        }
        self.action = Some(Action {
            label: label.to_string(),
            after,
            task: Self::spawn(ctx, sh, engine, f),
        });
    }

    fn poll_tasks(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        let Some(engine) = self.engine else { return };
        let b = &mut self.browser;
        if let Some(r) = poll(&mut b.dbs_task) {
            match r {
                Ok(list) => {
                    // Keep the selection while it still exists.
                    if b.db.as_ref().is_some_and(|d| !list.iter().any(|(n, _)| n == d)) {
                        b.db = None;
                        b.tables = None;
                        b.table = None;
                        b.rows = None;
                    }
                    let pick = if b.db.is_none() {
                        first_user_database(engine, &list, sh.demo)
                    } else {
                        None
                    };
                    b.dbs = Some(list);
                    if let Some(d) = pick {
                        b.db = Some(d.clone());
                        self.load_tables(ctx, sh, engine, &d);
                    }
                }
                Err(e) => self.browser.dbs_error = Some(e),
            }
        }
        let b = &mut self.browser;
        if let Some(r) = poll(&mut b.tables_task) {
            match r {
                Ok(list) => {
                    let pick = (sh.demo && b.table.is_none())
                        .then(|| list.iter().find(|(n, _)| n == "products").map(|(n, _)| n.clone()))
                        .flatten();
                    b.tables = Some(list);
                    if let Some(t) = pick {
                        b.table = Some(t);
                        b.page = 0;
                        self.load_rows(ctx, sh, engine);
                    }
                }
                Err(e) => b.tables_error = Some(e),
            }
        }
        let b = &mut self.browser;
        if let Some(r) = poll(&mut b.rows_task) {
            match r {
                Ok(t) => {
                    b.widths = grid::column_widths(&t);
                    b.numeric = grid::numeric_columns(&t);
                    b.rows = Some(t);
                }
                Err(e) => b.rows_error = Some(e),
            }
        }
        if let Some(r) = poll(&mut self.users_task) {
            self.users = Some(r);
        }
        if let Some(list) = poll(&mut self.backups_task) {
            self.backups = Some(list);
        }
        if let Some(r) = poll(&mut self.sql_task) {
            if let Ok(t) = &r {
                self.sql_widths = grid::column_widths(t);
                self.sql_numeric = grid::numeric_columns(t);
            }
            self.sql_result = Some(r);
        }
        // A finished change.
        let done = self.action.as_mut().and_then(|a| a.task.take());
        if let Some(r) = done {
            let a = self.action.take().expect("action");
            match r {
                Err(e) => {
                    sh.toast(format!("{} failed: {e}", a.label), true);
                    if matches!(a.after, After::Backups) {
                        self.load_backups(ctx, sh, engine);
                    }
                }
                Ok(msg) => {
                    match a.after {
                        After::Databases => self.load_databases(ctx, sh, engine),
                        After::DatabaseGone(name) => {
                            if self.browser.db.as_deref() == Some(name.as_str()) {
                                self.browser.db = None;
                                self.browser.tables = None;
                                self.browser.table = None;
                                self.browser.rows = None;
                            }
                            self.load_databases(ctx, sh, engine);
                        }
                        After::Users => {
                            if let Some(Dialog::Users(f)) = &mut self.dialog {
                                f.name.clear();
                                f.password.clear();
                                f.error = None;
                            }
                            self.load_users(ctx, sh, engine);
                        }
                        After::Password(e, sealed) => {
                            match e {
                                Engine::Postgres => sh.settings.pg_password = sealed,
                                _ => sh.settings.db_root_password = sealed,
                            }
                            sh.touch_settings();
                            // phpMyAdmin and Adminer get the new password.
                            ctl.apply_changes(&sh.settings);
                        }
                        After::Backups => self.load_backups(ctx, sh, engine),
                    }
                    if !msg.is_empty() {
                        sh.toast(msg, false);
                    }
                }
            }
        }
        // A finished import or export.
        if let Some(m) = &self.moving {
            match m.transfer.finished() {
                Some(r) => {
                    let (dir, eng) = (m.direction, m.engine);
                    match r {
                        Ok(msg) => sh.toast(msg, false),
                        Err(e) => sh.toast(e, true),
                    }
                    self.moving = None;
                    if dir == Direction::Import && Some(eng) == self.engine {
                        self.load_databases(ctx, sh, eng);
                        if let Some(d) = self.browser.db.clone() {
                            self.load_tables(ctx, sh, eng, &d);
                        }
                    }
                }
                None => ctx.request_repaint_after(Duration::from_millis(150)),
            }
        }
        // A file chosen in a native dialog.
        let picked = self.picking.as_mut().and_then(|(_, t)| t.take());
        if let Some(path) = picked {
            let (what, _) = self.picking.take().expect("picking");
            if let Some(path) = path {
                match what {
                    Picking::ImportFile => {
                        if let Some(Dialog::Import { file, new_name, .. }) = &mut self.dialog {
                            *file = path.display().to_string();
                            *new_name = db_name_from_file(&path.to_string_lossy());
                        }
                    }
                    Picking::ExportTo(dbname) => {
                        let path = export_path(path);
                        self.start_export(sh, engine, &dbname, &path);
                    }
                }
            }
        }
    }

    fn start_export(&mut self, sh: &mut Shared, engine: Engine, dbname: &str, path: &Path) {
        if self.moving.is_some() {
            sh.toast("Wait for the running import or export to finish.", true);
            return;
        }
        let Some(conn) = Conn::new(&sh.layout(), &sh.settings, engine) else {
            sh.toast(format!("{} is not installed.", engine.label()), true);
            return;
        };
        let hint = self
            .browser
            .dbs
            .as_ref()
            .and_then(|l| l.iter().find(|(n, _)| n == dbname).map(|(_, s)| *s))
            .unwrap_or(0);
        let transfer = db::export(&conn, dbname, path, hint);
        self.moving = Some(Moving {
            direction: Direction::Export,
            engine,
            db: dbname.to_string(),
            file: file_name(path),
            transfer,
        });
    }

    fn start_import(&mut self, sh: &mut Shared, engine: Engine, dbname: &str, path: &Path) -> Res<()> {
        if self.moving.is_some() {
            return Err("Wait for the running import or export to finish.".into());
        }
        let conn = Conn::new(&sh.layout(), &sh.settings, engine)
            .ok_or_else(|| format!("{} is not installed.", engine.label()))?;
        let transfer = db::import(&conn, dbname, path);
        self.moving = Some(Moving {
            direction: Direction::Import,
            engine,
            db: dbname.to_string(),
            file: file_name(path),
            transfer,
        });
        Ok(())
    }

    /// Opens a native file dialog on its own thread (never in screenshots).
    fn pick(&mut self, ctx: &egui::Context, sh: &mut Shared, what: Picking) {
        if sh.screenshot {
            return;
        }
        if sh.demo {
            sh.toast("The demo does not open or save files.", false);
            return;
        }
        let task = match &what {
            Picking::ImportFile => Task::spawn(ctx, || {
                rfd::FileDialog::new()
                    .set_title("Import a database dump")
                    .add_filter("SQL dump (.sql, .sql.gz)", &["sql", "gz"])
                    .pick_file()
            }),
            Picking::ExportTo(dbname) => {
                let name = format!("{dbname}-{}.sql.gz", crate::util::stamp_now());
                Task::spawn(ctx, move || {
                    rfd::FileDialog::new()
                        .set_title("Export the database")
                        .set_file_name(name)
                        .add_filter("Compressed SQL (.sql.gz)", &["gz"])
                        .add_filter("Plain SQL (.sql)", &["sql"])
                        .save_file()
                })
            }
        };
        self.picking = Some((what, task));
    }

    // ----------------------------------------------------------------------------------
    // Page
    // ----------------------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let ctx = ui.ctx().clone();
        let installed = Self::installed_engines(ctl);
        if let Some(focus) = sh.take_focus() {
            if let Some(e) = ENGINES.into_iter().find(|e| e.id() == focus || e.component() == focus) {
                if installed.contains(&e) {
                    self.select_engine(e);
                }
            }
        }
        if self.engine.is_none_or(|e| !installed.contains(&e)) {
            self.engine = None;
            if let Some(&e) = installed.first() {
                self.select_engine(e);
            }
        }
        self.poll_tasks(&ctx, sh, ctl);
        let p = pal(ui);

        let running = self.engine.is_some_and(|e| Self::running(ctl, e));
        let usable = running && self.engine.is_some();
        let mut new_db = false;
        let mut import = false;
        let mut users = false;
        widgets::page_header(
            ui,
            "Databases",
            "Browse, create, import, export and back up your local databases.",
            |ui| {
                new_db = widgets::primary_button(ui, &Icon::ADD.with("New database"), usable).clicked();
                import = widgets::ghost_button_enabled(ui, &Icon::IMPORT.with("Import…"), usable).clicked();
                users = widgets::ghost_button_enabled(ui, &Icon::ADMIN.with("Users"), usable).clicked();
            },
        );

        let Some(engine) = self.engine else {
            ui.add_space(20.0);
            widgets::empty_state(
                ui,
                Icon::DATABASE,
                p.udp,
                "No database server is installed",
                "Install MariaDB, MySQL or PostgreSQL on the Components page. It runs on this PC only and starts with an empty server.",
            );
            ui.vertical_centered(|ui| {
                if widgets::primary_button(ui, &Icon::PACKAGE.with("Open Components"), true).clicked() {
                    sh.go("components:mariadb");
                }
            });
            return;
        };
        if new_db {
            self.dialog = Some(Dialog::NewDb { name: String::new(), error: None });
        }
        if import {
            self.dialog = Some(Dialog::Import {
                file: String::new(),
                to_new: true,
                new_name: String::new(),
                existing: self.browser.db.clone().unwrap_or_default(),
                error: None,
            });
        }
        if users {
            self.open_users(&ctx, sh, engine);
        }

        // Engine picker, state and web tools.
        let mut start = false;
        let mut pma = false;
        let mut adminer = false;
        kit::bar(
            ui,
            38.0,
            |ui| {
                if installed.len() > 1 {
                    let labels: Vec<&str> = installed.iter().map(|e| e.label()).collect();
                    let cur = installed.iter().position(|e| *e == engine).unwrap_or(0);
                    if let Some(i) = widgets::segmented(ui, &labels, cur) {
                        self.select_engine(installed[i]);
                    }
                } else {
                    ui.label(RichText::new(engine.label()).font(semibold(16.0)));
                }
                ui.add_space(6.0);
                kit::state_badge(
                    ui,
                    running,
                    ctl.busy.get(engine.id()).map(|s| s.as_str()),
                    &format!("Running · port {}", Self::port(sh, engine)),
                );
            },
            |ui| {
                let has_pma = ctl.plan.phpmyadmin.is_some() && engine != Engine::Postgres;
                let has_adminer = ctl.plan.adminer.is_some();
                if has_adminer {
                    adminer = widgets::small_button_enabled(ui, &Icon::GLOBE.with("Adminer"), running)
                        .on_hover_text("Open the selected database in Adminer")
                        .clicked();
                }
                if has_pma {
                    pma = widgets::small_button_enabled(ui, &Icon::GLOBE.with("phpMyAdmin"), running)
                        .on_hover_text("Open the selected database in phpMyAdmin")
                        .clicked();
                }
            },
        );
        if pma || adminer {
            self.open_web_tool(sh, ctl, engine, pma);
        }
        let engine = self.engine.unwrap_or(engine);
        let running = Self::running(ctl, engine);

        // Reload when the server comes up; forget everything when it stops.
        if running && !self.was_running {
            self.reset_engine_data();
        }
        self.was_running = running;
        if !running {
            ui.add_space(10.0);
            let busy = ctl.busy.get(engine.id()).cloned();
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 160.0).max(200.0));
                        ui.label(RichText::new(format!("{} is not running", engine.label())).font(semibold(16.0)));
                        widgets::para(
                            ui,
                            &format!(
                                "Start it to see its databases. It listens on 127.0.0.1, port {}, so only this PC can reach it.",
                                Self::port(sh, engine)
                            ),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = busy.as_deref().map(|b| format!("{b}…")).unwrap_or_else(|| "Start".into());
                        start = widgets::primary_button(ui, &label, busy.is_none()).clicked();
                        if widgets::ghost_button(ui, "Open log").clicked() {
                            sh.go(format!("logs:{}", engine.id()));
                        }
                    });
                });
            });
            if start {
                ctl.start(&[engine.id().to_string()]);
            }
            return;
        }

        if self.browser.dbs.is_none() && self.browser.dbs_task.is_none() && self.browser.dbs_error.is_none() {
            self.load_databases(&ctx, sh, engine);
        }

        ui.add_space(4.0);
        // Views.
        let mut switch = None;
        kit::bar(
            ui,
            38.0,
            |ui| {
                let labels: Vec<&str> = VIEWS.iter().map(|v| v.1).collect();
                let cur = VIEWS.iter().position(|v| v.0 == self.view).unwrap_or(0);
                if let Some(i) = widgets::segmented(ui, &labels, cur) {
                    switch = Some(VIEWS[i].0);
                }
            },
            |ui| {
                if let Some(a) = &self.action {
                    ui.label(RichText::new(format!("{}…", a.label)).color(p.muted));
                    ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                }
            },
        );
        if let Some(v) = switch {
            self.view = v;
        }
        if let Some(m) = &self.moving {
            ui.add_space(6.0);
            if moving_card(ui, m) {
                m.transfer.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        ui.add_space(8.0);
        match self.view {
            View::Browse => self.browse_ui(ui, sh, ctl, engine),
            View::Sql => self.sql_ui(ui, sh, engine),
            View::Backups => self.backups_ui(ui, sh, engine),
            View::Access => self.access_ui(ui, sh, ctl, engine),
        }
    }

    /// Opens a dialog by name, for `--demo --view db-new` (screenshots and review).
    pub fn open_view(&mut self, sub: &str) {
        self.dialog = match sub {
            "new" => Some(Dialog::NewDb { name: String::new(), error: None }),
            "delete" => Some(Dialog::DeleteDb { name: "shop".into(), typed: String::new() }),
            "import" => Some(Dialog::Import {
                file: String::new(),
                to_new: true,
                new_name: String::new(),
                existing: String::new(),
                error: None,
            }),
            "users" => Some(Dialog::Users(dialogs::UsersForm::default())),
            "password" => Some(Dialog::Password { new: String::new(), again: String::new(), error: None }),
            _ => None,
        };
    }

    fn open_users(&mut self, ctx: &egui::Context, sh: &Shared, engine: Engine) {
        self.dialog = Some(Dialog::Users(dialogs::UsersForm::default()));
        self.load_users(ctx, sh, engine);
    }

    fn open_web_tool(&mut self, sh: &mut Shared, ctl: &Controller, engine: Engine, phpmyadmin: bool) {
        let http = sh.settings.ports.http;
        let url = web_tool_url(http, engine, phpmyadmin, self.browser.db.as_deref());
        if sh.demo {
            sh.toast(format!("The demo would open {url}"), false);
            return;
        }
        let web = sh.settings.web_server.id();
        if !ctl.is_running(web) {
            sh.toast(
                format!("Start {} first: the database tools run on the local web server.", sh.settings.web_server.label()),
                true,
            );
            return;
        }
        kit::open_url(sh, &url);
    }

    // ----------------------------------------------------------------------------------
    // Browse
    // ----------------------------------------------------------------------------------

    fn browse_ui(&mut self, ui: &mut Ui, sh: &mut Shared, _ctl: &mut Controller, engine: Engine) {
        let ctx = ui.ctx().clone();
        let area = ui.available_rect_before_wrap();
        let gap = 12.0;
        let w1 = (area.width() * 0.22).clamp(220.0, 290.0);
        let w2 = (area.width() * 0.22).clamp(220.0, 290.0);
        let h = (area.height() - 4.0).max(200.0);
        let r1 = Rect::from_min_size(area.min, vec2(w1, h));
        let r2 = Rect::from_min_size(pos2(r1.right() + gap, area.top()), vec2(w2, h));
        let r3 = Rect::from_min_max(pos2(r2.right() + gap, area.top()), pos2(area.right(), area.top() + h));
        let mut pick_db = None;
        let mut pick_table = None;
        kit::pane(ui, r1, 6, |ui| pick_db = self.databases_pane(ui, sh, engine));
        let mut export = false;
        let mut delete = false;
        kit::pane(ui, r2, 6, |ui| {
            let r = self.tables_pane(ui, sh, engine);
            pick_table = r.0;
            export = r.1;
            delete = r.2;
        });
        let mut page_to = None;
        kit::pane(ui, r3, 6, |ui| page_to = self.rows_pane(ui, sh));
        ui.allocate_rect(area, Sense::hover());

        if let Some(d) = pick_db {
            if self.browser.db.as_deref() != Some(d.as_str()) {
                self.browser.db = Some(d.clone());
                self.load_tables(&ctx, sh, engine, &d);
            }
        }
        if let Some(t) = pick_table {
            if self.browser.table.as_deref() != Some(t.as_str()) {
                self.browser.table = Some(t);
                self.browser.page = 0;
                self.browser.rows = None;
                self.load_rows(&ctx, sh, engine);
            }
        }
        if let Some(page) = page_to {
            self.browser.page = page;
            self.load_rows(&ctx, sh, engine);
        }
        if export {
            if let Some(d) = self.browser.db.clone() {
                self.pick(&ctx, sh, Picking::ExportTo(d));
            }
        }
        if delete {
            if let Some(d) = self.browser.db.clone() {
                self.dialog = Some(Dialog::DeleteDb { name: d, typed: String::new() });
            }
        }
    }

    fn databases_pane(&mut self, ui: &mut Ui, sh: &mut Shared, engine: Engine) -> Option<String> {
        let p = pal(ui);
        let mut picked = None;
        let mut retry = false;
        kit::bar(
            ui,
            34.0,
            |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("Databases").font(semibold(14.0)));
                if let Some(l) = &self.browser.dbs {
                    ui.label(RichText::new(l.len().to_string()).color(p.faint));
                }
            },
            |ui| {
                retry = widgets::icon_button(ui, Icon::REFRESH, "Reload the list").clicked();
            },
        );
        widgets::divider(ui);
        if retry {
            let ctx = ui.ctx().clone();
            self.load_databases(&ctx, sh, engine);
        }
        if let Some(e) = &self.browser.dbs_error {
            ui.add_space(8.0);
            kit::error_line(ui, e);
            return None;
        }
        let Some(list) = &self.browser.dbs else {
            widgets::busy_state(ui, "Loading…", "");
            return None;
        };
        let shown: Vec<&(String, u64)> = list.iter().filter(|(n, _)| matches(n, &sh.search)).collect();
        if shown.is_empty() {
            ui.add_space(10.0);
            widgets::para(ui, if list.is_empty() { "No databases yet." } else { "No database matches the search." });
            return None;
        }
        let system = engine.system_databases();
        egui::ScrollArea::vertical()
            .id_salt("db-list")
            .auto_shrink([false, false])
            .show_rows(ui, LIST_ROW_H, shown.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (name, size) in &shown[range] {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LIST_ROW_H), Sense::click());
                    let sel = self.browser.db.as_deref() == Some(name.as_str());
                    widgets::row_background(ui, rect, sel, resp.hovered(), widgets::RowTint::None);
                    let is_sys = system.contains(&name.as_str());
                    let inner = rect.shrink2(vec2(10.0, 0.0));
                    let size_w = 64.0;
                    let mut right = inner.right() - size_w;
                    widgets::text_in_right(
                        ui,
                        Rect::from_min_max(pos2(right, inner.top()), inner.max),
                        &fmt_bytes(*size),
                        regular(12.0),
                        p.faint,
                    );
                    let mut left = inner.left();
                    if is_sys {
                        // A small lock in front of protected system databases.
                        let glyph = Icon::LOCK.glyph();
                        let mark = if glyph.is_empty() { "•" } else { glyph };
                        ui.painter().text(
                            pos2(left + 7.0, inner.center().y),
                            egui::Align2::CENTER_CENTER,
                            mark,
                            regular(12.0),
                            p.faint,
                        );
                        left += 20.0;
                    }
                    right -= 4.0;
                    let name_rect = Rect::from_min_max(pos2(left, inner.top()), pos2(right - 6.0, inner.bottom()));
                    widgets::text_in(
                        ui,
                        name_rect,
                        name,
                        if sel { semibold(13.5) } else { regular(13.5) },
                        if is_sys { p.muted } else { p.text },
                    );
                    let resp = if is_sys {
                        resp.on_hover_text("A system database: it can be browsed but not deleted.")
                    } else {
                        resp
                    };
                    if resp.clicked() {
                        picked = Some(name.clone());
                    }
                }
            });
        picked
    }

    /// Returns (table picked, export clicked, delete clicked).
    fn tables_pane(&mut self, ui: &mut Ui, sh: &mut Shared, engine: Engine) -> (Option<String>, bool, bool) {
        let p = pal(ui);
        let mut picked = None;
        let (mut export, mut delete) = (false, false);
        let Some(db) = self.browser.db.clone() else {
            widgets::empty_state(ui, Icon::DATABASE, p.muted, "No database selected", "Pick a database on the left.");
            return (None, false, false);
        };
        let system = engine.system_databases().contains(&db.as_str());
        let busy = self.moving.is_some();
        kit::bar(
            ui,
            34.0,
            |ui| {
                ui.add_space(6.0);
                let w = ui.available_width() - 76.0;
                let (r, _) = ui.allocate_exact_size(vec2(w.max(40.0), 24.0), Sense::hover());
                widgets::text_in(ui, r, &db, semibold(14.0), p.text);
            },
            |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if !system {
                    delete = widgets::icon_button(ui, Icon::DELETE, "Delete this database…").clicked();
                }
                export = ui
                    .add_enabled_ui(!busy, |ui| widgets::icon_button(ui, Icon::EXPORT, "Export to a .sql or .sql.gz file…"))
                    .inner
                    .clicked();
            },
        );
        widgets::divider(ui);
        if let Some(e) = &self.browser.tables_error {
            ui.add_space(8.0);
            kit::error_line(ui, e);
            return (None, export, delete);
        }
        let Some(list) = &self.browser.tables else {
            widgets::busy_state(ui, "Loading…", "");
            return (None, export, delete);
        };
        let shown: Vec<&(String, u64)> = list.iter().filter(|(n, _)| matches(n, &sh.search)).collect();
        if shown.is_empty() {
            ui.add_space(10.0);
            widgets::para(
                ui,
                if list.is_empty() {
                    "This database has no tables. Import a dump or create tables with Run SQL."
                } else {
                    "No table matches the search."
                },
            );
            return (None, export, delete);
        }
        egui::ScrollArea::vertical()
            .id_salt(("table-list", &db))
            .auto_shrink([false, false])
            .show_rows(ui, LIST_ROW_H, shown.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (name, rows) in &shown[range] {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LIST_ROW_H), Sense::click());
                    let sel = self.browser.table.as_deref() == Some(name.as_str());
                    widgets::row_background(ui, rect, sel, resp.hovered(), widgets::RowTint::None);
                    let inner = rect.shrink2(vec2(10.0, 0.0));
                    let count_w = 70.0;
                    widgets::text_in_right(
                        ui,
                        Rect::from_min_max(pos2(inner.right() - count_w, inner.top()), inner.max),
                        &format!("{} rows", group_digits(*rows)),
                        regular(12.0),
                        p.faint,
                    );
                    let cut = widgets::text_in(
                        ui,
                        Rect::from_min_max(inner.min, pos2(inner.right() - count_w - 6.0, inner.bottom())),
                        name,
                        if sel { semibold(13.5) } else { regular(13.5) },
                        p.text,
                    );
                    let resp = if cut { resp.on_hover_text(name.as_str()) } else { resp };
                    if resp.clicked() {
                        picked = Some(name.clone());
                    }
                }
            });
        (picked, export, delete)
    }

    /// Returns the page to load when Previous / Next was clicked.
    fn rows_pane(&mut self, ui: &mut Ui, sh: &mut Shared) -> Option<u32> {
        let p = pal(ui);
        let Some(table) = self.browser.table.clone() else {
            let text = if self.browser.db.is_some() {
                "Pick a table to see its rows, 100 at a time."
            } else {
                "Pick a database, then a table."
            };
            widgets::empty_state(ui, Icon::LIST, p.muted, "No table selected", text);
            return None;
        };
        let page = self.browser.page;
        let count = self.browser.rows.as_ref().map(|t| t.rows.len()).unwrap_or(0) as u32;
        let loading = self.browser.rows_task.is_some();
        let mut to = None;
        kit::bar(
            ui,
            34.0,
            |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(&table).font(semibold(14.0)));
                let text = if count == 0 {
                    if page == 0 { "no rows".to_string() } else { "no more rows".to_string() }
                } else {
                    format!(
                        "rows {} – {}",
                        group_digits((page * PAGE_ROWS + 1) as u64),
                        group_digits((page * PAGE_ROWS + count) as u64)
                    )
                };
                if !loading {
                    ui.label(RichText::new(text).color(p.faint));
                }
            },
            |ui| {
                if widgets::small_button_enabled(ui, "Next ›", !loading && count == PAGE_ROWS).clicked() {
                    to = Some(page + 1);
                }
                if widgets::small_button_enabled(ui, "‹ Previous", !loading && page > 0).clicked() {
                    to = Some(page.saturating_sub(1));
                }
                if loading {
                    ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                }
            },
        );
        widgets::divider(ui);
        if let Some(e) = &self.browser.rows_error {
            ui.add_space(8.0);
            kit::error_line(ui, e);
            return to;
        }
        match &self.browser.rows {
            None => widgets::busy_state(ui, "Loading rows…", ""),
            Some(t) if t.columns.is_empty() || t.rows.is_empty() => {
                ui.add_space(10.0);
                widgets::para(ui, if page == 0 { "This table is empty." } else { "There are no more rows." });
            }
            Some(t) => {
                grid::show(ui, &format!("rows-{table}-{page}"), t, &self.browser.widths, &self.browser.numeric, &sh.search);
            }
        }
        to
    }

    // ----------------------------------------------------------------------------------
    // Run SQL
    // ----------------------------------------------------------------------------------

    fn sql_ui(&mut self, ui: &mut Ui, sh: &mut Shared, engine: Engine) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        let dbs: Vec<String> = self.browser.dbs.as_ref().map(|l| l.iter().map(|(n, _)| n.clone()).collect()).unwrap_or_default();
        let mut run = false;
        let mut chosen = None;
        let busy = self.sql_task.is_some();
        let can_run = !busy && !self.sql.trim().is_empty();
        let current = self.browser.db.clone();
        widgets::card(ui, |ui| {
            kit::bar(
                ui,
                32.0,
                |ui| {
                    ui.label(RichText::new("Database").color(p.muted));
                    egui::ComboBox::from_id_salt("sql-db")
                        .selected_text(current.clone().unwrap_or_else(|| "(none)".into()))
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            for d in &dbs {
                                if ui.selectable_label(current.as_deref() == Some(d.as_str()), d).clicked() {
                                    chosen = Some(d.clone());
                                }
                            }
                        });
                },
                |ui| {
                    run = widgets::primary_button(ui, &Icon::PLAY.with("Run"), can_run)
                        .on_hover_text("Ctrl+Enter")
                        .clicked();
                    if busy {
                        ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    }
                },
            );
            ui.add_space(6.0);
            let edit = egui::TextEdit::multiline(&mut self.sql)
                .code_editor()
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .hint_text("SELECT * FROM users WHERE id < 10");
            let r = ui.add(edit);
            if r.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter)) {
                run = true;
            }
            ui.label(
                RichText::new("Runs one statement on the selected database, as the administrator. Changes cannot be undone.")
                    .size(12.0)
                    .color(p.faint),
            );
        });
        if let Some(d) = chosen {
            self.browser.db = Some(d.clone());
            self.load_tables(&ctx, sh, engine, &d);
        }
        if run && !busy && !self.sql.trim().is_empty() {
            let sql = self.sql.clone();
            let dbname = self.browser.db.clone();
            self.sql_task = Some(if sh.demo {
                Task::ready(Ok(demo::rows("products")))
            } else {
                Self::spawn(&ctx, sh, engine, move |c| c.query(dbname.as_deref(), &sql))
            });
        }
        ui.add_space(10.0);
        let area = ui.available_rect_before_wrap();
        let rect = Rect::from_min_size(area.min, vec2(area.width(), (area.height() - 4.0).max(120.0)));
        let result = &self.sql_result;
        let (widths, numeric) = (&self.sql_widths, &self.sql_numeric);
        kit::pane(ui, rect, 6, |ui| match result {
            None => widgets::empty_state(ui, Icon::CODE, p.muted, "No result yet", "Write a statement above and press Run."),
            Some(Err(e)) => {
                ui.add_space(6.0);
                kit::error_line(ui, e);
            }
            Some(Ok(t)) if t.columns.is_empty() => {
                widgets::empty_state(ui, Icon::DONE, p.accent, "Done", "The statement ran. It returned no rows.");
            }
            Some(Ok(t)) => {
                kit::bar(ui, 28.0, |ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("{} rows", group_digits(t.rows.len() as u64))).color(p.faint));
                }, |_| {});
                grid::show(ui, "sql", t, widths, numeric, "");
            }
        });
        ui.allocate_rect(rect, Sense::hover());
    }

    // ----------------------------------------------------------------------------------
    // Backups
    // ----------------------------------------------------------------------------------

    fn backups_ui(&mut self, ui: &mut Ui, sh: &mut Shared, engine: Engine) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        if self.backups.is_none() && self.backups_task.is_none() {
            self.load_backups(&ctx, sh, engine);
        }
        let mut changed = false;
        let mut flip = false;
        let mut now = false;
        let mut open = false;
        let enabled = sh.settings.backups.enabled;
        egui::ScrollArea::vertical().id_salt("backups").auto_shrink([false, false]).show(ui, |ui| {
            kit::titled_card(
                ui,
                Icon::CLOCK,
                p.info,
                "Automatic backups",
                |ui| {
                    flip = widgets::toggle(ui, enabled, true).clicked();
                },
                |ui| {
                    widgets::para(
                        ui,
                        "Every user database of each running server is saved as a compressed .sql.gz file. Backups run while ServeForge is open.",
                    );
                    ui.add_space(6.0);
                    let b = &mut sh.settings.backups;
                    ui.horizontal(|ui| {
                        ui.label("Every");
                        changed |= ui.add(egui::DragValue::new(&mut b.every_hours).range(1..=168).suffix(" h")).changed();
                        ui.add_space(14.0);
                        ui.label("Keep the newest");
                        changed |= ui.add(egui::DragValue::new(&mut b.keep).range(1..=100)).changed();
                        ui.label("per database");
                    });
                    let last = if b.last_run > 0 {
                        format!(
                            "Last automatic backup: {} ago.",
                            crate::util::fmt_duration(crate::sys::now_unix() - b.last_run)
                        )
                    } else {
                        "No automatic backup has run yet.".into()
                    };
                    ui.label(RichText::new(last).size(12.5).color(p.faint));
                },
            );
            ui.add_space(10.0);
            let busy = self.action.is_some();
            kit::titled_card(
                ui,
                Icon::SAVE,
                p.accent,
                &format!("{} backups", engine.label()),
                |ui| {
                    now = widgets::primary_button(ui, "Back up now", !busy).clicked();
                    open = widgets::ghost_button(ui, &Icon::FOLDER_OPEN.with("Open folder")).clicked();
                },
                |ui| {
                    let dir = db::backup_dir(&sh.layout(), engine);
                    ui.label(RichText::new(dir.display().to_string()).size(12.5).color(p.faint));
                    ui.add_space(6.0);
                    match &self.backups {
                        None => {
                            ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                        }
                        Some(list) if list.is_empty() => widgets::para(ui, "No backups yet. “Back up now” makes the first one."),
                        Some(list) => {
                            let mut restore = None;
                            for f in list.iter().take(60) {
                                if backup_row(ui, f) {
                                    restore = Some(f.clone());
                                }
                            }
                            if list.len() > 60 {
                                ui.label(RichText::new(format!("And {} older files in the folder.", list.len() - 60)).color(p.faint));
                            }
                            if let Some(f) = restore {
                                let mut name = f.db.clone().unwrap_or_else(|| db_name_from_file(&f.name));
                                if engine == Engine::Postgres
                                    && self.browser.dbs.as_ref().is_some_and(|l| l.iter().any(|(n, _)| *n == name))
                                {
                                    name = format!("{name}_restored");
                                }
                                self.dialog = Some(Dialog::Restore { file: f, db: name, error: None });
                            }
                        }
                    }
                },
            );
        });
        if flip {
            sh.settings.backups.enabled = !enabled;
            changed = true;
        }
        if changed {
            sh.touch_settings();
        }
        if open {
            let dir = db::backup_dir(&sh.layout(), engine);
            if sh.demo {
                sh.toast("The demo does not open folders.", false);
            } else if let Err(e) = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| crate::sys::open_folder(&dir)) {
                sh.toast(e, true);
            }
        }
        if now {
            let layout = sh.layout();
            let keep = sh.settings.backups.keep;
            let stamp = crate::util::stamp_now();
            self.act(&ctx, sh, engine, "Backup", After::Backups, move |c| {
                let (files, failed) = db::backup_all(&layout, c, keep, &stamp)?;
                if !failed.is_empty() {
                    return Err(format!("{} (Databases backed up: {})", failed.join("\n"), files.len()));
                }
                Ok(match files.len() {
                    0 => "There are no user databases to back up.".to_string(),
                    1 => "Backed up 1 database.".to_string(),
                    n => format!("Backed up {n} databases."),
                })
            });
        }
    }

    // ----------------------------------------------------------------------------------
    // Password and users
    // ----------------------------------------------------------------------------------

    fn access_ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller, engine: Engine) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        let (account, has_password) = match engine {
            Engine::Postgres => ("postgres", !sh.settings.pg_password.is_empty()),
            _ => ("root", !sh.settings.db_root_password.is_empty()),
        };
        let mut change = false;
        let mut users = false;
        let mut auto_changed = false;
        egui::ScrollArea::vertical().id_salt("access").auto_shrink([false, false]).show(ui, |ui| {
            kit::titled_card(
                ui,
                Icon::KEY,
                p.warn,
                "Administrator password",
                |ui| {
                    change = widgets::ghost_button(ui, if has_password { "Change password…" } else { "Set a password…" }).clicked();
                },
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Account").color(p.muted));
                        ui.label(RichText::new(account).font(semibold(14.0)));
                        ui.add_space(8.0);
                        if has_password {
                            widgets::badge(ui, "Password set", p.accent);
                        } else {
                            widgets::badge(ui, "No password", p.warn);
                        }
                    });
                    ui.add_space(2.0);
                    let text = match (engine, has_password) {
                        (Engine::Postgres, false) => "PostgreSQL trusts connections from this PC (127.0.0.1), so no password is needed. Set one if your projects expect it.",
                        (_, false) => "Like most local stacks, root has no password and only accepts connections from this PC (127.0.0.1). Set one if your projects expect it.",
                        (_, true) => "ServeForge keeps the password encrypted for your Windows account (DPAPI): other users of this PC cannot read it from the settings file.",
                    };
                    widgets::para(ui, text);
                },
            );
            ui.add_space(10.0);
            kit::titled_card(
                ui,
                Icon::GLOBE,
                p.info,
                "Sign in to phpMyAdmin and Adminer automatically",
                |ui| {
                    let on = sh.settings.db_auto_login;
                    if widgets::toggle(ui, on, true).clicked() {
                        sh.settings.db_auto_login = !on;
                        auto_changed = true;
                    }
                },
                |ui| {
                    widgets::para(
                        ui,
                        "The tools open straight into your databases with the administrator account. Turn it off to see their login form instead. They only answer on this PC.",
                    );
                },
            );
            ui.add_space(10.0);
            kit::titled_card(
                ui,
                Icon::ADMIN,
                p.udp,
                "Users",
                |ui| {
                    users = widgets::ghost_button(ui, "Manage users…").clicked();
                },
                |ui| {
                    widgets::para(
                        ui,
                        "Give a project its own login with rights on one database, as on a real server. The administrator and system accounts are protected.",
                    );
                },
            );
        });
        if change {
            self.dialog = Some(Dialog::Password { new: String::new(), again: String::new(), error: None });
        }
        if users {
            self.open_users(&ctx, sh, engine);
        }
        if auto_changed {
            sh.touch_settings();
            ctl.apply_changes(&sh.settings);
        }
    }

    /// Modal dialogs; called every frame after the page.
    /// Whether an import or export is running.
    pub fn is_moving(&self) -> bool {
        self.moving.is_some()
    }

    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        // Also while another page is open: a changed password must be stored
        // before the settings are saved again.
        self.poll_tasks(ctx, sh, ctl);
        if let Some(engine) = self.engine {
            self.dialogs_ui(ctx, sh, engine);
        }
    }
}

// --------------------------------------------------------------------------------------
// Pieces
// --------------------------------------------------------------------------------------

/// The card of a running import or export. Returns true on Cancel.
fn moving_card(ui: &mut Ui, m: &Moving) -> bool {
    let p = pal(ui);
    let mut cancel = false;
    widgets::card(ui, |ui| {
        let title = match m.direction {
            Direction::Import => format!("Importing {} into {}", m.file, m.db),
            Direction::Export => format!("Exporting {} to {}", m.db, m.file),
        };
        ui.label(RichText::new(title).font(semibold(14.0)));
        let frac = m.transfer.fraction();
        let done = m.transfer.done.load(std::sync::atomic::Ordering::Relaxed);
        kit::bar(
            ui,
            28.0,
            |ui| {
                let w = (ui.available_width() - 260.0).max(120.0);
                ui.add(
                    egui::ProgressBar::new(frac.unwrap_or(0.0))
                        .desired_width(w)
                        .desired_height(8.0)
                        .fill(p.accent)
                        .animate(frac.is_none()),
                );
                let text = match frac {
                    Some(f) => format!("{:.0} %  ·  {}", f * 100.0, fmt_bytes(done)),
                    None => fmt_bytes(done),
                };
                ui.label(RichText::new(text).size(12.5).color(p.muted));
            },
            |ui| {
                cancel = widgets::small_button(ui, "Cancel").clicked();
            },
        );
    });
    cancel
}

/// One backup file. Returns true when Restore was clicked.
fn backup_row(ui: &mut Ui, f: &BackupFile) -> bool {
    let p = pal(ui);
    let mut restore = false;
    kit::bar(
        ui,
        34.0,
        |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(180.0, 24.0), Sense::hover());
            widgets::text_in(ui, r, f.db.as_deref().unwrap_or(&f.name), semibold(13.5), p.text);
            let (r, _) = ui.allocate_exact_size(vec2(150.0, 24.0), Sense::hover());
            widgets::text_in(ui, r, f.when.as_deref().unwrap_or(""), regular(13.0), p.muted);
            let (r, _) = ui.allocate_exact_size(vec2(80.0, 24.0), Sense::hover());
            widgets::text_in(ui, r, &fmt_bytes(f.size), regular(12.5), p.faint);
        },
        |ui| {
            restore = widgets::small_button(ui, "Restore…").clicked();
        },
    );
    restore
}

fn matches(name: &str, search: &str) -> bool {
    let s = search.trim();
    s.is_empty() || name.to_lowercase().contains(&s.to_lowercase())
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

/// The first database that is not a system one (selected when the list loads).
fn first_user_database(engine: Engine, list: &[(String, u64)], demo: bool) -> Option<String> {
    let user = |n: &&(String, u64)| !engine.system_databases().contains(&n.0.as_str());
    if demo {
        if let Some(s) = list.iter().find(|(n, _)| n == "shop") {
            return Some(s.0.clone());
        }
    }
    list.iter().find(user).map(|(n, _)| n.clone())
}

/// "1234567" -> "1,234,567".
pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Where phpMyAdmin or Adminer opens the selected database.
pub fn web_tool_url(http: u16, engine: Engine, phpmyadmin: bool, db: Option<&str>) -> String {
    let host = if http == 80 { "http://localhost".to_string() } else { format!("http://localhost:{http}") };
    let db = db.filter(|d| db::valid_identifier(d).is_ok());
    if phpmyadmin {
        match db {
            Some(d) => format!("{host}/phpmyadmin/index.php?route=/database/structure&db={d}"),
            None => format!("{host}/phpmyadmin/"),
        }
    } else {
        // Adminer signs in by itself; ServeForge's wrapper then opens `db`.
        let pg = if engine == Engine::Postgres { "pg" } else { "" };
        match (db, pg.is_empty()) {
            (Some(d), true) => format!("{host}/adminer/?db={d}"),
            (Some(d), false) => format!("{host}/adminer/?pg&db={d}"),
            (None, true) => format!("{host}/adminer/"),
            (None, false) => format!("{host}/adminer/?pg"),
        }
    }
}

/// A database name suggested by a dump's file name ("shop-20261201-030000.sql.gz" -> "shop").
pub fn db_name_from_file(path: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let lower = name.to_lowercase();
    let mut stem = name;
    for ext in [".sql.gz", ".gz", ".sql"] {
        if lower.ends_with(ext) {
            stem = &name[..name.len() - ext.len()];
            break;
        }
    }
    if let Some((db, _)) = parse_backup_stem(stem) {
        stem = db;
    }
    let mut out: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(63)
        .collect();
    out = out.trim_matches('_').to_string();
    if out.is_empty() {
        "imported".into()
    } else {
        out
    }
}

/// "shop-20261201-030000" -> ("shop", "2026-12-01 03:00").
fn parse_backup_stem(stem: &str) -> Option<(&str, String)> {
    if stem.len() < 17 || !stem.is_char_boundary(stem.len() - 15) {
        return None;
    }
    let (db, stamp) = stem.split_at(stem.len() - 15);
    let db = db.strip_suffix('-')?;
    let b = stamp.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(|c| c.is_ascii_digit());
    if db.is_empty() || !digits(0..8) || b[8] != b'-' || !digits(9..15) {
        return None;
    }
    let when = format!(
        "{}-{}-{} {}:{}",
        &stamp[0..4],
        &stamp[4..6],
        &stamp[6..8],
        &stamp[9..11],
        &stamp[11..13]
    );
    Some((db, when))
}

/// Parses a backup file name made by ServeForge.
pub fn parse_backup_name(name: &str) -> Option<(String, String)> {
    let stem = name.strip_suffix(".sql.gz")?;
    parse_backup_stem(stem).map(|(d, w)| (d.to_string(), w))
}

/// Adds `.sql.gz` when the chosen file name has no dump extension.
pub fn export_path(p: PathBuf) -> PathBuf {
    let lower = p.to_string_lossy().to_lowercase();
    if lower.ends_with(".sql") || lower.ends_with(".sql.gz") {
        p
    } else if lower.ends_with(".gz") {
        PathBuf::from(format!("{}", p.with_extension("sql.gz").display()))
    } else {
        PathBuf::from(format!("{}.sql.gz", p.display()))
    }
}

/// The backup files in a folder, newest first.
fn list_backups(dir: &Path) -> Vec<BackupFile> {
    let mut v: Vec<(std::time::SystemTime, BackupFile)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let lower = name.to_lowercase();
            if !(lower.ends_with(".sql.gz") || lower.ends_with(".sql")) {
                return None;
            }
            let meta = e.metadata().ok()?;
            let parsed = parse_backup_name(&name);
            Some((
                meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                BackupFile {
                    path: e.path(),
                    size: meta.len(),
                    db: parsed.as_ref().map(|p| p.0.clone()),
                    when: parsed.map(|p| p.1),
                    name,
                },
            ))
        })
        .collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.0));
    v.into_iter().map(|x| x.1).collect()
}

fn demo_users(engine: Engine) -> Vec<String> {
    match engine {
        Engine::Postgres => vec!["api_user".into(), "postgres".into()],
        _ => vec![
            "blog@127.0.0.1".into(),
            "blog@localhost".into(),
            "mariadb.sys@localhost".into(),
            "root@127.0.0.1".into(),
            "root@localhost".into(),
            "shop@127.0.0.1".into(),
            "shop@localhost".into(),
        ],
    }
}

fn demo_backups(engine: Engine) -> Vec<BackupFile> {
    let names: &[(&str, u64)] = match engine {
        Engine::Postgres => &[("api-20261205-030000.sql.gz", 1_240_000), ("analytics-20261205-030000.sql.gz", 8_310_000)],
        _ => &[
            ("shop-20261205-030000.sql.gz", 4_120_000),
            ("blog-20261205-030000.sql.gz", 2_930_000),
            ("crm_legacy-20261205-030000.sql.gz", 880_000),
            ("shop-20261204-030000.sql.gz", 4_090_000),
            ("blog-20261204-030000.sql.gz", 2_910_000),
        ],
    };
    names
        .iter()
        .map(|(n, s)| {
            let parsed = parse_backup_name(n);
            BackupFile {
                path: PathBuf::from(n),
                name: n.to_string(),
                size: *s,
                db: parsed.as_ref().map(|p| p.0.clone()),
                when: parsed.map(|p| p.1),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_grouped() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(1234567), "1,234,567");
    }

    #[test]
    fn names_from_files() {
        assert_eq!(db_name_from_file("C:\\dumps\\shop-20261201-030000.sql.gz"), "shop");
        assert_eq!(db_name_from_file("D:/x/My Blog.sql"), "My_Blog");
        assert_eq!(db_name_from_file("crm_legacy.SQL.GZ"), "crm_legacy");
        assert_eq!(db_name_from_file("..sql"), "imported");
        assert!(db::valid_identifier(&db_name_from_file("ä ö ü.sql")).is_ok());
    }

    #[test]
    fn backup_names() {
        assert_eq!(
            parse_backup_name("shop-20261201-030000.sql.gz"),
            Some(("shop".into(), "2026-12-01 03:00".into()))
        );
        assert_eq!(
            parse_backup_name("my-db-20261201-235959.sql.gz"),
            Some(("my-db".into(), "2026-12-01 23:59".into()))
        );
        assert_eq!(parse_backup_name("shop.sql.gz"), None);
        assert_eq!(parse_backup_name("-20261201-030000.sql.gz"), None);
        assert_eq!(parse_backup_name("shop-2026120x-030000.sql.gz"), None);
    }

    #[test]
    fn export_extensions() {
        assert_eq!(export_path(PathBuf::from("a\\shop.sql")), PathBuf::from("a\\shop.sql"));
        assert_eq!(export_path(PathBuf::from("a\\shop.sql.gz")), PathBuf::from("a\\shop.sql.gz"));
        assert_eq!(export_path(PathBuf::from("a\\shop")), PathBuf::from("a\\shop.sql.gz"));
        assert_eq!(export_path(PathBuf::from("a\\shop.gz")), PathBuf::from("a\\shop.sql.gz"));
    }

    #[test]
    fn tool_urls() {
        assert_eq!(web_tool_url(80, Engine::MariaDb, true, None), "http://localhost/phpmyadmin/");
        assert_eq!(
            web_tool_url(8080, Engine::MariaDb, true, Some("shop")),
            "http://localhost:8080/phpmyadmin/index.php?route=/database/structure&db=shop"
        );
        assert_eq!(web_tool_url(80, Engine::Postgres, false, None), "http://localhost/adminer/?pg");
        // Adminer opens the selected database, PostgreSQL included.
        assert_eq!(web_tool_url(80, Engine::MySql, false, Some("shop")), "http://localhost/adminer/?db=shop");
        assert_eq!(web_tool_url(8080, Engine::Postgres, false, Some("shop")), "http://localhost:8080/adminer/?pg&db=shop");
        assert_eq!(web_tool_url(80, Engine::Postgres, false, Some("x&y")), "http://localhost/adminer/?pg");
        assert_eq!(web_tool_url(80, Engine::MariaDb, true, Some("bad name")), "http://localhost/phpmyadmin/");
    }

    #[test]
    fn first_user_db() {
        let l = vec![("information_schema".to_string(), 0), ("blog".to_string(), 1), ("shop".to_string(), 2)];
        assert_eq!(first_user_database(Engine::MariaDb, &l, false), Some("blog".into()));
        assert_eq!(first_user_database(Engine::MariaDb, &l, true), Some("shop".into()));
        assert_eq!(first_user_database(Engine::MariaDb, &l[..1], false), None);
    }
}
