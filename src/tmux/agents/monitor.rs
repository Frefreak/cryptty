use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use super::super::client::{ClientServer, Control, Server, quote};
use super::super::{CLIENT_FORMAT, Client};
use super::status::Stream;
use super::{
    Agent, Options, Pane, Request, Status, Target, Update, list_panes, process,
};

struct Watch {
    pid: u32,
    window: String,
    stream: Stream,
    changed: bool,
}

#[derive(Default)]
struct Streams {
    panes: HashMap<String, Watch>,
    queued: bool,
    active: String,
    visited: HashSet<String>,
}

fn notification(
    line: &[u8],
    session: &str,
    streams: &Mutex<Streams>,
    tx: &Sender<Request>,
) {
    let mut streams = streams.lock().unwrap();
    if let Some(output) = line.strip_prefix(b"%output ") {
        let Some(i) = memchr::memchr(b' ', output) else {
            return;
        };
        let Ok(id) = std::str::from_utf8(&output[..i]) else {
            return;
        };
        let Streams { panes, active, .. } = &mut *streams;
        let Some(watch) = panes.get_mut(id) else {
            return;
        };
        if !watch.stream.feed(&output[i + 1..]) {
            return;
        }
        watch.changed = watch.window != *active;
    } else if let Some(args) = line.strip_prefix(b"%session-window-changed ") {
        if let Ok(args) = std::str::from_utf8(args)
            && let Some((id, window)) = args.split_once(' ')
            && id == session
        {
            // Acknowledge in stream order. A later alert may arrive before
            // the worker handles this visit.
            streams.active = window.into();
            streams.visited.insert(window.into());
            for watch in streams.panes.values_mut() {
                if watch.window == window {
                    watch.changed = false;
                }
            }
        } else {
            return;
        }
    } else if !line.starts_with(b"%window-add ")
        && !line.starts_with(b"%layout-change ")
        && !line.starts_with(b"%window-close ")
    {
        return;
    }
    if !streams.queued {
        streams.queued = true;
        let _ = tx.send(Request::Refresh);
    }
}

struct Session {
    id: String,
    control: Control,
    streams: Arc<Mutex<Streams>>,
    known: HashSet<String>,
}

impl Session {
    fn attach(
        server: &Server,
        id: String,
        tx: Sender<Request>,
    ) -> Result<Self> {
        let streams = Arc::new(Mutex::new(Streams::default()));
        let reader = streams.clone();
        let session = id.clone();
        let control = server.attach(&id, move |line| {
            notification(line, &session, &reader, &tx);
        })?;
        Ok(Self {
            id,
            control,
            streams,
            known: HashSet::new(),
        })
    }

    fn client(&mut self, tty: &Path) -> Result<Client> {
        let cmd = format!("list-clients -F {}", quote(CLIENT_FORMAT));
        let text = self.control.query(&[cmd])?.remove(0);
        Client::find(&text, tty).context("tmux client detached")
    }

    fn filter(
        &mut self,
        present: HashSet<String>,
        wanted: HashMap<String, (u32, String)>,
    ) -> Result<()> {
        let mut command = String::from("refresh-client");
        let mut streams = self.streams.lock().unwrap();
        let map = &mut streams.panes;
        let muted = map.is_empty();
        if wanted.is_empty() {
            if !muted {
                command.push_str(" -f no-output");
            }
        } else {
            // Changing no-output resets the pane flags. Apply both together.
            if muted {
                command.push_str(" -f '!no-output'");
            }
            for id in &present {
                let on = wanted.contains_key(id);
                if muted || on != map.contains_key(id) {
                    let flag = if on { "on" } else { "off" };
                    command.push_str(&format!(" -A '{id}:{flag}'"));
                }
            }
        }
        map.retain(|id, entry| {
            wanted.get(id).is_some_and(|(pid, _)| *pid == entry.pid)
        });
        for (id, (pid, window)) in wanted {
            let watch = map.entry(id).or_insert_with(|| Watch {
                pid,
                window: String::new(),
                stream: Stream::default(),
                changed: false,
            });
            watch.window = window;
        }
        drop(streams);
        if command != "refresh-client" {
            self.control.query(&[command])?;
        }
        self.known = present;
        Ok(())
    }

    fn scan(
        &mut self,
        client: &Client,
        options: &Options,
        visible: bool,
    ) -> Result<Vec<Agent>> {
        let text = self.control.query(&[list_panes(visible)])?.remove(0);
        let panes: Vec<_> = text.lines().filter_map(Pane::parse).collect();
        let present = panes
            .iter()
            .filter(|p| p.target.session == self.id)
            .map(|p| p.target.pane.clone())
            .collect::<HashSet<_>>();

        // New panes stream by default. Silence them before inspecting processes.
        if !self.streams.lock().unwrap().panes.is_empty() {
            let mut args = String::from("refresh-client");
            for id in present.difference(&self.known) {
                args.push_str(&format!(" -A '{id}:off'"));
            }
            if args != "refresh-client" {
                self.control.query(&[args])?;
            }
        }

        let processes = process::foreground(&panes)?;
        let mut wanted = HashMap::new();
        for pane in &panes {
            if pane.target.session == self.id
                && let Some(p) = processes.get(&pane.pid)
                && options.programs.contains(&p.name)
            {
                wanted.insert(
                    pane.target.pane.clone(),
                    (p.pid, pane.target.window.clone()),
                );
            }
        }
        {
            let mut streams = self.streams.lock().unwrap();
            if streams.visited.is_empty() {
                streams.active.clone_from(&client.window);
            }
        }
        self.filter(present, wanted)?;

        let mut alerts = Vec::new();
        let mut rows = Vec::new();
        let mut streams = self.streams.lock().unwrap();
        let visited = std::mem::take(&mut streams.visited);
        for pane in panes {
            let process = processes.get(&pane.pid);
            let id = &pane.target.pane;
            let mut status = Status::Unknown;
            let mut changed = false;
            let local = pane.target.session == self.id;
            if let Some(watch) = streams.panes.get_mut(id) {
                status = watch.stream.status();
                changed = local && std::mem::take(&mut watch.changed);
            }
            if local {
                let seen = pane.target.window == streams.active
                    || visited.contains(&pane.target.window);
                pane.update_alert(process, changed, seen, status, &mut alerts);
            }
            if visible
                && let Some(process) = process
                && options.programs.contains(&process.name)
            {
                rows.push(pane.agent(process, status));
            }
        }
        drop(streams);
        self.control.query(&alerts)?;
        Ok(rows)
    }
}

pub(super) struct Watcher {
    tty: PathBuf,
    options: Options,
    tx: Sender<Request>,
    session: Option<Session>,
}

impl Watcher {
    pub(super) fn new(
        tty: PathBuf,
        options: Options,
        tx: Sender<Request>,
    ) -> Self {
        Self {
            tty,
            options,
            tx,
            session: None,
        }
    }

    fn refresh(&mut self, visible: bool) -> Result<Vec<Agent>> {
        if let Some(session) = &mut self.session
            && let Ok(client) = session.client(&self.tty)
            && session.id == client.session
        {
            return session.scan(&client, &self.options, visible);
        }
        let server =
            Server::discover(&self.tty).context("tmux client detached")?;
        let client = server.client(&self.tty)?;
        self.session = Some(Session::attach(
            &server,
            client.session.clone(),
            self.tx.clone(),
        )?);
        self.session
            .as_mut()
            .unwrap()
            .scan(&client, &self.options, visible)
    }

    fn jump(&mut self, target: &Target) -> Result<()> {
        let session = self.session.as_mut().context("tmux client detached")?;
        ensure!(
            session.client(&self.tty)?.session == session.id,
            "tmux session changed"
        );
        let panes = session.control.query(&[list_panes(true)])?.remove(0);
        let selected: Vec<_> = panes
            .lines()
            .filter_map(Pane::parse)
            .filter(|pane| &pane.target == target)
            .collect();
        ensure!(
            process::foreground(&selected)?
                .values()
                .any(|p| self.options.programs.contains(&p.name)),
            "The selected agent has exited"
        );
        let tty = self.tty.to_str().context("Invalid terminal name")?;
        let command = format!(
            "switch-client -c {} -t {}",
            quote(tty),
            quote(&target.address())
        );
        session.control.query(&[command])?;
        Ok(())
    }

    pub(super) fn run(
        mut self,
        input: Receiver<Request>,
        _child: Option<u32>,
        wake: impl Fn(),
    ) {
        let mut output: Option<Sender<Update>> = None;
        let publish = |output: &Option<Sender<Update>>, update| {
            if let Some(tx) = output
                && tx.send(update).is_ok()
            {
                wake();
            }
        };
        let mut previous = None;
        loop {
            let interval = if output.is_some() && self.session.is_some() {
                150
            } else {
                750
            };
            match input.recv_timeout(Duration::from_millis(interval)) {
                Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    break;
                }
                Ok(Request::Show(open)) => {
                    output = open;
                    previous = None;
                }
                Ok(Request::Configure(options)) => self.options = options,
                Ok(Request::Jump(target)) => match self.jump(&target) {
                    Ok(()) => {
                        publish(&output, Update::Jumped);
                        output = None;
                    }
                    Err(err) => {
                        publish(&output, Update::JumpFailed(err.to_string()));
                    }
                },
                Ok(Request::Refresh) => {
                    if let Some(session) = &self.session {
                        session.streams.lock().unwrap().queued = false;
                    }
                }
                Err(RecvTimeoutError::Timeout) => (),
            }
            let visible = output.is_some();
            if !visible && self.options.programs.is_empty() {
                self.session = None;
                continue;
            }
            #[cfg(target_os = "linux")]
            if !visible
                && self.session.is_none()
                && !_child.is_some_and(process::in_tmux)
            {
                continue;
            }
            #[cfg(not(target_os = "linux"))]
            if !visible
                && self.session.is_none()
                && cryptty_remote::terminal::foreground_tmux(&self.tty)
                    .is_none()
            {
                continue;
            }
            let result = self.refresh(visible).map_err(|err| {
                self.session = None;
                err.to_string()
            });
            if visible && previous.as_ref() != Some(&result) {
                previous = Some(result.clone());
                publish(
                    &output,
                    match result {
                        Ok(rows) => Update::List(rows),
                        Err(error) => Update::Error(error),
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn later_alert_survives_a_quick_visit_before_the_worker_wakes() {
        let streams = Mutex::new(Streams::default());
        let (tx, rx) = mpsc::channel();
        streams.lock().unwrap().panes.insert(
            "%2".into(),
            Watch {
                pid: 42,
                window: "@1".into(),
                stream: Stream::default(),
                changed: false,
            },
        );
        let send = |line| notification(line, "$0", &streams, &tx);
        send(br"%output %8 \033]7501;state=done\007");
        assert!(rx.try_recv().is_err());
        send(br"%output %2 \033]7501;state=blocked\007");
        send(b"%session-window-changed $0 @1");
        assert!(!streams.lock().unwrap().panes["%2"].changed);
        send(b"%session-window-changed $0 @0");
        send(br"%output %2 \033]7501;state=done\007");
        send(b"%session-window-changed $5 @1");
        assert_eq!(rx.try_iter().count(), 1);
        let state = streams.lock().unwrap();
        assert!(state.panes["%2"].changed);
        assert_eq!(state.panes["%2"].stream.status(), Status::Done);
    }
}
