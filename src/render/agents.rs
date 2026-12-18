use unicode_width::UnicodeWidthChar;

use super::{Renderer, blend, markers::Rect};
use crate::terminal::Theme;
use crate::tmux::agents::{Agent, Picker, Status};

#[derive(Default)]
pub(super) struct Panel {
    pub rects: Vec<Rect>,
    pub glyphs: Vec<(char, usize, usize, usize, u32)>,
}

impl Panel {
    pub(super) fn rect(&mut self, bounds: [usize; 4], color: u32, alpha: u8) {
        self.rects.push(Rect {
            bounds,
            color,
            alpha,
        });
    }

    pub(super) fn text(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        s: &str,
        color: u32,
    ) {
        let end = x + width;
        let mut col = x;
        let mut chars = s.chars().peekable();
        while let Some(ch) = chars.next() {
            let columns = ch.width().unwrap_or(0);
            if columns == 0 {
                continue;
            }
            if col + columns > end
                || (col + columns == end && chars.peek().is_some())
            {
                if col < end {
                    self.glyphs.push(('…', col, y, 1, color));
                }
                break;
            }
            if ch != ' ' {
                self.glyphs.push((ch, col, y, columns, color));
            }
            col += columns;
        }
    }

    fn item(&mut self, row: &Agent, area: [usize; 4], theme: &Theme, dim: u32) {
        let [x, y, width, lines] = area;
        let fg = theme.foreground;
        let (icon, state, color) = match row.status {
            Status::Blocked => ("!", "Waiting", theme.palette[9]),
            Status::Working => ("", "Running", theme.palette[6]),
            Status::Done => ("✓", "Done", theme.palette[2]),
            Status::Error => ("×", "Failed", theme.palette[1]),
            Status::Idle => ("·", "Idle", dim),
            Status::Unknown => ("·", "", dim),
        };
        self.text(x, y, 1, icon, color);
        if lines == 2 {
            let detail = format!("{} · {}", row.project, row.program);
            let extra = if width >= 32 { 12 } else { 0 };
            let w = width.saturating_sub(2 + extra);
            self.text(x + 2, y, w, &row.title, fg);
            self.text(x + 2, y + 1, w, &detail, dim);
            if extra > 0 {
                self.text(x + width - 10, y, 10, state, color);
                self.text(x + width - 10, y + 1, 10, &row.location, dim);
            }
        } else {
            self.text(x + 2, y, width.saturating_sub(2), &row.title, fg);
        }
    }
}

impl Renderer {
    pub fn set_picker(
        &mut self,
        picker: Option<&Picker>,
        theme: &Theme,
        size: (u32, u32),
        preedit: &str,
        progress: f32,
    ) -> Option<(usize, usize)> {
        let Some(picker) = picker else {
            if self.picker.take().is_some() {
                self.invalidate();
            }
            return None;
        };
        let (panel, cursor) =
            self.panel(picker, theme, size, preedit, progress);
        self.picker = Some(panel.into());
        Some(cursor)
    }

    fn panel(
        &self,
        picker: &Picker,
        theme: &Theme,
        size: (u32, u32),
        preedit: &str,
        progress: f32,
    ) -> (Panel, (usize, usize)) {
        let (cols, rows) = self.grid_size(size.0, size.1);
        let width = cols.min(80);
        let margin = if width >= 26 { 3 } else { 1 };
        let inner = width.saturating_sub(margin * 2);
        let lines = if rows >= 3 { 2 } else { 1 };
        let roomy = rows >= 10;
        let header = if roomy { 3 } else { 1 };
        let footer = if roomy {
            2
        } else {
            usize::from(rows > 1 && picker.jump_error.is_some())
        };
        let space = rows.saturating_sub(header + footer + usize::from(roomy));
        let limit = (space / lines).min(9);
        let count = picker.rows().len();
        let shown = count.max(1).min(limit);
        let height = header + shown * lines + footer;
        let col = (cols - width) / 2;
        let row = (rows - height) / 2;
        let (left, top) = self.cell_origin(col, row);
        let x = col + margin;
        let w = self.cell_width;
        let h = self.cell_height;
        let fg = theme.foreground;
        let bg = blend(theme.background, fg, 7);
        let dim = blend(bg, fg, 152);
        let accent = theme.palette[6];
        let mut panel = Panel::default();
        let visible = (shown as f32 * progress).ceil() as usize;
        let expanded = visible >= shown;
        let reveal =
            header + visible * lines + if expanded { footer } else { 0 };
        panel.rect(
            [0, 0, size.0 as usize, size.1 as usize],
            theme.background,
            (181.0 * progress) as u8,
        );
        panel.rect([left + w / 2, top + h / 3, width * w, reveal * h], 0, 58);
        panel.rect([left, top, width * w, reveal * h], bg, 255);
        panel.rect([left, top, width * w, 2], accent, 255);

        let search = row + usize::from(roomy);
        if rows == 1
            && let Some(error) = &picker.jump_error
        {
            panel.text(x, search, inner, error, theme.palette[9]);
            return (panel, (x, search));
        }
        let counter = format!("{} / {}", count, picker.total());
        let available = if inner > counter.len() + 10 {
            panel.text(
                x + inner - counter.len(),
                search,
                counter.len(),
                &counter,
                dim,
            );
            inner - counter.len() - 2
        } else {
            inner
        };
        panel.text(x, search, 1, "›", accent);
        let input = format!("{}{preedit}", picker.query);
        let mut start = 0;
        let mut used = 0;
        for (offset, ch) in input.char_indices().rev() {
            let columns = ch.width().unwrap_or(0);
            if used + columns + 3 > available {
                start = offset + ch.len_utf8();
                break;
            }
            used += columns;
        }
        if input.is_empty() {
            panel.text(
                x + 3,
                search,
                available.saturating_sub(3),
                "Search tasks or projects",
                dim,
            );
        } else {
            panel.text(x + 2, search, used, &input[start..], fg);
        }
        if roomy {
            let (sx, sy) = self.cell_origin(x, search + 1);
            panel.rect([sx, sy + h / 2, inner * w, 1], blend(bg, fg, 38), 255);
        }
        let cursor = ((x + 2 + used).min(cols - 1), search);
        let (cx, cy) = self.cell_origin(cursor.0, cursor.1);
        panel.rect([cx, cy + 2, 2, h.saturating_sub(4)], accent, 255);
        let first = picker
            .selected
            .saturating_sub(shown / 2)
            .min(count.saturating_sub(shown));
        for (index, agent) in
            picker.rows().enumerate().skip(first).take(visible)
        {
            let y = row + header + (index - first) * lines;
            if index == picker.selected {
                let (sx, sy) = self.cell_origin(x - 1, y);
                panel.rect(
                    [sx, sy, (inner + 2) * w, lines * h],
                    blend(bg, theme.palette[8], 94),
                    255,
                );
                panel.rect([sx, sy, 3, lines * h], accent, 255);
            }
            panel.item(agent, [x, y, inner, lines], theme, dim);
        }
        if count == 0 && visible > 0 {
            let message =
                picker.message.as_deref().unwrap_or(if picker.total() == 0 {
                    "No agents in tmux"
                } else {
                    "No matches"
                });
            panel.text(x, row + header, inner, message, dim);
        }
        if footer > 0 && expanded {
            let y = row + height - 1;
            let (sx, sy) = self.cell_origin(x, y);
            if roomy {
                panel.rect(
                    [sx, sy - h / 2, inner * w, 1],
                    blend(bg, fg, 44),
                    255,
                );
            }
            if let Some(error) = &picker.jump_error {
                panel.text(x, y, inner, error, theme.palette[9]);
            } else {
                panel.text(
                    x,
                    y,
                    inner,
                    "↑↓ Move   Enter Jump   Esc Close",
                    dim,
                );
            }
        }
        (panel, cursor)
    }
}
