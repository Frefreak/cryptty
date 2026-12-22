use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use super::{
    Lookup, Snapshot,
    client::{ClientServer, Server},
};
use crate::terminal::{Position, Terminal};

const REFRESH_INTERVAL: Duration = Duration::from_millis(100);
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

struct Request {
    generation: u64,
    size: (usize, usize),
}

struct Response {
    generation: u64,
    snapshot: Option<Snapshot>,
    failed: Option<String>,
    missing_binary: bool,
}

struct Worker {
    requests: Sender<Request>,
    responses: Receiver<Response>,
}

impl Worker {
    fn spawn(
        tty: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        generation: Arc<AtomicU64>,
    ) -> Self {
        let (requests, receive) = mpsc::channel::<Request>();
        let (send, responses) = mpsc::channel();
        thread::spawn(move || {
            let mut connection = None;
            while let Ok(request) = receive.recv() {
                let current =
                    || generation.load(Ordering::Relaxed) == request.generation;
                let result = (|| {
                    let capture = |control: &mut super::client::Control| {
                        Snapshot::capture(control, &tty, request.size, &current)
                    };
                    // A different server may now own the same terminal.
                    if let Some(control) = &mut connection
                        && let Ok(snapshot) = capture(control)
                    {
                        return Ok(snapshot);
                    }
                    connection = None;
                    anyhow::ensure!(current(), "tmux request canceled");
                    let server = Server::discover(&tty)
                        .ok_or_else(|| anyhow::anyhow!("no tmux client"))?;
                    let control = server.connect(&tty, &current)?;
                    capture(connection.insert(control))
                })();
                let failed =
                    result.as_ref().err().filter(|_| connection.is_some()).map(
                        |error| format!("tty={}: {error:#}", tty.display()),
                    );
                let missing_binary = result.as_ref().err().is_some_and(|e| {
                    e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        e.kind() == std::io::ErrorKind::NotFound
                    })
                });
                if result.is_err() {
                    connection = None;
                }
                if send
                    .send(Response {
                        generation: request.generation,
                        snapshot: result.ok(),
                        failed,
                        missing_binary,
                    })
                    .is_err()
                {
                    break;
                }
                wake();
            }
        });
        Self {
            requests,
            responses,
        }
    }
}

/// No worker or tmux process exists until a text interaction is activated.
pub struct Integration {
    tty: Option<PathBuf>,
    wake: Arc<dyn Fn() + Send + Sync>,
    worker: Option<Worker>,
    command_output: Option<Receiver<anyhow::Result<String>>>,
    active: bool,
    generation: u64,
    worker_generation: Arc<AtomicU64>,
    pending: bool,
    dirty: bool,
    snapshot: Option<Snapshot>,
    failed: Option<String>,
    missing_binary: bool,
    missing_binary_notified: bool,
    next_request: Instant,
    idle_until: Option<Instant>,
}

impl Integration {
    pub fn new(
        tty: Option<PathBuf>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            tty,
            wake: Arc::new(wake),
            worker: None,
            command_output: None,
            active: false,
            generation: 0,
            worker_generation: Arc::new(AtomicU64::new(0)),
            pending: false,
            dirty: false,
            snapshot: None,
            failed: None,
            missing_binary: false,
            missing_binary_notified: false,
            next_request: Instant::now(),
            idle_until: None,
        }
    }

    pub fn request_command_output(&mut self, terminal: &Terminal) -> bool {
        if self.command_output.is_some() {
            return false;
        }
        let tty = self.tty.clone();
        let limits = terminal.output_limits;
        let direct = if terminal.alternate_screen() {
            Err(anyhow::anyhow!("No shell command output on this screen"))
        } else {
            terminal.last_command_output().map(str::to_owned)
        };
        let wake = self.wake.clone();
        let (send, receive) = mpsc::channel();
        self.command_output = Some(receive);
        thread::spawn(move || {
            let result = match tty {
                Some(tty) => super::last_command_output(&tty, limits)
                    .and_then(|pane| pane.map_or(direct, Ok)),
                None => direct,
            };
            let _ = send.send(result);
            wake();
        });
        true
    }

    pub fn take_command_output(&mut self) -> Option<anyhow::Result<String>> {
        let result = self.command_output.as_ref()?.try_recv().ok()?;
        self.command_output = None;
        Some(result)
    }

    pub fn invalidate(&mut self) {
        if self.active {
            self.generation = self.generation.wrapping_add(1);
            self.worker_generation
                .store(self.generation, Ordering::Relaxed);
            self.snapshot = None;
            self.dirty = true;
        }
    }

    // Discard stale hover results and skip the retry interval on mode entry.
    pub fn request_snapshot(&mut self) {
        self.invalidate();
        self.next_request = Instant::now();
    }

    pub fn update(&mut self, active: bool, size: (usize, usize), now: Instant) {
        let active = active && self.tty.is_some();
        if self.active != active {
            self.active = active;
            self.generation = self.generation.wrapping_add(1);
            self.worker_generation
                .store(self.generation, Ordering::Relaxed);
            self.snapshot = None;
            self.failed = None;
            self.dirty = active;
            self.next_request = now;
            self.idle_until = (!active).then_some(now + IDLE_TIMEOUT);
        }
        if self.idle_until.is_some_and(|deadline| deadline <= now) {
            self.worker = None;
            self.pending = false;
            self.idle_until = None;
        }
        if let Some(worker) = &self.worker {
            while let Ok(response) = worker.responses.try_recv() {
                self.pending = false;
                if self.active && response.generation == self.generation {
                    self.snapshot = response.snapshot;
                    self.failed = response.failed;
                    self.missing_binary = response.missing_binary;
                    if self.snapshot.is_none() {
                        self.next_request = now + Duration::from_secs(1);
                    }
                }
            }
        }
        if self.active
            && self.dirty
            && !self.pending
            && now >= self.next_request
        {
            let worker = self.worker.get_or_insert_with(|| {
                Worker::spawn(
                    self.tty.clone().unwrap(),
                    self.wake.clone(),
                    self.worker_generation.clone(),
                )
            });
            let request = Request {
                generation: self.generation,
                size,
            };
            self.pending = worker.requests.send(request).is_ok();
            self.dirty = false;
            self.next_request = now + REFRESH_INTERVAL;
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        if self.active && self.dirty && !self.pending {
            Some(self.next_request)
        } else {
            self.idle_until
        }
    }

    pub fn take_missing_binary_notice(&mut self) -> bool {
        if self.missing_binary && !self.missing_binary_notified {
            self.missing_binary_notified = true;
            true
        } else {
            false
        }
    }

    pub fn text(
        &self,
        display: &Terminal,
        policy: super::SnapshotPolicy,
    ) -> super::TextSnapshot {
        if self.active && (self.pending || self.dirty) {
            super::TextSnapshot::Pending
        } else if let Some(snapshot) = &self.snapshot {
            snapshot.text(display, policy)
        } else if let Some(reason) = &self.failed {
            super::TextSnapshot::Failed(reason.clone())
        } else {
            super::TextSnapshot::Unavailable
        }
    }

    pub fn lookup(&self, terminal: &Terminal, position: Position) -> Lookup {
        if self.active && (self.pending || self.dirty) {
            Lookup::Pending
        } else if let Some(snapshot) = &self.snapshot {
            snapshot.lookup(terminal, position)
        } else {
            Lookup::Unavailable
        }
    }
}

impl Drop for Integration {
    fn drop(&mut self) {
        self.worker_generation
            .store(self.generation.wrapping_add(1), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_notice_survives_deactivation_and_appears_once() {
        let mut integration = Integration::new(None, || {});
        assert!(!integration.take_missing_binary_notice());
        integration.missing_binary = true;
        integration.update(false, (80, 24), Instant::now());
        assert!(integration.take_missing_binary_notice());
        assert!(!integration.take_missing_binary_notice());
        integration.missing_binary = false;
        assert!(!integration.take_missing_binary_notice());
        integration.missing_binary = true;
        assert!(!integration.take_missing_binary_notice());
    }

    #[test]
    #[ignore = "called with a live tmux TTY and an empty PATH"]
    fn missing_binary_with_live_tmux_shows_notice() {
        let tty = std::env::var_os("CRYPTTY_TEST_TMUX_TTY").unwrap();
        let mut integration = Integration::new(Some(tty.into()), || {});
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            integration.update(true, (81, 12), Instant::now());
            if !integration.pending {
                break;
            }
            assert!(Instant::now() < deadline, "tmux lookup timed out");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(integration.take_missing_binary_notice());
        assert!(!integration.take_missing_binary_notice());
    }

    #[test]
    fn inactive_integration_has_no_worker_or_deadlines() {
        let mut integration =
            Integration::new(Some("/dev/pts/1".into()), || {});
        for _ in 0..10 {
            integration.invalidate();
            integration.update(false, (80, 24), Instant::now());
            assert!(integration.worker.is_none());
            assert!(integration.deadline().is_none());
            assert!(matches!(
                integration.lookup(
                    &Terminal::new(80, 24),
                    Position { row: 0, col: 0 }
                ),
                Lookup::Unavailable
            ));
        }
    }

    #[test]
    fn shortcut_bypasses_hover_backoff() {
        let (requests, receive) = mpsc::channel();
        let (send, responses) = mpsc::channel();
        let mut integration =
            Integration::new(Some("/dev/pts/1".into()), || {});
        integration.worker = Some(Worker {
            requests,
            responses,
        });
        let now = Instant::now();
        integration.update(true, (80, 24), now);
        let request = receive.try_recv().unwrap();
        send.send(Response {
            generation: request.generation,
            failed: Some("detached".into()),
            snapshot: None,
            missing_binary: false,
        })
        .unwrap();
        integration.update(true, (80, 24), now);
        assert!(receive.try_recv().is_err());
        integration.request_snapshot();
        integration.update(true, (80, 24), Instant::now());
        assert_eq!(receive.try_recv().unwrap().size, (80, 24));
    }

    #[test]
    fn releasing_control_cancels_results_and_expires_the_worker() {
        let (requests, receive) = mpsc::channel();
        let (send, responses) = mpsc::channel();
        let mut integration =
            Integration::new(Some("/dev/pts/1".into()), || {});
        integration.worker = Some(Worker {
            requests,
            responses,
        });
        let now = Instant::now();
        integration.update(true, (80, 24), now);
        let request = receive.try_recv().unwrap();
        integration.update(false, (80, 24), now);
        send.send(Response {
            failed: None,
            missing_binary: false,
            generation: request.generation,
            snapshot: Some(Snapshot {
                focused: None,
                incomplete: None,
                size: (80, 24),
                panes: Vec::new(),
            }),
        })
        .unwrap();
        integration.update(false, (80, 24), now);
        assert!(integration.snapshot.is_none());
        assert!(receive.try_recv().is_err());
        integration.update(false, (80, 24), now + IDLE_TIMEOUT);
        assert!(integration.worker.is_none());
        assert!(integration.deadline().is_none());
    }
}
