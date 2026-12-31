//! Replay synthetic media references in an isolated working directory.
use std::io::{self, BufRead};
use std::path::Path;

use anyhow::{Result, ensure};
use cryptty::marker::Session;
use cryptty::rendered_text::{self, Format, Options};
use cryptty::terminal::{Position, Terminal};
use cryptty::tmux::PaneText;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Case {
    cols: usize,
    filename: String,
    lines: Vec<String>,
}

#[derive(Serialize)]
struct Score {
    selected: bool,
    extra: usize,
    preview: bool,
    error: bool,
}

fn fixture_text(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || " ._()-[]!@".contains(c))
}

fn replay(case: Case) -> Result<Score> {
    ensure!((16..=256).contains(&case.cols));
    ensure!(case.filename.ends_with(".png") && case.filename.len() < 200);
    ensure!(fixture_text(&case.filename));
    ensure!((1..=8).contains(&case.lines.len()));
    let source = case.lines.join("\r\n");
    ensure!(source.len() < 384 && case.lines.iter().all(|s| fixture_text(s)));

    // No path separators, home expansion or terminal escapes in the input.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(case.filename);
    image::RgbaImage::new(4, 4).save(&path)?;
    let mut screen = Terminal::new(case.cols, 32);
    screen.working_directory = Some(dir.path().into());
    screen.feed(source.as_bytes());
    let pane = || PaneText {
        origin: Position { row: 0, col: 0 },
        terminal: screen.visible_snapshot(),
    };
    let hits =
        Session::media(screen.visible_snapshot(), pane()).visible_targets();
    let selected = hits.iter().any(|t| Path::new(&t.text) == path);
    let options = Options {
        enabled: vec![Format::Image],
    };
    let result = rendered_text::prepare(
        screen.visible_snapshot(),
        pane(),
        &options,
        &|| true,
    );
    Ok(Score {
        selected,
        extra: hits.len() - usize::from(selected),
        preview: matches!(result, Ok(Some(_))),
        error: result.is_err(),
    })
}

fn main() -> Result<()> {
    for line in io::stdin().lock().lines() {
        let score = replay(serde_json::from_str(&line?)?)?;
        println!("{}", serde_json::to_string(&score)?);
    }
    Ok(())
}
