//! Generate synthetic, labelled tmux fixtures and run the current recognizers.
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use cryptty::marker::{Options, Session};
use cryptty::terminal::{Content, Position, Terminal};
use cryptty::tmux::PaneText;
use serde_json::{Value, json};

const ROWS: usize = 12;
const MEDIA: &str = "reports/weekly/screenshots/desktop/preview-night.png";
const URL: &str = "https://example.org/reports/weekly/screenshots/desktop";
const COMMAND: &str =
    "git log --oneline --decorate --graph --all --max-count=30";

struct Server<'a>(&'a Path);

impl Server<'_> {
    fn tmux(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("tmux")
            .env_remove("TMUX")
            .args(["-f", "/dev/null", "-S"])
            .arg(self.0)
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "tmux: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]);
    }
}

fn capture(
    dir: &Path,
    cols: usize,
    input: &str,
    screen: &Terminal,
) -> Result<(Terminal, Value)> {
    let isolated = tempfile::tempdir_in(dir)?;
    let socket = isolated.path().join("socket");
    let server = Server(&socket);
    fs::write(dir.join("fixture"), input)?;
    server.tmux(&[
        "new-session",
        "-d",
        "-x",
        &cols.to_string(),
        "-y",
        &ROWS.to_string(),
        "-c",
        dir.to_str().context("non-UTF8 fixture directory")?,
        "/bin/sh",
        "-c",
        "cat fixture; exec sleep 30",
    ])?;
    let mut expected = Vec::new();
    for row in &screen.rows {
        let mut line = String::new();
        for cell in row.iter() {
            if let Content::Text { text } = &cell.content {
                line.extend(text.chars());
            }
        }
        expected.push(line.trim_end_matches(' ').to_owned());
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let physical = server.tmux(&["capture-pane", "-p"])?;
        if physical.lines().eq(expected.iter().map(String::as_str)) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "tmux grid mismatch: {physical:?}"
        );
        sleep(Duration::from_millis(15));
    }
    let physical = server.tmux(&["capture-pane", "-pN"])?;
    let joined = server.tmux(&["capture-pane", "-pJ"])?;
    let styled = server.tmux(&["capture-pane", "-peN"])?;
    let capture = format!("0 0 {cols} {ROWS}\n{physical}\0{joined}");
    let display = PaneText {
        origin: Position { row: 0, col: 0 },
        terminal: screen.visible_snapshot(),
    };
    let mut replay = display
        .remote_pane(&capture)
        .context("could not decode tmux capture")?
        .terminal;
    replay.working_directory = Some(dir.to_owned());
    ensure!(
        replay
            .rows
            .iter()
            .zip(&screen.rows)
            .all(|(a, b)| a.wrapped == b.wrapped),
        "wrap mismatch"
    );
    Ok((
        replay,
        json!({"ansi": styled, "joined": joined,
                        "physical": physical}),
    ))
}

struct Case {
    name: &'static str,
    source: String,
    expected: &'static str,
    relation: &'static str,
}

// Leave room at the right margin like a TUI with a padded content box.
fn reflow(text: &str, cols: usize, words: bool) -> String {
    let mut rest = text;
    let mut lines = Vec::new();
    while rest.len() > cols - 5 {
        let end = if words {
            rest[..cols - 5].rfind(' ').unwrap()
        } else {
            cols - 5
        };
        lines.push(&rest[..end]);
        rest = &rest[end + usize::from(words)..];
    }
    lines.push(rest);
    lines.join("\n  ")
}

fn cases(cols: usize) -> Vec<Case> {
    let media = format!("@media({MEDIA})");
    let mut cases = Vec::new();
    for (name, text, expected, words) in [
        ("media", media.as_str(), MEDIA, false),
        ("url", URL, URL, false),
        ("command", COMMAND, COMMAND, true),
    ] {
        let source = reflow(text, cols, words);
        if source != text {
            cases.push(Case {
                name,
                source,
                expected,
                relation: if words { "space" } else { "concat" },
            });
        }
        cases.push(Case {
            name,
            source: text.to_owned(),
            expected,
            relation: "native",
        });
    }
    let block = "for f in *.rs\n    echo $f\nend";
    cases.extend([
        Case {
            name: "fish",
            source: block.into(),
            expected: block,
            relation: "newline",
        },
        Case {
            name: "adjacent",
            source: "git status\ngit diff".into(),
            expected: "git status\ngit diff",
            relation: "separate",
        },
        Case {
            name: "prose",
            source: concat!(
                "Edit \x1b[34m~/.kimi-code/config.toml\x1b[0m ",
                "(e.g. right after \x1b[34mdefault_model\x1b[0m):"
            )
            .into(),
            expected: "~/.kimi-code/config.toml",
            relation: "native",
        },
        Case {
            name: "chinese",
            source: "请编辑 \x1b[34m./src/main.rs\x1b[0m，随后重试。".into(),
            expected: "./src/main.rs",
            relation: "native",
        },
        Case {
            name: "emphasis",
            source: "Look at \x1b[1mthese\x1b[0m things".into(),
            expected: "these",
            relation: "noise",
        },
    ]);
    cases
}

// Map each unique fixture target to its occupied cells across layout breaks.
fn segments(
    screen: &Terminal,
    text: &str,
    relation: &str,
) -> Result<Vec<[usize; 3]>> {
    let mut glyphs = Vec::new();
    for (y, row) in screen.rows.iter().enumerate() {
        for (x, cell) in row.iter().enumerate() {
            if let Content::Text { text } = &cell.content {
                for ch in text.chars().filter(|c| !c.is_whitespace()) {
                    glyphs.push((ch, y, x, x + text.columns()));
                }
            }
        }
    }
    let needle: Vec<_> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut hits = glyphs
        .windows(needle.len())
        .filter(|w| w.iter().map(|g| g.0).eq(needle.iter().copied()));
    let hit = hits.next().context("missing fixture text")?;
    ensure!(hits.next().is_none(), "ambiguous fixture text");
    let mut spans: Vec<[usize; 3]> = Vec::new();
    for &(_, row, start, end) in hit {
        if let Some(last) = spans.last_mut()
            && last[0] == row
        {
            last[2] = end;
        } else {
            spans.push([row, start, end]);
        }
    }
    for span in &mut spans {
        let row = span[0];
        if row > hit[0].1
            && (relation == "newline" || screen.rows[row - 1].wrapped.is_some())
        {
            span[1] = 0;
        }
        if row < hit.last().unwrap().1
            && let Some(end) = screen.rows[row].wrapped
        {
            span[2] = end;
        }
    }
    let mut restored = String::new();
    for &[row, start, end] in &spans {
        if row > hit[0].1 && screen.rows[row - 1].wrapped.is_none() {
            match relation {
                "space" => restored.push(' '),
                "newline" => restored.push('\n'),
                "concat" => (),
                _ => anyhow::bail!("unexpected hard break"),
            }
        }
        for col in start..end {
            if let Content::Text { text } = &screen.rows[row][col].content {
                restored.extend(text.chars());
            }
        }
    }
    ensure!(restored == text, "label mismatch: {restored:?} vs {text:?}");
    Ok(spans)
}

fn labels(screen: &Terminal, case: &Case) -> Result<Value> {
    let (required, forbidden) = match case.relation {
        "separate" => (
            case.expected.lines().collect::<Vec<_>>(),
            vec![case.expected],
        ),
        "noise" => (vec![], vec![case.expected]),
        _ => (vec![case.expected], vec![]),
    };
    let mut spans = Vec::new();
    for text in required {
        let positions = segments(screen, text, case.relation)?;
        spans.push(json!({"text": text, "segments": positions}));
    }
    Ok(json!({"required": spans, "forbidden": forbidden}))
}

fn baseline(screen: &Terminal, case: &Case, dir: &Path) -> Result<Value> {
    let pane = || PaneText {
        origin: Position { row: 0, col: 0 },
        terminal: screen.visible_snapshot(),
    };
    let session =
        Session::new(screen.visible_snapshot(), vec![], &Options::default());
    let targets = session.visible_targets();
    let mut result = json!({
        "marker_texts": targets.iter().map(|t| &t.text).collect::<Vec<_>>(),
    });
    if case.name == "media" {
        let hints = Session::media(screen.visible_snapshot(), pane());
        result["media_exact"] = json!(
            hints
                .visible_targets()
                .iter()
                .any(|t| { Path::new(&t.text) == dir.join(MEDIA) })
        );
        let options = cryptty::rendered_text::Options::default();
        let preview = cryptty::rendered_text::prepare(
            screen.visible_snapshot(),
            pane(),
            &options,
            &|| true,
        )?;
        result["preview"] = json!(preview.is_some());
    }
    if case.name == "url" {
        let at = Position { row: 0, col: 2 };
        result["hover_exact"] =
            json!(screen.link_at(at).is_some_and(|l| l.uri == URL));
        let selected = screen.selected_text(screen.word_selection(at));
        result["word_exact"] = json!(selected == URL);
    }
    Ok(result)
}

fn main() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let image = dir.path().join(MEDIA);
    fs::create_dir_all(image.parent().unwrap())?;
    image::RgbImage::new(8, 8).save(image)?;
    for cols in [32, 48, 80, 198] {
        for case in cases(cols) {
            let input = case.source.replace('\n', "\r\n");
            let mut screen = Terminal::new(cols, ROWS);
            screen.feed(input.as_bytes());
            let (screen, captured) =
                capture(dir.path(), cols, &input, &screen)?;
            let expected = labels(&screen, &case)?;
            let result = baseline(&screen, &case, dir.path())?;
            let wraps: Vec<_> = screen.rows.iter().map(|r| r.wrapped).collect();
            let record = json!({
                "case": case.name, "cols": cols, "source": input,
                "wraps": wraps, "tmux": captured, "baseline": result,
                "relation": case.relation, "labels": expected,
            });
            println!("{record}");
        }
    }
    Ok(())
}
