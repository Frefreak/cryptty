//! Inspect proposals before overlap resolution in an offline ANSI replay.
#![cfg(not(test))]

use std::io::{self, BufRead};

use anyhow::{Result, ensure};
use cryptty::marker::{Options, Segment, Session, Target};
use cryptty::terminal::{Position, Terminal};
use cryptty::tmux::PaneText;
use cryptty::{terminal, tmux};
use serde::Deserialize;

// Compile the private scanners in this example without exporting them.
#[allow(dead_code)]
mod commands {
    include!("../src/marker/commands.rs");
}

#[path = "../src/text_token.rs"]
mod text_token;

mod rendered_text {
    pub fn reference(_: &str) -> Option<&str> {
        unreachable!("the copy scanner never opens the media scanner")
    }
}

#[allow(dead_code)]
mod recognize {
    include!("../src/marker/recognize.rs");

    // CellText::append_to is private to the library.
    trait Append {
        fn append_to(&self, out: &mut String);
    }

    impl Append for crate::terminal::CellText {
        fn append_to(&self, out: &mut String) {
            out.extend(self.chars());
        }
    }

    pub fn commands(pane: &PaneText, options: &Options) -> Vec<Target> {
        let history = HashSet::new();
        scan(pane, true, |line| {
            command_range(line, &pane.terminal, options, &history)
                .and_then(|range| target(line, range))
                .into_iter()
                .collect()
        })
    }

    pub fn pool(pane: &PaneText, options: &Options) -> Vec<Target> {
        let display = &pane.terminal;
        let history = HashSet::new();
        scan(pane, true, |line| {
            let command = command_range(line, display, options, &history);
            let styled = styled_candidates(line, display, options);
            let tokens = token_candidates(line, options);
            command
                .into_iter()
                .chain(tokens.into_iter().chain(styled).map(|c| c.range))
                .filter_map(|range| target(line, range))
                .collect()
        })
    }
}

#[derive(Deserialize)]
struct Input {
    cols: usize,
    source: String,
    #[serde(default)]
    commands: bool,
}

fn strings(targets: Vec<Target>) -> Vec<String> {
    targets.into_iter().map(|t| t.text).collect()
}

fn main() -> Result<()> {
    let options = Options::default();
    for line in io::stdin().lock().lines() {
        let Input {
            cols,
            source,
            commands,
        } = serde_json::from_str(&line?)?;
        ensure!((16..=256).contains(&cols) && source.len() <= 32 * 1024);
        let mut screen = Terminal::new(cols, 32);
        screen.feed(source.as_bytes());
        let pane = PaneText {
            origin: Position { row: 0, col: 0 },
            terminal: screen.visible_snapshot(),
        };
        let raw = strings(recognize::pool(&pane, &options));
        let spans =
            commands.then(|| strings(recognize::commands(&pane, &options)));
        let session = Session::new(screen, vec![pane], &options);
        let kept = strings(session.visible_targets());
        ensure!(kept.iter().all(|s| raw.contains(s)));
        if let Some(spans) = spans {
            ensure!(spans.iter().all(|s| raw.contains(s)));
            println!("{}", serde_json::to_string(&(raw, kept, spans))?);
        } else {
            println!("{}", serde_json::to_string(&(raw, kept))?);
        }
    }
    Ok(())
}
