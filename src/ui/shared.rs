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
    /// The settings as last read or saved, to tell what the window changed.
    pub settings_base: Settings,
    /// Time and size of the settings file when it was last read.
    pub settings_stamp: Option<(std::time::SystemTime, u64)>,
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

    /// Saves what the window changed; changes another ServeForge (the command
    /// line) saved meanwhile stay and show up here too.
    pub fn save_settings(&mut self) -> Result<(), String> {
        self.settings_dirty = false;
        self.settings.sanitize();
        self.settings = self.settings.save_changes(&self.settings_base, &self.app_dir)?;
        self.settings_base = self.settings.clone();
        Ok(())
    }

    /// Takes over settings that another ServeForge saved while the window is
    /// open. True when something changed.
    pub fn reload_settings(&mut self) -> bool {
        // Unsaved changes of the window: saving them merges anyway.
        if self.demo || self.settings_dirty {
            return false;
        }
        let stamp = std::fs::metadata(Settings::file(&self.app_dir)).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        if stamp == self.settings_stamp {
            return false;
        }
        // Not readable right now: the next look tries again.
        let Ok(disk) = Settings::read(&self.app_dir) else { return false };
        self.settings_stamp = stamp;
        let Some(disk) = disk else { return false };
        let merged = crate::util::merge(&self.settings_base, &self.settings, &disk);
        self.settings_base = disk;
        let changed = merged != self.settings;
        self.settings = merged;
        changed
    }

    /// Replaces the settings by the saved ones (after a restore).
    pub fn load_settings(&mut self) {
        self.settings = Settings::load(&self.app_dir);
        self.settings_base = self.settings.clone();
        self.settings_dirty = false;
    }

    /// Where the stack lives (components, sites, data, logs, mail...).
    pub fn layout(&self) -> Layout {
        Layout::from_settings(&self.settings, &self.app_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(dir: &std::path::Path) -> Shared {
        Shared {
            demo: false,
            screenshot: false,
            elevated: false,
            settings: Settings::load(dir),
            settings_base: Settings::load(dir),
            settings_stamp: None,
            settings_dirty: false,
            app_dir: dir.to_path_buf(),
            search: String::new(),
            toasts: Vec::new(),
            goto: None,
            focus: None,
            unread_mail: 0,
        }
    }

    #[test]
    fn the_window_keeps_what_the_command_line_changed() {
        let dir = std::env::temp_dir().join(format!("sf-shared-{}", crate::sys::random_token(8)));
        Settings::default().save(&dir).unwrap();
        let mut sh = window(&dir);
        // The command line, while the window is open.
        Settings::update(&dir, |s| {
            s.ports.http = 18_080;
            s.active.insert("php".into(), "8.4.29".into());
        })
        .unwrap();
        // The window changes something else and saves.
        sh.settings.ports.redis = 16_379;
        sh.settings.active.insert("node".into(), "24.1.0".into());
        sh.touch_settings();
        sh.save_settings().unwrap();
        let disk = Settings::load(&dir);
        assert_eq!((disk.ports.http, disk.ports.redis), (18_080, 16_379));
        assert_eq!((disk.active_version("php"), disk.active_version("node")), (Some("8.4.29"), Some("24.1.0")));
        assert_eq!(sh.settings, disk, "the window shows the new values too");

        // Without a change of its own the window takes them over as well.
        assert!(!sh.reload_settings());
        Settings::update(&dir, |s| s.ports.smtp = 11_025).unwrap();
        assert!(sh.reload_settings() && sh.settings.ports.smtp == 11_025);
        assert!(!sh.reload_settings());
        // A deleted file does not reset the window's settings.
        std::fs::remove_file(Settings::file(&dir)).unwrap();
        assert!(!sh.reload_settings());
        sh.settings.ports.redis = 16_380;
        sh.save_settings().unwrap();
        let disk = Settings::load(&dir);
        assert_eq!((disk.ports.http, disk.ports.smtp, disk.ports.redis), (18_080, 11_025, 16_380));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
