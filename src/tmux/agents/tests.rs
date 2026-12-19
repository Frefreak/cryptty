use std::time::{Duration, Instant};

use portable_pty::PtySize;

use super::*;
use crate::pty::Pty;
use crate::tmux::client::{ClientServer, Server};

fn eventually(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !check() {
        assert!(Instant::now() < deadline, "condition timed out");
        thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn a_second_client_keeps_an_alert_until_the_job_changes() {
    let pane = Pane::parse("$0\t@1\t%3\t10\t/dev/pts/8\tdone\t42").unwrap();
    let mut commands = Vec::new();
    let mut process = Process {
        pid: 42,
        name: "codex".into(),
    };
    for job in [None, Some(&process)] {
        pane.update_alert(job, false, false, Status::Unknown, &mut commands);
        assert!(commands.is_empty());
    }
    process.pid += 1;
    pane.update_alert(
        Some(&process),
        false,
        false,
        Status::Unknown,
        &mut commands,
    );
    assert_eq!(commands.len(), 2);
    assert!(commands.iter().all(|command| command.contains("-pqu")));
}

#[test]
fn working_agent_keeps_the_pane_title_spinner() {
    let process = Process {
        pid: 42,
        name: "codex".into(),
    };
    for title in ["⠋ 部署计划", "⠙ 部署计划"] {
        let line = format!(
            "$1\t@2\t%3\t42\t/dev/pts/8\t\t\tmain:2.3\tapp\t{title} | app"
        );
        let row = Pane::parse(&line).unwrap().agent(&process, Status::Working);
        assert_eq!(row.title, title);
    }
}

#[test]
fn picker_handles_unicode_resize_and_restores_terminal_pixels() {
    use crate::render::Renderer;
    use crate::terminal::Terminal;

    let mut renderer = Renderer::new(16.0).unwrap();
    let mut picker = Picker::new(mpsc::channel().1);
    let mut term = Terminal::new(96, 24);
    term.feed(b"active terminal");
    let row = Pane::parse(
        "$1\t@2\t%3\t42\t/dev/pts/8\t\t\tmain:2.3\tapp\t[ ! ] Action Required | 部署计划 | app",
    ).unwrap().agent(&Process { pid: 42, name: "codex".into() }, Status::Blocked);
    assert_eq!(row.title, "部署计划");
    picker.update(vec![row; 12]);
    picker.move_by(11);
    for (w, h) in [(960, 480), (300, 180), (160, 100), (1, 1)] {
        renderer.draw(&term, w, h, "");
        let before = renderer.pixels.clone();
        for progress in [0.0, 0.5, 1.0] {
            let cursor = renderer.set_picker(
                Some(&picker),
                term.theme(),
                (w, h),
                "部署",
                progress,
            );
            let (cols, rows) = renderer.grid_size(w, h);
            assert!(cursor.is_some_and(|(x, y)| x < cols && y < rows));
            renderer.draw(&term, w, h, "");
        }
        if w > 1 {
            assert_ne!(renderer.pixels, before);
        }
        renderer.set_picker(None, term.theme(), (w, h), "", 1.0);
        renderer.draw(&term, w, h, "");
        assert_eq!(renderer.pixels, before);
    }
}

#[test]
#[ignore = "requires tmux and a local PTY"]
fn real_tmux_filters_agents_and_acknowledges_the_whole_window() {
    struct Guard(Server);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.command().arg("kill-server").output();
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tmux.sock");
    let server = Server::Socket(socket.clone());
    let _guard = Guard(server.clone());
    let run = |args: &[&str]| {
        let output = server.command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    };
    run(&["-f", "/dev/null", "new-session", "-ds", "main", "sleep 60"]);
    run(&["new-session", "-ds", "first", "sleep 60"]);
    let pty = Pty::spawn(
        &[
            "tmux".into(),
            "-S".into(),
            socket.into(),
            "attach-session".into(),
            "-t".into(),
            "main".into(),
        ],
        PtySize {
            rows: 24,
            cols: 100,
            ..PtySize::default()
        },
        || {},
    )
    .unwrap();
    let tty = pty.tty_name().unwrap();
    eventually(|| server.client(&tty).is_ok());
    #[cfg(target_os = "linux")]
    assert!(process::in_tmux(pty.child_pid().unwrap()));

    let (tx, input) = mpsc::channel();
    let options = Options {
        programs: vec!["cat".into()],
    };
    let watcher = monitor::Watcher::new(tty.clone(), options, tx.clone());
    let (send, updates) = mpsc::channel();
    let pid = pty.child_pid();
    let worker = thread::spawn(move || watcher.run(input, pid, || {}));
    tx.send(Request::Show(Some(send))).unwrap();
    let list = || match updates.recv_timeout(Duration::from_secs(3)).unwrap() {
        Update::List(entries) => entries,
        Update::Error(err) | Update::JumpFailed(err) => panic!("{err}"),
        _ => panic!("expected a list"),
    };
    assert!(list().is_empty());
    let muted = || {
        run(&["list-clients", "-F", "#{client_flags}"]).contains("no-output")
    };
    assert!(muted());

    let cat = "stty raw -echo; exec cat";
    run(&["new-window", "-d", cat]);
    run(&["split-window", "-dt", "%2", cat]);
    run(&["link-window", "-ds", "main:1", "-t", "first:1"]);
    let mut rows = list();
    while rows.len() < 4 {
        rows = list();
    }
    assert!(!muted());
    let target = rows
        .iter()
        .find(|row| row.target.pane == "%3" && row.target.session == "$0")
        .unwrap()
        .target
        .clone();
    let emit = |pane, state| {
        let packet = format!("\x1b]7501;state={state}:app=codex\x1b\\");
        run(&["send-keys", "-t", pane, "-l", &packet]);
    };
    let alert =
        |pane| run(&["display-message", "-pt", pane, "#{@cryptty_alert}"]);
    run(&["new-window", "-d", "stty raw -echo; exec tee /dev/null"]);
    eventually(|| {
        run(&["display-message", "-pt", "%4", "#{pane_current_command}"])
            == "tee"
    });
    // Wait for a complete scan after the new pane appears.
    emit("%2", "working");
    eventually(|| {
        list()
            .iter()
            .any(|a| a.target.pane == "%2" && a.status == Status::Working)
    });
    run(&["send-keys", "-t", "%4", "-l", &"x".repeat(4096)]);
    emit("%4", "blocked");
    emit("%2", "blocked");
    emit("%3", "done");
    eventually(|| alert("%2") == "blocked" && alert("%3") == "done");
    assert!(run(&["capture-pane", "-pt", "%4"]).contains("xxxxx"));
    assert!(alert("%4").is_empty());
    let owner =
        || run(&["display-message", "-pt", "%2", "#{@cryptty_alert_pid}"]);
    assert!(owner().parse::<u32>().is_ok());

    tx.send(Request::Jump(target)).unwrap();
    loop {
        match updates.recv_timeout(Duration::from_secs(3)).unwrap() {
            Update::Jumped => break,
            Update::List(_) => (),
            Update::Error(err) | Update::JumpFailed(err) => panic!("{err}"),
        }
    }
    assert_eq!(server.client(&tty).unwrap().pane, "%3");
    eventually(|| alert("%2").is_empty() && alert("%3").is_empty());
    assert!(owner().is_empty());
    run(&["select-window", "-t", "@0"]);
    let (send, updates) = mpsc::channel();
    tx.send(Request::Show(Some(send))).unwrap();
    let Update::List(rows) =
        updates.recv_timeout(Duration::from_secs(3)).unwrap()
    else {
        panic!("expected both agents");
    };
    assert!(rows.iter().any(|row| row.status == Status::Blocked));
    assert!(rows.iter().any(|row| row.status == Status::Done));
    assert_eq!(alert("%2"), "");
    emit("%3", "error");
    eventually(|| alert("%3") == "error");
    run(&["respawn-pane", "-kt", "%3", "sleep 60"]);
    eventually(|| alert("%3").is_empty());
    assert!(!muted());
    run(&["respawn-pane", "-kt", "%2", "sleep 60"]);
    eventually(muted);

    run(&["new-window", "-dt", "first:", cat]);
    let target = loop {
        if let Update::List(rows) =
            updates.recv_timeout(Duration::from_secs(3)).unwrap()
            && let Some(row) = rows.iter().find(|row| row.target.pane == "%5")
        {
            break row.target.clone();
        }
    };
    tx.send(Request::Jump(target)).unwrap();
    eventually(|| server.client(&tty).unwrap().pane == "%5");
    eventually(|| !muted());
    tx.send(Request::Stop).unwrap();
    worker.join().unwrap();
}
