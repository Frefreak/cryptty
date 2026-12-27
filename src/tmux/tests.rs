use super::*;
use crate::terminal::Content;

fn p(row: usize, col: usize) -> Position {
    Position { row, col }
}

#[test]
fn captures_distinguish_wrapping_from_explicit_newlines() {
    let physical = "https://a/\n1234567890\nend       \n          \n";
    let joined = "https://a/1234567890end\n\n";
    let terminal = pane_terminal(10, 4, physical, joined).unwrap();
    assert_eq!(
        terminal.link_at(p(2, 1)).unwrap().uri,
        "https://a/1234567890end"
    );
    let terminal = pane_terminal(10, 4, physical, physical).unwrap();
    assert_eq!(terminal.link_at(p(0, 2)).unwrap().uri, "https://a/");
    assert!(terminal.link_at(p(1, 1)).is_none());
}

#[test]
fn plain_and_complex_capture_rows_match_terminal_input() {
    for (width, lines) in [
        (2, "中\n©\u{fe0f}\n\nxy\n"),
        (12, "word\n中e\u{301}\nA\tB\ne\u{301}\u{308}\nplain\n"),
    ] {
        let height = lines.lines().count();
        let actual = pane_terminal(width, height, lines, lines).unwrap();
        let mut expected = Terminal::new(width, height);
        for (i, line) in lines.lines().enumerate() {
            expected.feed(format!("\x1b[{};1H{line}", i + 1).as_bytes());
        }
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(actual.cursor, expected.cursor);
    }
}

#[test]
fn pane_matching_ignores_blank_styles_but_checks_wide_cells() {
    let mut term = Terminal::new(10, 1);
    term.feed("\x1b[2G中a\x1b[44m\x1b[K".as_bytes());
    let pane = pane_terminal(4, 1, "中a \n", "中a\n").unwrap();
    let row = &pane.rows[0];
    assert!(row.matches_text(&term.rows[0], 1));
    assert!(!row.matches_text(&term.rows[0], 2));
    assert!(!row.matches_text(&term.rows[0], 7));
    term.feed("\x1b[5G中".as_bytes());
    assert!(!row.matches_text(&term.rows[0], 1));
}

#[test]
fn links_and_words_span_empty_soft_wraps() {
    let terminal = pane_terminal(
        10,
        3,
        "https://a/\n          \nend       \n",
        "https://a/end\n",
    )
    .unwrap();
    assert_eq!(terminal.rows[1].wrapped, Some(0));
    for pos in [p(0, 1), p(2, 1)] {
        assert_eq!(terminal.link_at(pos).unwrap().uri, "https://a/end");
    }
    let word =
        pane_terminal(5, 4, "begin\n     \n     \nend  \n", "beginend\n")
            .unwrap();
    for pos in [p(0, 1), p(3, 1)] {
        assert_eq!(word.selected_text(word.word_selection(pos)), "beginend");
    }
}

#[test]
fn inconsistent_captures_are_rejected() {
    assert!(pane_terminal(1, 1, "ab\n", "ab\n").is_none());
    assert!(pane_terminal(1, 1, "中\n", "中\n").is_none());
    assert!(
        pane_terminal(10, 2, "https://a/\nchanged   \n", "https://a/old\n")
            .is_none()
    );
}

#[test]
fn unicode_wide_padding_and_combining_marks_keep_coordinates() {
    let terminal =
        pane_terminal(4, 3, "abc \n中e\u{301} \n尾  \n", "abc中e\u{301}\n尾\n")
            .unwrap();
    assert_eq!(terminal.rows[0].wrapped, Some(3));
    assert_eq!(
        terminal.selected_text(TextRange::between(p(0, 0), p(1, 3))),
        "abc中e\u{301}"
    );
}

#[test]
fn pane_links_and_highlights_stay_inside_their_rectangle() {
    let physical = "https://a/\n1234567890\nend       \n          \n";
    let terminal =
        pane_terminal(10, 4, physical, "https://a/1234567890end\n\n").unwrap();
    let mut display = Terminal::new(22, 6);
    for (row, line) in physical.lines().enumerate() {
        display.feed(format!("\x1b[{};12H{line}", row + 2).as_bytes());
    }
    let snapshot = Snapshot {
        focused: None,
        incomplete: None,
        size: (22, 6),
        panes: vec![CapturedPane::Application(PaneText {
            origin: p(1, 11),
            terminal,
        })],
    };
    let Lookup::Ready(Some(link)) = snapshot.lookup(&display, p(3, 12)) else {
        panic!("wrapped suffix must resolve");
    };
    assert_eq!(link.uri, "https://a/1234567890end");
    assert_eq!(
        link.ranges,
        vec![
            TextRange::between(p(1, 11), p(1, 21)),
            TextRange::between(p(2, 11), p(2, 21)),
            TextRange::between(p(3, 11), p(3, 14)),
        ]
    );
    assert!(matches!(
        snapshot.lookup(&display, p(3, 5)),
        Lookup::Unavailable
    ));
    display.feed(b"\x1b[2;12HX");
    assert!(matches!(
        snapshot.lookup(&display, p(3, 12)),
        Lookup::Unavailable
    ));
}

#[test]
fn client_selection_uses_exact_tty_and_checks_viewport() {
    let text = concat!(
        "/dev/pts/9\t$1\t@2\t80\t24\t80\t23\ton\tbottom\toff\t0\t%0\n",
        "/dev/pts/1\t$3\t@4\t80\t24\t80\t22\t2\ttop\toff\t1\t%2\n",
    );
    let client = Client::find(text, Path::new("/dev/pts/1")).unwrap();
    assert_eq!(client.window, "@4");
    assert!(client.status_top);
    assert!(client.zoomed);
    assert!(client.fits((80, 24)));
    assert!(!client.fits((80, 25)));
    assert!(Client::find(text, Path::new("/dev/pts/10")).is_none());
}

#[test]
#[ignore = "requires tmux and a local PTY"]
fn real_tmux_split_recovers_url_and_tracks_layout_changes() {
    use crate::pty::{Event, Pty};
    use portable_pty::PtySize;
    use std::ffi::OsString;
    use std::process::Command;
    use std::time::{Duration, Instant};

    struct ServerGuard(OsString);
    impl Drop for ServerGuard {
        fn drop(&mut self) {
            let _ = Command::new("tmux")
                .arg("-L")
                .arg(&self.0)
                .arg("kill-server")
                .env_remove("TMUX")
                .output();
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().file_name().unwrap().to_owned();
    let _guard = ServerGuard(socket.clone());
    let run = |args: &[&str]| {
        let output = Command::new("tmux")
            .arg("-L")
            .arg(&socket)
            .args(args)
            .env_remove("TMUX")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let uuid = "01a281fa-4816-7783-a48e-a357e7718925";
    let resume = format!("printf '%35s%s' 'codex resume ' {uuid}; sleep 30");
    run(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-s",
        "test",
        "-x",
        "81",
        "-y",
        "12",
        &resume,
    ]);
    run(&["set-option", "-g", "status-position", "top"]);
    let uri = concat!(
        "https://carso.nz/1111111111111111/",
        "222222222222222222/3333333333333333333333/",
        "444444444444444444444444444/5555555555555"
    );
    let command = format!("printf '%s' {}; sleep 30", quote(uri));
    run(&["split-window", "-h", "-l", "40", "-t", "test", &command]);
    let command: Vec<OsString> = vec![
        "tmux".into(),
        "-L".into(),
        socket.clone(),
        "attach-session".into(),
        "-t".into(),
        "test".into(),
    ];
    let mut pty = Pty::spawn(
        &command,
        PtySize {
            cols: 81,
            rows: 12,
            ..PtySize::default()
        },
        || {},
    )
    .unwrap();
    let tty = pty.tty_name().unwrap();
    let mut terminal = Terminal::new(81, 12);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let event = pty
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let Event::Output(bytes) = event else {
            panic!("tmux exited")
        };
        let replies = terminal.feed(&bytes);
        pty.write(replies).unwrap();
        // Each pane can finish printing first. Freeze only a complete frame.
        let displayed = |col: usize, start: usize, value: &str| {
            value.chars().enumerate().all(|(i, ch)| {
                let offset = start + i;
                let cell = &terminal.rows[1 + offset / 40][col + offset % 40];
                matches!(&cell.content, Content::Text { text }
                    if text.chars().eq([ch]))
            })
        };
        if displayed(0, 35, uuid) && displayed(41, 0, uri) {
            break;
        }
    }
    assert_eq!(terminal.rows[1].wrapped, None);
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tmux::integration::tests::missing_binary_with_live_tmux_shows_notice",
            "--ignored",
            "--nocapture",
        ])
        .env("PATH", "")
        .env("CRYPTTY_TEST_TMUX_TTY", &tty)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert_ne!(terminal.link_at(p(1, 45)).unwrap().uri, uri);
    let server = client::Server::discover(&tty).unwrap();
    assert_eq!(server, client::Server::Label((&socket).into()));
    let mut connection = server.connect(&tty, &|| true).unwrap();
    let snapshot =
        Snapshot::capture(&mut connection, &tty, (81, 12), &|| true).unwrap();
    for point in [p(1, 45), p(2, 42), p(3, 42)] {
        let Lookup::Ready(Some(link)) = snapshot.lookup(&terminal, point)
        else {
            panic!("tmux link at {point:?} missing");
        };
        assert_eq!(link.uri, uri);
        assert!(
            link.ranges
                .iter()
                .all(|range| range.start.col >= 41 && range.end.col <= 81)
        );
    }
    let TextSnapshot::Ready(panes) =
        snapshot.text(&terminal, SnapshotPolicy::UseFrozenRows)
    else {
        panic!("missing marker snapshot");
    };
    let mut markers = crate::marker::Session::new(
        terminal.visible_snapshot(),
        panes,
        &crate::marker::Options::default(),
    );
    let target = markers
        .visible_targets()
        .into_iter()
        .find(|t| t.text == uuid)
        .expect("standalone UUID");
    assert_eq!(target.segments.len(), 2);
    let mut action = crate::vim::Action::Stay;
    for ch in target.label.chars() {
        action = markers.key(crate::vim::Key::Char(ch));
    }
    assert!(matches!(action, crate::vim::Action::Copy(text) if text == uuid));
    let before = Instant::now();
    for _ in 0..50 {
        Snapshot::capture(&mut connection, &tty, (81, 12), &|| true).unwrap();
    }
    eprintln!("tmux snapshot average: {:?}", before.elapsed() / 50);
    run(&["resize-pane", "-Z", "-t", "test:0.1"]);
    let zoomed =
        Snapshot::capture(&mut connection, &tty, (81, 12), &|| true).unwrap();
    assert_eq!(zoomed.panes.len(), 1);
    assert_eq!(zoomed.panes[0].pane().origin, p(1, 0));
    assert_eq!(zoomed.panes[0].pane().terminal.cols(), 81);
    run(&["copy-mode", "-t", "test:0.1"]);
    let copy_mode =
        Snapshot::capture(&mut connection, &tty, (81, 12), &|| true).unwrap();
    assert!(copy_mode.incomplete.is_none());
    assert_eq!(copy_mode.panes.len(), 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !terminal.rows.iter().any(|row| row.iter().any(|cell| {
        matches!(&cell.content, Content::Text { text } if text.chars().next() == Some('['))
    })) {
        let event = pty
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let Event::Output(bytes) = event else {
            panic!("tmux exited")
        };
        let replies = terminal.feed(&bytes);
        pty.write(replies).unwrap();
    }
    assert!(matches!(
        copy_mode.text(&terminal, SnapshotPolicy::RequireMatch),
        TextSnapshot::Ready(_)
    ));
}

#[test]
fn vim_snapshot_rejects_partial_pane_coverage() {
    let display = Terminal::new(10, 3);
    let snapshot = Snapshot {
        focused: None,
        incomplete: Some("partial capture".into()),
        size: (10, 3),
        panes: vec![CapturedPane::Application(PaneText {
            origin: p(0, 0),
            terminal: display.visible_snapshot(),
        })],
    };
    assert!(
        matches!(snapshot.text(&display, SnapshotPolicy::RequireMatch), TextSnapshot::Changed(reason)
        if reason == "partial capture")
    );
}

#[test]
fn copy_mode_uses_visible_headers_and_preserves_matching_wraps() {
    let physical =
        "headerxxxx\nhttps://a/\n1234567890\nend       \npromptxxxx\n";
    let backing = pane_terminal(
        10,
        5,
        physical,
        "headerxxxx\nhttps://a/1234567890end\npromptxxxx\n",
    )
    .unwrap();
    let mut display = Terminal::new(22, 7);
    for (row, line) in physical.lines().enumerate() {
        display.feed(format!("\x1b[{};12H{line}", row + 2).as_bytes());
    }
    display.feed(b"\x1b[2;12H[copy top]\x1b[6;12H/search   ");
    let captured = CapturedPane::CopyMode(PaneText {
        origin: p(1, 11),
        terminal: backing,
    });
    let visible = captured.visible(&display).unwrap();
    assert_eq!(
        visible.terminal.link_at(p(2, 2)).unwrap().uri,
        "https://a/1234567890end"
    );
    assert_eq!(
        visible
            .terminal
            .selected_text(TextRange::between(p(0, 0), p(0, 10))),
        "[copy top]"
    );
    assert_eq!(
        visible
            .terminal
            .selected_text(TextRange::between(p(4, 0), p(4, 10))),
        "/search"
    );
    display.feed(b"\x1b[4;12H/changed  ");
    let visible = captured.visible(&display).unwrap();
    assert_eq!(visible.terminal.rows[1].wrapped, None);
    assert_eq!(visible.terminal.rows[2].wrapped, None);
    assert_eq!(visible.terminal.link_at(p(1, 2)).unwrap().uri, "https://a/");
}

#[test]
fn application_capture_uses_visible_styles_for_marker_targets() {
    let plain = "even-cloud-core::connection::Connection TerminalEndpoint";
    let mut capture = Terminal::new(30, 3);
    capture.feed(plain.as_bytes());
    let mut display = Terminal::new(34, 5);
    for (y, row) in capture.rows.iter().enumerate() {
        let text: String = row
            .iter()
            .filter_map(|cell| match &cell.content {
                Content::Text { text } => Some(text.chars()),
                _ => None,
            })
            .flatten()
            .collect();
        display
            .feed(format!("\x1b[{};3H\x1b[33m{text}\x1b[0m", y + 2).as_bytes());
    }
    let captured = CapturedPane::Application(PaneText {
        origin: p(1, 2),
        terminal: capture,
    });
    let pane = captured.visible(&display).unwrap();
    assert_eq!(
        pane.terminal.rows[0][0].style().fg,
        display.rows[1][2].style().fg
    );
    assert_eq!(pane.terminal.rows[0].wrapped, Some(30));
    let session = crate::marker::Session::new(
        display,
        vec![pane],
        &crate::marker::Options::default(),
    );
    let targets = session.visible_targets();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].text, plain);
    assert_eq!(targets[0].segments[0].start, p(1, 2));
    assert_eq!(targets[0].segments.len(), 2);
}

#[test]
fn captured_tabs_preserve_pane_text_and_reject_changes() {
    let capture = "origin\thttps://example.com\n中e\u{301}\tpath\n";
    let terminal = pane_terminal(40, 2, capture, capture).unwrap();
    assert_eq!(
        terminal.link_at(p(0, 8)).unwrap().uri,
        "https://example.com"
    );
    assert_eq!(
        terminal.selected_text(TextRange::between(p(1, 0), p(1, 12))),
        "中e\u{301}     path"
    );
    assert!(
        pane_terminal(
            40,
            2,
            capture,
            "origin\thttps://example.com\n中e\u{301}\tother\n"
        )
        .is_none()
    );
}

#[test]
fn changed_snapshot_identifies_the_pane_without_logging_its_text() {
    let display = Terminal::new(10, 3);
    let mut terminal = Terminal::new(5, 2);
    terminal.feed(b"secret");
    let snapshot = Snapshot {
        focused: None,
        incomplete: None,
        size: (10, 3),
        panes: vec![CapturedPane::Application(PaneText {
            origin: p(1, 5),
            terminal,
        })],
    };
    let TextSnapshot::Changed(reason) =
        snapshot.text(&display, SnapshotPolicy::RequireMatch)
    else {
        panic!("expected a changed snapshot");
    };
    assert_eq!(reason, "pane at col=5 row=1 size=5x2 differs from display");
}

#[test]
fn retained_short_wraps_keep_coordinates_and_text() {
    let terminal =
        pane_terminal(10, 3, "https://\na/中\nend\n", "https://a/中\nend\n")
            .unwrap();
    assert_eq!(terminal.rows[0].wrapped, Some(8));
    assert_eq!(terminal.rows[1].wrapped, None);
    for col in 0..4 {
        assert_eq!(terminal.link_at(p(1, col)).unwrap().uri, "https://a/中");
    }
}

#[test]
fn retained_wraps_preserve_spaces_and_reject_extra_text() {
    let terminal = pane_terminal(10, 2, "abc  \ndef\n", "abc  def\n").unwrap();
    assert_eq!(terminal.rows[0].wrapped, Some(5));
    assert_eq!(
        terminal.selected_text(TextRange::between(p(0, 0), p(1, 3))),
        "abc  def"
    );
    assert!(pane_terminal(10, 1, "abc\n", "abc\nextra\n").is_none());
    assert!(pane_terminal(3, 1, "abcd\n", "abcd\n").is_none());
}

#[test]
fn whitespace_only_continuation_keeps_its_wrap() {
    let terminal = pane_terminal(3, 2, "abc\n \n", "abc \n").unwrap();
    assert_eq!(terminal.rows[0].wrapped, Some(3));
    assert_eq!(terminal.rows[1].wrapped, None);
}

#[test]
fn marker_uses_frozen_cells_and_only_wraps_matching_neighbors() {
    let mut display = Terminal::new(21, 4);
    display.feed(b"abcdefghij\x1b[2;1Hsrc/new.rs\x1b[3;1Hklmnopqrst");
    display.feed(b"\x1b[1;12Hsrc/longer\x1b[2;12H/file.rs");
    let mut left = Terminal::new(10, 4);
    left.feed(b"abcdefghijsrc/old.rsklmnopqrst");
    let mut right = Terminal::new(10, 4);
    right.feed(b"src/longer/file.rs");
    let snapshot = Snapshot {
        focused: None,
        incomplete: None,
        size: (21, 4),
        panes: vec![
            CapturedPane::Application(PaneText {
                origin: p(0, 0),
                terminal: left,
            }),
            CapturedPane::Application(PaneText {
                origin: p(0, 11),
                terminal: right,
            }),
        ],
    };
    let TextSnapshot::Ready(panes) =
        snapshot.text(&display, SnapshotPolicy::UseFrozenRows)
    else {
        panic!("a changed row should not cancel marker mode");
    };
    assert_eq!(panes[0].terminal.rows[0].wrapped, None);
    assert_eq!(panes[0].terminal.rows[1].wrapped, None);
    assert_eq!(panes[1].terminal.rows[0].wrapped, Some(10));
    let session = crate::marker::Session::new(
        display,
        panes,
        &crate::marker::Options::default(),
    );
    let targets = session.visible_targets();
    assert!(targets.iter().any(|t| t.text == "src/new.rs"));
    assert!(!targets.iter().any(|t| t.text.contains("old")));
    assert!(
        targets.iter().any(|t| t.text == "src/longer/file.rs"
            && t.segments[0].start == p(0, 11))
    );
}

#[test]
fn focused_media_ignores_an_unavailable_neighbour() {
    let mut display = Terminal::new(32, 3);
    display.feed(b"/other.png\x1b[1;17Hclip.mp4");
    let snapshot = Snapshot {
        focused: Some((0, "/work".into())),
        incomplete: Some("other pane in tree-mode".into()),
        size: (32, 3),
        panes: vec![CapturedPane::Application(PaneText {
            origin: p(0, 16),
            terminal: Terminal::new(16, 3),
        })],
    };
    let TextSnapshot::Ready(mut panes) =
        snapshot.text(&display, SnapshotPolicy::FocusedRows)
    else {
        panic!("active pane must remain selectable");
    };
    let session = crate::marker::Session::media(display, panes.remove(0));
    let targets = session.visible_targets();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].text, "/work/clip.mp4");
    assert_eq!(targets[0].segments[0].start, p(0, 16));
}

#[test]
fn copy_mode_rejects_either_half_of_a_wide_glyph() {
    let mut screen = Terminal::new(4, 1);
    screen.feed("x中y".as_bytes());
    for (col, width, valid) in
        [(0, 1, true), (1, 1, false), (2, 1, false), (1, 2, true)]
    {
        let capture = CapturedPane::CopyMode(PaneText {
            origin: p(0, col),
            terminal: pane_terminal(width, 1, "\n", "\n").unwrap(),
        });
        assert_eq!(capture.visible(&screen).is_some(), valid, "{col}");
    }
}

#[test]
fn one_column_panes_use_exactly_the_requested_cell() {
    let mut screen = Terminal::new(2, 2);
    screen.feed("ab\r\nce\u{301}".as_bytes());
    let pane = PaneText {
        origin: p(0, 0),
        terminal: screen,
    };
    for (col, text) in [(1, "b\ne\u{301}\n"), (0, "a\nc\n")] {
        let input = format!("{col} 0 1 2\n{text}\0{text}");
        let part = pane.remote_pane(&input).unwrap();
        assert!(part.matches(&pane.terminal));
        assert_eq!(part.terminal.cols(), 1);
        assert!(part.terminal.rows.iter().all(|row| row.len() == 1));
        assert_eq!(part.terminal.cursor, (0, 1));
        assert!(part.local_position(p(0, col + 1)).is_none());
    }
}

#[test]
fn remote_pane_uses_visible_cells_and_preserves_soft_wraps() {
    let mut screen = Terminal::new(10, 2);
    screen.feed(b"test|https\r\nelse|://a/");
    let pane = PaneText {
        origin: p(2, 3),
        terminal: screen,
    };
    let remote = pane
        .remote_pane("5 0 5 2\nhttps\n://a/\n\0https://a/\n")
        .unwrap();
    assert_eq!(remote.origin, p(2, 8));
    assert_eq!(remote.terminal.rows[0].wrapped, Some(5));
    assert!(
        pane.remote_pane("8 0 5 2\nhttps\n://a/\n\0https://a/\n")
            .is_none()
    );
}
