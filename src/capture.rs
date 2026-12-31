use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use cryptty::input::kitty::KeyInput;
use cryptty::terminal::{Content, Row, Terminal, Underline};
use regex::Regex;
use serde::Serialize;
use winit::keyboard::{Key, NamedKey};

use crate::View;
use crate::vim_mode::Mode;

pub(super) struct Preview {
    pub screen: Terminal,
    masked: Vec<Option<Row>>,
    help: bool,
    pub presented: bool,
    error: Option<String>,
}

impl Preview {
    fn new(mut screen: Terminal) -> Self {
        screen.graphics = Default::default();
        screen.cursor_visible = true;
        screen.cursor = (0, 0);
        let mut preview = Self {
            masked: vec![None; screen.rows.len()],
            screen,
            help: true,
            presented: false,
            error: None,
        };
        let sensitive = Regex::new(concat!(
            r"(?i)(?:password|passwd|secret|token|api[_-]?key|authorization)",
            r#"["']?\s*[:=]|\bbearer\s+|\bsk-[\w-]{12,}|"#,
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        ))
        .unwrap();
        let mut line = String::new();
        let mut start = 0;
        let mut private_key = false;
        for i in 0..preview.screen.rows.len() {
            let row = &preview.screen.rows[i];
            for cell in row.iter().take(row.wrapped.unwrap_or(row.len())) {
                if let Content::Text { text } = &cell.content {
                    line.extend(text.chars());
                }
            }
            if row.wrapped.is_some() && i + 1 < preview.screen.rows.len() {
                continue;
            }
            private_key |= line.contains("-----BEGIN ")
                && line.contains("PRIVATE KEY-----");
            let end_key =
                line.contains("-----END ") && line.contains("PRIVATE KEY-----");
            if end_key && !private_key {
                start = 0;
            }
            if private_key || end_key || sensitive.is_match(&line) {
                for index in start..=i {
                    if preview.masked[index].is_none() {
                        preview.toggle(index);
                    }
                }
            }
            private_key &= !end_key;
            line.clear();
            start = i + 1;
        }
        preview
    }

    fn toggle(&mut self, index: usize) {
        if let Some(original) = self.masked[index].take() {
            self.screen.rows[index] = original;
            return;
        }
        let mut blank = Terminal::new(self.screen.cols(), 1);
        let label = b"[masked]";
        blank.feed(&label[..label.len().min(self.screen.cols())]);
        self.masked[index] = Some(std::mem::replace(
            &mut self.screen.rows[index],
            blank.rows.pop_front().unwrap(),
        ));
    }

    pub fn notice(&self) -> Option<String> {
        self.error
            .clone()
            .or_else(|| self.help.then(|| self.status()))
    }

    pub fn status(&self) -> String {
        let count = self.masked.iter().flatten().count();
        format!(
            "SAMPLE  Enter save  Esc cancel  Up/Down row {}  \
             Space mask  Tab help  ({count} masked)",
            self.screen.cursor.1 + 1
        )
    }

    fn sample(&self) -> Sample {
        let mut rows = Vec::new();
        for (row, mask) in self.screen.rows.iter().zip(&self.masked) {
            if mask.is_some() {
                rows.push(None);
                continue;
            }
            let mut runs: Vec<Run> = Vec::new();
            for (col, cell) in row.iter().enumerate() {
                let Content::Text { text } = &cell.content else {
                    continue;
                };
                let style = cell.style();
                if style.hidden {
                    continue;
                }
                let (fg, bg) = self.screen.colors(style);
                let attributes = Attributes {
                    fg,
                    bg,
                    bold: style.bold,
                    italic: style.italic,
                    underline: style.underline != Underline::None,
                    link: cell.hyperlink.is_some(),
                };
                if !runs.last().is_some_and(|r| {
                    r.col + r.width == col && r.style == attributes
                }) {
                    runs.push(Run {
                        col,
                        width: 0,
                        style: attributes,
                        text: String::new(),
                    });
                }
                let run = runs.last_mut().unwrap();
                run.width += text.columns();
                run.text.extend(text.chars());
            }
            rows.push(Some(Line {
                wrapped: row.wrapped,
                runs,
            }));
        }
        Sample {
            version: 1,
            cols: self.screen.cols(),
            rows,
        }
    }
}

#[derive(Serialize)]
struct Sample {
    version: u8,
    cols: usize,
    rows: Vec<Option<Line>>,
}

#[derive(Serialize)]
struct Line {
    wrapped: Option<usize>,
    runs: Vec<Run>,
}

#[derive(Serialize)]
struct Run {
    col: usize,
    width: usize,
    style: Attributes,
    text: String,
}

#[derive(Serialize, PartialEq)]
struct Attributes {
    fg: u32,
    bg: u32,
    bold: bool,
    italic: bool,
    underline: bool,
    link: bool,
}

fn directory() -> Result<PathBuf> {
    let home = std::env::home_dir().context("Home directory unavailable")?;
    Ok(home.join(".local/share/cryptty/marker-samples"))
}

fn save(dir: &Path, sample: &Sample) -> Result<String> {
    let data = serde_json::to_vec(sample)?;
    let mut hash = DefaultHasher::new();
    data.hash(&mut hash);
    let name = format!("{:016x}.json", hash.finish());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "Sample directory must be private (0700)"
    );
    let path = dir.join(&name);
    if path.try_exists()? {
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_file()
                && meta.len() == data.len() as u64
                && fs::read(&path)? == data,
            "Sample filename conflict"
        );
        return Ok(format!("Duplicate sample {name}"));
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&data)?;
    file.persist_noclobber(path)?;
    Ok(format!("Saved sample {name}"))
}

impl View {
    pub(super) fn capture_input(&mut self, input: &KeyInput<'_>) -> bool {
        if let Some(Mode::Capture(preview)) = &mut self.vim {
            if !input.state.is_pressed() || !input.modifiers.is_empty() {
                return true;
            }
            preview.error = None;
            let index = preview.screen.cursor.1;
            match input.key {
                Key::Named(NamedKey::Escape) => {
                    self.leave_vim();
                    return true;
                }
                Key::Named(NamedKey::Enter)
                    if !input.repeat && preview.presented =>
                {
                    let result = directory()
                        .and_then(|dir| save(&dir, &preview.sample()));
                    match result {
                        Ok(message) => {
                            self.leave_vim();
                            self.render_notice(message);
                        }
                        Err(error) => {
                            preview.error = Some(format!(
                                "Save failed ({error}). Enter retry / Esc cancel"
                            ));
                            self.window.request_redraw();
                        }
                    }
                    return true;
                }
                Key::Named(NamedKey::ArrowUp) => {
                    preview.screen.cursor.1 = index.saturating_sub(1);
                }
                Key::Named(NamedKey::ArrowDown) => {
                    preview.screen.cursor.1 =
                        (index + 1).min(preview.screen.rows.len() - 1);
                }
                Key::Named(NamedKey::Space) if !input.repeat => {
                    preview.toggle(index);
                    preview.presented = false;
                }
                Key::Named(NamedKey::Tab) if !input.repeat => {
                    preview.help ^= true
                }
                _ => return true,
            }
        } else if self.vim.is_none()
            && self.preedit.is_empty()
            && self
                .keyboard
                .captures_sample(&input.unmodified, input.modifiers)
        {
            if !input.state.is_pressed() || input.repeat {
                return true;
            }
            let preview = Preview::new(self.freeze_screen());
            self.window.set_ime_allowed(false);
            self.vim = Some(Mode::Capture(Box::new(preview)));
        } else {
            return false;
        }
        self.renderer.invalidate();
        self.update_title();
        self.window.request_redraw();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cryptty::config::{Config, Keyboard};
    use winit::keyboard::ModifiersState;

    #[test]
    fn truncated_key_is_masked_through_footer() {
        let mut terminal = Terminal::new(48, 4);
        terminal
            .feed(b"token=test\r\nopaque\r\n-----END PRIVATE KEY-----\r\nsafe");
        let sample = Preview::new(terminal).sample();
        assert!(sample.rows[..3].iter().all(Option::is_none));
        assert!(sample.rows[3].is_some());
    }

    #[test]
    fn shortcut_can_be_rebound() {
        let mods = ModifiersState::CONTROL | ModifiersState::SHIFT;
        let key = Key::Named(NamedKey::F12);
        assert!(Keyboard::default().captures_sample(&key, mods));
        assert!(
            !Keyboard::default().captures_sample(&key, ModifiersState::SHIFT)
        );
        let config = Config::parse(
            "keyboard:\n  bindings:\n    - key: F9\n      action: CaptureSample\n",
        ).unwrap();
        assert!(!config.keyboard.captures_sample(&key, mods));
        assert!(config.keyboard.captures_sample(
            &Key::Named(NamedKey::F9),
            ModifiersState::empty(),
        ));
    }

    #[test]
    fn mask_wrapped_lines_and_restore_manually() {
        let mut terminal = Terminal::new(10, 4);
        terminal.feed(b"token=abcdef\r\nnext");
        let mut preview = Preview::new(terminal.visible_snapshot());
        terminal.feed(b"changed");
        let sample = preview.sample();
        assert!(sample.rows[..2].iter().all(Option::is_none));
        assert!(
            sample.rows[2].as_ref().unwrap().runs[0]
                .text
                .starts_with("next ")
        );
        preview.toggle(0);
        assert_eq!(
            preview.sample().rows[0].as_ref().unwrap().wrapped,
            Some(10)
        );
        preview.toggle(0);
        assert!(preview.sample().rows[0].is_none());
    }

    #[test]
    fn sample_keeps_visible_styles_and_excludes_hidden_data() {
        let mut terminal = Terminal::new(40, 3);
        terminal.feed(b"\x1b]8;;https://private.example\x1b\\\x1b[1;4;34m");
        terminal.feed("中a".as_bytes());
        terminal.feed(b"\x1b]8;;\x1b\\\x1b[8mhidden\x1b[0m\r\nremove");
        let mut preview = Preview::new(terminal);
        preview.toggle(1);
        let sample = preview.sample();
        let first = &sample.rows[0].as_ref().unwrap().runs[0];
        assert_eq!(first.text, "中a");
        assert_eq!(first.width, 3);
        assert!(first.style.bold && first.style.underline && first.style.link);
        let json = serde_json::to_string(&sample).unwrap();
        for omitted in ["private.example", "hidden", "remove"] {
            assert!(!json.contains(omitted));
        }
    }

    #[test]
    fn explicit_save_is_private_and_deduplicated() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("samples");
        let preview = Preview::new(Terminal::new(20, 3));
        let sample = preview.sample();
        assert!(!dir.exists());
        assert!(save(&dir, &sample).unwrap().starts_with("Saved"));
        assert!(save(&dir, &sample).unwrap().starts_with("Duplicate"));
        let mut files = fs::read_dir(&dir).unwrap();
        let file = files.next().unwrap().unwrap();
        assert!(files.next().is_none());
        assert_eq!(
            file.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::read(file.path()).unwrap(),
            serde_json::to_vec(&sample).unwrap()
        );
        fs::write(file.path(), b"").unwrap();
        assert!(save(&dir, &sample).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(save(&dir, &sample).is_err());
    }
}
