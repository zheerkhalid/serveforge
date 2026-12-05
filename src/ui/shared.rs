//! State that every view may need: settings, toasts, the search text, rights.
//!
//! Views get `&mut Shared` next to their own state. New members may be added;
//! existing ones must keep their names and meaning.

use crate::paths::Layout;
use crate::settings::Settings;
use std::path::PathBuf;
use std::time::Instant;

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub born: Instant,
}

pub struct Shared {
    /// Invented data; nothing on this PC is read or changed.
    pub demo: bool,
    /// Rendering a screenshot: no animations that never settle, no native dialogs.
    pub screenshot: bool,
    /// Running with administrator rights.
    pub elevated: bool,
    pub settings: Settings,
    /// Set when `settings` changed; the app saves them and clears the flag.
    pub settings_dirty: bool,
    /// The ServeForge folder (settings, catalog, FTP sites...). Invented in the demo.
    pub app_dir: PathBuf,
    /// The header's search box. Each view filters by it.
    pub search: String,
    pub toasts: Vec<Toast>,
    /// Set by a page to switch pages: "logs:apache", "databases:mariadb",
    /// "components:php", "settings:ports". The app switches the tab and puts
    /// the part after ':' into `focus` for the target page to take.
    pub goto: Option<String>,
    pub focus: Option<String>,
    /// Unread mails in the catcher (set by the app every frame).
    pub unread_mail: usize,
}

impl Shared {
    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            born: Instant::now(),
        });
    }

    /// Asks the app to show another page (see `goto`).
    pub fn go(&mut self, target: impl Into<String>) {
        self.goto = Some(target.into());
    }

    /// The focus left for this page by `go`, if it is for this page.
    pub fn take_focus(&mut self) -> Option<String> {
        self.focus.take()
    }

    /// Marks the settings as changed so that they get saved.
    pub fn touch_settings(&mut self) {
        self.settings_dirty = true;
    }

    /// Where the stack lives (components, sites, data, logs, mail...).
    pub fn layout(&self) -> Layout {
        Layout::from_settings(&self.settings, &self.app_dir)
    }
}
