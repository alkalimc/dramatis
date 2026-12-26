//! Select the client before starting a runtime, webview or tray.

use clap::{CommandFactory, Parser, error::ErrorKind};
use sermo_cli::Terminal;

#[derive(Parser)]
#[command(
    version,
    about = "Sermo opens chat in a terminal and a window when launched from the desktop."
)]
struct Launch {
    /// Open the desktop window even from a terminal.
    #[arg(long)]
    gui: bool,

    #[command(flatten)]
    terminal: Terminal,
}

impl Launch {
    fn select(self, attached: bool) -> clap::error::Result<Option<Terminal>> {
        if self.gui && !self.terminal.is_empty() {
            return Err(Self::command().error(
                ErrorKind::ArgumentConflict,
                "--gui cannot be combined with terminal commands or options",
            ));
        }
        // Explicit commands also work with redirected I/O and in headless scripts.
        Ok((!self.gui && (attached || !self.terminal.is_empty())).then_some(self.terminal))
    }
}

pub fn terminal() -> Option<Terminal> {
    let selected = Launch::parse()
        .select(attached())
        .unwrap_or_else(|e| e.exit());
    #[cfg(windows)]
    if selected.is_none() {
        detach();
    }
    selected
}

#[cfg(not(windows))]
fn attached() -> bool {
    use std::io::{self, IsTerminal};
    io::stdin().is_terminal() || io::stdout().is_terminal() || io::stderr().is_terminal()
}

// Keep the console subsystem so cmd and PowerShell wait for chat to exit.
// Explorer creates a console just for us. A shell shares its console with us.
#[cfg(windows)]
#[allow(unsafe_code, reason = "Windows console process count requires Win32")]
fn attached() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut pid = 0;
    // SAFETY: the buffer holds one DWORD. A larger list returns its required size.
    unsafe { GetConsoleProcessList(&mut pid, 1) > 1 }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "Windows console detachment requires Win32")]
fn detach() {
    // SAFETY: FreeConsole takes no arguments and detaches only this process.
    unsafe { windows_sys::Win32::System::Console::FreeConsole() };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(args: &[&str], attached: bool) -> clap::error::Result<bool> {
        let launch = Launch::try_parse_from(std::iter::once("sermo").chain(args.iter().copied()))?;
        Ok(launch.select(attached)?.is_some())
    }

    #[test]
    fn only_an_implicit_launch_depends_on_the_terminal() {
        assert!(terminal(&[], true).unwrap());
        assert!(!terminal(&[], false).unwrap());
        for attached in [false, true] {
            assert!(!terminal(&["--gui"], attached).unwrap());
            assert!(terminal(&["--tui", "--library"], attached).unwrap());
            assert!(terminal(&["--folio", "demo.folio"], attached).unwrap());
            assert!(terminal(&["chat", "--plain"], attached).unwrap());
            assert!(terminal(&["search", "topic"], attached).unwrap());
        }
    }

    #[test]
    fn conflicting_or_invalid_commands_do_not_open_a_window() {
        for args in [
            &["--gui", "chat"][..],
            &["--gui", "--tui"],
            &["--gui", "-f", "demo"],
        ] {
            assert_eq!(
                terminal(args, false).unwrap_err().kind(),
                ErrorKind::ArgumentConflict
            );
        }
        assert_eq!(
            terminal(&["--unknown"], false).unwrap_err().kind(),
            ErrorKind::UnknownArgument
        );
    }
}
