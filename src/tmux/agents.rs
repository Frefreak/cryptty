//! Discover the foreground agents on a local tmux server.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;

use serde::Deserialize;

use super::client::Server;
use super::identifier;
use process::Process;

mod monitor;
mod picker;
mod process;
mod status;
#[cfg(test)]
mod tests;

pub use picker::Picker;
pub use status::Status;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub programs: Vec<String>,
    pub monitor: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            programs: ["codex", "claude", "agy"].map(String::from).into(),
            monitor: vec!["codex".into()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    session: String,
    window: String,
    pane: String,
}

impl Target {
    fn parse(session: &str, window: &str, pane: &str) -> Option<Self> {
        Some(Self {
            session: identifier(session, '$')?,
            window: identifier(window, '@')?,
            pane: identifier(pane, '%')?,
        })
    }

    fn address(&self) -> String {
        format!("{}:{}.{}", self.session, self.window, self.pane)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub target: Target,
    pub location: String,
    pub project: String,
    pub program: String,
    pub title: String,
    pub status: Status,
}

struct Pane<'a> {
    target: Target,
    pid: u32,
    tty: &'a str,
    alert: &'a str,
    alert_pid: Option<u32>,
    location: &'a str,
    project: &'a str,
    title: &'a str,
}

fn list_panes(visible: bool) -> String {
    let scope = if visible { "-a" } else { "-s" };
    let details = if visible {
        "\t#S:#I.#P\t#{b:pane_current_path}\t#{pane_title}"
    } else {
        ""
    };
    let fields = concat!(
        "#{session_id}\t#{window_id}\t#{pane_id}\t",
        "#{pane_pid}\t#{pane_tty}\t#{@cryptty_alert}\t#{@cryptty_alert_pid}",
    );
    format!("list-panes {scope} -F '{fields}{details}'")
}

impl<'a> Pane<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let mut fields = line.splitn(10, '\t');
        Some(Self {
            target: Target::parse(
                fields.next()?,
                fields.next()?,
                fields.next()?,
            )?,
            pid: fields.next()?.parse().ok()?,
            tty: fields.next()?.strip_prefix("/dev/")?,
            alert: fields.next()?,
            alert_pid: fields.next()?.parse().ok(),
            location: fields.next().unwrap_or_default(),
            project: fields.next().unwrap_or_default(),
            title: fields.next().unwrap_or_default(),
        })
    }

    fn update_alert(
        &self,
        process: Option<&Process>,
        changed: bool,
        seen: bool,
        status: Status,
        commands: &mut Vec<String>,
    ) {
        let id = &self.target.pane;
        let current = process.map(|p| p.pid);
        // Sessions may have multiple watchers with different filters.
        let stale = self.alert_pid.zip(current).is_some_and(|(a, b)| a != b);
        if changed && let (Some(value), Some(pid)) = (status.alert(), current) {
            if self.alert != value || self.alert_pid != Some(pid) {
                commands.push(format!(
                    "set-option -p -t '{id}' @cryptty_alert_pid {pid}"
                ));
                commands.push(format!(
                    "set-option -p -t '{id}' @cryptty_alert {value}"
                ));
            }
        } else if (seen || changed || stale)
            && (!self.alert.is_empty() || self.alert_pid.is_some())
        {
            commands.push(format!("set-option -pqu -t '{id}' @cryptty_alert"));
            commands
                .push(format!("set-option -pqu -t '{id}' @cryptty_alert_pid"));
        }
    }

    fn agent(self, process: &Process, status: Status) -> Agent {
        let suffix = format!(" | {}", self.project);
        let mut title = self.title.strip_suffix(&suffix).unwrap_or(self.title);
        if status != Status::Unknown {
            for prefix in
                ["[ ! ] Action Required | ", "[ . ] Action Required | "]
            {
                if let Some(task) = title.strip_prefix(prefix) {
                    title = task;
                }
            }
            if let Some((spinner, task)) = title.split_once(' ')
                && spinner.chars().count() == 1
                && "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".contains(spinner)
            {
                title = task;
            }
        }
        let title = if title.is_empty() || title == self.project {
            "(untitled)".into()
        } else {
            title.replace(char::is_control, " ")
        };
        Agent {
            target: self.target,
            location: self.location.to_owned(),
            project: self.project.to_owned(),
            program: process.name.clone(),
            title,
            status,
        }
    }
}

enum Request {
    Show(Option<Sender<Update>>),
    Configure(Options),
    Jump(Target),
    Refresh,
    Stop,
}

pub enum Update {
    List(Vec<Agent>),
    Jumped,
    JumpFailed(String),
    Error(String),
}

pub struct Agents {
    requests: Sender<Request>,
}

impl Agents {
    pub fn new(
        tty: Option<PathBuf>,
        child: Option<u32>,
        options: Options,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let (requests, input) = mpsc::channel();
        let Some(tty) = tty else {
            return Self { requests };
        };
        let tx = requests.clone();
        thread::spawn(move || {
            let watcher =
                monitor::Watcher::new(Server::default(), tty, options, tx);
            watcher.run(input, child, wake);
        });
        Self { requests }
    }

    pub fn open(&self) -> Picker {
        let (send, receive) = mpsc::channel();
        let mut picker = Picker::new(receive);
        if self.requests.send(Request::Show(Some(send))).is_err() {
            picker.error("No local terminal available".into());
        }
        picker
    }

    pub fn close(&self) {
        let _ = self.requests.send(Request::Show(None));
    }

    pub fn configure(&self, options: Options) {
        let _ = self.requests.send(Request::Configure(options));
    }

    pub fn jump(&self, target: Target) {
        let _ = self.requests.send(Request::Jump(target));
    }
}

impl Drop for Agents {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Stop);
    }
}
