//! Score synthetic ANSI inputs without opening a terminal or a file target.
use std::io::{self, BufRead};

use anyhow::{Result, ensure};
use cryptty::marker::{Options, Session};
use cryptty::terminal::Terminal;
use serde::Deserialize;

#[derive(Deserialize)]
struct Input {
    cols: usize,
    source: String,
}

fn main() -> Result<()> {
    for line in io::stdin().lock().lines() {
        let Input { cols, source } = serde_json::from_str(&line?)?;
        ensure!((16..=256).contains(&cols) && source.len() <= 2048);
        let mut screen = Terminal::new(cols, 32);
        screen.feed(source.as_bytes());
        let session = Session::new(screen, vec![], &Options::default());
        let texts: Vec<_> = session
            .visible_targets()
            .into_iter()
            .map(|target| target.text)
            .collect();
        println!("{}", serde_json::to_string(&texts)?);
    }
    Ok(())
}
