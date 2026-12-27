use super::*;

#[test]
fn row_equality_matches_visible_cells_with_different_storage() {
    let mut rows = Vec::new();
    for width in [4, 8] {
        for bg in [Color::Background, Color::Indexed(3)] {
            for prefix in [0, 2, 4] {
                let mut row = Row::new(
                    width,
                    Style {
                        bg,
                        ..Style::default()
                    },
                );
                for x in 0..prefix {
                    let blank = row.blank().clone();
                    row.set(x, blank);
                }
                rows.push(row.clone());
                row[1].hyperlink = Some(Arc::new("https://example.org".into()));
                rows.push(row.clone());
                row.wrapped = Some(width);
                rows.push(row);
            }
        }
    }
    for a in &rows {
        for b in &rows {
            assert_eq!(a == b, a.wrapped == b.wrapped && a.iter().eq(b.iter()));
        }
    }
}

#[test]
fn blinking_text_ignores_erased_storage_and_follows_screen_switches() {
    let mut terminal = Terminal::new(20, 3);
    assert!(!terminal.has_blinking_text());
    terminal.feed(b"\x1b[5mblink\x1b[0m");
    assert!(terminal.has_blinking_text());
    terminal.feed(b"\x1b[?1049h");
    assert!(!terminal.has_blinking_text());
    terminal.feed(b"\x1b[?1049l");
    assert!(terminal.has_blinking_text());
    terminal.feed(b"\x1b[H\x1b[2J");
    assert!(!terminal.has_blinking_text());
    terminal.resize(40, 5);
    assert!(!terminal.has_blinking_text());
}

#[test]
fn cursor_blink_reset_reports_visible_changes() {
    for (visible, blinking, phase, changed) in [
        (true, true, false, true),
        (true, true, true, false),
        (true, false, false, false),
        (false, true, false, false),
        (false, false, false, false),
    ] {
        let mut terminal = Terminal::new(10, 2);
        terminal.cursor_visible = visible;
        terminal.cursor_style.blinking = blinking;
        terminal.cursor_blink_on = phase;
        assert_eq!(terminal.reset_cursor_blink(), changed);
        assert!(terminal.cursor_blink_on);
        assert!(!terminal.reset_cursor_blink());
    }
}

#[test]
#[cfg(target_pointer_width = "64")]
fn cell_storage_stays_within_the_compact_layout() {
    assert_eq!(std::mem::size_of::<Content>(), 16);
    assert_eq!(std::mem::size_of::<Cell>(), 40);
}

#[test]
fn recycled_history_rows_clear_text_links_and_wrapping() {
    let mut terminal = Terminal::new(8, 2);
    terminal.feed(
        "\x1b[1m\x1b]8;;https://example.org\x1b\\中e\u{301}abcdef".as_bytes(),
    );
    terminal.feed(b"\x1b]8;;\x1b\\\x1b[0m");
    while terminal.history.len() < reflow::HISTORY_LIMIT {
        terminal.feed(b"\r\nline");
    }
    let oldest = terminal.history.front().unwrap().storage_id();
    assert!(terminal.history.front().unwrap().wrapped.is_some());
    terminal.feed(b"\x1b[1;31;44m\r\n");
    let blank = terminal.rows.back().unwrap();
    assert_eq!(blank.storage_id(), oldest);
    assert_eq!(blank.wrapped, None);
    assert!(
        blank
            .iter()
            .all(|cell| *cell == Cell::blank(terminal.style))
    );
    assert_eq!(terminal.history.len(), reflow::HISTORY_LIMIT);
    assert!(
        terminal.history.back().unwrap()[0]
            .content
            .eq(&Content::Text {
                text: CellText::new('l', false),
            })
    );
    for alternate in [false, true] {
        if alternate {
            terminal.feed(b"\x1b[?1049h");
        }
        terminal.resize(12 + usize::from(alternate), 4);
        if alternate {
            terminal.feed(b"\x1b[?1049l");
        }
        while terminal.history.len() < reflow::HISTORY_LIMIT {
            terminal.feed(b"\r\nline");
        }
        let oldest = terminal.history.front().unwrap().storage_id();
        terminal.feed(b"\r\n");
        assert_eq!(terminal.rows.back().unwrap().storage_id(), oldest);
        assert!(
            terminal
                .rows
                .iter()
                .chain(&terminal.history)
                .all(|row| row.len() == terminal.cols())
        );
    }
}

#[test]
fn printable_fast_path_matches_general_placement() {
    let prefixes = [
        "",
        "abcdefg",
        "\x1b[1;4H",
        "\x1b[1;2He\u{301}\x1b[1;6H",
        "abcdefgh",
        "\x1b[?7labcdefgh",
        "\x1b[4habcd\r",
        "中x\r",
        "x中\r",
        "中x\x1b[1;2H",
        "e\u{301}\r",
        "\x1b[1;3;4;31;44m",
        "\x1b]8;;https://example.org\x1b\\",
        "\x1b[2;4r\x1b[4;8H",
    ];
    for prefix in prefixes {
        for ch in (' '..='~').chain(['é', '中', '😀', '\u{301}']) {
            let mut fast = Terminal::new(8, 4);
            let mut general = Terminal::new(8, 4);
            fast.feed(prefix.as_bytes());
            general.feed(prefix.as_bytes());
            fast.put(ch);
            general.put_slow(ch, ch.width().unwrap_or(0));
            assert_eq!(fast.rows, general.rows, "{prefix:?}, {ch:?}");
            assert_eq!(fast.cursor, general.cursor);
            assert_eq!(fast.pending_wrap, general.pending_wrap);
            assert_eq!(fast.history, general.history);
            let suffix = "\u{301}Z\r\nnext".as_bytes();
            fast.feed(suffix);
            general.feed(suffix);
            assert_eq!(fast.rows, general.rows);
            assert_eq!(fast.cursor, general.cursor);
        }
    }
}

#[test]
fn combining_text_preserves_the_byte_limit_with_four_byte_scalars() {
    let mut text = CellText::new('a', false);
    for _ in 0..31 {
        text.push_combining('\u{301}');
    }
    text.push_combining('\u{e0100}');
    let expected: String = text.chars().collect();
    assert_eq!(expected.len(), 67);
    text.push_combining('\u{301}');
    assert_eq!(text.chars().collect::<String>(), expected);
}

#[test]
fn multiple_scrolled_rows_preserve_history_order_at_capacity() {
    for initial_len in [reflow::HISTORY_LIMIT - 1, reflow::HISTORY_LIMIT] {
        let mut terminal = Terminal::new(8, 4);
        let mut index = 0;
        while terminal.history.len() < initial_len {
            terminal.feed(format!("{index:05}\r\n").as_bytes());
            index += 1;
        }
        let removed = initial_len + 3 - reflow::HISTORY_LIMIT;
        let first_retained = terminal.history[removed].clone();
        let scrolled =
            terminal.rows.iter().take(3).cloned().collect::<Vec<_>>();
        terminal.feed(b"\x1b[3S");
        assert_eq!(terminal.history.len(), reflow::HISTORY_LIMIT);
        assert_eq!(terminal.history.front().unwrap(), &first_retained);
        assert!(
            terminal
                .history
                .iter()
                .rev()
                .take(3)
                .eq(scrolled.iter().rev())
        );
        assert!(terminal.rows.iter().skip(1).all(|row| {
            row.wrapped.is_none()
                && row.iter().all(|cell| *cell == Cell::blank(terminal.style))
        }));
    }
}

#[test]
fn lazy_rows_hide_recycled_cells_and_materialize_gaps() {
    let mut row = Row::new(8, Style::default());
    let mut styled = Cell::blank(Style {
        fg: Color::Rgb(3, 4, 5),
        bg: Color::Indexed(6),
        ..Style::default()
    });
    styled.content = Content::Text {
        text: CellText::new('中', true),
    };
    styled.hyperlink = Some(Arc::new("https://example.org".into()));
    row.fill(styled.clone());
    row.wrapped = Some(8);
    let erase = Style {
        bg: Color::Indexed(4),
        bold: true,
        ..Style::default()
    };
    row.clear(erase);
    let blank = Cell::blank(erase);
    assert!(row.iter().all(|cell| cell == &blank));
    assert!(row.iter().rev().all(|cell| cell == &blank));
    assert_eq!(row.get(8), None);
    assert_eq!(row.wrapped, None);
    let mut expected = vec![blank.clone(); 8];
    row.set(3, styled.clone());
    expected[3] = styled.clone();
    row[6].style = styled.style;
    expected[6].style = styled.style;
    assert!(row.iter().eq(expected.iter()));
    assert_eq!(row.iter().len(), 8);
    let mut clone = row.clone();
    clone.materialized_mut()[2..].rotate_left(2);
    expected[2..].rotate_left(2);
    assert!(clone.iter().eq(expected.iter()));
    assert_ne!(clone, row);
    clone.clear(Style::default());
    assert_eq!(clone, Row::new(8, Style::default()));
    assert_eq!(clone.iter().nth(7), Some(&Cell::blank(Style::default())));
}

#[test]
fn row_snapshots_copy_logical_cells_across_widths_and_clears() {
    for source_width in [4, 8, 12] {
        for target_width in [2, 8, 16] {
            let mut source = Row::new(source_width, Style::default());
            let mut cell = Cell::blank(Style::default());
            cell.content = Content::Text {
                text: CellText::new('e', false),
            };
            if let Content::Text { text, .. } = &mut cell.content {
                text.push_combining('\u{301}');
            }
            cell.hyperlink = Some(Arc::new("https://example.org".into()));
            source.fill(cell.clone());
            let mut target = Row::new(target_width, Style::default());
            target.fill(cell.clone());
            target.clone_from(&source);
            assert_eq!(target, source);
            source.clear(Style {
                bg: Color::Indexed(3),
                ..Style::default()
            });
            source.set(1, cell.clone());
            target.clone_from(&source);
            assert_eq!(target, source);
            assert!(target.iter().skip(2).all(|cell| {
                cell.hyperlink.is_none()
                    && cell.content == Cell::blank(Style::default()).content
            }));
            source.clear(Style::default());
            target.clone_from(&source);
            assert_eq!(target, Row::new(source_width, Style::default()));
            assert!(target.iter().all(|cell| cell.hyperlink.is_none()));
        }
    }
}

impl Terminal {
    fn feed_unbuffered(&mut self, mut bytes: &[u8]) -> Vec<u8> {
        let mut parser = self.parser.take().unwrap_or_default();
        while let Some(index) = memchr::memchr2(0x18, 0x1a, bytes) {
            parser.advance(self, &bytes[..index]);
            self.cancelling = true;
            parser.advance(self, &bytes[index..index + 1]);
            self.cancelling = false;
            bytes = &bytes[index + 1..];
        }
        parser.advance(self, bytes);
        self.parser = Some(parser);
        std::mem::take(&mut self.replies)
    }
}

#[test]
fn buffered_parser_matches_direct_callbacks_at_every_chunk_boundary() {
    let mut bytes = b"\x1b]0;title\x07".to_vec();
    bytes.extend_from_slice(&[b'a'; 600]);
    bytes.extend_from_slice(b"\x1b[31\x1aafter\r\n\x1b]0;bad\x18plain");
    bytes.extend_from_slice("e\u{301}\u{302}中\u{301}\u{302}".as_bytes());
    bytes.extend_from_slice(
        concat!(
            "\r\n中e\u{301}😀\rABCDE\x1b[2Dabc",
            "\x1b[1;31;44mstyled\x1b[0m\x1b[6n",
            "\x1b[?7l0123456789abcdef\x1b[?7h",
            "\x1b[4hinsert\x1b[4l\x1b(0lqk\x1b(B",
            "\x1b]8;;https://example.org\x1b\\linked\x1b]8;;\x1b\\",
            "\x1b[?1049halternate\x1b[?1049l\x1b[3b",
            "\x1bP$qm\x1b\\\x1b[2J\x1b[2;3r\x1b[3;1Hbottom\n",
        )
        .as_bytes(),
    );
    bytes.extend_from_slice(b"\xe4ab\x1b]2;cancel\x18after\x1b[6n");
    bytes.extend_from_slice(b"before\x1bcreset\x1bP$qm\x18cancelled\x1b[6n");
    for size in [1, 2, 3, 7, 16, 255, 256, 257, 1024] {
        let mut buffered = Terminal::new(8, 4);
        let mut direct = Terminal::new(8, 4);
        for (index, chunk) in bytes.chunks(size).enumerate() {
            let replies = buffered.feed(chunk);
            assert_eq!(replies, direct.feed_unbuffered(chunk));
            assert_eq!(buffered.rows, direct.rows, "{size}: {index}");
            assert_eq!(buffered.history, direct.history);
            assert_eq!(buffered.cursor, direct.cursor);
            assert_eq!(buffered.pending_wrap, direct.pending_wrap);
            assert_eq!(buffered.preceding, direct.preceding);
            assert_eq!(buffered.style, direct.style);
            assert_eq!(buffered.title, direct.title);
        }
    }
}

#[test]
fn scrolling_complete_lines_matches_individual_callbacks() {
    let text = "a\r\n12345\r\n1234567890\r\nabcdef\r\n".repeat(23);
    for height in [1, 2, 4, 5, 34] {
        for setup in [
            "",
            "\x1b[?1049h",
            "\x1b[32;44m\x1b]8;;https://example.com\x1b\\",
            "\x1b[?7l",
            "\x1b[4h",
            "\x1b(0",
            "\x1b[2;4r",
            "\x1b[1;4r\x1b[?6h",
        ] {
            let mut batched = Terminal::new(5, height);
            let mut direct = Terminal::new(5, height);
            let bytes = format!("{setup}\x1b[999H{text}\x1b[2b\x1b[6n");
            for part in bytes.as_bytes().chunks(257) {
                assert_eq!(batched.feed(part), direct.feed_unbuffered(part));
                assert_eq!(batched.rows, direct.rows, "{height} {setup:?}");
                assert_eq!(batched.history, direct.history);
                assert_eq!(batched.cursor, direct.cursor);
                assert_eq!(batched.pending_wrap, direct.pending_wrap);
                assert_eq!(batched.preceding, direct.preceding);
            }
        }
    }
}

#[test]
fn scrolling_complete_lines_preserves_command_output_and_history() {
    let mut term = Terminal::new(5, 4);
    let mut direct = Terminal::new(5, 4);
    let command = b"\x1b[4H\x1b]133;C\x07a\r\nbc\r\ndef\r\ng\x1b]133;D\x07";
    term.feed(command);
    direct.feed_unbuffered(command);
    assert_eq!(term.last_command_output().unwrap(), "a\nbc\ndef\ng");
    let bytes = "ab\r\ncdefgh\r\nz\r\n".repeat(reflow::HISTORY_LIMIT / 4 + 7);
    term.feed(bytes.as_bytes());
    direct.feed_unbuffered(bytes.as_bytes());
    assert_eq!(term.history.len(), reflow::HISTORY_LIMIT);
    assert_eq!(term.history, direct.history);
    assert_eq!(term.rows, direct.rows);
}

#[test]
fn batched_erasure_matches_cellwise_erasure_and_later_writes() {
    let styles = [
        Style::default(),
        Style {
            fg: Color::Indexed(4),
            bg: Color::Rgb(12, 34, 56),
            bold: true,
            underline: Underline::Curly,
            inverse: true,
            ..Style::default()
        },
    ];
    for cols in 1..=12 {
        for prefix in ["", "abc", "中e\u{301}😀xyz", "0123456789ab"] {
            let mut source = Terminal::new(cols, 1);
            source.feed("\x1b]8;;https://example.org\x1b\\".as_bytes());
            source.feed(prefix.as_bytes());
            for recycled in [false, true] {
                let mut original = source.rows[0].clone();
                original.wrapped = Some(cols);
                for style in styles {
                    for start in 0..=cols {
                        for end in start..=cols {
                            let mut expected = Terminal::new(cols, 1);
                            expected.rows[0] = original.clone();
                            let mut actual = original.clone();
                            if recycled {
                                for row in [&mut actual, &mut expected.rows[0]]
                                {
                                    row.clear(styles[1]);
                                    row.write_text(
                                        0,
                                        'x',
                                        false,
                                        &styles[0].into(),
                                        &None,
                                    );
                                    row.wrapped = Some(cols);
                                }
                            }
                            expected.style = style.into();
                            for col in start..end {
                                expected.clear_cell(col, 0);
                            }
                            actual.erase(start..end, style);
                            assert_eq!(
                                actual, expected.rows[0],
                                "cols={cols} prefix={prefix:?} recycled={recycled} range={start}..{end}"
                            );
                            for col in [cols - 1, 0, cols / 2] {
                                let cell = Cell {
                                    content: Content::Text {
                                        text: CellText::new('Z', false),
                                    },
                                    style: style.into(),
                                    hyperlink: None,
                                };
                                actual.set(col, cell.clone());
                                expected.rows[0].set(col, cell);
                                assert_eq!(actual, expected.rows[0]);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn theme_reload_preserves_content_and_updates_color_reset_defaults() {
    let mut terminal = Terminal::new(8, 2);
    terminal.feed(b"one\r\ntwo\r\nthree\x1b[?1049hALT");
    terminal.feed(b"\x1b]4;42;#abcdef\x07");
    let rows = terminal.rows.clone();
    let history = terminal.history.clone();
    let inactive = terminal.inactive.rows.clone();
    let cursor = terminal.cursor;
    let revision = terminal.color_revision;
    let mut theme = Theme {
        foreground: 0x112233,
        background: 0x223344,
        cursor: 0x334455,
        ..Theme::default()
    };
    theme.palette[1] = 0x445566;
    terminal.set_theme(theme);
    assert_eq!(terminal.rows, rows);
    assert_eq!(terminal.history, history);
    assert_eq!(terminal.inactive.rows, inactive);
    assert_eq!(terminal.cursor, cursor);
    assert!(terminal.alternate);
    assert_ne!(terminal.color_revision, revision);
    assert_eq!(terminal.color(Color::Foreground), 0x112233);
    assert_eq!(terminal.color(Color::Background), 0x223344);
    assert_eq!(terminal.theme().cursor, 0x334455);
    assert_eq!(terminal.color(Color::Indexed(1)), 0x445566);
    assert_eq!(terminal.color(Color::Indexed(42)), indexed_color(42));

    terminal.feed(
        concat!(
            "\x1b]10;#ffffff\x07\x1b]11;#ffffff\x07",
            "\x1b]12;#ffffff\x07\x1b]4;1;#ffffff\x07",
            "\x1b]110\x07\x1b]111\x07\x1b]112\x07\x1b]104;1\x07",
        )
        .as_bytes(),
    );
    assert_eq!(terminal.color(Color::Foreground), 0x112233);
    assert_eq!(terminal.color(Color::Background), 0x223344);
    assert_eq!(terminal.theme().cursor, 0x334455);
    assert_eq!(terminal.color(Color::Indexed(1)), 0x445566);
    terminal.feed(b"\x1bc");
    assert_eq!(terminal.color(Color::Background), 0x223344);
}

#[test]
fn shared_ascii_attributes_survive_splitting_and_local_edits() {
    let mut t = Terminal::new(12, 3);
    t.feed(b"\x1b[31m\x1b]8;;https://example.org/\x07abcdef");
    let original = t.rows[0].clone();
    let link = original[0].hyperlink.clone();
    assert!(link.is_some());
    t.feed(b"ghij\x1b]8;;\x07\x1b[0m\x1b[H");
    t.resize(5, 4);
    assert_eq!(t.rows[1][4].hyperlink, link);
    t.feed("\x1b[1;2H中".as_bytes());
    assert!(t.rows[0][1].hyperlink.is_none());
    assert_eq!(t.rows[0][3].hyperlink, link);
    assert_eq!(t.rows[0][3].style().fg, Color::Indexed(1));
    assert_eq!(original[1].hyperlink, link);
    assert!(original[6].hyperlink.is_none());
}

#[test]
fn empty_snapshot_releases_a_previously_expanded_link() {
    let mut t = Terminal::new(10, 2);
    t.feed(b"\x1b]8;;https://example.org/\x07link\x1b]8;;\x07");
    let mut row = t.rows[0].clone();
    let link = Arc::downgrade(row[0].hyperlink.as_ref().unwrap());
    drop(t);
    row.clone_from(&Row::new(10, Style::default()));
    assert!(link.upgrade().is_none());
}

#[test]
fn scrolling_empty_lines_releases_the_oldest_compact_link() {
    let mut t = Terminal::new(80, 1);
    t.feed(b"\x1b]8;;https://example.org/\x07text\x1b]8;;\x07");
    let link = Arc::downgrade(t.rows[0][0].hyperlink.as_ref().unwrap());
    let allocation = t.rows[0].storage_id();
    t.feed(&b"\r\n".repeat(reflow::HISTORY_LIMIT + 1));
    assert_eq!(t.rows[0].storage_id(), allocation);
    assert!(link.upgrade().is_none());
}

#[test]
fn unicode_spans_match_individual_callbacks_across_wraps_and_splits() {
    let data = concat!(
        "文档中英e\u{301}😀日文\r\n甲乙丙丁戊己\r\n",
        "ab中\u{301}🙂👨\u{200d}💻abc\r\n",
        "⏸\u{fe0f}\tA\u{301}\u{308}文\u{85}字\r\n",
        "\x1b[?7l结束✈\u{fe0f}测\x1b[?7h\r\n",
        "\x1b[5;34m☀️ hello世界\r\n\x1b[0m末尾字",
    )
    .as_bytes();
    for cols in [2, 3, 5, 8, 15, 19] {
        for size in [1, 2, 3, 5, 8, 9, 17, 32, 97, data.len()] {
            let mut fast = Terminal::new(cols, 3);
            let mut slow = Terminal::new(cols, 3);
            for (i, chunk) in data.chunks(size).enumerate() {
                let desc = (cols, size, i);
                assert_eq!(fast.feed(chunk), slow.feed_unbuffered(chunk));
                assert_eq!(fast.cursor, slow.cursor, "{desc:?}");
                assert_eq!(fast.pending_wrap, slow.pending_wrap, "{desc:?}");
                assert_eq!(fast.preceding, slow.preceding, "{desc:?}");
                assert_eq!(fast.rows, slow.rows, "{desc:?}");
                assert_eq!(fast.history, slow.history, "{desc:?}");
                assert_eq!(fast.has_blinking_text(), slow.has_blinking_text());
            }
            fast.resize(7, 9);
            slow.resize(7, 9);
            assert_eq!(fast.rows, slow.rows);
            assert_eq!(fast.history, slow.history);
        }
    }
}

#[test]
fn text_and_blink_caches_follow_writes_but_preserve_the_snapshot() {
    let mut t = Terminal::new(20, 2);
    let range = t.line_selection(Position { row: 0, col: 0 });
    let text = |t: &Terminal| t.selected_text(range);
    t.feed("prefix\x1b[5m中文\x1b[0m".as_bytes());
    assert_eq!(text(&t), "prefix中文\n");
    assert!(t.has_blinking_text());
    let snapshot = t.visible_snapshot();
    t.feed(b"\x1b[7G\x1b[K");
    assert_eq!(text(&t), "prefix\n");
    assert!(!t.has_blinking_text());
    t.feed(b"\x1b[5mA\x1b[0m");
    assert_eq!(text(&t), "prefixA\n");
    assert!(t.has_blinking_text());
    t.feed(b"\x1b[2K");
    assert!(!t.has_blinking_text());
    assert_eq!(text(&t), "\n");
    assert_eq!(text(&snapshot), "prefix中文\n");
    assert!(snapshot.has_blinking_text());
}

#[test]
fn partial_run_overwrite_preserves_both_edges_and_attributes() {
    let mut t = Terminal::new(20, 2);
    t.feed(b"\x1b[31m0123456789");
    let before = t.rows[0].clone();
    assert_eq!(t.rows[0][4].style().fg, Color::Indexed(1));
    t.feed(b"\x1b[4Gabc\x1b[9GDEFG\x1b[11G\x1b[K");
    assert_eq!(t.rows[0].cells.ascii(), Some(&b"012abc67DE"[..]));
    let range = t.line_selection(Position { row: 0, col: 0 });
    assert_eq!(t.selected_text(range), "012abc67DE\n");
    assert_eq!(
        before[3].content,
        Content::Text {
            text: CellText::new('3', false)
        }
    );
    t.feed(b"\x1b[4G\x1b[32mX");
    assert_eq!(t.rows[0][3].style().fg, Color::Indexed(2));
    assert_eq!(t.rows[0][4].style().fg, Color::Indexed(1));
    assert_eq!(t.selected_text(range), "012Xbc67DE\n");
}

#[test]
fn erasing_a_link_releases_it_in_both_compact_and_edited_rows() {
    for edit in [false, true] {
        let mut t = Terminal::new(12, 2);
        t.feed(b"a\x1b]8;;https://example.org/\x07bc\x1b]8;;\x07");
        if edit {
            t.feed(b"\r\x1b[31mA");
        }
        let link = Arc::downgrade(t.rows[0][1].hyperlink.as_ref().unwrap());
        t.feed(b"\x1b[2G\x1b[K");
        let snapshot = t.rows[0].clone();
        drop(t);
        assert!(link.upgrade().is_none());
        assert!(snapshot[1].hyperlink.is_none());
    }
}

#[test]
fn styled_text_survives_split_input_snapshots_and_width_changes() {
    let bytes = concat!(
        "\x1b[32m开头\x1b[0m abc\x1b[5m中\u{301}尾\x1b[0m",
        "\x1b]8;;https://example.com/\x07link💡\x1b]8;;\x07",
        " \x1b[34m末\x1b[0m\r\n",
    )
    .as_bytes();
    for size in 1..=bytes.len() {
        let mut t = Terminal::new(22, 3);
        let mut direct = Terminal::new(22, 3);
        for chunk in bytes.chunks(size) {
            t.feed(chunk);
            direct.feed_unbuffered(chunk);
        }
        assert_eq!(t.rows, direct.rows);
        let snapshot = t.visible_snapshot();
        assert_eq!(snapshot.rows, direct.rows);
        assert!(snapshot.has_blinking_text());
        for width in [5, 7, 23] {
            t.resize(width, 10);
            direct.resize(width, 10);
            assert_eq!(t.rows, direct.rows);
            assert_eq!(t.cursor, direct.cursor);
        }
    }
}

#[test]
fn utf8_c1_controls_survive_a_split_sequence() {
    for control in 0x80..=0x9f {
        let mut whole = Terminal::new(12, 4);
        let mut split = Terminal::new(12, 4);
        whole.feed(&[b'A', 0xc2, control, b'B']);
        split.feed(&[b'A', 0xc2]);
        split.feed(&[control, b'B']);
        assert_eq!(whole.cursor, split.cursor, "{control:#x}");
        assert_eq!(whole.rows, split.rows, "{control:#x}");
        assert_eq!(whole.preceding, split.preceding, "{control:#x}");
    }
}

#[test]
fn only_an_explicit_frame_boundary_skips_redraw_coalescing() {
    let frame = "\x1b[?2026hchange\x1b[?2026l";
    for tail in ["", "text", "\x1b[2J", "\x18more", "\x1b[?2026h"] {
        let input = format!("{frame}{tail}");
        for split in 0..=input.len() {
            let mut term = Terminal::new(32, 4);
            term.feed(&input.as_bytes()[..split]);
            term.feed(&input.as_bytes()[split..]);
            assert_eq!(
                term.synchronized_update_complete(),
                tail.is_empty(),
                "split {split}, tail {tail:?}"
            );
            assert_eq!(
                term.synchronized_until().is_some(),
                tail == "\x1b[?2026h"
            );
        }
    }
    let mut term = Terminal::new(32, 4);
    term.feed(b"\x1b[?2026l");
    assert!(!term.synchronized_update_complete());
    term.sync_update = SynchronizedUpdate::Active(Instant::now());
    term.feed(b"\x1b[?2026l");
    assert!(!term.synchronized_update_complete());
    assert_eq!(term.synchronized_until(), None);
}
