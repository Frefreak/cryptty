//! Run with cargo run --release --example throughput.
use cryptty::{render::Renderer, terminal::Terminal};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let line = "0123 INFO service worker request completed in 42ms";
    for (name, body) in [
        ("ascii", line.to_owned()),
        ("short", "ok".into()),
        ("alternate", line.to_owned()),
        ("mixed", format!("{line}\r\n{}\r\nok", line.repeat(3))),
        ("marks", "e\u{301}".repeat(40)),
        ("wrap", line.repeat(8)),
        ("sgr", format!("\x1b[32m{line}\x1b[0m")),
        (
            "unicode",
            "文档与终端 café e\u{301} 世界 😀 编译完成".into(),
        ),
        ("redraw", format!("\x1b[2K\r{line}\x1b[12Dupdated\x1b[K")),
        (
            "link",
            format!("\x1b]8;;https://example.com/\x1b\\{line}\x1b]8;;\x1b\\"),
        ),
        ("rgb", format!("\x1b[38;2;54;120;33m{line}\x1b[0m")),
    ] {
        let mut term = Terminal::new(120, 40);
        term.feed(b"\x1b]0;benchmark\x07");
        if name == "alternate" {
            term.feed(b"\x1b[?1049h");
        }
        let chunk = format!("{body}\r\n").repeat(128);
        let run = |term: &mut Terminal| {
            for part in chunk.as_bytes().chunks(8192) {
                black_box(term.feed(part));
            }
        };
        for _ in 0..90 {
            run(&mut term);
        }
        let count = 12_000_000 / chunk.len().max(2048);
        let start = Instant::now();
        for _ in 0..count {
            run(&mut term);
        }
        let elapsed = start.elapsed().as_secs_f64();
        black_box(&term);
        println!(
            "{name} {:.2} MB/s",
            chunk.len() as f64 * count as f64 / elapsed / 1e6
        );
    }
    let mut renderer = Renderer::new(14.).unwrap();
    let mut term = Terminal::new(120, 40);
    term.feed(format!("{line}{line}\r\n").repeat(40).as_bytes());
    let w = (renderer.cell_width * 120) as u32;
    let h = (renderer.cell_height * 40) as u32;
    renderer.draw(&term, w, h, "");
    for (name, count) in [("cursor", 2000), ("full", 80), ("alpha", 20)] {
        if name == "alpha" {
            renderer.set_opacity(0.8.try_into().unwrap());
        }
        let start = Instant::now();
        for i in 0..count {
            term.cursor.0 = i % 80;
            if name != "cursor" {
                renderer.invalidate();
            }
            renderer.draw(&term, w, h, "");
            black_box(&renderer.pixels);
        }
        let micros = start.elapsed().as_secs_f64() * 1e6 / count as f64;
        let checksum = renderer.pixels.iter().fold(0u64, |sum, &pixel| {
            sum.rotate_left(7).wrapping_add(u64::from(pixel))
        });
        println!("{name} {micros:.2} us/frame {checksum:016x}");
    }
}
