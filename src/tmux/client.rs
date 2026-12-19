use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const TIMEOUT: Duration = Duration::from_millis(500);
const MAX_REPLY: u64 = 4 * 1024 * 1024;

pub(super) use cryptty_remote::terminal::{Server, output, output_with_limit};

pub(super) trait ClientServer {
    fn connect(
        &self,
        tty: &Path,
        current: &impl Fn() -> bool,
    ) -> Result<Control>;
    fn client(&self, tty: &Path) -> Result<super::Client>;
    fn attach(
        &self,
        session: &str,
        event: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Control>;
}

impl ClientServer for Server {
    fn connect(
        &self,
        tty: &Path,
        current: &impl Fn() -> bool,
    ) -> Result<Control> {
        anyhow::ensure!(current(), "tmux request canceled");
        let target = self.client(tty)?;
        anyhow::ensure!(current(), "tmux request canceled");
        self.attach(&target.session, |_| {})
    }

    fn client(&self, tty: &Path) -> Result<super::Client> {
        let text = output(self.command().args([
            "list-clients",
            "-F",
            super::CLIENT_FORMAT,
        ]))?;
        super::Client::find(&text, tty)
            .context("no tmux client on this terminal")
    }

    fn attach(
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
