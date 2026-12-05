//! The command line. Placeholder: grows with the service manager.

use crate::ui::Options;
use std::path::PathBuf;

pub const USAGE: &str = "ServeForge: a local web development stack for Windows

  ServeForge.exe                      open the window
  ServeForge.exe --demo               the window with invented data; nothing is read or changed
  ServeForge.exe --screenshot <png> [--view <name>] [--light]
  ServeForge.exe --help | --version";

#[derive(Debug)]
pub enum Command {
    Gui(Options),
    Help,
    Version,
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut value = || -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{a} needs a value.\n\n{USAGE}"))
        };
        match a {
            "--help" | "-h" | "/?" => return Ok(Command::Help),
            "--version" => return Ok(Command::Version),
            "--demo" => o.demo = true,
            "--light" => o.light = true,
            "--screenshot" => o.screenshot = Some(PathBuf::from(value()?)),
            "--view" => o.view = Some(value()?),
            "--autostart" => o.autostart = true,
            _ => return Err(format!("Unknown option {a}.\n\n{USAGE}")),
        }
        i += 1;
    }
    Ok(Command::Gui(o))
}

pub fn wants_console(_c: &Command) -> bool {
    true
}

pub fn run(c: Command) -> i32 {
    match c {
        Command::Help => {
            println!("{USAGE}");
            0
        }
        Command::Version => {
            println!("ServeForge {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Command::Gui(_) => 2,
    }
}
