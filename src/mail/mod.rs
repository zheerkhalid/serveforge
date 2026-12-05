//! The local mail catcher (SMTP server, store, web viewer). Placeholder until merged.
use std::path::Path;

pub fn run_daemon(_dir: &Path, _smtp_port: u16, _web_port: u16, _keep: u32) -> i32 {
    eprintln!("The mail catcher is not part of this build.");
    1
}
