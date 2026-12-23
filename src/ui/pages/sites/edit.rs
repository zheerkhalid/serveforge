//! The "Edit site" dialog: PHP version, web server, document root, HTTPS,
//! extra names, sharing on the local network, and the app port for proxy sites.

use super::new_site::{php_combo, server_choice};
use crate::paths::Layout;
use crate::settings::{Settings, WebServer};
use crate::sites::{Site, SiteOptions, SiteStore};
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{self, RichText, Ui};
use std::net::Ipv4Addr;

pub(super) struct EditSite {
    site: Site,
    php: String,
    server: Option<WebServer>,
    docroot: String,
    https: bool,
    aliases: String,
    share: bool,
    proxy: bool,
    port: String,
    command: String,
    task: Option<Task<Result<String, String>>>,
    error: Option<String>,
}

/// What the dialog asks to save; checked by [`validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub php: String,
    pub server: Option<WebServer>,
    pub docroot: String,
    pub https: bool,
    pub aliases: String,
    pub share: bool,
    pub proxy: bool,
    pub port: String,
    pub command: String,
}

/// Turns the dialog's text into site options, or explains what is wrong.
/// `share_port` is filled in when saving.
pub fn validate(base: &SiteOptions, d: &Draft) -> Result<SiteOptions, String> {
    let mut o = base.clone();
    o.php = d.php.trim().to_string();
    o.server = d.server;
    let root = d.docroot.trim().trim_matches(['/', '\\']).replace('/', "\\");
    if !root.is_empty() && (root.contains(':') || crate::packages::safe_relative(&root).is_none()) {
        return Err("The document root must be a folder inside the site folder, such as public.".into());
    }
    o.docroot = root;
    o.https = d.https;
    let mut aliases = Vec::new();
    for a in d.aliases.split([',', ' ', ';', '\n']).map(|a| a.trim().to_ascii_lowercase()).filter(|a| !a.is_empty()) {
        if !crate::sites::valid_alias(&a) {
            return Err(format!("\"{a}\" is not a host name. Use letters, digits, dots and hyphens (*.name for subdomains)."));
        }
        if !aliases.contains(&a) {
            aliases.push(a);
        }
    }
    o.aliases = aliases;
    if d.proxy {
        let port: u16 = d.port.trim().parse().map_err(|_| "The app port must be a number from 1024 to 65535.".to_string())?;
        if port < 1024 {
            return Err("The app port must be a number from 1024 to 65535.".into());
        }
        o.proxy_port = Some(port);
        o.app_command = d.command.trim().to_string();
    } else {
        o.proxy_port = None;
    }
    if !d.share {
        o.share_port = None;
    }
    Ok(o)
}

/// Saves the options: picks a network port when sharing is new, makes the
/// HTTPS certificate when it is missing. Blocking (port checks, key
/// generation); run it on a thread. Returns a short summary.
/// `base` is what the dialog started from: only the differences are saved.
pub fn save_site(layout: &Layout, settings: &Settings, name: &str, base: &SiteOptions, mut o: SiteOptions, share: bool) -> Result<String, String> {
    let mut notes = Vec::new();
    if share && o.share_port.is_none() {
        let store = SiteStore::load(&layout.sites_file());
        let p = &settings.ports;
        let mut used = crate::scaffold::reserved_ports(settings);
        for (n, s) in &store.sites {
            if n != name {
                used.extend(s.share_port);
                used.extend(s.proxy_port);
            }
        }
        let port = (p.share_base.max(1024)..=65000)
            .find(|port| !used.contains(port) && crate::sys::port_free(*port))
            .ok_or("No free port was found for sharing.")?;
        o.share_port = Some(port);
        notes.push(format!("Shared on port {port}"));
    }
    if o.https {
        let ssl = layout.ssl();
        let crt = ssl.join("sites").join(format!("{name}.crt"));
        let key = ssl.join("sites").join(format!("{name}.key"));
        if !crate::certs::ca_exists(&ssl) || !crt.exists() || !key.exists() {
            if crate::certs::ensure_ca(&ssl)? {
                notes.push("Made the local certificate authority".into());
            }
            crate::certs::issue_site(&ssl, name)?;
            notes.push("made the HTTPS certificate".into());
        }
    }
    SiteStore::update(&layout.sites_file(), |store| {
        store.merge_site(name, base, &o);
        Ok(())
    })?;
    Ok(if notes.is_empty() { "Saved.".into() } else { format!("Saved. {}.", notes.join(", ")) })
}

impl EditSite {
    pub(super) fn new(_sh: &Shared, site: &Site) -> EditSite {
        let o = &site.options;
        EditSite {
            site: site.clone(),
            php: o.php.clone(),
            server: o.server,
            docroot: o.docroot.clone(),
            https: o.https,
            aliases: o.aliases.join(", "),
            share: o.share_port.is_some(),
            proxy: o.proxy_port.is_some(),
            port: o.proxy_port.map(|p| p.to_string()).unwrap_or_else(|| "3000".into()),
            command: if o.app_command.is_empty() { "npm start".into() } else { o.app_command.clone() },
            task: None,
            error: None,
        }
    }

    fn draft(&self) -> Draft {
        Draft {
            php: self.php.clone(),
            server: self.server,
            docroot: self.docroot.clone(),
            https: self.https,
            aliases: self.aliases.clone(),
            share: self.share,
            proxy: self.proxy,
            port: self.port.clone(),
            command: self.command.clone(),
        }
    }

    /// Returns false when the dialog should close.
    pub(super) fn show(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller, lan: &[Ipv4Addr]) -> bool {
        if let Some(r) = task::poll(&mut self.task) {
            match r {
                Ok(msg) => {
                    ctl.apply_changes(&sh.settings);
                    sh.toast(format!("{}: {msg} The web server configuration was updated.", self.site.name), false);
                    return false;
                }
                Err(e) => self.error = Some(e),
            }
        }
        let mut keep = true;
        let busy = self.task.is_some();
        let dismissed = widgets::modal(ctx, "sites-edit", 600.0, |ui| {
            keep = self.form(ui, sh, ctl, lan, busy);
        });
        if dismissed && !busy {
            keep = false;
        }
        keep
    }

    fn form(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller, lan: &[Ipv4Addr], busy: bool) -> bool {
        let p = pal(ui);
        let mut keep = true;
        let domain = format!("{}.{}", self.site.name, sh.settings.domain_mode.tld());
        widgets::modal_title(ui, &format!("Edit {domain}"));
        widgets::para(ui, &self.site.folder.to_string_lossy());
        ui.add_space(12.0);

        egui::ScrollArea::vertical().max_height(ui.ctx().screen_rect().height() - 260.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                if !self.proxy {
                    ui.vertical(|ui| {
                        label(ui, "PHP version");
                        php_combo(ui, "sites-edit-php", &mut self.php, sh, ctl);
                    });
                }
                ui.vertical(|ui| {
                    label(ui, "Web server");
                    server_choice(ui, &mut self.server, sh.settings.web_server);
                });
            });
            ui.add_space(12.0);

            if !self.proxy {
                label(ui, "Document root");
                ui.horizontal(|ui| {
                    widgets::text_box(ui, &mut self.docroot, 220.0, "found automatically");
                    let shown = {
                        let mut s = self.site.clone();
                        s.options.docroot = self.docroot.trim().to_string();
                        s.document_root()
                    };
                    ui.add(egui::Label::new(RichText::new(shown.to_string_lossy()).size(12.5).color(p.muted)).truncate());
                });
                hint(ui, "A folder inside the site folder, such as public. Empty: public, web or the site folder itself, whichever has an index file.");
                ui.add_space(12.0);
            }

            // HTTPS.
            ui.horizontal(|ui| {
                if widgets::toggle(ui, self.https, true).clicked() {
                    self.https = !self.https;
                }
                ui.label(RichText::new("HTTPS").font(semibold(14.0)));
            });
            if self.https {
                hint(ui, "The certificate is made by ServeForge's local certificate authority when you save.");
                if !sh.settings.ca_trusted {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(Icon::WARNING.with("Browsers warn about this site until you trust the local authority.")).size(12.5).color(p.warn));
                        if ui.link(RichText::new("HTTPS settings").size(12.5)).clicked() {
                            sh.go("settings:https");
                            keep = false;
                        }
                    });
                }
            }
            ui.add_space(12.0);

            label(ui, "Other names");
            widgets::text_box(ui, &mut self.aliases, 400.0, &format!("www.{domain}, shop.example"));
            hint(ui, &format!("Extra host names for this site, separated by commas. *.{domain} always works."));
            ui.add_space(12.0);

            // Sharing on the local network.
            ui.horizontal(|ui| {
                if widgets::toggle(ui, self.share, true).clicked() {
                    self.share = !self.share;
                }
                ui.label(RichText::new("Share on the local network").font(semibold(14.0)));
            });
            if self.share {
                let port = self.site.options.share_port;
                match port {
                    Some(port) if !lan.is_empty() => {
                        for ip in lan {
                            let url = format!("http://{ip}:{port}/");
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&url).monospace().color(p.accent));
                                if widgets::small_button(ui, &Icon::COPY.with("Copy")).clicked() {
                                    ui.ctx().copy_text(url.clone());
                                }
                            });
                        }
                    }
                    Some(port) => hint(ui, &format!("Port {port}. No network address was found on this PC.")),
                    None => hint(ui, &format!("A port from {} up is picked when you save.", sh.settings.ports.share_base)),
                }
                widgets::note_card(
                    ui,
                    Icon::SHIELD,
                    p.warn,
                    "Other devices on your network can open this site",
                    "Phones and other computers on the same network reach it at the address above. Windows Firewall may ask whether to allow the web server; ServeForge never changes firewall rules itself.",
                );
            }
            ui.add_space(12.0);

            // A Node (or other) app behind the web server.
            ui.horizontal(|ui| {
                if widgets::toggle(ui, self.proxy, true).clicked() {
                    self.proxy = !self.proxy;
                }
                ui.label(RichText::new("Pass requests to an app").font(semibold(14.0)));
            });
            if self.proxy {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    ui.vertical(|ui| {
                        label(ui, "App port");
                        widgets::text_box(ui, &mut self.port, 70.0, "3000");
                    });
                    ui.vertical(|ui| {
                        label(ui, "Command that starts it");
                        widgets::text_box(ui, &mut self.command, 260.0, "npm start");
                    });
                });
                hint(ui, "For Node.js and other apps with their own server: the site's address goes to this port on 127.0.0.1. Start app runs the command in a terminal.");
            }
        });

        let checked = validate(&self.site.options, &self.draft());
        if let Err(e) = &checked {
            ui.add_space(8.0);
            ui.label(RichText::new(Icon::ERROR.with(e)).size(13.0).color(p.danger));
        }
        if let Some(e) = &self.error {
            ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new(Icon::ERROR.with(e)).size(13.0).color(p.danger)).wrap());
        }
        ui.add_space(16.0);
        let mut save = false;
        widgets::button_row(ui, |ui| {
            save = widgets::primary_button(ui, if busy { "Saving…" } else { "Save" }, checked.is_ok() && !busy).clicked();
            if widgets::ghost_button_enabled(ui, "Cancel", !busy).clicked() {
                keep = false;
            }
            if busy {
                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
            }
        });
        if let (true, Ok(options)) = (save, checked) {
            if sh.demo {
                sh.toast("The demo does not change sites.", false);
                return false;
            }
            self.error = None;
            let layout = ctl.layout().clone();
            let settings = sh.settings.clone();
            let name = self.site.name.clone();
            let share = self.share;
            let base = self.site.options.clone();
            self.task = Some(Task::spawn(ui.ctx(), move || save_site(&layout, &settings, &name, &base, options, share)));
        }
        keep
    }
}

fn label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(semibold(13.5)));
}

fn hint(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(p.muted)).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> Draft {
        Draft {
            php: "8.3".into(),
            server: None,
            docroot: "public/".into(),
            https: false,
            aliases: "www.shop.localhost, Shop.Example ; www.shop.localhost".into(),
            share: false,
            proxy: false,
            port: "3000".into(),
            command: "npm start".into(),
        }
    }

    #[test]
    fn drafts_are_checked() {
        let base = SiteOptions { kind: "laravel".into(), share_port: Some(8100), ..Default::default() };
        let o = validate(&base, &draft()).unwrap();
        assert_eq!(o.docroot, "public");
        assert_eq!(o.aliases, vec!["www.shop.localhost".to_string(), "shop.example".to_string()]);
        assert_eq!(o.share_port, None);
        assert_eq!(o.kind, "laravel");
        let mut d = draft();
        d.docroot = "..\\..\\Windows".into();
        assert!(validate(&base, &d).is_err());
        d.docroot = "C:\\x".into();
        assert!(validate(&base, &d).is_err());
        let mut d = draft();
        d.aliases = "bad name!".into();
        assert!(validate(&base, &d).is_err());
        let mut d = draft();
        d.proxy = true;
        d.port = "80".into();
        assert!(validate(&base, &d).is_err());
        d.port = "5173".into();
        d.share = true;
        let o = validate(&base, &d).unwrap();
        assert_eq!(o.proxy_port, Some(5173));
        assert_eq!(o.share_port, Some(8100));
    }

    #[test]
    fn saving_keeps_what_the_command_line_changed_meanwhile() {
        let root = std::env::temp_dir().join(format!("sf-site-edit2-{}", crate::sys::random_token(8)));
        let layout = Layout::new(&root, root.join("www"));
        // The dialog was opened with these choices.
        let base = SiteOptions { php: "8.3".into(), kind: "php".into(), ..Default::default() };
        // Then "ServeForge.exe site shop php 8.4" ran.
        let mut store = SiteStore::default();
        store.sites.insert("shop".into(), SiteOptions { php: "8.4".into(), ..base.clone() });
        store.save(&layout.sites_file()).unwrap();
        // The dialog saves another document root.
        let ours = SiteOptions { docroot: "public".into(), ..base.clone() };
        save_site(&layout, &Settings::default(), "shop", &base, ours, false).unwrap();
        let saved = &SiteStore::load(&layout.sites_file()).sites["shop"];
        assert_eq!((saved.php.as_str(), saved.docroot.as_str(), saved.kind.as_str()), ("8.4", "public", "php"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saving_picks_a_share_port_and_makes_the_certificate() {
        let root = std::env::temp_dir().join(format!("sf-site-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::new(&root, root.join("www"));
        let mut settings = Settings::default();
        settings.ports.share_base = 38_150;
        let mut store = SiteStore::default();
        store.sites.insert("other".into(), SiteOptions { share_port: Some(38_150), ..Default::default() });
        store.save(&layout.sites_file()).unwrap();
        let o = SiteOptions { https: true, ..Default::default() };
        let msg = save_site(&layout, &settings, "shop", &SiteOptions::default(), o, true).unwrap();
        assert!(msg.contains("Shared on port"));
        let saved = SiteStore::load(&layout.sites_file());
        let port = saved.sites["shop"].share_port.unwrap();
        assert!(port > 38_150);
        assert!(layout.ssl().join("sites").join("shop.crt").exists());
        assert!(crate::certs::ca_exists(&layout.ssl()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
