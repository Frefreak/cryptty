//! Run with cargo run --release --example interaction.
use cryptty::render::Renderer;
use cryptty::terminal::{Position, Terminal, TextRange};
use cryptty::{marker, vim};
use std::hint::black_box;
use std::time::Instant;

fn measure<T>(name: &str, iterations: usize, mut f: impl FnMut() -> T) {
    black_box(f());
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(f());
    }
    let micros = start.elapsed().as_secs_f64() * 1e6 / iterations as f64;
    println!("{name} {micros:.3} us");
}

fn filled(line: &str, lines: usize) -> Terminal {
    let mut term = Terminal::new(160, 48);
    let output = format!("{line}\r\n").repeat(lines);
    for chunk in output.as_bytes().chunks(8192) {
        term.feed(chunk);
    }
    term
}

fn main() {
    let log = "2026-12-27 service completed in 42ms at src/lib.rs:125";
    let link = format!("{log} https://example.org/search?q=terminal");
    let rich = format!("\x1b[32m层级\x1b[0m {link} 文档 e\u{301} 😀");
    for (name, text) in [
        ("resize_log", log.to_string()),
        ("resize_styled", rich.clone()),
        ("resize_wrap", rich.repeat(4)),
        ("resize_ascii_wrap", log.repeat(8)),
        (
            "resize_osc8",
            format!("\x1b]8;;https://example.org/\x07{log}\x1b]8;;\x07"),
        ),
    ] {
        let mut term = filled(&text, 10_100);
        let mut cols = 145;
        measure(name, 12, || {
            cols = 305 - cols;
            term.resize(cols, 48);
            black_box(&term.rows);
        });
    }
    let mut term = filled(&rich, 48);
    measure("snapshot", 300, || term.visible_snapshot());
    measure("vim_enter", 80, || {
        vim::Session::new(term.visible_snapshot(), vec![])
    });
    term.cursor = (8, 12);
    let mut session = vim::Session::new(term.visible_snapshot(), vec![]);
    session.key(vim::Key::Enter, Instant::now());
    session.key(vim::Key::Escape, Instant::now());
    assert!(session.status().ends_with("NORMAL"));
    measure("vim_move", 400, || {
        session.key(vim::Key::Left, Instant::now());
        session.key(vim::Key::Right, Instant::now())
    });
    measure("markers", 30, || {
        marker::Session::new(
            term.visible_snapshot(),
            vec![],
            &marker::Options::default(),
        )
    });
    let word = Position { row: 10, col: 19 };
    let url = Position { row: 10, col: 78 };
    assert_eq!(term.selected_text(term.word_selection(word)), "service");
    assert!(term.link_at(word).is_none());
    assert_eq!(
        term.link_at(url).unwrap().uri,
        "https://example.org/search?q=terminal"
    );
    measure("hover_log", 2000, || term.link_at(word));
    measure("hover_link", 2000, || term.link_at(url));
    measure("word", 2000, || term.word_selection(word));
    term.cursor = (0, 47);
    measure("blink", 10000, || term.has_blinking_text());
    let range = TextRange::between(
        Position { row: 0, col: 0 },
        Position { row: 44, col: 0 },
    );
    measure("copy", 500, || term.selected_text(range));
    term.selection = Some(range);
    measure("selected_update", 500, || term.feed(b"\rstatus"));
    term.selection = None;
    measure("update", 10000, || term.feed(b"\rstatus"));
    let long = filled(&"log text ".repeat(850), 1);
    measure("hover_wrapped", 100, || {
        long.link_at(Position { row: 20, col: 20 })
    });
    let long = filled(&"abcdefghijklmnop".repeat(450), 1);
    measure("hover_token", 100, || {
        long.link_at(Position { row: 20, col: 20 })
    });
    measure("font_init", 4, || Renderer::new(17.).unwrap());
    let mut renderer = Renderer::new(17.).unwrap();
    let w = 160 * renderer.cell_width as u32;
    let h = 48 * renderer.cell_height as u32;
    let chars = (0x4e00..0x4f00)
        .filter_map(char::from_u32)
        .collect::<String>();
    let cjk = filled(&chars, 1);
    let start = Instant::now();
    renderer.draw(&cjk, w, h, "");
    println!(
        "cjk_first_frame {:.3} us",
        start.elapsed().as_secs_f64() * 1e6
    );
    let mut updates = [b"\rupdate1", b"\rupdate2"].into_iter().cycle();
    measure("sw_small", 500, || {
        term.feed(updates.next().unwrap());
        renderer.draw(&term, w, h, "");
        black_box(&renderer.pixels);
    });
    let scroll: Vec<_> =
        (0..100).map(|i| format!("\r\n{i:04} {rich}")).collect();
    let mut scroll = scroll.iter().cycle();
    measure("sw_counter", 80, || {
        term.feed(scroll.next().unwrap().as_bytes());
        renderer.draw(&term, w, h, "");
        black_box(&renderer.pixels);
    });
    let lines: Vec<_> = (0..26)
        .map(|i| {
            let text: String =
                (0..144).map(|x| char::from(b'a' + (i + x) % 26)).collect();
            format!("\r\n\x1b[36m{text}\x1b[0m")
        })
        .collect();
    for line in lines.iter().cycle().take(48) {
        term.feed(line.as_bytes());
    }
    let mut lines = lines.iter().cycle().skip(48);
    measure("sw_scroll", 80, || {
        term.feed(lines.next().unwrap().as_bytes());
        renderer.draw(&term, w, h, "");
        black_box(&renderer.pixels);
    });
}
