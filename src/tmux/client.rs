use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const TIMEOUT: Duration = Duration::from_millis(500);
const MAX_REPLY: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Server {
    Label(PathBuf),
    Socket(PathBuf),
}

impl Server {
    pub(super) fn discover(tty: &Path) -> Option<Self> {
        let pid = foreground_tmux(tty)?;
        Some(
            client_server(pid).unwrap_or_else(|| Self::Label("default".into())),
        )
    }

    pub(super) fn command(&self) -> Command {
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

    pub fn connect(
        &self,
        tty: &Path,
        current: &impl Fn() -> bool,
    ) -> Result<Control> {
        anyhow::ensure!(current(), "tmux request canceled");
        let target = self.client(tty)?;
        anyhow::ensure!(current(), "tmux request canceled");
        self.attach(&target.session, |_| {})
    }

    pub(super) fn client(&self, tty: &Path) -> Result<super::Client> {
        let text = output(self.command().args([
            "list-clients",
            "-F",
            super::CLIENT_FORMAT,
        ]))?;
        super::Client::find(&text, tty)
            .context("no tmux client on this terminal")
    }

    pub(super) fn attach(
        &self,
        session: &str,
        event: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Control> {
        let child = self
            .command()
            .args([
                "-C",
                "attach-session",
                "-E",
                "-f",
                "no-output,ignore-size",
                "-t",
                session,
            ])
            .stdin(Stdio::piped())
            .spawn()?;
        Control::new(child, event)
    }
}

pub(super) fn output(command: &mut Command) -> Result<String> {
    output_with_limit(command, MAX_REPLY)
}

pub(super) fn output_with_limit(
    command: &mut Command,
    limit: u64,
) -> Result<String> {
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

pub(super) fn foreground_tmux(tty: &Path) -> Option<u32> {
    let text = output(
        Command::new("/bin/ps")
            .arg("-t")
            .arg(tty)
            .args(["-o", "pid=,stat=,comm="])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .ok()?;
    text.lines().find_map(client_pid)
}

fn client_pid(line: &str) -> Option<u32> {
    let (pid, rest) = line.trim().split_once(char::is_whitespace)?;
    let (state, command) = rest.trim_start().split_once(char::is_whitespace)?;
    let name = Path::new(command.trim()).file_name()?.to_str()?;
    if state.contains('+') && matches!(name, "tmux" | "tmux: client") {
        pid.parse().ok()
    } else {
        None
    }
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

pub(super) struct Control {
    child: Child,
    input: ChildStdin,
    replies: Receiver<Result<String>>,
}

impl Control {
    fn new(
        mut child: Child,
        mut event: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Self> {
        let input = child.stdin.take().context("missing tmux stdin")?;
        let output = child.stdout.take().context("missing tmux stdout")?;
        let (send, replies) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(output);
            let mut block: Option<(String, String)> = None;
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match reader
                    .by_ref()
                    .take(MAX_REPLY)
                    .read_until(b'\n', &mut raw)
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) if raw.len() as u64 >= MAX_REPLY => break,
                    Ok(_) => (),
                }
                let raw = raw.strip_suffix(b"\n").unwrap_or(&raw);
                if block.is_none() && !raw.starts_with(b"%begin ") {
                    if raw.starts_with(b"%exit") {
                        break;
                    }
                    event(raw);
                    continue;
                }
                let text_line = String::from_utf8_lossy(raw);
                let line = text_line.as_ref();
                if let Some((header, text)) = &mut block {
                    if line == format!("%end {header}") {
                        let (_, text) = block.take().unwrap();
                        if send.send(Ok(text)).is_err() {
                            break;
                        }
                    } else if line == format!("%error {header}") {
                        if send
                            .send(Err(anyhow::anyhow!("tmux command failed")))
                            .is_err()
                        {
                            break;
                        }
                        block = None;
                    } else {
                        text.push_str(line);
                        text.push('\n');
                        if text.len() as u64 > MAX_REPLY {
                            break;
                        }
                    }
                } else if let Some(header) = line.strip_prefix("%begin ") {
                    block = Some((header.to_owned(), String::new()));
                }
            }
        });
        let connection = Self {
            child,
            input,
            replies,
        };
        // Consume attach-session's response before sending any queries.
        connection.replies.recv_timeout(TIMEOUT)??;
        Ok(connection)
    }

    pub fn query(&mut self, commands: &[String]) -> Result<Vec<String>> {
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        if self.child.try_wait()?.is_some() {
            bail!("tmux control client exited");
        }
        writeln!(self.input, "{}", commands.join(" ; "))?;
        self.input.flush()?;
        let deadline = Instant::now() + TIMEOUT;
        commands
            .iter()
            .map(|_| {
                self.replies.recv_timeout(
                    deadline.saturating_duration_since(Instant::now()),
                )?
            })
            .collect()
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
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
