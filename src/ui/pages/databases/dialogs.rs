//! The Databases page's modal dialogs.

use super::{db_name_from_file, After, DatabasesPage, Dialog, Picking};
use crate::db::{self, Engine};
use crate::ui::pages::components::kit;
use crate::ui::shared::Shared;
use crate::ui::theme::{pal, regular, semibold};
use crate::ui::widgets;
use eframe::egui::{self, vec2, RichText, Sense, Ui};
use std::path::PathBuf;

/// The state of the Users dialog.
#[derive(Default)]
pub struct UsersForm {
    pub name: String,
    pub password: String,
    /// Empty = every database.
    pub db: String,
    pub confirm_drop: Option<String>,
    pub error: Option<String>,
}

/// Accounts that are never removed: the administrator and the server's own.
pub fn protected_user(engine: Engine, user: &str) -> bool {
    match engine {
        Engine::Postgres => user == "postgres" || user.starts_with("pg_"),
        _ => {
            let name = user.split_once('@').map(|(n, _)| n).unwrap_or(user);
            name.is_empty()
                || name == "root"
                || name == "PUBLIC"
                || name.starts_with("mariadb.")
                || name.starts_with("mysql.")
        }
    }
}

/// What is wrong with a new database name, if anything.
pub fn new_name_problem(name: &str, existing: &[(String, u64)]) -> Option<String> {
    if let Err(e) = db::valid_identifier(name) {
        return Some(e);
    }
    if existing.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(format!("A database named {name} already exists."));
    }
    None
}

fn enter_pressed(ui: &Ui) -> bool {
    ui.input(|i| i.key_pressed(egui::Key::Enter))
}

impl DatabasesPage {
    pub(super) fn dialogs_ui(&mut self, ctx: &egui::Context, sh: &mut Shared, engine: Engine) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let keep = match &mut dialog {
            Dialog::NewDb { name, error } => self.new_db_dialog(ctx, sh, engine, name, error),
            Dialog::DeleteDb { name, typed } => self.delete_dialog(ctx, sh, engine, name, typed),
            Dialog::Import { file, to_new, new_name, existing, error } => {
                self.import_dialog(ctx, sh, engine, file, to_new, new_name, existing, error)
            }
            Dialog::Users(form) => {
                if self.users.is_none() && self.users_task.is_none() {
                    self.load_users(ctx, sh, engine);
                }
                self.users_dialog(ctx, sh, engine, form)
            }
            Dialog::Restore { file, db, error } => self.restore_dialog(ctx, sh, engine, file, db, error),
            Dialog::Password { new, again, error } => self.password_dialog(ctx, sh, engine, new, again, error),
        };
        // A dialog opened while this one was shown wins.
        if keep && self.dialog.is_none() {
            self.dialog = Some(dialog);
        }
    }

    fn new_db_dialog(
        &mut self,
        ctx: &egui::Context,
        sh: &mut Shared,
        engine: Engine,
        name: &mut String,
        error: &mut Option<String>,
    ) -> bool {
        let mut create = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "db-new", 440.0, |ui| {
            widgets::modal_title(ui, "New database");
            widgets::para(
                ui,
                match engine {
                    Engine::Postgres => "An empty database with UTF-8 encoding.",
                    _ => "An empty database with full Unicode (utf8mb4), so every language and emoji is stored correctly.",
                },
            );
            ui.add_space(10.0);
            kit::label(ui, "Name");
            let r = kit::input(ui, name, 380.0, "my_project", false);
            if !r.has_focus() && name.is_empty() {
                r.request_focus();
            }
            if r.lost_focus() && enter_pressed(ui) {
                create = true;
            }
            ui.label(RichText::new("Letters, digits, _ and -; up to 63 characters.").size(12.0).color(pal(ui).faint));
            if let Some(e) = error {
                kit::error_line(ui, e);
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                create |= widgets::primary_button(ui, "Create", !name.trim().is_empty()).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if cancel || dismissed {
            return false;
        }
        if create {
            let n = name.trim().to_string();
            let existing = self.browser.dbs.clone().unwrap_or_default();
            if let Some(p) = new_name_problem(&n, &existing) {
                *error = Some(p);
                return true;
            }
            let msg = format!("Created the database {n}.");
            self.act(ctx, sh, engine, "Creating the database", After::Databases, move |c| {
                c.create_database(&n).map(|_| msg)
            });
            return false;
        }
        true
    }

    fn delete_dialog(
        &mut self,
        ctx: &egui::Context,
        sh: &mut Shared,
        engine: Engine,
        name: &mut String,
        typed: &mut String,
    ) -> bool {
        let mut delete = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "db-delete", 460.0, |ui| {
            widgets::modal_title(ui, &format!("Delete the database {name}?"));
            widgets::para(
                ui,
                "All its tables and data are deleted at once. This cannot be undone: export it first if you may need it again.",
            );
            ui.add_space(10.0);
            kit::label(ui, &format!("Type {name} to confirm"));
            let r = kit::input(ui, typed, 400.0, name, false);
            if r.lost_focus() && enter_pressed(ui) && typed == name {
                delete = true;
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                delete |= widgets::danger_button(ui, "Delete database", typed == name).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if cancel || dismissed {
            return false;
        }
        if delete && typed == name {
            let n = name.clone();
            let msg = format!("Deleted the database {n}.");
            self.act(ctx, sh, engine, "Deleting the database", After::DatabaseGone(n.clone()), move |c| {
                c.drop_database(&n).map(|_| msg)
            });
            return false;
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn import_dialog(
        &mut self,
        ctx: &egui::Context,
        sh: &mut Shared,
        engine: Engine,
        file: &mut String,
        to_new: &mut bool,
        new_name: &mut String,
        existing: &mut String,
        error: &mut Option<String>,
    ) -> bool {
        let dbs: Vec<String> = self
            .browser
            .dbs
            .as_ref()
            .map(|l| {
                l.iter()
                    .filter(|(n, _)| !engine.system_databases().contains(&n.as_str()))
                    .map(|(n, _)| n.clone())
                    .collect()
            })
            .unwrap_or_default();
        let picking = self.picking.is_some();
        let mut browse = false;
        let mut go = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "db-import", 520.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, "Import a database");
            widgets::para(ui, "Runs a .sql or .sql.gz dump, such as one made by phpMyAdmin, mysqldump, pg_dump or ServeForge's own export.");
            ui.add_space(10.0);
            kit::label(ui, "File");
            ui.horizontal(|ui| {
                let before = file.clone();
                kit::input(ui, file, 360.0, "C:\\dumps\\shop.sql.gz", false);
                if *file != before && (new_name.is_empty() || *new_name == db_name_from_file(&before)) {
                    *new_name = db_name_from_file(file);
                }
                browse = widgets::small_button_enabled(ui, "Browse…", !picking).clicked();
            });
            ui.add_space(8.0);
            kit::label(ui, "Into");
            ui.horizontal(|ui| {
                ui.radio_value(to_new, true, "A new database");
                ui.add_space(10.0);
                ui.add_enabled_ui(!dbs.is_empty(), |ui| ui.radio_value(to_new, false, "An existing database"));
            });
            ui.add_space(2.0);
            if *to_new {
                kit::input(ui, new_name, 300.0, "database name", false);
            } else {
                if existing.is_empty() || !dbs.contains(existing) {
                    *existing = dbs.first().cloned().unwrap_or_default();
                }
                egui::ComboBox::from_id_salt("import-into")
                    .selected_text(existing.clone())
                    .width(300.0)
                    .show_ui(ui, |ui| {
                        for d in &dbs {
                            ui.selectable_value(existing, d.clone(), d);
                        }
                    });
                ui.label(
                    RichText::new("Tables in the dump replace tables with the same name when the dump says so.")
                        .size(12.0)
                        .color(p.faint),
                );
            }
            if let Some(e) = error {
                ui.add_space(4.0);
                kit::error_line(ui, e);
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                go = widgets::primary_button(ui, "Import", !file.trim().is_empty()).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if browse {
            self.pick(ctx, sh, Picking::ImportFile);
        }
        if cancel || dismissed {
            return false;
        }
        if go {
            if sh.demo {
                sh.toast("The demo does not import anything.", false);
                return false;
            }
            let path = PathBuf::from(file.trim().trim_matches('"'));
            let lower = path.to_string_lossy().to_lowercase();
            if !(lower.ends_with(".sql") || lower.ends_with(".sql.gz") || lower.ends_with(".gz")) {
                *error = Some("Pick a .sql or .sql.gz file.".into());
                return true;
            }
            if !path.is_file() {
                *error = Some("That file does not exist.".into());
                return true;
            }
            let target = if *to_new { new_name.trim().to_string() } else { existing.clone() };
            if *to_new {
                let list = self.browser.dbs.clone().unwrap_or_default();
                if let Some(e) = new_name_problem(&target, &list) {
                    *error = Some(e);
                    return true;
                }
            }
            if let Err(e) = self.start_import(sh, engine, &target, &path) {
                *error = Some(e);
                return true;
            }
            return false;
        }
        true
    }

    fn users_dialog(&mut self, ctx: &egui::Context, sh: &mut Shared, engine: Engine, form: &mut UsersForm) -> bool {
        let dbs: Vec<String> = self
            .browser
            .dbs
            .as_ref()
            .map(|l| {
                l.iter()
                    .filter(|(n, _)| !engine.system_databases().contains(&n.as_str()))
                    .map(|(n, _)| n.clone())
                    .collect()
            })
            .unwrap_or_default();
        let users = self.users.clone();
        let loading = self.users_task.is_some();
        let busy = self.action.is_some();
        let mut drop_user = None;
        let mut add = false;
        let mut close = false;
        let dismissed = widgets::modal(ctx, "db-users", 560.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, &format!("{} users", engine.label()));
            widgets::para(ui, "Logins your projects use. Each can have full rights on one database or on all of them.");
            ui.add_space(8.0);
            egui::Frame::new()
                .stroke(egui::Stroke::new(1.0_f32, p.border))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                        match &users {
                            None if loading => {
                                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                            }
                            None => {}
                            Some(Err(e)) => kit::error_line(ui, e),
                            Some(Ok(list)) => {
                                for u in list {
                                    let protected = protected_user(engine, u);
                                    let confirming = form.confirm_drop.as_deref() == Some(u.as_str());
                                    kit::bar(
                                        ui,
                                        32.0,
                                        |ui| {
                                            let (r, _) = ui.allocate_exact_size(vec2(260.0, 24.0), Sense::hover());
                                            widgets::text_in(ui, r, u, regular(14.0), if protected { p.muted } else { p.text });
                                            if protected {
                                                widgets::badge(ui, "protected", p.faint);
                                            }
                                        },
                                        |ui| {
                                            if protected {
                                                return;
                                            }
                                            if confirming {
                                                if widgets::small_button(ui, "Keep").clicked() {
                                                    form.confirm_drop = None;
                                                }
                                                if widgets::small_button_enabled(ui, "Remove for good", !busy).clicked() {
                                                    drop_user = Some(u.clone());
                                                }
                                            } else if widgets::small_button_enabled(ui, "Remove…", !busy).clicked() {
                                                form.confirm_drop = Some(u.clone());
                                            }
                                        },
                                    );
                                }
                            }
                        }
                    });
                });
            ui.add_space(12.0);
            ui.label(RichText::new("Add a user").font(semibold(14.5)));
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    kit::label(ui, "Name");
                    kit::input(ui, &mut form.name, 150.0, "shop", false);
                });
                ui.vertical(|ui| {
                    kit::label(ui, "Password");
                    kit::input(ui, &mut form.password, 150.0, "", true);
                });
                ui.vertical(|ui| {
                    kit::label(ui, "Rights on");
                    let shown = if form.db.is_empty() { "All databases".to_string() } else { form.db.clone() };
                    egui::ComboBox::from_id_salt("user-db").selected_text(shown).width(150.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut form.db, String::new(), "All databases");
                        for d in &dbs {
                            ui.selectable_value(&mut form.db, d.clone(), d);
                        }
                    });
                });
            });
            if engine == Engine::Postgres && !form.db.is_empty() {
                ui.label(RichText::new("The user becomes the owner of that database.").size(12.0).color(p.faint));
            }
            if let Some(e) = &form.error {
                kit::error_line(ui, e);
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                add = widgets::primary_button(ui, "Add user", !busy && !form.name.trim().is_empty()).clicked();
                close = widgets::ghost_button(ui, "Close").clicked();
            });
        });
        if close || dismissed {
            return false;
        }
        if let Some(u) = drop_user {
            form.confirm_drop = None;
            if protected_user(engine, &u) {
                return true;
            }
            let msg = format!("Removed the user {u}.");
            self.act(ctx, sh, engine, "Removing the user", After::Users, move |c| c.drop_user(&u).map(|_| msg));
        }
        if add {
            let name = form.name.trim().to_string();
            form.error = None;
            if let Err(e) = db::valid_identifier(&name) {
                form.error = Some(format!("Name: {e}"));
                return true;
            }
            if protected_user(engine, &name) {
                form.error = Some(format!("{name} is a reserved account name."));
                return true;
            }
            if form.password.is_empty() {
                form.error = Some("Give the user a password.".into());
                return true;
            }
            let (pw, dbn) = (form.password.clone(), form.db.clone());
            let msg = format!(
                "Added the user {name} with rights on {}.",
                if dbn.is_empty() { "all databases".to_string() } else { dbn.clone() }
            );
            self.act(ctx, sh, engine, "Adding the user", After::Users, move |c| {
                c.create_user(&name, &pw, &dbn).map(|_| msg)
            });
        }
        true
    }

    fn restore_dialog(
        &mut self,
        ctx: &egui::Context,
        sh: &mut Shared,
        engine: Engine,
        file: &mut super::BackupFile,
        dbname: &mut String,
        error: &mut Option<String>,
    ) -> bool {
        let mut go = false;
        let mut cancel = false;
        let exists = self.browser.dbs.as_ref().is_some_and(|l| l.iter().any(|(n, _)| n == dbname));
        let dismissed = widgets::modal(ctx, "db-restore", 480.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, "Restore a backup");
            ui.label(RichText::new(&file.name).font(semibold(13.5)).color(p.muted));
            ui.add_space(8.0);
            kit::label(ui, "Into the database");
            kit::input(ui, dbname, 300.0, "database name", false);
            ui.add_space(4.0);
            let text = match (engine, exists) {
                (_, false) => "A new database with this name is created first.",
                (Engine::Postgres, true) => "This database exists. PostgreSQL backups restore cleanly only into a new, empty database: pick another name.",
                (_, true) => "This database exists: every table in the backup replaces the table of the same name. Tables that are not in the backup stay.",
            };
            ui.add(egui::Label::new(RichText::new(text).color(if exists { p.warn } else { p.muted })).wrap());
            if let Some(e) = error {
                kit::error_line(ui, e);
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                let label = if exists { "Restore over it" } else { "Restore" };
                go = if exists {
                    widgets::danger_button(ui, label, !dbname.trim().is_empty()).clicked()
                } else {
                    widgets::primary_button(ui, label, !dbname.trim().is_empty()).clicked()
                };
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if cancel || dismissed {
            return false;
        }
        if go {
            if sh.demo {
                sh.toast("The demo does not restore anything.", false);
                return false;
            }
            let n = dbname.trim().to_string();
            if let Err(e) = db::valid_identifier(&n) {
                *error = Some(e);
                return true;
            }
            if let Err(e) = self.start_import(sh, engine, &n, &file.path.clone()) {
                *error = Some(e);
                return true;
            }
            self.view = super::View::Browse;
            return false;
        }
        true
    }

    fn password_dialog(
        &mut self,
        ctx: &egui::Context,
        sh: &mut Shared,
        engine: Engine,
        new: &mut String,
        again: &mut String,
        error: &mut Option<String>,
    ) -> bool {
        let account = if engine == Engine::Postgres { "postgres" } else { "root" };
        let mut go = false;
        let mut cancel = false;
        let busy = self.action.is_some();
        let dismissed = widgets::modal(ctx, "db-password", 460.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, &format!("Password for {account}"));
            widgets::para(
                ui,
                "The server gets the new password at once. ServeForge stores it encrypted for your Windows account and gives it to phpMyAdmin and Adminer.",
            );
            if engine != Engine::Postgres {
                ui.label(RichText::new("MariaDB and MySQL share this stored password.").size(12.0).color(p.faint));
            }
            ui.add_space(10.0);
            kit::label(ui, "New password");
            kit::input(ui, new, 380.0, "", true);
            ui.add_space(4.0);
            kit::label(ui, "Type it again");
            let r = kit::input(ui, again, 380.0, "", true);
            if r.lost_focus() && enter_pressed(ui) {
                go = true;
            }
            if let Some(e) = error {
                kit::error_line(ui, e);
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                go |= widgets::primary_button(ui, "Change password", !busy && !new.is_empty()).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if cancel || dismissed {
            return false;
        }
        if go {
            if let Some(e) = password_problem(new, again) {
                *error = Some(e);
                return true;
            }
            if let Err(e) = self.change_password(ctx, sh, engine, new.clone()) {
                *error = Some(e);
                return true;
            }
            return false;
        }
        true
    }

    /// Changes the administrator password on the server, then stores it sealed.
    ///
    /// The worker saves the settings file itself as soon as the server took the
    /// new password, so closing ServeForge right then cannot lose it; the page
    /// then updates its own copy of the settings and the tools' configuration.
    pub(super) fn change_password(&mut self, ctx: &egui::Context, sh: &mut Shared, engine: Engine, new: String) -> Result<(), String> {
        if sh.demo {
            sh.toast("The demo does not change any password.", false);
            return Ok(());
        }
        let sealed = crate::sys::seal(&new).map_err(|e| format!("Could not encrypt the password: {e}"))?;
        let app_dir = sh.app_dir.clone();
        let stored = sealed.clone();
        self.act(ctx, sh, engine, "Changing the password", After::Password(engine, sealed), move |c| {
            set_admin_password(c, &new)?;
            let mut s = crate::settings::Settings::load(&app_dir);
            match engine {
                Engine::Postgres => s.pg_password = stored,
                _ => s.db_root_password = stored,
            }
            Ok(match s.save(&app_dir) {
                Ok(()) => "Password changed. phpMyAdmin and Adminer use the new one.".to_string(),
                Err(e) => format!("Password changed. {e}"),
            })
        });
        Ok(())
    }
}

/// Changes the administrator password.
///
/// MariaDB and MySQL have one root account per host (127.0.0.1, ::1,
/// localhost…). All of them change in one client session: once the first one
/// has the new password, a new connection with the old one is refused.
fn set_admin_password(c: &db::Conn, new: &str) -> Result<(), String> {
    if c.engine == Engine::Postgres {
        return c.set_admin_password(new);
    }
    let hosts: Vec<String> = c
        .query(None, "SELECT host FROM mysql.user WHERE user = 'root'")?
        .rows
        .into_iter()
        .filter_map(|r| r.into_iter().next().flatten())
        .collect();
    let sql = root_password_sql(&hosts, new).ok_or("The root account was not found.")?;
    c.exec(None, &sql)
}

/// One statement list that gives the local root accounts the same password.
///
/// Root accounts for other host names (the Windows setup adds one for the PC's
/// name) are left alone: with name resolution off they cannot be used, and
/// MariaDB refuses to change them, which would stop the whole list.
pub fn root_password_sql(hosts: &[String], new: &str) -> Option<String> {
    let local: Vec<&String> = hosts.iter().filter(|h| matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1")).collect();
    (!local.is_empty()).then(|| {
        local
            .iter()
            .map(|h| format!("ALTER USER 'root'@{} IDENTIFIED BY {}", db::my_str(h), db::my_str(new)))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// What is wrong with a new password, if anything.
pub fn password_problem(new: &str, again: &str) -> Option<String> {
    if new.is_empty() {
        Some("Type a password.".into())
    } else if new != again {
        Some("The two passwords are not the same.".into())
    } else if new.contains(['\n', '\r', '\0']) {
        Some("A password cannot contain line breaks.".into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_accounts() {
        assert!(protected_user(Engine::MariaDb, "root@localhost"));
        assert!(protected_user(Engine::MariaDb, "mariadb.sys@localhost"));
        assert!(protected_user(Engine::MySql, "mysql.session@localhost"));
        assert!(!protected_user(Engine::MariaDb, "shop@127.0.0.1"));
        assert!(protected_user(Engine::Postgres, "postgres"));
        assert!(protected_user(Engine::Postgres, "pg_monitor"));
        assert!(!protected_user(Engine::Postgres, "api_user"));
    }

    #[test]
    fn new_names() {
        let list = vec![("Shop".to_string(), 0)];
        assert!(new_name_problem("shop", &list).is_some());
        assert!(new_name_problem("bad name", &list).is_some());
        assert!(new_name_problem("blog", &list).is_none());
    }

    #[test]
    fn root_password_in_one_session() {
        let hosts = vec!["127.0.0.1".to_string(), "my-pc".to_string(), "localhost".to_string()];
        assert_eq!(
            root_password_sql(&hosts, "it's").as_deref(),
            Some("ALTER USER 'root'@'127.0.0.1' IDENTIFIED BY 'it''s'; ALTER USER 'root'@'localhost' IDENTIFIED BY 'it''s'")
        );
        assert_eq!(root_password_sql(&[], "x"), None);
        assert_eq!(root_password_sql(&["my-pc".to_string()], "x"), None);
    }

    #[test]
    fn passwords() {
        assert!(password_problem("", "").is_some());
        assert!(password_problem("a", "b").is_some());
        assert!(password_problem("a\nb", "a\nb").is_some());
        assert!(password_problem("s3cret!", "s3cret!").is_none());
    }
}
