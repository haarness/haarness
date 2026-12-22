//! A terminal that goes away while its input is being read.
//!
//! crossterm reads a closed terminal's end of file again and again and never
//! returns, so the loop that called it never saw the SIGHUP it was sent: the
//! chat ran on without a window, one core busy, and what was typed in its
//! composer was not saved. It took a key, a click or a focus change right
//! before the window closed, which is how windows close. Once the loop has
//! had its chance to leave by itself, standard input becomes one that is
//! quiet: crossterm finds nothing more to read and hands the loop back,
//! which then leaves as it does for any SIGHUP or SIGTERM.

use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinHandle;

/// How long the loop may take to leave by itself.
const GRACE: Duration = Duration::from_secs(1);

/// How long it may take once its input is quiet, before the process ends.
const LAST: Duration = Duration::from_secs(5);

/// Watches for the terminal's end until dropped, when the loop has left.
pub(crate) struct Watch(JoinHandle<()>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) fn watch() -> Watch {
    Watch(tokio::spawn(async {
        let (Ok(mut hangup), Ok(mut terminate)) = (
            signal(SignalKind::hangup()),
            signal(SignalKind::terminate()),
        ) else {
            return;
        };
        let status = tokio::select! {
            _ = hangup.recv() => 129,
            _ = terminate.recv() => 143,
        };
        tokio::time::sleep(GRACE).await;
        // Kept open: a closed end would be an end of file again.
        let _quiet = quiet_input();
        tokio::time::sleep(LAST).await;
        crate::terminal::restore_terminal();
        std::process::exit(status);
    }))
}

/// Makes standard input one with nothing to read and no end.
fn quiet_input() -> std::io::Result<std::os::unix::net::UnixStream> {
    let (input, open) = std::os::unix::net::UnixStream::pair()?;
    input.set_nonblocking(true)?;
    nix::unistd::dup2_stdin(&input)?;
    Ok(open)
}
