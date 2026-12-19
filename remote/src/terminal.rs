use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
const TIMEOUT: Duration = Duration::from_millis(500);
const MAX_REPLY: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Server {
    Label(PathBuf),
    Socket(PathBuf),
}

impl Server {
    pub fn discover(tty: &Path) -> Option<Self> {
        let pid = foreground_tmux(tty)?;
        Some(Self::for_pid(pid))
    }

    pub(crate) fn for_pid(pid: u32) -> Self {
        client_server(pid).unwrap_or_else(|| Self::Label("default".into()))
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        match self {
            Self::Label(name) => command.arg("-L").arg(name),
            Self::Socket(path) => command.arg("-S").arg(path),
        };
        command
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }
}
pub fn output(command: &mut Command) -> Result<String> {
    output_with_limit(command, MAX_REPLY)
}

pub fn output_with_limit(command: &mut Command, limit: u64) -> Result<String> {
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().context("missing command stdout")?;
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut text = String::new();
        let result = stdout.take(limit + 1).read_to_string(&mut text);
        let _ = send.send(result.map(|_| text));
    });
    let result = receive.recv_timeout(TIMEOUT);
    if !matches!(result, Ok(Ok(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    let text = result??;
    if text.len() as u64 > limit {
        let _ = child.kill();
        let _ = child.wait();
        bail!("tmux capture exceeds the read limit");
    }
    anyhow::ensure!(child.wait()?.success(), "tmux query failed");
    Ok(text)
}

pub fn foreground_tmux(tty: &Path) -> Option<u32> {
    processes(tty).ok()?.lines().find_map(client_pid)
}

pub(crate) fn processes(tty: &Path) -> Result<String> {
    output(
        Command::new("/bin/ps")
            .arg("-t")
            .arg(tty)
            .args(["-o", "pid=,stat=,comm="])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
}

pub(crate) fn foreground(line: &str) -> Option<(u32, &str)> {
    let (pid, rest) = line.trim().split_once(char::is_whitespace)?;
    let (state, command) = rest.trim_start().split_once(char::is_whitespace)?;
    let name = Path::new(command.trim()).file_name()?.to_str()?;
    state.contains('+').then_some((pid.parse().ok()?, name))
}

fn client_pid(line: &str) -> Option<u32> {
    let (pid, name) = foreground(line)?;
    matches!(name, "tmux" | "tmux: client").then_some(pid)
}

#[cfg(target_os = "linux")]
fn client_server(pid: u32) -> Option<Server> {
    use std::os::unix::ffi::OsStrExt;

    let proc = PathBuf::from(format!("/proc/{pid}"));
    let bytes = std::fs::read(proc.join("cmdline")).ok()?;
    let args = bytes.split(|b| *b == 0).map(OsStr::from_bytes);
    match server_option(args)? {
        Server::Socket(path) if path.is_relative() => {
            let cwd = std::fs::read_link(proc.join("cwd")).ok()?;
            Some(Server::Socket(cwd.join(path)))
        }
        server => Some(server),
    }
}

#[cfg(not(target_os = "linux"))]
fn client_server(pid: u32) -> Option<Server> {
    let args = output(
        Command::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", "args="])
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .ok()?;
    server_option(args.split_ascii_whitespace().map(OsStr::new))
}

// Only inspect global options. A session command can contain its own -L or -S.
fn server_option<'a>(args: impl Iterator<Item = &'a OsStr>) -> Option<Server> {
    use std::os::unix::ffi::OsStrExt;

    let mut args = args.skip(1);
    let mut label = None;
    while let Some(arg) = args.next() {
        let Some(flags) = arg.as_bytes().strip_prefix(b"-") else {
            break;
        };
        if flags == b"-" {
            break;
        }
        for (i, flag) in flags.iter().enumerate() {
            if !matches!(flag, b'L' | b'S' | b'f' | b'T' | b'c') {
                continue;
            }
            let value = match &flags[i + 1..] {
                [] => args.next()?,
                tail => OsStr::from_bytes(tail),
            };
            match flag {
                b'L' => label = Some(Server::Label(value.into())),
                b'S' => return Some(Server::Socket(value.into())),
                _ => {}
            }
            break;
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_only_foreground_tmux_clients() {
        assert_eq!(client_pid(" 1 S+ /opt/homebrew/bin/tmux"), Some(1));
        assert_eq!(client_pid("42 S+ tmux: client"), Some(42));
        assert_eq!(client_pid("2 S+ tmux: server"), None);
        assert_eq!(client_pid("3 S tmux"), None);
        assert_eq!(client_pid("4 S+ tmux-helper"), None);
        assert_eq!(client_pid("5 S+ /bin/fish"), None);
    }

    #[test]
    fn server_options_end_at_the_command() {
        let parse = |args: &[&str]| server_option(args.iter().map(OsStr::new));
        let main = Some(Server::Label("main".into()));
        assert_eq!(parse(&["tmux", "-L", "main", "at"]), main);
        assert_eq!(parse(&["tmux", "-f", "config", "-uLmain"]), main);
        assert_eq!(
            parse(&["tmux", "-L", "main", "-S", "/tmp/my socket", "attach"]),
            Some(Server::Socket("/tmp/my socket".into()))
        );
        assert_eq!(parse(&["tmux", "new", "ssh", "-L", "other"]), None);
        assert_eq!(parse(&["tmux", "-f", "-L", "at"]), None);
    }
}
