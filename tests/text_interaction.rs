use cryptty::terminal::{Position, Terminal, TextRange};

fn p(row: usize, col: usize) -> Position {
    Position { row, col }
}

#[test]
fn long_url_survives_soft_wrapping_at_every_cell() {
    let uri = format!(
        "https://example.com/auth?scope={}&redirect=https%3A%2F%2Fexample.com%2Fcallback&state=test#result",
        "read%20write%20".repeat(30),
    );
    let mut terminal = Terminal::new(31, 30);
    terminal.feed(uri.as_bytes());
    for index in 0..uri.len() {
        let link = terminal.link_at(p(index / 31, index % 31)).unwrap();
        assert_eq!(link.uri, uri);
    }
    let range = TextRange::between(p(0, 0), p(uri.len() / 31, uri.len() % 31));
    assert_eq!(terminal.selected_text(range), uri);
}

#[test]
fn hard_line_breaks_stay_separate_even_with_matching_underlines() {
    let mut terminal = Terminal::new(40, 4);
    terminal.feed(b"\x1b[4;34m https://example.com/first\r\n continuation?state=second\x1b[0m");
    assert_eq!(
        terminal.link_at(p(0, 10)).unwrap().uri,
        "https://example.com/first"
    );
    assert!(terminal.link_at(p(1, 5)).is_none());
    assert_eq!(
        terminal.selected_text(TextRange::between(p(0, 0), p(1, 26))),
        " https://example.com/first\n continuation?state=second"
    );
}

#[test]
fn osc8_target_is_independent_of_display_text() {
    let mut terminal = Terminal::new(40, 4);
    terminal.feed(b"\x1b]8;;https://example.com/full?one=1&two=2\x1b\\Open login page\x1b]8;;\x1b\\");
    let link = terminal.link_at(p(0, 5)).unwrap();
    assert_eq!(link.uri, "https://example.com/full?one=1&two=2");
    assert_eq!(terminal.selected_text(link.range), "Open login page");
    terminal.feed(b"\r\n\x1b]8;;mailto:test@example.com\x07mail\x1b]8;;\x07");
    assert!(terminal.link_at(p(1, 1)).is_none());
}

#[test]
fn punctuation_and_balanced_parentheses_preserve_the_url() {
    let mut terminal = Terminal::new(80, 4);
    terminal.feed(b"See (https://example.com/a_(b)?q=x&other=y#part).\r\nmailto:test@example.com");
    assert_eq!(
        terminal.link_at(p(0, 15)).unwrap().uri,
        "https://example.com/a_(b)?q=x&other=y#part"
    );
    assert!(
        terminal
            .link_at(p(
                0,
                5 + "https://example.com/a_(b)?q=x&other=y#part".len()
            ))
            .is_none()
    );
    assert!(terminal.link_at(p(1, 5)).is_none());
}

#[test]
fn chinese_comma_after_parenthesized_url_is_excluded() {
    let prefix = "已创建 MR !1071 (";
    let uri = "http://192.168.2.101/even/applications/backend/admin-portal/-/merge_requests/1071";
    let start = unicode_width::UnicodeWidthStr::width(prefix);
    for cols in [32, 80, 160] {
        let mut terminal = Terminal::new(cols, 8);
        terminal.feed(format!("{prefix}{uri})，题为：").as_bytes());
        for index in start..start + uri.len() {
            let link = terminal.link_at(p(index / cols, index % cols)).unwrap();
            assert_eq!(link.uri, uri);
            assert_eq!(terminal.selected_text(link.range), uri);
        }
        let end = start + uri.len();
        assert!(terminal.link_at(p(end / cols, end % cols)).is_none());
    }
}

#[test]
fn automatic_links_and_markers_agree_on_prose_boundaries() {
    use cryptty::marker::{Options, Session};
    use unicode_width::UnicodeWidthStr;

    for uri in [
        "https://example.com/a_(b_(c))?x=1,2",
        "http://[::1]:8080/中文/%29%EF%BC%8C",
        "http://ci.example:8080/job/服务端/job/中台-后端/616/console",
        "https://example.com/café/abc后文",
        "https://example.com/cafe\u{301}",
        "https://example.com?搜索=中文",
        "https://example.com#章节",
        "file:///tmp/报告（终稿）.txt",
        "file:///tmp/report.txt",
    ] {
        for suffix in [
            "),more",
            "，题为：",
            "）后文",
            "。后文",
            "'label",
            "”后文",
            "」后文",
            "│other",
        ] {
            for cols in [18, 29, 120] {
                let mut terminal = Terminal::new(cols, 12);
                terminal
                    .feed(format!("(\x1b[34m{uri}{suffix}\x1b[0m").as_bytes());
                let session = Session::new(
                    terminal.visible_snapshot(),
                    Vec::new(),
                    &Options::default(),
                );
                let targets = session.visible_targets();
                assert_eq!(targets.len(), 1, "{uri}{suffix}");
                assert_eq!(targets[0].text, uri);
                let segments = &targets[0].segments;
                assert_eq!(
                    segments.iter().map(|s| s.columns).sum::<usize>(),
                    uri.width()
                );
                let mut pos = p(0, 1);
                for _ in 0..uri.width() {
                    let link = terminal.link_at(pos).unwrap();
                    assert_eq!(link.uri, uri);
                    assert_eq!(terminal.selected_text(link.range), uri);
                    pos.col += 1;
                    if pos.col == terminal.rows[pos.row].wrapped.unwrap_or(cols)
                    {
                        pos = p(pos.row + 1, 0);
                    }
                }
                assert!(terminal.link_at(pos).is_none());
            }
        }
    }
}

#[test]
fn non_ascii_host_leaves_no_automatic_link_or_marker() {
    use cryptty::marker::{Options, Session};

    let mut terminal = Terminal::new(40, 3);
    terminal.feed("https://中文.example".as_bytes());
    assert!(terminal.link_at(p(0, 0)).is_none());
    let session = Session::new(
        terminal.visible_snapshot(),
        Vec::new(),
        &Options::default(),
    );
    assert!(session.visible_targets().is_empty());
}

#[test]
fn explicit_links_preserve_punctuation_in_the_uri() {
    let uri = "https://中文.example/a)，题为：";
    let mut terminal = Terminal::new(40, 3);
    terminal.feed(format!("\x1b]8;;{uri}\x07label\x1b]8;;\x07").as_bytes());
    assert_eq!(terminal.link_at(p(0, 2)).unwrap().uri, uri);
}

#[test]
fn selection_includes_wide_and_combining_characters_without_wrap_padding() {
    let mut terminal = Terminal::new(4, 4);
    terminal.feed("abc中e\u{301}".as_bytes());
    assert_eq!(
        terminal.selected_text(TextRange::between(p(0, 0), p(1, 3))),
        "abc中e\u{301}"
    );
    let range = terminal.selection_between(p(1, 1), p(1, 2));
    assert_eq!(range, TextRange::between(p(1, 0), p(1, 2)));
    assert_eq!(terminal.selected_text(range), "中");
}

#[test]
fn wrap_metadata_follows_scrolling_and_alternate_screen() {
    let mut terminal = Terminal::new(20, 3);
    terminal.feed(b"header\r\nhttps://example.com/a-long-url");
    terminal.feed(b"\r\nnext");
    assert_eq!(
        terminal.link_at(p(0, 10)).unwrap().uri,
        "https://example.com/a-long-url"
    );
    terminal.feed(b"\x1b[?1049hother\x1b[?1049l");
    assert_eq!(
        terminal.link_at(p(0, 10)).unwrap().uri,
        "https://example.com/a-long-url"
    );
    terminal.feed(b"\x1b[2J");
    assert!(terminal.rows.iter().all(|row| row.wrapped.is_none()));
}

#[test]
fn editing_rows_breaks_links_at_the_changed_boundary() {
    for edit in *b"LM" {
        let mut terminal = Terminal::new(20, 4);
        terminal.feed(b"https://example.com/a-long-url\r\nunrelated");
        terminal.feed(&[27, b'[', b'2', b';', b'1', b'H', 27, b'[', edit]);
        assert_eq!(
            terminal.link_at(p(0, 10)).unwrap().uri,
            "https://example.com/"
        );
    }
}

#[test]
fn clicking_a_wide_character_without_drag_keeps_selection_empty() {
    let mut terminal = Terminal::new(20, 3);
    terminal.feed("中".as_bytes());
    let range = terminal.selection_between(p(0, 1), p(0, 1));
    assert_eq!(range.start, range.end);
}

#[test]
fn automatic_wrap_after_scrolling_keeps_link_continuous() {
    let mut terminal = Terminal::new(20, 2);
    terminal.feed(b"header\r\nhttps://example.com/a-long-url");
    assert_eq!(
        terminal.link_at(p(1, 3)).unwrap().uri,
        "https://example.com/a-long-url"
    );
}

#[test]
fn shrinking_then_growing_does_not_join_unrelated_rows() {
    let mut terminal = Terminal::new(10, 3);
    terminal.feed(b"https://a/bbbbb\x1b[H");
    terminal.resize(10, 1);
    terminal.resize(10, 3);
    terminal.feed(b"\x1b[2;1Hsuffix");
    assert_eq!(terminal.link_at(p(0, 3)).unwrap().uri, "https://a/");
}

#[test]
fn double_click_keeps_paths_and_unicode_words() {
    let mut t = Terminal::new(80, 3);
    t.feed("foo.bar-baz /usr/local/bin  变量_name2 cafe\u{301}".as_bytes());
    for (col, expected) in [
        (4, "foo.bar-baz"),
        (13, "/usr/local/bin"),
        (26, "  "),
        (28, "变量_name2"),
        (40, "cafe\u{301}"),
    ] {
        assert_eq!(t.selected_text(t.word_selection(p(0, col))), expected);
    }
}

#[test]
fn double_click_crosses_soft_wraps_and_skips_wide_padding() {
    let mut t = Terminal::new(4, 5);
    t.feed("abc中e\u{301}文".as_bytes());
    assert_eq!(
        t.selected_text(t.word_selection(p(1, 1))),
        "abc中e\u{301}文"
    );
}

#[test]
fn triple_click_selects_one_logical_line_and_its_newline() {
    let mut t = Terminal::new(6, 5);
    t.feed(b"first logical line\r\nnext");
    let range = t.line_selection(p(1, 2));
    assert_eq!(t.selected_text(range), "first logical line\n");
    assert_eq!(t.selected_text(t.line_selection(p(3, 2))), "next\n");
}

#[test]
fn echoed_interrupt_suffix_is_excluded_from_plain_urls_and_word_selection() {
    let uri = "https://asdf/asdfasdfasdf/adfasdf";
    let mut t = Terminal::new(12, 5);
    t.feed(format!("{uri}^C^C").as_bytes());
    let position = p(1, 3);
    assert_eq!(t.link_at(position).unwrap().uri, uri);
    assert_eq!(t.selected_text(t.word_selection(position)), uri);
    let suffix = p(uri.len() / 12, uri.len() % 12);
    assert!(t.link_at(suffix).is_none());
    assert_eq!(t.selected_text(t.word_selection(suffix)), "^");
}

#[test]
fn literal_interrupt_text_in_osc8_targets_remains_intact() {
    let mut t = Terminal::new(40, 3);
    t.feed(b"\x1b]8;;https://example.com/^C\x07label\x1b]8;;\x07");
    assert_eq!(t.link_at(p(0, 2)).unwrap().uri, "https://example.com/^C");
}

#[test]
fn echoed_interrupt_is_excluded_when_a_url_has_a_label_or_brackets() {
    for token in ["URL=https://example.com/x", "(https://example.com/x)"] {
        let mut t = Terminal::new(80, 3);
        t.feed(format!("{token}^C").as_bytes());
        assert_eq!(
            t.selected_text(t.word_selection(p(0, 10))),
            token.trim_matches(['(', ')'])
        );
        assert_eq!(t.link_at(p(0, 15)).unwrap().uri, "https://example.com/x");
    }
}

#[test]
fn tmux_separator_stops_path_selection_and_extra_characters_are_configurable() {
    let mut t = Terminal::new(80, 3);
    t.feed("left│/Users/even/.cargo/bin/cryptty".as_bytes());
    assert_eq!(
        t.selected_text(t.word_selection(p(0, 15))),
        "/Users/even/.cargo/bin/cryptty"
    );
    assert_eq!(t.selected_text(t.word_selection(p(0, 4))), "│");
    t.word_characters = "_".into();
    assert_eq!(t.selected_text(t.word_selection(p(0, 8))), "Users");
    t.feed(b"\x1bc");
    assert_eq!(t.word_characters, "_");
    t.feed(b"foo.bar_baz");
    assert_eq!(t.selected_text(t.word_selection(p(0, 5))), "bar_baz");
}

#[test]
fn selection_survives_queries_and_output_away_from_selected_text() {
    let mut t = Terminal::new(20, 4);
    t.feed(b"selected word\r\nother");
    let range = t.word_selection(p(0, 2));
    t.selection = Some(range);
    for bytes in [b"\x1b[6n".as_slice(), b" text", b"\x1b]2;title\x07"] {
        t.feed(bytes);
        assert_eq!(t.selection, Some(range));
        assert_eq!(t.selected_text(range), "selected");
    }
    t.feed(b"\x1b[Hselected");
    assert_eq!(t.selection, Some(range));
    t.feed(b"\x1b[HX");
    assert_eq!(t.selection, None);
}

#[test]
fn selection_follows_scrolling_until_selected_rows_leave_the_screen() {
    let mut t = Terminal::new(12, 3);
    t.feed(b"first\r\nselected\r\nlast");
    t.selection = Some(t.word_selection(p(1, 1)));
    t.feed(b"\r\nnew");
    let range = t.selection.unwrap();
    assert_eq!(range, TextRange::between(p(0, 0), p(0, 8)));
    assert_eq!(t.selected_text(range), "selected");
    t.feed(b"\r\nnext");
    assert_eq!(t.selection, None);
}

#[test]
fn line_selection_tracks_reverse_scroll_with_exclusive_row_endpoint() {
    let mut t = Terminal::new(12, 4);
    t.feed(b"first\r\nselected\r\nthird");
    t.selection = Some(t.line_selection(p(1, 2)));
    t.feed(b"\x1b[H\x1bM");
    let range = t.selection.unwrap();
    assert_eq!(range, TextRange::between(p(2, 0), p(3, 0)));
    assert_eq!(t.selected_text(range), "selected\n");
    t.feed(b"\x1bM\x1bM");
    assert_eq!(t.selection, None);
}

#[test]
fn scrolling_region_preserves_outside_selection_and_clears_partial_overlap() {
    let mut t = Terminal::new(12, 4);
    t.feed(b"outside\r\nsecond\r\nthird\r\nfourth");
    t.feed(b"\x1b[2;4r");
    let range = t.word_selection(p(0, 1));
    t.selection = Some(range);
    t.feed(b"\x1b[S");
    assert_eq!(t.selection, Some(range));
    t.selection = Some(TextRange::between(p(0, 0), p(1, 3)));
    t.feed(b"\x1b[S");
    assert_eq!(t.selection, None);
}

#[test]
fn edits_and_screen_switches_invalidate_affected_selection() {
    for edit in [b"\x1b[H\x1b[K".as_slice(), b"\x1b[H\x1b[@", b"\x1b[?1049h"] {
        let mut t = Terminal::new(12, 3);
        t.feed(b"selected");
        t.selection = Some(t.word_selection(p(0, 1)));
        t.feed(edit);
        assert_eq!(t.selection, None, "{edit:?}");
    }
    let mut t = Terminal::new(12, 3);
    t.feed("中文".as_bytes());
    t.selection = Some(t.word_selection(p(0, 1)));
    t.feed(b"\x1b[1;2HX");
    assert_eq!(t.selection, None);
}

#[test]
fn copying_styled_selected_text_keeps_only_characters() {
    let mut source = Terminal::new(20, 3);
    source.feed(b"\x1b[31;44;4mred\x1b[7m inverse\x1b[0m");
    let range = TextRange::between(p(0, 0), p(0, 11));
    source.selection = Some(range);
    let copied = source.selected_text(range);
    assert_eq!(copied, "red inverse");
    assert_eq!(
        cryptty::input::paste(&copied, true),
        b"\x1b[200~red inverse\x1b[201~"
    );
    let mut destination = Terminal::new(20, 3);
    destination.feed(&cryptty::input::paste(&copied, false));
    assert_eq!(destination.selected_text(range), "red inverse");
    for col in 0..11 {
        assert_eq!(destination.cell_style(col, 0), Default::default());
    }
}

#[test]
fn file_links_support_plain_wrapped_uris_and_osc8_targets() {
    for uri in ["file:///tmp/a%20b.txt", "FILE://localhost/tmp/test"] {
        let mut terminal = Terminal::new(12, 5);
        terminal.feed(uri.as_bytes());
        for index in 0..uri.len() {
            assert_eq!(
                terminal.link_at(p(index / 12, index % 12)).unwrap().uri,
                uri
            );
        }
        let mut terminal = Terminal::new(40, 2);
        terminal
            .feed(format!("\x1b]8;;{uri}\x07open file\x1b]8;;\x07").as_bytes());
        assert_eq!(terminal.link_at(p(0, 3)).unwrap().uri, uri);
    }
}

#[test]
fn automatic_links_cross_narrow_rows_and_stop_at_delimiters() {
    let mut t = Terminal::new(3, 12);
    t.feed("H file F<HTtPs://e.org/例> ok".as_bytes());
    let link = t.link_at(p(3, 1)).unwrap();
    assert_eq!(link.uri, "HTtPs://e.org/例");
    assert_eq!(link.range.start, p(3, 0));
    assert!(t.link_at(p(2, 1)).is_none());
    assert_eq!(t.link_at(p(6, 0)), Some(link));
}

#[test]
fn a_configured_interrupt_suffix_can_start_on_the_next_row() {
    let mut t = Terminal::new(8, 4);
    t.word_characters.push('^');
    t.feed(b"https://exam.org^C^C");
    let url = t.word_selection(p(0, 1));
    assert_eq!(url.end, p(1, 8));
    assert_eq!(t.selected_text(url), "https://exam.org");
    assert_eq!(t.selected_text(t.word_selection(p(2, 1))), "^C^C");
}
