//! On-demand previews anchored to the visible cells containing their source.

use std::ops::Range;
use std::sync::Arc;

use anyhow::Result;

mod latex;
use serde::Deserialize;

use crate::graphics::Raster;
use crate::terminal::{Position, Terminal};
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

#[derive(Clone, Copy)]
pub struct Style {
    pub cell: (u32, u32),
    pub foreground: u32,
}

pub struct Block {
    pub origin: Position,
    pub image: Arc<Raster>,
    spans: Vec<Range<usize>>,
}

impl Terminal {
    pub(crate) fn preview_columns(
        &self,
        row: usize,
    ) -> impl Iterator<Item = Range<usize>> + '_ {
        self.rendered_blocks.iter().filter_map(move |b| {
            b.spans.get(row.checked_sub(b.origin.row)?).cloned()
        })
    }

    pub fn preview_request_pending(&self) -> bool {
        self.pending_preview_writes.is_some()
    }

    pub fn begin_preview_request(&mut self) {
        self.pending_preview_writes =
            Some(vec![false; self.cols() * self.rows.len()]);
    }

    pub fn clear_previews(&mut self) {
        self.pending_preview_writes = None;
        self.rendered_blocks.clear();
    }

    pub fn finish_preview_request(&mut self, mut blocks: Vec<Block>) {
        let Some(writes) = self.pending_preview_writes.take() else {
            return;
        };
        let width = self.cols();
        blocks.retain(|block| {
            block.spans.iter().enumerate().all(|(dy, span)| {
                let offset = (block.origin.row + dy) * width;
                !writes[offset + span.start..offset + span.end].contains(&true)
            })
        });
        self.rendered_blocks = blocks;
    }

    #[inline]
    pub(crate) fn touch_previews(
        &mut self,
        rows: std::ops::Range<usize>,
        cols: std::ops::Range<usize>,
    ) {
        if !self.rendered_blocks.is_empty() {
            self.rendered_blocks.retain(|b| {
                let first = rows.start.saturating_sub(b.origin.row);
                let end =
                    rows.end.saturating_sub(b.origin.row).min(b.spans.len());
                first >= end
                    || b.spans[first..end]
                        .iter()
                        .all(|s| cols.end <= s.start || cols.start >= s.end)
            });
        }
        let width = self.cols();
        if let Some(writes) = &mut self.pending_preview_writes {
            for y in rows {
                let offset = y * width;
                writes[offset + cols.start..offset + cols.end].fill(true);
            }
        }
    }
}

pub fn render(
    pane: PaneText,
    options: &Options,
    style: Style,
    current: &impl Fn() -> bool,
) -> Result<Vec<Block>> {
    let mut blocks = Vec::new();
    let mut first_error = None;
    for (index, format) in options.enabled.iter().enumerate() {
        if options.enabled[..index].contains(format) {
            continue;
        }
        let candidates = match format {
            Format::Latex => latex::formulas(&pane.terminal),
        };
        for formula in candidates {
            if !current() {
                return Ok(Vec::new());
            }
            match latex::render(&formula, style) {
                Ok(image) => {
                    let spans: Vec<_> = formula
                        .spans
                        .into_iter()
                        .map(|s| {
                            pane.origin.col + s.start..pane.origin.col + s.end
                        })
                        .collect();
                    blocks.push(Block {
                        origin: Position {
                            row: pane.origin.row + formula.top,
                            col: spans.iter().map(|s| s.start).min().unwrap(),
                        },
                        spans,
                        image: Arc::new(image),
                    });
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use latex::{formulas, occupied_width};
    use ratex_types::math_style::MathStyle;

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
    fn renders_chinese_labels_with_system_noto() {
        if std::env::var_os("RATEX_UNICODE_FONT").is_some() {
            return;
        }
        let mut fonts = fontdb::Database::new();
        fonts.load_system_fonts();
        let query = fontdb::Query {
            families: &[fontdb::Family::Name("Noto Sans CJK SC")],
            ..Default::default()
        };
        if fonts.query(&query).is_none() {
            return;
        }

        for label in "房价面积卧室数预测误差惩罚项".chars() {
            let mut screen = Terminal::new(80, 5);
            screen.feed(format!("\\[\r\n{label}\r\n\\]").as_bytes());
            let blocks = previews(&screen, &Options::default());
            assert_eq!(blocks.len(), 1);
            let pixels = &blocks[0].image.rgba;
            assert!(pixels.chunks_exact(4).any(|p| p[3] > 0), "{label}");
        }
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
        screen.rendered_blocks = blocks;
        screen.feed(b"\x1b[3;5Hx");
        assert!(screen.rendered_blocks.is_empty());
    }

    #[test]
    fn same_writes_and_scrolls_dismiss_only_the_affected_preview() {
        for pending in [false, true] {
            for (op, remaining) in [
                ("\x1b[1;1Hx\x1b[1;30Hy", 2),
                ("\x1b[1;7H\x1b[6n\x1b[?25l", 2),
                ("\x1b[1;7Ha", 1),
                ("\x1b[1;8H\x1b[X", 1),
                ("\x1b[4;7r\x1b[S", 2),
                ("\x1b[1;2r\x1b[S", 0),
                ("\x1b[?1049h\x1b[?1049l", 0),
                ("\x1bc", 0),
            ] {
                let mut t = Terminal::new(40, 8);
                t.feed(br"    \(a b\) and \(y\)");
                t.begin_preview_request();
                let mut blocks = previews(&t, &Options::default());
                assert_eq!(blocks.len(), 2);
                if !pending {
                    t.finish_preview_request(std::mem::take(&mut blocks));
                }
                t.feed(op.as_bytes());
                if pending {
                    t.finish_preview_request(blocks);
                }
                assert_eq!(
                    t.rendered_blocks.len(),
                    remaining,
                    "{op:?}, pending={pending}"
                );
            }
        }
    }

    #[test]
    fn inline_wrap_owns_only_its_source_cells() {
        let mut t = Terminal::new(28, 5);
        let expr = r"v_2-v_1\not\equiv0\pmod\ell";
        t.feed(format!(r"另外 \({expr}\) 后文").as_bytes());
        let found = formulas(&t);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].input, expr);
        assert_eq!(found[0].style, MathStyle::Text);
        let blocks = previews(&t, &Options::default());
        assert_eq!(blocks[0].spans, [5..28, 0..8]);
        for (row, span) in blocks[0].spans.iter().enumerate() {
            let image = &blocks[0].image;
            let mut ink = false;
            for y in row * 20..(row + 1) * 20 {
                for x in 0..image.width as usize {
                    if image.rgba[(y * image.width as usize + x) * 4 + 3] != 0 {
                        assert!(span.contains(&(x / 10)));
                        ink = true;
                    }
                }
            }
            assert!(ink);
        }
        t.rendered_blocks = blocks;
        t.feed(b"\x1b[1;1Hx\x1b[2;15Hy");
        assert_eq!(t.rendered_blocks.len(), 1);
        t.feed(b"\x1b[2;1H\x1b[X");
        assert!(t.rendered_blocks.is_empty());
    }

    #[test]
    fn soft_wrap_can_split_delimiters_but_a_blank_line_ends_inline_math() {
        let mut t = Terminal::new(8, 8);
        t.feed(b"1234567\\(x+123\\)\r\n\\(y\r\n\r\n+z\\)\r\n\\\\(a\\)");
        let found = formulas(&t);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].input, "x+123");
        assert_eq!(found[0].spans, [7..8, 0..8]);
    }

    #[test]
    fn display_keeps_prose_outside_both_delimiters() {
        let mut t = Terminal::new(50, 8);
        t.feed("注 • \\[\r\nx+1\r\n\\] 见 \\(y\\)\r\n".as_bytes());
        let blocks = previews(&t, &Options::default());
        assert_eq!(blocks.len(), 2);
        let display = &blocks[0];
        assert_eq!(display.spans, [5..7, 0..7, 0..2]);
        for (y, pixels) in display.image.rgba.chunks_exact(70 * 4).enumerate() {
            if y / 20 != 1 {
                assert!(pixels.chunks_exact(4).all(|p| p[3] == 0));
            }
        }
        assert_eq!(blocks[1].origin.row, 2);
    }

    #[test]
    fn display_delimiters_allow_wrapped_prose_and_shared_lines() {
        let mut t = Terminal::new(12, 12);
        t.feed("abcdefghijkl前 \\[　\r\nx\r\n\\] next \\[\r\ny\r\n\\] long suffix here".as_bytes());
        let blocks = previews(&t, &Options::default());
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].spans[0].start, 3);
        assert_eq!(blocks[0].spans.last().unwrap().end, 2);
        assert_eq!(blocks[1].spans[0].start, 8);
        assert_eq!(blocks[1].spans.last().unwrap().end, 2);
    }

    #[test]
    fn typesets_pi_across_application_drawn_rows() {
        let mut t = Terminal::new(120, 5);
        let head = r"The n=0 term alone gives \(\displaystyle \pi\approx\frac{9801}{2206\sqrt{2}}\approx";
        t.feed(head.as_bytes());
        t.feed(b"\r\n  3.14159273\\).");
        let blocks = previews(&t, &Options::default());
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].spans, [25..head.len(), 2..14]);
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
