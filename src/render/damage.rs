use super::Renderer;
use crate::terminal::{Content, Row, Terminal, TextRange};
use std::ops::Range;

// Cell styles also depend on transient state outside the row.
#[derive(Default)]
pub(super) struct Highlights {
    selection: Option<TextRange>,
    hovered: Vec<TextRange>,
    blink: u8,
}

impl Highlights {
    // Detect a likely vertical scroll. The draw loop still compares each row.
    pub(super) fn scroll<'a>(
        &self,
        terminal: &Terminal,
        mut previous: impl Iterator<Item = &'a Row>,
    ) -> Option<usize> {
        if self.selection.is_some() || !self.hovered.is_empty() {
            return None;
        }
        let shift = previous.position(|old| *old == terminal.rows[0])?;
        (shift > 0 && previous.next()? == terminal.rows.get(1)?)
            .then_some(shift)
    }

    pub(super) fn changed(&self, terminal: &Terminal, y: usize) -> bool {
        let columns = |r: &TextRange| {
            if y < r.start.row || y > r.end.row {
                return None;
            }
            let start = if y == r.start.row { r.start.col } else { 0 };
            let end = if y == r.end.row {
                r.end.col
            } else {
                terminal.cols()
            };
            (start < end).then_some(start..end)
        };
        (self.blink != terminal.text_blink_phase && terminal.rows[y].blinks())
            || self.selection.as_ref().and_then(columns)
                != terminal.selection.as_ref().and_then(columns)
            || self
                .hovered
                .iter()
                .filter_map(columns)
                .ne(terminal.hovered_link.iter().filter_map(columns))
    }

    pub(super) fn update(&mut self, terminal: &Terminal) {
        self.selection = terminal.selection;
        self.hovered.clone_from(&terminal.hovered_link);
        self.blink = terminal.text_blink_phase;
    }
}

fn dirty_columns(
    row: &Row,
    previous: &Row,
    changed: bool,
    cursors: impl Iterator<Item = usize>,
) -> Range<usize> {
    let mut start = row.len();
    let mut end = 0;
    if changed {
        let mut cells = row.iter().zip(previous);
        if let Some(first) = cells.position(|(a, b)| a != b) {
            start = first;
            end = row.len() - cells.rev().take_while(|(a, b)| a == b).count();
        }
    }
    for col in cursors {
        start = start.min(col.saturating_sub(1));
        end = end.max((col + 2).min(row.len()));
    }
    // A cursor or a changed style can touch half of a wide glyph.
    if start < end {
        if matches!(row[start].content, Content::Continuation) {
            start = start.saturating_sub(1);
        }
        if end < row.len() && matches!(row[end].content, Content::Continuation)
        {
            end += 1;
        }
    }
    start..end
}

impl Renderer {
    fn scroll_pixels(&mut self, term: &Terminal) -> Option<Range<usize>> {
        let top = self.padding.1;
        let end = top + self.cell_height * term.rows.len();
        if self.previous.is_empty()
            || end > self.content_end().1
            || term.vim_mode
        {
            return None;
        }
        let shift = self.highlights.scroll(term, self.previous.iter())?;
        let first = &term.rows[0];
        // Repainting a small field is cheaper than copying a full frame.
        let dirty =
            dirty_columns(first, &self.previous[0], true, std::iter::empty());
        if dirty.len() <= first.len() / 8 {
            return None;
        }

        let start = top + shift * self.cell_height;
        self.pixels.copy_within(
            start * self.width..end * self.width,
            top * self.width,
        );
        self.previous.drain(..shift);
        self.old_cursor = self
            .old_cursor
            .and_then(|(x, y)| Some((x, y.checked_sub(shift)?)));
        self.old_preedit_row =
            self.old_preedit_row.and_then(|y| y.checked_sub(shift));
        Some(top..end)
    }

    pub(super) fn update_rows(
        &mut self,
        terminal: &Terminal,
        width: usize,
        height: usize,
        cursor: Option<(usize, usize)>,
        preedit_row: Option<usize>,
    ) -> Range<usize> {
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.pixels.resize(width * height, 0);
            self.invalidate();
        }
        if self.image_revision != terminal.graphics.revision {
            self.image_revision = terminal.graphics.revision;
            self.invalidate();
        }
        if self.color_revision != terminal.color_revision {
            self.color_revision = terminal.color_revision;
            self.invalidate();
        }
        if self.old_vim_mode != terminal.vim_mode {
            self.invalidate();
        }
        let overlay = terminal.document.is_some()
            || terminal.preview_pane.is_some()
            || !terminal.rendered_blocks.is_empty()
            || self.tooltip.is_some()
            || self.notice.is_some()
            || self.picker.is_some()
            || !self.markers.is_empty();
        if overlay {
            self.invalidate();
        }
        if self.previous.len() != terminal.rows.len()
            || self
                .previous
                .front()
                .is_some_and(|r| r.len() != terminal.cols())
        {
            self.invalidate();
        }
        let mut damage = height..0;
        if self.previous.is_empty() {
            damage = 0..height;
            let background = self.background(terminal.theme().background);
            self.pixels.fill(background);
        }
        let plain = terminal.graphics.images.is_empty()
            && terminal.rendered_blocks.is_empty();
        if plain && let Some(moved) = self.scroll_pixels(terminal) {
            damage = moved;
        }
        for (y, row) in terminal.rows.iter().enumerate() {
            let mut span = 0..row.len();
            if let Some(previous) = self.previous.get_mut(y) {
                let changed = *previous != *row;
                let preedit_here =
                    preedit_row == Some(y) || self.old_preedit_row == Some(y);
                let cursors = [self.old_cursor, cursor]
                    .into_iter()
                    .flatten()
                    .filter_map(|(x, cy)| (y == cy).then_some(x));
                let highlight = self.highlights.changed(terminal, y);
                if !changed
                    && !preedit_here
                    && !highlight
                    && cursors.clone().next().is_none()
                {
                    continue;
                }
                if plain && !preedit_here && !highlight {
                    span = dirty_columns(row, previous, changed, cursors);
                }
                if changed {
                    previous.clone_from(row);
                }
            } else if !overlay {
                // Overlay pixels must also be cleared when it disappears.
                self.previous.push_back(row.clone());
            }
            if !span.is_empty() {
                self.draw_row(y, terminal, span);
                let (_, top) = self.cell_origin(0, y);
                damage.start = damage.start.min(top);
                damage.end =
                    damage.end.max((top + self.cell_height).min(height));
            }
        }
        self.highlights.update(terminal);
        self.old_vim_mode = terminal.vim_mode;
        self.old_cursor = cursor;
        self.old_preedit_row = preedit_row;
        if damage.is_empty() { 0..0 } else { damage }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Position;

    #[test]
    fn selection_hover_and_blink_match_a_full_redraw() {
        let mut cached = Renderer::new(16.).unwrap();
        let mut fresh = Renderer::new(16.).unwrap();
        let mut term = Terminal::new(32, 5);
        term.feed(
            "\x1b[?25lA中文B\r\n\x1b[5mblink\x1b[0m\r\nhttps://a.b".as_bytes(),
        );
        let range = |row, col| TextRange {
            start: Position { row, col },
            end: Position { row, col: col + 2 },
        };
        for phase in 0..6 {
            term.text_blink_phase = phase;
            term.selection = match phase {
                1 => Some(range(0, 1)),
                2 | 3 => Some(range(0, 2)),
                _ => None,
            };
            term.hovered_link.clear();
            if (2..=4).contains(&phase) {
                term.hovered_link.push(range(2, 0));
            }
            cached.draw(&term, 480, 256, "");
            fresh.invalidate();
            fresh.draw(&term, 480, 256, "");
            assert!(cached.pixels == fresh.pixels, "phase {phase}");
        }
    }

    #[test]
    fn software_scroll_restores_overlays_and_rechecks_unmatched_rows() {
        let mut cached = Renderer::new(16.).unwrap();
        let mut fresh = Renderer::new(16.).unwrap();
        let mut term = Terminal::new(32, 8);
        for letter in "ABCDEFF".chars() {
            term.feed(
                format!("{}\r\n", letter.to_string().repeat(30)).as_bytes(),
            );
        }
        for (data, ime) in [
            ("\x1b[3;32H", "拼"),
            ("\x1b[8;1Htail\r\n", ""),
            ("\x1b[4;2H", "拼"),
            ("\x1b[8;1Hchanged\r\n", ""),
            ("one\r\ntwo\r\n", ""),
            ("\x1b[3;4H中\x1b[8;1Hlast\r\n", ""),
            ("\x1b[?25lmore\r\n", ""),
        ] {
            term.feed(data.as_bytes());
            cached.draw(&term, 480, 256, ime);
            fresh.invalidate();
            fresh.draw(&term, 480, 256, ime);
            assert!(cached.pixels == fresh.pixels, "{data:?}");
        }
    }

    #[test]
    fn partial_software_frames_match_fresh_pixels() {
        let mut cached = Renderer::new(17.0).unwrap();
        let mut fresh = Renderer::new(17.0).unwrap();
        let width = (cached.cell_width * 15) as u32;
        let height = (cached.cell_height * 5) as u32;
        for opacity in [1.0, 0.85] {
            cached.set_opacity(opacity.try_into().unwrap());
            fresh.set_opacity(opacity.try_into().unwrap());
            let mut term = Terminal::new(15, 5);
            for (data, ime) in [
                ("0123456789\r\nabc中日xy\x1b[2 q", ""),
                ("\x1b[2;5H", ""),
                ("\x1b[2;7H", "试e\u{301}"),
                ("\x1b[4;1H", ""),
                ("\x1b[1;3H2", ""),
                ("\x1b[2;6H\x1b[4;31m文\x1b[0m", ""),
                ("\x1b[2;4H\x1b[44m\x1b[K\x1b[0m", ""),
                ("\x1b[?25l", ""),
                ("\x1b[5;1Hhello", ""),
                ("\r\nline 2\r\nline 3", ""),
                ("\x1b[?25h", ""),
            ] {
                term.feed(data.as_bytes());
                let before = cached.pixels.clone();
                let damage = cached.draw_with_damage(&term, width, height, ime);
                fresh.invalidate();
                fresh.draw(&term, width, height, ime);
                assert!(cached.pixels == fresh.pixels, "{data:?}");
                for (i, (a, b)) in before.iter().zip(&cached.pixels).enumerate()
                {
                    assert!(a == b || damage.contains(&(i / width as usize)));
                }
            }
        }
    }
}
