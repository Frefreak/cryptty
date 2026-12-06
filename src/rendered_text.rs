//! On-demand previews anchored to the visible cells containing their source.

use std::sync::Arc;

use anyhow::Result;

mod latex;
use serde::Deserialize;

use crate::graphics::Raster;
use crate::terminal::{Content, Position, Row, Terminal, TextRange};
use crate::tmux::PaneText;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub enabled: Vec<Format>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            enabled: vec![Format::Latex],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Latex,
}

impl Format {
    fn delimiters(self) -> (&'static str, &'static str) {
        match self {
            Self::Latex => (r"\[", r"\]"),
        }
    }

    fn render(
        self,
        input: &str,
        size: (u32, u32),
        style: Style,
    ) -> Result<Raster> {
        match self {
            Self::Latex => latex::render(input, size, style),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Style {
    pub cell: (u32, u32),
    pub foreground: u32,
}

pub struct Block {
    pub origin: Position,
    pub image: Arc<Raster>,
    pane_col: usize,
    pane_width: usize,
    end_col: usize,
    source: Vec<String>,
}

fn characters(
    row: &Row,
    left: usize,
    width: usize,
) -> impl Iterator<Item = char> {
    row.iter()
        .skip(left)
        .take(width)
        .filter_map(|cell| match &cell.content {
            Content::Text { text } => Some(text.chars()),
            Content::Continuation => None,
        })
        .flatten()
}

impl Terminal {
    pub(crate) fn preview_columns(&self, row: usize) -> std::ops::Range<usize> {
        self.rendered_blocks
            .iter()
            .find(|b| {
                (b.origin.row..b.origin.row + b.source.len()).contains(&row)
            })
            .map_or(0..0, |b| b.origin.col..b.end_col)
    }
}

impl Block {
    pub fn matches(&self, screen: &Terminal) -> bool {
        self.pane_col + self.pane_width <= screen.cols()
            && self.source.iter().enumerate().all(|(i, expected)| {
                screen.rows.get(self.origin.row + i).is_some_and(|row| {
                    characters(row, self.pane_col, self.pane_width)
                        .eq(expected.chars())
                })
            })
    }
}

pub fn render(
    pane: PaneText,
    options: &Options,
    style: Style,
    current: &impl Fn() -> bool,
) -> Result<Vec<Block>> {
    let screen = &pane.terminal;
    let width = screen.cols();
    let lines: Vec<_> = screen
        .rows
        .iter()
        .map(|r| characters(r, 0, width).collect::<String>())
        .collect();
    let mut blocks = Vec::new();
    let mut start = None;
    let mut first_error = None;
    for (y, line) in lines.iter().enumerate() {
        let continued = y > 0 && screen.rows[y - 1].wrapped.is_some();
        if continued || screen.rows[y].wrapped.is_some() {
            continue;
        }
        let token = line.trim();
        if let Some(format) =
            options.enabled.iter().find(|f| f.delimiters().0 == token)
        {
            start = Some((y, *format));
            continue;
        }
        let Some((top, format)) = start else { continue };
        if token != format.delimiters().1 {
            continue;
        }
        start = None;
        if y == top + 1 {
            continue;
        }
        let input = screen.selected_text(TextRange::between(
            Position {
                row: top + 1,
                col: 0,
            },
            Position { row: y, col: 0 },
        ));
        if !current() {
            break;
        }
        let source = &lines[top..=y];
        let left = source
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.bytes().take_while(|&b| b == b' ').count())
            .min()
            .unwrap_or(0);
        let right = (top..=y)
            .map(|i| occupied_width(&screen.rows[i]))
            .max()
            .unwrap_or(left);
        let size = (
            (right.saturating_sub(left) as u32) * style.cell.0,
            (source.len() as u32) * style.cell.1,
        );
        match format.render(&input, size, style) {
            Ok(image) => blocks.push(Block {
                origin: Position {
                    row: pane.origin.row + top,
                    col: pane.origin.col + left,
                },
                pane_col: pane.origin.col,
                pane_width: width,
                source: source.to_vec(),
                end_col: pane.origin.col + right,
                image: Arc::new(image),
            }),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if blocks.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }
    Ok(blocks)
}

fn occupied_width(row: &Row) -> usize {
    row.iter()
        .enumerate()
        .filter_map(|(x, cell)| match &cell.content {
            Content::Text { text } if text.chars().any(|c| c != ' ') => {
                Some(x + text.columns())
            }
            _ => None,
        })
        .last()
        .unwrap_or(0)
        .min(row.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLE: Style = Style {
        cell: (10, 20),
        foreground: 0xffffff,
    };

    fn previews(screen: &Terminal, options: &Options) -> Vec<Block> {
        let pane = PaneText {
            origin: Position { row: 0, col: 0 },
            terminal: screen.visible_snapshot(),
        };
        render(pane, options, STYLE, &|| true).unwrap()
    }

    #[test]
    fn fits_indented_source_and_leaves_other_lines_untouched() {
        let mut screen = Terminal::new(80, 14);
        let formula = r"a\equiv(u_1-u_2)(v_2-v_1)^{-1}\pmod\ell.";
        screen.feed(
            format!("before\r\n  \\[\r\n  {formula}\r\n  \\]\r\nafter")
                .as_bytes(),
        );
        screen.feed(b"\r\ninline \\[x\\]\r\n\\[\r\nincomplete");
        let blocks = previews(&screen, &Options::default());
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].origin, Position { row: 1, col: 2 });
        assert_eq!(blocks[0].image.width, formula.len() as u32 * STYLE.cell.0);
        assert_eq!(blocks[0].image.height, 3 * STYLE.cell.1);
        assert!(blocks[0].image.rgba.chunks_exact(4).any(|p| p[0] > 100));
        assert!(previews(&screen, &Options { enabled: vec![] }).is_empty());
        assert!(blocks[0].matches(&screen));
        screen.feed(b"\x1b[3;5Hx");
        assert!(!blocks[0].matches(&screen));
    }

    #[test]
    fn preserves_spaces_at_soft_wraps_and_uses_terminal_cell_widths() {
        let mut narrow = Terminal::new(7, 7);
        narrow.feed(b"\\[\r\n\\alpha x\r\n\\]");
        assert_eq!(narrow.rows[1].wrapped, Some(7));
        assert_eq!(previews(&narrow, &Options::default()).len(), 1);
        let mut wide = Terminal::new(40, 5);
        wide.feed("a👩‍💻".as_bytes());
        assert_eq!(occupied_width(&wide.rows[0]), wide.cursor.0);
    }
}
