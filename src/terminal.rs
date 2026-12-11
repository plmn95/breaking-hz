use std::io::{self, IsTerminal};
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};
use std::time::Duration;

use signal_hook::consts::{SIGHUP, SIGTERM};

fn supports_images(program: &str, rex: bool, multiplexed: bool) -> bool {
    !multiplexed
        && (rex
            || ["ghostty", "rex", "kitty"]
                .iter()
                .any(|name| program.eq_ignore_ascii_case(name)))
}

pub fn graphics() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    std::io::stdout().is_terminal()
        && supports_images(
            &std::env::var("TERM_PROGRAM").unwrap_or_default(),
            std::env::var_os("REX_BLOCK").is_some() || term == "xterm-kitty",
            term == "dumb"
                || term.starts_with("screen")
                || term.starts_with("tmux")
                || std::env::var_os("TMUX").is_some()
                || std::env::var_os("STY").is_some(),
        )
}

fn hung_up(fd: libc::c_int) -> bool {
    let mut entry = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // poll writes one record.
    (unsafe { libc::poll(&mut entry, 1, 0) > 0 })
        && (entry.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0)
}

pub fn monitor(stop: Arc<AtomicBool>) -> io::Result<()> {
    for signal in [SIGHUP, SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    let tty_stop = stop.clone();
    std::thread::Builder::new().spawn(move || {
        while !tty_stop.load(Relaxed) {
            if hung_up(libc::STDIN_FILENO) {
                tty_stop.store(true, Relaxed);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })?;
    if let Some(block) = std::env::var_os("REX_BLOCK") {
        std::thread::Builder::new().spawn(move || {
            let mut misses = 0;
            while !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(400));
                if stop.load(Relaxed) {
                    break;
                }
                if disconnected(&mut misses, attached(&block).unwrap_or(false)) {
                    stop.store(true, Relaxed);
                }
            }
        })?;
    }
    Ok(())
}

fn disconnected(misses: &mut u8, attached: bool) -> bool {
    *misses = if attached { 0 } else { *misses + 1 };
    *misses >= 3
}

// Rex accepts a full block ID as a session selector. A closed pane can
// no longer resolve, even if another pane in the same window is still open.
fn attached(block: &std::ffi::OsStr) -> io::Result<bool> {
    let mut rex = Command::new("rex")
        .args([
            "client",
            "ls",
            "--json",
            "--autostart=false",
            "--timeout=1s",
            "-s",
        ])
        .arg(block)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = Command::new("jq")
        .args([
            "-e",
            r#"any(.clients[]; .connection_state == "connected" and .info.kind == "app")"#,
        ])
        .stdin(rex.stdout.take().unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(rex.wait()?.success() && result?.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn only_direct_graphics_terminals() {
        assert!(supports_images("Ghostty", false, false));
        assert!(supports_images("", true, false));
        assert!(!supports_images("Apple_Terminal", false, false));
        assert!(!supports_images("ghostty", true, true));
    }

    #[test]
    fn hangup_and_persistent_disconnect() {
        let (reader, writer) = std::io::pipe().unwrap();
        assert!(!hung_up(reader.as_raw_fd()));
        drop(writer);
        assert!(hung_up(reader.as_raw_fd()));
        let mut misses = 0;
        assert_eq!(
            [false, true, false, false, false].map(|v| disconnected(&mut misses, v)),
            [false, false, false, false, true]
        );
    }
}
