//! On-demand previews anchored to the visible cells containing their source.

use std::ops::Range;
use std::sync::Arc;

use anyhow::Result;

mod document;
mod latex;
pub(crate) mod video;
pub(crate) use document::{Layout, reference};
pub use document::{prepare, prepare_with_remote};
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
            enabled: vec![Format::Latex, Format::Image, Format::Video],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Latex,
    Image,
    Video,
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
}

pub fn render(
    pane: &PaneText,
    options: &Options,
    style: Style,
    current: &impl Fn() -> bool,
) -> Result<Vec<Block>> {
    let mut blocks = Vec::new();
    let mut first_error = None;
    if options.enabled.contains(&Format::Latex) {
        let candidates = latex::formulas(&pane.terminal);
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
        render(&pane, options, STYLE, &|| true).unwrap()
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
    }

    #[test]
    fn inline_dollars_preserve_surrounding_text_and_other_math() {
        let mut t = Terminal::new(48, 3);
        t.feed(r"取 $X$、\(Y\) 与 $x + y$。".as_bytes());
        let found = formulas(&t);
        let inputs: Vec<_> = found.iter().map(|f| f.input.as_str()).collect();
        assert_eq!(inputs, ["X", "Y", "x + y"]);
        assert!(found.iter().all(|f| f.style == MathStyle::Text));
        let blocks = previews(&t, &Options::default());
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].spans.len(), 1);
        assert_eq!(blocks[0].spans[0], 3..6);
    }

    #[test]
    fn inline_dollars_follow_soft_wraps_and_respect_escapes() {
        let mut t = Terminal::new(8, 8);
        t.feed(b"1234567$x + y$!\r\n\\$5 and $X$\r\n\\\\$a\\$b$");
        let found = formulas(&t);
        let inputs: Vec<_> = found.iter().map(|f| f.input.as_str()).collect();
        assert_eq!(inputs, ["x + y", "X", r"a\$b"]);
        assert_eq!(found[0].spans, [7..8, 0..6]);
    }

    #[test]
    fn literal_dollars_can_touch_inline_math() {
        let mut t = Terminal::new(8, 6);
        t.feed(b"find . \\(\r\n123456\\$$X$ $a+\\$$");
        let found = formulas(&t);
        let inputs: Vec<_> = found.iter().map(|f| f.input.as_str()).collect();
        assert_eq!(inputs, ["X", r"a+\$"]);
    }

    #[test]
    fn matched_parentheses_keep_dollars_in_their_body() {
        let mut t = Terminal::new(48, 3);
        t.feed(br"\(\text{value $x$}\) then $y$");
        let found = formulas(&t);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].input, r"\text{value $x$}");
        assert_eq!(found[1].input, "y");
    }

    #[test]
    fn inline_dollars_leave_prices_shell_text_and_unmatched_marks_alone() {
        for text in [
            "$5 and $10",
            "$5-$10",
            "echo $HOME $PATH",
            "$HOME/$USER",
            "${HOME}/${USER}",
            "$(pwd)/$(date)",
            r"\$x\$",
            "$ x $",
            "$ x$",
            "$x $",
            "$x\r\ny$",
            "1234567$$x$$",
        ] {
            let mut t = Terminal::new(8, 4);
            t.feed(text.as_bytes());
            assert!(formulas(&t).is_empty(), "{text:?}");
        }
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
    fn standalone_dollars_render_like_display_brackets() {
        let expr = r"逻辑尺寸 = \frac{物理尺寸}{缩放倍率}";
        let render_block = |open: &str, close: &str| {
            let mut t = Terminal::new(64, 5);
            let text = format!(
                "前文\r\n   {open}  \r\n   {expr}\r\n   {close}\r\n后文"
            );
            t.feed(text.as_bytes());
            let found = formulas(&t);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].style, MathStyle::Display);
            assert_eq!(found[0].input.trim(), expr);
            let blocks = previews(&t, &Options::default());
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].origin, Position { row: 1, col: 3 });
            assert_eq!(blocks[0].spans, [3..39, 3..39, 3..39]);
            blocks
        };
        let dollars = render_block("$$", "$$");
        let brackets = render_block(r"\[", r"\]");
        assert!(dollars[0].image.rgba == brackets[0].image.rgba);
    }

    #[test]
    fn double_dollars_require_two_standalone_lines() {
        for text in [
            "$$x$$",
            "$$ x $$",
            "$$\r\nx",
            "echo $$\r\nx\r\n$$",
            "$$\r\nx\r\n$$ extra",
            "$$\r\nx\r\n\\]",
            "\\[\r\nx\r\n$$",
            "$$\r\n$$",
            "$$\r\n   \r\n$$",
            "12345678$$\r\nx\r\n$$",
            "$$\r\nx\r\n      $$tail",
        ] {
            let mut t = Terminal::new(8, 6);
            t.feed(text.as_bytes());
            assert!(formulas(&t).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn soft_wraps_can_split_double_dollars_or_their_padding() {
        for width in 2..=10 {
            let mut t = Terminal::new(width, 12);
            t.feed(b"      $$  \r\nx\r\n        $$");
            let found = formulas(&t);
            assert_eq!(found.len(), 1, "width {width}");
            assert_eq!(found[0].input.trim(), "x");
            assert_eq!(found[0].style, MathStyle::Display);
            assert!(found[0].spans.iter().all(|s| s.end <= width));
        }
    }

    #[test]
    fn consecutive_dollar_blocks_preserve_other_math() {
        let mut t = Terminal::new(8, 12);
        t.feed(b"\\(a\\)\r\n$$\r\nx+1234567\r\n$$\r\n$$\r\ny\r\n$$");
        t.feed(b"\r\n\\[\r\nz\r\n\\]\r\n\\(b\\)");
        let found = formulas(&t);
        let inputs: Vec<_> = found.iter().map(|f| f.input.trim()).collect();
        assert_eq!(inputs, ["a", "x+1234567", "y", "z", "b"]);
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
