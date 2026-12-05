//! The mail catcher page: the caught mails on the left, the open mail on the
//! right.
//!
//! The catcher itself is a separate process that writes into the mail folder;
//! this page only reads that folder. A background thread lists it (and checks
//! that the SMTP port answers) every two seconds; opening, deleting and saving
//! also run on threads, so the window never waits for the disk or the network.

use super::bidi;
use super::shared::Shared;
use super::theme::{pal, regular, semibold, Icon};
use super::widgets;
use crate::mail::{self, parse, AttachmentInfo, Detail, Store, Summary};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, Frame, Margin, Rect, RichText, Sense, Stroke,
    Ui,
};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ROW_H: f32 = 58.0;
/// The raw message is shown up to this size; the rest can be saved as .eml.
const RAW_SHOWN: usize = 1 << 20;
/// Attachments with these extensions are never opened directly, only saved.
const RISKY: &[&str] = &[
    "exe", "com", "bat", "cmd", "scr", "pif", "msi", "msp", "ps1", "psm1", "vbs", "vbe", "js",
    "jse", "wsf", "wsh", "hta", "lnk", "reg", "cpl", "jar", "dll", "url", "appx", "msix", "chm",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Text,
    Html,
    Headers,
    Raw,
    Attachments,
}

const TABS: [Tab; 5] = [
    Tab::Text,
    Tab::Html,
    Tab::Headers,
    Tab::Raw,
    Tab::Attachments,
];

/// A mail that has been opened, with what its tabs show prepared once.
struct Open {
    detail: Detail,
    /// The text tab: the plain-text body, or the text of the HTML body.
    text: String,
    text_from_html: bool,
    raw: String,
    raw_cut: bool,
}

impl Open {
    fn new(detail: Detail, raw: &[u8]) -> Open {
        let (text, text_from_html) = match (&detail.text, &detail.html) {
            (Some(t), _) => (t.clone(), false),
            (None, Some(h)) => (parse::html_to_text(h), true),
            _ => (String::new(), false),
        };
        let raw_cut = raw.len() > RAW_SHOWN;
        let raw = String::from_utf8_lossy(&raw[..raw.len().min(RAW_SHOWN)]).to_string();
        Open {
            detail,
            text,
            text_from_html,
            raw,
            raw_cut,
        }
    }
}

/// Results coming back from the background threads.
enum Msg {
    Snapshot { mails: Vec<Summary>, running: bool },
    Opened(String, Option<Box<Open>>),
    Sent(Result<(), String>),
    Toast(String, bool),
}

/// What the polling thread needs; the window keeps it up to date.
struct PollCfg {
    dir: PathBuf,
    smtp_port: u16,
    ctx: Option<egui::Context>,
    /// Look again now instead of at the next tick.
    wake: bool,
}

pub struct MailView {
    demo: bool,
    /// Raw demo mails by id (the demo never touches the disk).
    demo_raw: Vec<(String, Vec<u8>)>,
    mails: Vec<Summary>,
    /// None until the first check.
    running: Option<bool>,
    poll: Option<Arc<Mutex<PollCfg>>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    selected: Option<String>,
    open: Option<Box<Open>>,
    loading: bool,
    tab: Tab,
    search: String,
    sending: bool,
    confirm_delete_all: bool,
}

impl MailView {
    pub fn new(sh: &Shared) -> MailView {
        let (tx, rx) = channel();
        let mut view = MailView {
            demo: sh.demo,
            demo_raw: Vec::new(),
            mails: Vec::new(),
            running: None,
            poll: None,
            tx,
            rx,
            selected: None,
            open: None,
            loading: false,
            tab: Tab::Text,
            search: String::new(),
            sending: false,
            confirm_delete_all: false,
        };
        if sh.demo {
            view.load_demo();
        } else {
            let cfg = Arc::new(Mutex::new(PollCfg {
                dir: sh.layout().mail(),
                smtp_port: sh.settings.ports.smtp,
                ctx: None,
                wake: true,
            }));
            let tx = view.tx.clone();
            let thread_cfg = cfg.clone();
            let started = std::thread::Builder::new()
                .name("mail-poll".into())
                .spawn(move || poll_loop(thread_cfg, tx));
            if started.is_ok() {
                view.poll = Some(cfg);
            }
        }
        view
    }

    /// Number shown next to "Mail" in the side bar (unread mails).
    pub fn badge(&self) -> Option<usize> {
        let n = self.mails.iter().filter(|m| !m.read).count();
        (n > 0).then_some(n)
    }

    fn dir(sh: &Shared) -> PathBuf {
        sh.layout().mail()
    }

    fn wake_poller(&self) {
        if let Some(cfg) = &self.poll {
            if let Ok(mut c) = cfg.lock() {
                c.wake = true;
            }
        }
    }

    fn handle_messages(&mut self, sh: &mut Shared) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Snapshot { mails, running } => {
                    self.mails = mails;
                    self.running = Some(running);
                    if let Some(id) = &self.selected {
                        if !self.mails.iter().any(|m| &m.id == id) {
                            self.selected = None;
                            self.open = None;
                            self.loading = false;
                        }
                    }
                }
                Msg::Opened(id, open) => {
                    if self.selected.as_deref() == Some(id.as_str()) {
                        self.loading = false;
                        if open.is_none() {
                            sh.toast("This mail no longer exists.", true);
                            self.selected = None;
                        }
                        self.set_open(open);
                    }
                }
                Msg::Sent(result) => {
                    self.sending = false;
                    match result {
                        Ok(()) => sh.toast(
                            "Test mail sent. It shows up in the list in a moment.",
                            false,
                        ),
                        Err(e) => sh.toast(format!("The test mail could not be sent: {e}"), true),
                    }
                    self.wake_poller();
                }
                Msg::Toast(text, error) => sh.toast(text, error),
            }
        }
    }

    fn set_open(&mut self, open: Option<Box<Open>>) {
        // Keep the tab when it still makes sense for the new mail.
        if let Some(o) = &open {
            let has = |t: Tab| match t {
                Tab::Html => o.detail.html.is_some(),
                Tab::Attachments => !o.detail.attachments.is_empty(),
                _ => true,
            };
            if !has(self.tab) {
                self.tab = Tab::Text;
            }
        }
        self.open = open;
    }

    // ----------------------------------------------------------------------------------
    // Actions
    // ----------------------------------------------------------------------------------

    fn select(&mut self, id: &str, sh: &Shared) {
        if self.selected.as_deref() == Some(id) {
            return;
        }
        self.selected = Some(id.to_string());
        if let Some(m) = self.mails.iter_mut().find(|m| m.id == id) {
            m.read = true;
        }
        if self.demo {
            let open = self
                .demo_raw
                .iter()
                .find(|(i, _)| i == id)
                .and_then(|(_, raw)| {
                    let summary = self.mails.iter().find(|m| m.id == id)?.clone();
                    let mut d = parse::parse(raw);
                    d.summary = Summary {
                        snippet: d.summary.snippet,
                        ..summary
                    };
                    Some(Box::new(Open::new(d, raw)))
                });
            self.set_open(open);
            return;
        }
        self.loading = true;
        self.open = None;
        let (dir, id, tx) = (Self::dir(sh), id.to_string(), self.tx.clone());
        let ctx = self.poll.as_ref().and_then(|c| c.lock().ok()?.ctx.clone());
        std::thread::spawn(move || {
            let store = Store::new(dir);
            let open = store.get(&id).and_then(|d| {
                let raw = store.raw(&id)?;
                Some(Box::new(Open::new(d, &raw)))
            });
            if open.is_some() {
                store.mark_read(&id, true);
            }
            let _ = tx.send(Msg::Opened(id, open));
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
    }

    fn delete(&mut self, id: &str, sh: &mut Shared) {
        self.mails.retain(|m| m.id != id);
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
            self.open = None;
        }
        if self.demo {
            self.demo_raw.retain(|(i, _)| i != id);
            return;
        }
        let (dir, id, tx) = (Self::dir(sh), id.to_string(), self.tx.clone());
        std::thread::spawn(move || {
            if !Store::new(dir).delete(&id) {
                let _ = tx.send(Msg::Toast("The mail could not be deleted.".into(), true));
            }
        });
        self.wake_poller();
    }

    fn delete_all(&mut self, sh: &mut Shared) {
        let n = self.mails.len();
        self.mails.clear();
        self.selected = None;
        self.open = None;
        if self.demo {
            self.demo_raw.clear();
            sh.toast(format!("Deleted {n} mails."), false);
            return;
        }
        let (dir, tx) = (Self::dir(sh), self.tx.clone());
        std::thread::spawn(move || {
            let n = Store::new(dir).delete_all();
            let text = if n == 1 {
                "Deleted 1 mail.".to_string()
            } else {
                format!("Deleted {n} mails.")
            };
            let _ = tx.send(Msg::Toast(text, false));
        });
        self.wake_poller();
    }

    fn send_test(&mut self, sh: &mut Shared) {
        if self.demo {
            let raw = mail::smtp::test_message(sh.settings.ports.smtp);
            let mut s = parse::parse(&raw).summary;
            s.id = format!("demo-{}", self.demo_raw.len() + 100);
            s.received = crate::sys::now_unix();
            s.envelope_from = "app@example.test".into();
            s.envelope_to = vec!["someone@example.com".into()];
            self.demo_raw.push((s.id.clone(), raw));
            self.mails.insert(0, s);
            sh.toast("Test mail sent.", false);
            return;
        }
        if self.running == Some(false) {
            sh.toast(
                "The mail catcher is not running. Start Mail on the Services page first.",
                true,
            );
            return;
        }
        self.sending = true;
        let (port, tx) = (sh.settings.ports.smtp, self.tx.clone());
        let ctx = self.poll.as_ref().and_then(|c| c.lock().ok()?.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Sent(mail::send_test_mail(port)));
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
    }

    fn open_web(&self, sh: &mut Shared, id: Option<&str>) {
        if self.demo {
            sh.toast("The web viewer is not opened in the demo.", false);
            return;
        }
        if self.running == Some(false) {
            sh.toast(
                "The mail catcher is not running. Start Mail on the Services page first.",
                true,
            );
            return;
        }
        let mut url = format!("http://127.0.0.1:{}/", sh.settings.ports.mail_web);
        if let Some(id) = id {
            url.push_str(&format!("#/{id}"));
        }
        if let Err(e) = crate::sys::open_url(&url) {
            sh.toast(e, true);
        }
    }

    /// Saves an attachment (`index`), or the whole message (`None`) as .eml.
    fn save(&self, sh: &mut Shared, id: &str, index: Option<usize>) {
        if self.demo || sh.screenshot {
            sh.toast("Nothing is saved in the demo.", false);
            return;
        }
        let (dir, id, tx) = (Self::dir(sh), id.to_string(), self.tx.clone());
        std::thread::spawn(move || {
            let store = Store::new(dir);
            let found = match index {
                Some(i) => store
                    .attachment(&id, i)
                    .map(|(info, bytes)| (info.name, bytes)),
                None => store.raw(&id).map(|raw| {
                    let subject = store.summary(&id).map(|s| s.subject).unwrap_or_default();
                    let name = if subject.trim().is_empty() {
                        id.clone()
                    } else {
                        subject
                    };
                    (format!("{}.eml", parse::safe_file_name(&name)), raw)
                }),
            };
            let Some((name, bytes)) = found else {
                let _ = tx.send(Msg::Toast("This mail no longer exists.".into(), true));
                return;
            };
            let Some(path) = rfd::FileDialog::new()
                .set_file_name(parse::safe_file_name(&name))
                .save_file()
            else {
                return;
            };
            let msg = match std::fs::write(&path, &bytes) {
                Ok(()) => Msg::Toast(format!("Saved {}", path.display()), false),
                Err(e) => Msg::Toast(format!("Could not save {}: {e}", path.display()), true),
            };
            let _ = tx.send(msg);
        });
    }

    /// Opens an attachment with its default program (from a temporary copy).
    fn open_attachment(&self, sh: &mut Shared, id: &str, att: &AttachmentInfo) {
        let ext = att
            .name
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if att.name.contains('.') && RISKY.contains(&ext.as_str()) {
            sh.toast(
                format!(
                    "“{}” could run a program, so it is not opened. Save it instead.",
                    att.name
                ),
                true,
            );
            return;
        }
        if self.demo {
            sh.toast("Nothing is opened in the demo.", false);
            return;
        }
        let (dir, id, index, tx) = (Self::dir(sh), id.to_string(), att.index, self.tx.clone());
        std::thread::spawn(move || {
            let Some((info, bytes)) = Store::new(dir).attachment(&id, index) else {
                let _ = tx.send(Msg::Toast("This attachment no longer exists.".into(), true));
                return;
            };
            let folder = std::env::temp_dir().join("ServeForge mail").join(&id);
            let path = folder.join(parse::safe_file_name(&info.name));
            let result = std::fs::create_dir_all(&folder)
                .and_then(|_| std::fs::write(&path, &bytes))
                .map_err(|e| format!("Could not write {}: {e}", path.display()))
                .and_then(|_| crate::sys::open_url(&path.to_string_lossy()));
            if let Err(e) = result {
                let _ = tx.send(Msg::Toast(e, true));
            }
        });
    }

    // ----------------------------------------------------------------------------------
    // Page
    // ----------------------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        if let Some(cfg) = &self.poll {
            if let Ok(mut c) = cfg.lock() {
                let dir = sh.layout().mail();
                if c.dir != dir || c.smtp_port != sh.settings.ports.smtp {
                    c.dir = dir;
                    c.smtp_port = sh.settings.ports.smtp;
                    c.wake = true;
                }
                if c.ctx.is_none() {
                    c.ctx = Some(ui.ctx().clone());
                }
            }
        }
        self.handle_messages(sh);
        // A screenshot of the demo shows an open mail.
        if self.demo && sh.screenshot && self.selected.is_none() {
            if let Some(id) = self.mails.first().map(|m| m.id.clone()) {
                self.select(&id, sh);
            }
        }
        let p = pal(ui);
        let smtp = sh.settings.ports.smtp;

        let mut send = false;
        let mut web = false;
        let mut delete_all = false;
        widgets::page_header(
            ui,
            "Mail",
            "Mail your sites send is caught here and never delivered. PHP's mail() is sent here automatically.",
            |ui| {
                delete_all = widgets::danger_button(ui, "Delete all", !self.mails.is_empty()).clicked();
                web = widgets::ghost_button(ui, &Icon::GLOBE.with("Open in browser")).clicked();
                send = widgets::primary_button(
                    ui,
                    if self.sending { "Sending…" } else { "Send a test mail" },
                    !self.sending,
                )
                .clicked();
            },
        );
        if send {
            self.send_test(sh);
        }
        if web {
            self.open_web(sh, None);
        }
        if delete_all {
            self.confirm_delete_all = true;
        }

        // Status and how other programs connect.
        ui.horizontal(|ui| {
            let (text, color) = if self.demo {
                ("Catcher running", p.accent)
            } else {
                match self.running {
                    Some(true) => ("Catcher running", p.accent),
                    Some(false) => ("Catcher stopped", p.danger),
                    None => ("Checking…", p.muted),
                }
            };
            widgets::badge(ui, &format!("●  {text}"), color);
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Other apps: SMTP host 127.0.0.1, port {smtp}, no encryption, any user name and password."
                ))
                .color(p.muted),
            );
        });
        if !self.demo && self.running == Some(false) {
            ui.add_space(8.0);
            widgets::note_card(
                ui,
                Icon::WARNING,
                p.warn,
                "The mail catcher is not running",
                "Start Mail on the Services page. Mails sent while it is stopped are refused by the port, not lost silently.",
            );
        }
        ui.add_space(10.0);

        // Two panes.
        let area = ui.available_rect_before_wrap();
        let list_w = (area.width() * 0.4).clamp(300.0, 480.0);
        let gap = 14.0;
        let left = Rect::from_min_size(area.min, vec2(list_w, area.height() - 4.0));
        let right = Rect::from_min_max(
            pos2(left.right() + gap, area.top()),
            pos2(area.right(), area.bottom() - 4.0),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
            pane_frame(ui, Margin::same(6), |ui| self.list_ui(ui, sh));
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
            pane_frame(ui, Margin::same(16), |ui| self.detail_ui(ui, sh));
        });
        ui.allocate_rect(area, Sense::hover());
    }

    fn visible(&self, sh: &Shared) -> Vec<usize> {
        self.mails
            .iter()
            .enumerate()
            .filter(|(_, m)| m.matches(&sh.search) && m.matches(&self.search))
            .map(|(i, _)| i)
            .collect()
    }

    fn list_ui(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let w = ui.available_width() - 34.0;
            widgets::text_box(ui, &mut self.search, w.max(60.0), "Filter mails");
        });
        ui.add_space(6.0);
        let shown = self.visible(sh);
        if self.mails.is_empty() {
            let text = if self.demo || self.running != Some(false) {
                format!(
                    "Mail sent to 127.0.0.1:{} shows up here.",
                    sh.settings.ports.smtp
                )
            } else {
                "Start Mail on the Services page to catch mail.".to_string()
            };
            widgets::empty_state(ui, Icon::MAIL, p.info, "No mail yet", &text);
            return;
        }
        if shown.is_empty() {
            widgets::empty_state(
                ui,
                Icon::SEARCH,
                p.muted,
                "No match",
                "No mail matches the search.",
            );
            return;
        }
        let now = crate::sys::now_unix();
        let mut clicked = None;
        egui::ScrollArea::vertical()
            .id_salt("mail-list")
            .auto_shrink([false, false])
            .show_rows(ui, ROW_H, shown.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for &i in &shown[range] {
                    let m = &self.mails[i];
                    let selected = self.selected.as_deref() == Some(m.id.as_str());
                    let (rect, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
                    if resp.clicked() {
                        clicked = Some(m.id.clone());
                    }
                    paint_row(ui, rect, m, selected, resp.hovered(), now);
                }
            });
        if let Some(id) = clicked {
            self.select(&id, sh);
        }
    }

    fn detail_ui(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        if self.loading {
            widgets::busy_state(ui, "Opening the mail…", "");
            return;
        }
        let Some(open) = self.open.take() else {
            if !self.mails.is_empty() {
                widgets::empty_state(
                    ui,
                    Icon::MAIL,
                    p.muted,
                    "No mail selected",
                    "Pick a mail on the left to read it, see its headers or save its attachments.",
                );
            } else {
                widgets::empty_state(
                    ui,
                    Icon::INFO,
                    p.info,
                    "Nothing to show yet",
                    "Send a test mail, or let a site send one: with PHP, mail() needs no setup.",
                );
            }
            return;
        };
        let d = &open.detail;
        let s = &d.summary;
        let id = s.id.clone();

        // Subject and addresses.
        let subject = if s.subject.is_empty() {
            "(no subject)"
        } else {
            s.subject.as_str()
        };
        bidi::label(ui, subject, 19.0, true, p.text);
        ui.add_space(4.0);
        let mut rows: Vec<(&str, String)> = vec![
            (
                "From",
                if s.from.is_empty() {
                    s.envelope_from.clone()
                } else {
                    s.from.clone()
                },
            ),
            ("To", s.to.join(", ")),
        ];
        if !s.cc.is_empty() {
            rows.push(("Cc", s.cc.join(", ")));
        }
        let hidden = bcc(s);
        if !hidden.is_empty() {
            rows.push(("Bcc", hidden.join(", ")));
        }
        let date = if s.date != 0 { s.date } else { s.received };
        rows.push((
            "Date",
            format!("{}   ·   {}", long_time(date), fmt_size(s.size)),
        ));
        egui::Grid::new("mail-meta")
            .num_columns(2)
            .spacing(vec2(12.0, 2.0))
            .show(ui, |ui| {
                for (k, v) in rows {
                    ui.label(RichText::new(k).color(p.faint));
                    bidi::label(ui, &v, 13.5, false, p.text);
                    ui.end_row();
                }
            });
        ui.add_space(8.0);

        let mut delete = false;
        let mut save_eml = false;
        let mut open_html = false;
        ui.horizontal(|ui| {
            if d.html.is_some() {
                open_html =
                    widgets::small_button(ui, &Icon::GLOBE.with("Open HTML in browser")).clicked();
            }
            save_eml = widgets::small_button(ui, &Icon::SAVE.with("Save .eml")).clicked();
            delete = widgets::small_button(ui, &Icon::DELETE.with("Delete")).clicked();
        });
        ui.add_space(8.0);

        let labels: Vec<String> = TABS
            .iter()
            .map(|t| match t {
                Tab::Text => "Text".to_string(),
                Tab::Html => "HTML source".to_string(),
                Tab::Headers => "Headers".to_string(),
                Tab::Raw => "Raw".to_string(),
                Tab::Attachments => format!("Attachments ({})", d.attachments.len()),
            })
            .collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let current = TABS.iter().position(|t| *t == self.tab).unwrap_or(0);
        if let Some(i) = widgets::segmented(ui, &refs, current) {
            self.tab = TABS[i];
        }
        ui.add_space(8.0);
        widgets::divider(ui);
        ui.add_space(6.0);

        let mut save_att = None;
        let mut open_att = None;
        egui::ScrollArea::both()
            .id_salt(("mail-body", &id, current))
            .auto_shrink([false, false])
            .show(ui, |ui| match self.tab {
                Tab::Text => text_tab(ui, &open),
                Tab::Html => match &d.html {
                    Some(h) => {
                        if d.remote_content {
                            ui.label(
                                RichText::new("This HTML loads pictures from the internet; the web viewer blocks them until asked.")
                                    .color(p.muted)
                                    .size(12.5),
                            );
                            ui.add_space(4.0);
                        }
                        code(ui, h)
                    }
                    None => widgets::para(ui, "This mail has no HTML version."),
                },
                Tab::Headers => {
                    egui::Grid::new("mail-headers")
                        .num_columns(2)
                        .spacing(vec2(14.0, 4.0))
                        .striped(false)
                        .show(ui, |ui| {
                            for (k, v) in &d.headers {
                                ui.label(RichText::new(k).font(semibold(12.5)).color(p.muted));
                                if bidi::needs_native(v) {
                                    bidi::label(ui, v, 12.5, false, p.text);
                                } else {
                                    ui.add(
                                        egui::Label::new(RichText::new(v).size(12.5))
                                            .wrap()
                                            .selectable(true),
                                    );
                                }
                                ui.end_row();
                            }
                        });
                }
                Tab::Raw => {
                    if open.raw_cut {
                        ui.label(
                            RichText::new("Only the first megabyte is shown. Save the .eml to see everything.")
                                .color(p.warn),
                        );
                    }
                    code(ui, &open.raw);
                }
                Tab::Attachments => {
                    if d.attachments.is_empty() {
                        widgets::para(ui, "This mail has no attachments.");
                    }
                    for a in &d.attachments {
                        match attachment_row(ui, a) {
                            Some(true) => save_att = Some(a.index),
                            Some(false) => open_att = Some(a.clone()),
                            None => {}
                        }
                    }
                }
            });
        self.open = Some(open);

        if delete {
            self.delete(&id, sh);
        }
        if save_eml {
            self.save(sh, &id, None);
        }
        if open_html {
            self.open_web(sh, Some(&id));
        }
        if let Some(i) = save_att {
            self.save(sh, &id, Some(i));
        }
        if let Some(a) = open_att {
            self.open_attachment(sh, &id, &a);
        }
    }

    /// Modal dialogs; called once per frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        if !self.confirm_delete_all {
            return;
        }
        let n = self.mails.len();
        let mut confirm = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "mail-delete-all", 420.0, |ui| {
            widgets::modal_title(ui, "Delete all mail?");
            widgets::para(
                ui,
                &format!(
                    "{} caught {} will be deleted from the mail folder. This cannot be undone.",
                    n,
                    if n == 1 { "mail" } else { "mails" }
                ),
            );
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                confirm = widgets::danger_button(ui, "Delete all", true).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if confirm {
            self.confirm_delete_all = false;
            self.delete_all(sh);
        } else if cancel || dismissed {
            self.confirm_delete_all = false;
        }
    }

    // ----------------------------------------------------------------------------------
    // Demo
    // ----------------------------------------------------------------------------------

    fn load_demo(&mut self) {
        let now = crate::sys::now_unix();
        for (i, (ago, read, from, to, raw)) in demo_mails().into_iter().enumerate() {
            let mut s = parse::parse(&raw).summary;
            s.id = format!("demo-{}", i + 1);
            s.received = now - ago;
            if s.date == 0 {
                s.date = s.received;
            }
            s.read = read;
            s.envelope_from = from.to_string();
            s.envelope_to = to.iter().map(|t| t.to_string()).collect();
            self.demo_raw.push((s.id.clone(), raw));
            self.mails.push(s);
        }
        self.running = Some(true);
    }
}

// --------------------------------------------------------------------------------------
// Background polling
// --------------------------------------------------------------------------------------

fn poll_loop(cfg: Arc<Mutex<PollCfg>>, tx: Sender<Msg>) {
    let mut store: Option<Store> = None;
    let mut last: Option<(Vec<Summary>, bool)> = None;
    loop {
        // The page is gone: only this thread still holds the settings.
        if Arc::strong_count(&cfg) == 1 {
            return;
        }
        let (dir, port, ctx) = {
            let Ok(mut c) = cfg.lock() else { return };
            c.wake = false;
            (c.dir.clone(), c.smtp_port, c.ctx.clone())
        };
        if store.as_ref().is_none_or(|s| s.dir() != dir) {
            store = Some(Store::new(dir));
        }
        let mails = store.as_ref().map(|s| s.list()).unwrap_or_default();
        let running = mail::is_running(port);
        let changed = last
            .as_ref()
            .is_none_or(|(m, r)| *r != running || *m != mails);
        if changed {
            if tx
                .send(Msg::Snapshot {
                    mails: mails.clone(),
                    running,
                })
                .is_err()
            {
                return;
            }
            if let Some(ctx) = &ctx {
                ctx.request_repaint();
            }
            last = Some((mails, running));
        }
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(100));
            let wake = cfg.lock().map(|c| c.wake).unwrap_or(true);
            if wake || Arc::strong_count(&cfg) == 1 {
                break;
            }
        }
    }
}

// --------------------------------------------------------------------------------------
// Drawing helpers
// --------------------------------------------------------------------------------------

fn pane_frame(ui: &mut Ui, margin: Margin, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    let height = ui.available_height();
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height((height - 2.0 * margin.top as f32 - 2.0).max(60.0));
            add(ui)
        });
}

/// One line of text in `rect`, drawing right-to-left scripts natively.
fn line(ui: &Ui, rect: Rect, text: &str, size: f32, bold: bool, color: Color32) {
    if bidi::needs_native(text) && bidi::paint(ui, rect, text, size, bold, color, false).is_some() {
        return;
    }
    let font = if bold { semibold(size) } else { regular(size) };
    widgets::text_in(ui, rect, text, font, color);
}

fn paint_row(ui: &Ui, rect: Rect, m: &Summary, selected: bool, hovered: bool, now: i64) {
    let p = pal(ui);
    widgets::row_background(ui, rect, selected, hovered, widgets::RowTint::None);
    let unread = !m.read;
    if unread {
        ui.painter()
            .circle_filled(pos2(rect.left() + 10.0, rect.top() + 19.0), 3.5, p.accent);
    }
    let inner = rect.shrink2(vec2(0.0, 6.0));
    let x = rect.left() + 20.0;
    let right = rect.right() - 10.0;
    let top = Rect::from_min_max(pos2(x, inner.top()), pos2(right, inner.center().y));
    let bottom = Rect::from_min_max(pos2(x, inner.center().y), pos2(right, inner.bottom()));

    // First line: sender, time on the right.
    let time = short_time(m.received, now);
    let time_w = ui
        .painter()
        .layout_no_wrap(time.clone(), regular(12.0), p.muted)
        .size()
        .x;
    widgets::text_in_right(
        ui,
        top,
        &time,
        regular(12.0),
        if unread { p.accent } else { p.muted },
    );
    let from_rect = Rect::from_min_max(top.min, pos2(top.right() - time_w - 10.0, top.bottom()));
    line(ui, from_rect, m.from_display(), 14.0, unread, p.text);

    // Second line: subject, size and attachment mark on the right.
    let size = fmt_size(m.size);
    let size_w = ui
        .painter()
        .layout_no_wrap(size.clone(), regular(11.5), p.faint)
        .size()
        .x;
    widgets::text_in_right(ui, bottom, &size, regular(11.5), p.faint);
    let mut end = bottom.right() - size_w - 8.0;
    if m.has_attachments {
        ui.painter().text(
            pos2(end - 7.0, bottom.center().y),
            Align2::CENTER_CENTER,
            Icon::ATTACH.glyph(),
            regular(12.0),
            p.muted,
        );
        end -= 20.0;
    }
    let subject = if m.subject.is_empty() {
        "(no subject)"
    } else {
        m.subject.as_str()
    };
    let subject_rect = Rect::from_min_max(bottom.min, pos2(end, bottom.bottom()));
    line(
        ui,
        subject_rect,
        subject,
        13.0,
        false,
        if unread { p.text } else { p.muted },
    );
}

fn text_tab(ui: &mut Ui, open: &Open) {
    let p = pal(ui);
    if open.text.is_empty() {
        widgets::para(ui, "This mail has no text.");
        return;
    }
    if open.text_from_html {
        ui.label(
            RichText::new("This mail has no plain-text version; this is the text of its HTML.")
                .color(p.muted)
                .size(12.5),
        );
        ui.add_space(6.0);
    }
    if bidi::needs_native(&open.text) {
        // Line by line, so that Kurdish or Arabic lines are shaped properly.
        for l in open.text.lines().take(5000) {
            if bidi::needs_native(l) {
                bidi::label(ui, l, 14.0, false, p.text);
            } else {
                ui.add(
                    egui::Label::new(RichText::new(l).size(14.0))
                        .wrap()
                        .selectable(true),
                );
            }
        }
    } else {
        ui.add(
            egui::Label::new(RichText::new(open.text.as_str()).size(14.0))
                .wrap()
                .selectable(true),
        );
    }
}

/// Read-only, selectable monospace text.
fn code(ui: &mut Ui, text: &str) {
    let mut view = text;
    ui.add(
        egui::TextEdit::multiline(&mut view)
            .code_editor()
            .desired_width(f32::INFINITY)
            .frame(false),
    );
}

/// One attachment. Returns Some(true) for "Save", Some(false) for "Open".
fn attachment_row(ui: &mut Ui, a: &AttachmentInfo) -> Option<bool> {
    let p = pal(ui);
    let mut action = None;
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.info.gamma_multiply(0.14));
        let icon = if a.mime.starts_with("image/") {
            Icon::EYE
        } else {
            Icon::ATTACH
        };
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon.glyph(),
            regular(15.0),
            p.info,
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width((ui.available_width() - 170.0).max(120.0));
            bidi::label(ui, &a.name, 14.0, false, p.text);
            let mut info = format!("{} · {}", a.mime, fmt_size(a.size as u64));
            if a.inline {
                info.push_str(" · inline");
            }
            if let Some(cid) = &a.content_id {
                info.push_str(&format!(" · cid:{cid}"));
            }
            ui.add(egui::Label::new(RichText::new(info).size(12.0).color(p.muted)).truncate());
        });
        if widgets::small_button(ui, "Open").clicked() {
            action = Some(false);
        }
        if widgets::small_button(ui, &Icon::SAVE.with("Save…")).clicked() {
            action = Some(true);
        }
    });
    ui.add_space(6.0);
    action
}

/// Envelope recipients that are in neither To nor Cc: blind copies.
fn bcc(s: &Summary) -> Vec<String> {
    let shown: Vec<String> =
        s.to.iter()
            .chain(&s.cc)
            .map(|a| match (a.rfind('<'), a.rfind('>')) {
                (Some(i), Some(j)) if i < j => a[i + 1..j].to_ascii_lowercase(),
                _ => a.to_ascii_lowercase(),
            })
            .collect();
    s.envelope_to
        .iter()
        .filter(|e| !shown.contains(&e.to_ascii_lowercase()))
        .cloned()
        .collect()
}

pub(crate) fn fmt_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

/// Seconds east of UTC on this computer right now.
fn local_offset() -> i64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    let now = (crate::sys::now_unix() + 11_644_473_600) as u64 * 10_000_000;
    let utc = FILETIME {
        dwLowDateTime: now as u32,
        dwHighDateTime: (now >> 32) as u32,
    };
    let mut local = FILETIME::default();
    // SAFETY: both pointers refer to valid FILETIME values on the stack.
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) }.is_err() {
        return 0;
    }
    let local = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
    (local as i64 - now as i64) / 10_000_000
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Local (year, month, day, hour, minute) of a Unix time.
fn local_parts(unix: i64, offset: i64) -> (i64, i64, i64, i64, i64) {
    let t = unix + offset;
    let (y, m, d) = mail::smtp::civil(t.div_euclid(86_400));
    let secs = t.rem_euclid(86_400);
    (y, m, d, secs / 3600, secs / 60 % 60)
}

/// "14:05" today, "3 Dec" this year, "3 Dec 2025" before.
fn short_time_at(unix: i64, now: i64, offset: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let (y, m, d, h, min) = local_parts(unix, offset);
    let (ny, nm, nd, _, _) = local_parts(now, offset);
    if (y, m, d) == (ny, nm, nd) {
        format!("{h:02}:{min:02}")
    } else if y == ny {
        format!("{d} {}", MONTHS[(m - 1) as usize])
    } else {
        format!("{d} {} {y}", MONTHS[(m - 1) as usize])
    }
}

fn short_time(unix: i64, now: i64) -> String {
    short_time_at(unix, now, local_offset())
}

/// "3 Dec 2026, 14:05".
fn long_time(unix: i64) -> String {
    if unix <= 0 {
        return "Unknown".into();
    }
    let (y, m, d, h, min) = local_parts(unix, local_offset());
    format!("{d} {} {y}, {h:02}:{min:02}", MONTHS[(m - 1) as usize])
}

// --------------------------------------------------------------------------------------
// Demo mails (invented; example.* domains only)
// --------------------------------------------------------------------------------------

fn encoded(s: &str) -> String {
    use base64::Engine;
    format!(
        "=?UTF-8?B?{}?=",
        base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
    )
}

fn simple(from: &str, to: &str, subject: &str, text: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{text}\r\n"
    )
    .into_bytes()
}

fn alternative(from: &str, to: &str, subject: &str, text: &str, html: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{text}\r\n--alt\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{html}\r\n--alt--\r\n"
    )
    .into_bytes()
}

/// (seconds ago, read, envelope from, envelope to, raw message)
fn demo_mails() -> Vec<(i64, bool, &'static str, Vec<&'static str>, Vec<u8>)> {
    let order = alternative(
        "Northwind Shop <orders@northwind.example>",
        "Dana Miller <dana@example.com>",
        "Your order #10482 is confirmed",
        "Hi Dana,\r\n\r\nThanks for your order #10482.\r\n\r\n  1 x Ceramic mug, blue      12.00\r\n  2 x Notebook A5            9.00\r\n  Shipping                   4.50\r\n  Total                     25.50\r\n\r\nWe will let you know when it ships.\r\nNorthwind Shop",
        "<html><body style=\"font-family:sans-serif\"><h2>Thanks for your order!</h2><p>Order <b>#10482</b></p><table><tr><td>1 x Ceramic mug, blue</td><td>12.00</td></tr><tr><td>2 x Notebook A5</td><td>9.00</td></tr><tr><td>Shipping</td><td>4.50</td></tr><tr><td><b>Total</b></td><td><b>25.50</b></td></tr></table></body></html>",
    );
    let reset = simple(
        "Acme Accounts <no-reply@acme.example>",
        "sam@example.com",
        "Reset your password",
        "Someone asked to reset the password of your Acme account.\r\n\r\nOpen this link within 30 minutes to choose a new one:\r\nhttp://acme.test/password/reset/7f3c9a1e2b\r\n\r\nIf it was not you, ignore this mail.",
    );
    let newsletter = alternative(
        "Blue Lantern <news@bluelantern.example>",
        "subscribers@bluelantern.example",
        "December newsletter: five new features",
        "Five new features this month: dark mode, faster search, CSV export, shared folders and keyboard shortcuts.",
        "<!DOCTYPE html><html><body style=\"margin:0;background:#f3f4f6;font-family:sans-serif\"><div style=\"max-width:560px;margin:auto;background:#fff;padding:24px\"><img src=\"https://cdn.bluelantern.example/banner.png\" width=\"512\" alt=\"Blue Lantern\"><h1 style=\"color:#1f4e79\">Five new features</h1><ul><li>Dark mode</li><li>Faster search</li><li>CSV export</li><li>Shared folders</li><li>Keyboard shortcuts</li></ul><p><a href=\"https://bluelantern.example/blog\">Read more</a></p></div></body></html>",
    );
    let invoice = format!(
        "From: Billing <billing@hostly.example>\r\nTo: Dana Miller <dana@example.com>\r\nCc: accounts@example.com\r\nSubject: Invoice INV-2026-0117\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"mix\"\r\n\r\n--mix\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello,\r\n\r\nYour invoice INV-2026-0117 (49.00 EUR) is attached.\r\n\r\nHostly Billing\r\n--mix\r\nContent-Type: application/pdf; name=\"INV-2026-0117.pdf\"\r\nContent-Disposition: attachment; filename=\"INV-2026-0117.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--mix--\r\n",
        {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .encode(b"%PDF-1.4\n% invented demo invoice\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n")
        }
    )
    .into_bytes();
    let kurdish = alternative(
        &format!("{} <hello@shop-krd.example>", encoded("فرۆشگای نموونە")),
        "aras@example.com",
        &encoded("بەخێربێیت بۆ فرۆشگاکەمان"),
        "سڵاو ئاراس،\r\n\r\nسوپاس بۆ خۆتۆمارکردنت. ئێستا دەتوانیت داواکاری بکەیت.\r\n\r\nتیمی فرۆشگا",
        "<html dir=\"rtl\"><body style=\"font-family:Tahoma,sans-serif\"><h2>بەخێربێیت!</h2><p>سوپاس بۆ خۆتۆمارکردنت. ئێستا دەتوانیت داواکاری بکەیت.</p></body></html>",
    );
    let shipped = simple(
        "Northwind Shop <orders@northwind.example>",
        "Dana Miller <dana@example.com>",
        "Order #10471 has shipped",
        "Good news: order #10471 is on its way.\r\nTracking number: NW-5521-0098",
    );
    let contact = String::from(
        "From: My Site <form@mysite.test>\r\nReply-To: Lee Chen <lee@example.org>\r\nTo: owner@mysite.test\r\nSubject: Contact form: question about pricing\r\nX-Mailer: PHP/8.3.14\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nName: Lee Chen\r\nEmail: lee@example.org\r\n\r\nMessage:\r\nHello, do you offer a discount for yearly plans?\r\n"
    )
    .into_bytes();
    vec![
        (
            120,
            false,
            "orders@northwind.example",
            vec!["dana@example.com"],
            order,
        ),
        (
            14 * 60,
            false,
            "no-reply@acme.example",
            vec!["sam@example.com"],
            reset,
        ),
        (
            55 * 60,
            false,
            "hello@shop-krd.example",
            vec!["aras@example.com"],
            kurdish,
        ),
        (
            3 * 3600,
            true,
            "form@mysite.test",
            vec!["owner@mysite.test", "archive@mysite.test"],
            contact,
        ),
        (
            26 * 3600,
            true,
            "news@bluelantern.example",
            vec!["subscribers@bluelantern.example"],
            newsletter,
        ),
        (
            2 * 86_400,
            true,
            "billing@hostly.example",
            vec!["dana@example.com", "accounts@example.com"],
            invoice,
        ),
        (
            5 * 86_400,
            true,
            "orders@northwind.example",
            vec!["dana@example.com"],
            shipped,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_mails_parse() {
        let mails = demo_mails();
        assert!(mails.len() >= 6);
        let summaries: Vec<Summary> = mails.iter().map(|m| parse::parse(&m.4).summary).collect();
        assert!(summaries
            .iter()
            .all(|s| !s.subject.is_empty() && !s.from.is_empty()));
        assert!(summaries
            .iter()
            .any(|s| s.subject == "بەخێربێیت بۆ فرۆشگاکەمان"));
        assert!(summaries.iter().any(|s| s.has_attachments));
        let news = parse::parse(&mails[4].4);
        assert!(news.html.is_some() && news.remote_content);
    }

    #[test]
    fn times_and_sizes() {
        // 2026-12-05 10:30 UTC.
        let t = 1_796_466_600;
        assert_eq!(short_time_at(t, t + 60, 0), "10:30");
        assert_eq!(short_time_at(t, t + 60, 3 * 3600), "13:30");
        assert_eq!(short_time_at(t - 86_400, t, 0), "4 Dec");
        assert_eq!(short_time_at(t - 365 * 86_400, t, 0), "5 Dec 2025");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(2048), "2.0 KB");
        let o = local_offset();
        assert!(o.abs() <= 14 * 3600);
    }

    #[test]
    fn blind_copies() {
        let s = Summary {
            to: vec!["Dana <Dana@example.com>".into()],
            cc: vec!["c@example.com".into()],
            envelope_to: vec![
                "dana@example.com".into(),
                "c@example.com".into(),
                "hidden@example.com".into(),
            ],
            ..Default::default()
        };
        assert_eq!(bcc(&s), vec!["hidden@example.com".to_string()]);
    }
}
