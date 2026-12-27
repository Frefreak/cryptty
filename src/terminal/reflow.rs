use std::collections::VecDeque;
use std::ops::Range;

use super::{Cell, Row, SavedCursor, Style};

pub(super) const HISTORY_LIMIT: usize = 10_000;

type Point = (usize, usize);

impl Row {
    pub(super) fn fits(&self, cols: usize) -> bool {
        self.occupied <= cols && self.blank.is_none() && self.wrapped.is_none()
    }

    pub(super) fn set_width(&mut self, cols: usize) {
        debug_assert!(self.fits(cols));
        if matches!(self.cells, super::Storage::Grid(_)) {
            self.cells.truncate(self.occupied);
        }
        self.cols = cols;
    }
}

pub(super) fn resize_primary(
    screen: &mut VecDeque<Row>,
    history: &mut VecDeque<Row>,
    cursor: &mut Point,
    pending_wrap: &mut bool,
    saved: &mut SavedCursor,
    graphics: &mut crate::graphics::Graphics,
    (cols, rows): (usize, usize),
) {
    let old_cols = screen[0].len();
    if rows < screen.len() {
        let removed = (cursor.1 + 1).saturating_sub(rows);
        for row in screen.iter_mut().take(removed) {
            row.cells.discard_expansion();
        }
        history.extend(screen.drain(..removed));
        cursor.1 -= removed;
        for p in &mut graphics.positioned {
            p.row -= removed as isize;
        }
        saved.position.1 = saved.position.1.saturating_sub(removed);
        if screen.len() > rows {
            screen[rows - 1].wrapped = None;
        }
        screen.truncate(rows);
    } else if rows > screen.len() {
        let pulled = (rows - screen.len()).min(history.len());
        let mut prefix: VecDeque<_> =
            history.drain(history.len() - pulled..).collect();
        prefix.append(screen);
        *screen = prefix;
        cursor.1 += pulled;
        for p in &mut graphics.positioned {
            p.row += pulled as isize;
        }
        saved.position.1 += pulled;
        screen.resize_with(rows, || Row::new(old_cols, Style::default()));
    }
    saved.position.1 = saved.position.1.min(rows - 1);
    if old_cols != cols {
        let history_len = history.len();
        let mut anchors = vec![
            (
                cursor.0 + usize::from(*pending_wrap),
                cursor.1 + history_len,
            ),
            (
                saved.position.0 + usize::from(saved.pending_wrap),
                saved.position.1 + history_len,
            ),
        ];
        let image_indices: Vec<_> = graphics
            .positioned
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let row = p.row + history_len as isize;
                (row >= 0 && row < (history_len + screen.len()) as isize)
                    .then_some(i)
            })
            .collect();
        anchors.extend(image_indices.iter().map(|&i| {
            let p = &graphics.positioned[i];
            (p.col.min(old_cols), (p.row + history_len as isize) as usize)
        }));
        let fits = anchors.iter().all(|&(x, _)| x <= cols)
            && history
                .iter()
                .chain(screen.iter())
                .all(|row| row.fits(cols));
        let (mapped, start) = if fits {
            for row in history.iter_mut().chain(screen.iter_mut()) {
                row.set_width(cols);
            }
            (anchors, history_len)
        } else {
            let discard = discarded_prefix(history, screen, cursor.1, cols);
            let carry = wrapped_prefix(history, discard.min(history_len));
            let source = history.drain(..).chain(screen.drain(..));
            let mut output =
                reflow(source, &anchors, cols, carry, discard, rows);
            let start =
                output.next.saturating_sub(rows).min(output.mapped[0].1);
            if output.next > start + rows {
                output.rows.back_mut().unwrap().wrapped = None;
            }
            let split = output.rows.len().saturating_sub(rows);
            *screen = output.rows.split_off(split);
            *history = output.rows;
            screen.resize_with(rows, || Row::new(cols, Style::default()));
            (output.mapped, start)
        };
        (*cursor, *pending_wrap) =
            cursor_position(mapped[0], start, cols, rows);
        (saved.position, saved.pending_wrap) =
            cursor_position(mapped[1], start, cols, rows);
        for (&i, point) in image_indices.iter().zip(&mapped[2..]) {
            let p = &mut graphics.positioned[i];
            p.col = point.0;
            p.row = point.1 as isize - start as isize;
        }
    }
    let excess = history.len().saturating_sub(HISTORY_LIMIT);
    history.drain(..excess);
    if !graphics.positioned.is_empty() {
        graphics.positioned.retain(|p| {
            p.row < rows as isize && p.row >= -(HISTORY_LIMIT as isize)
        });
        graphics.revision = graphics.revision.wrapping_add(1);
    }
}

fn cursor_position(
    point: Point,
    start: usize,
    cols: usize,
    rows: usize,
) -> (Point, bool) {
    (
        (
            point.0.min(cols - 1),
            point.1.saturating_sub(start).min(rows - 1),
        ),
        point.0 == cols,
    )
}

// A shrink can produce millions of rows. Count backwards until the
// remaining columns alone fill history, screen and a shared boundary row.
fn discarded_prefix(
    history: &VecDeque<Row>,
    screen: &VecDeque<Row>,
    cursor_row: usize,
    cols: usize,
) -> usize {
    let mut needed = (HISTORY_LIMIT + screen.len() + 1).saturating_mul(cols);
    let count = history.len() + cursor_row;
    if count.saturating_mul(screen[0].len()) <= needed {
        return 0;
    }
    let blank = Cell::blank(Style::default());
    let before = history.iter().chain(screen.range(..cursor_row));
    for (i, row) in (0..count).rev().zip(before.rev()) {
        let end = row.wrapped.unwrap_or_else(|| row.text_end(&blank));
        needed = needed.saturating_sub(end);
        if needed == 0 {
            return i;
        }
    }
    0
}

// Only the final soft-wrapped line of the discarded prefix can affect
// the column at which retained text starts.
fn wrapped_prefix(history: &VecDeque<Row>, discard: usize) -> Range<usize> {
    let start = history
        .range(..discard)
        .rposition(|row| row.wrapped.is_none())
        .map_or(0, |i| i + 1);
    start..discard
}

// Keep absolute row numbers for anchors even when the corresponding
// text falls outside the history or below the active cursor's screen.
struct Output {
    rows: VecDeque<Row>,
    height: usize,
    next: usize,
    cursor: Option<usize>,
    mapped: Vec<Point>,
    margin: Vec<usize>,
}

impl Output {
    fn map(&mut self, index: usize, x: usize, cols: usize) {
        self.mapped[index] = (x, self.next);
        if index == 0 {
            self.cursor = Some(self.next);
        }
        if x == cols {
            self.margin.push(index);
        }
    }

    fn full(&self) -> bool {
        self.cursor.is_some_and(|y| self.next >= y + self.height)
    }

    fn push(&mut self, row: Row) -> Option<Row> {
        self.next += 1;
        // An anchor just past the margin belongs on the next row only
        // when the next glyph actually wraps.
        if row.wrapped.is_some() {
            for &index in &self.margin {
                self.mapped[index] = (0, self.next);
                if index == 0 {
                    self.cursor = Some(self.next);
                }
            }
        }
        self.margin.clear();
        if self.cursor.is_some_and(|y| self.next > y + self.height) {
            return Some(row);
        }
        let spare = if self.rows.len() == HISTORY_LIMIT + self.height {
            self.rows.pop_front()
        } else {
            None
        };
        self.rows.push_back(row);
        spare
    }

    fn advance(&mut self, row: Row) -> Row {
        let cols = row.len();
        if let Some(mut spare) = self.push(row) {
            spare.clear(Style::default());
            spare
        } else {
            Row::new(cols, Style::default())
        }
    }
}

fn reflow(
    source: impl Iterator<Item = Row>,
    anchors: &[Point],
    cols: usize,
    carry: Range<usize>,
    discard: usize,
    height: usize,
) -> Output {
    let blank = Cell::blank(Style::default());
    let source = source.enumerate().skip(carry.start);
    let mut output = Output {
        rows: VecDeque::with_capacity(
            source.size_hint().0.min(HISTORY_LIMIT + height),
        ),
        height,
        next: 0,
        cursor: None,
        mapped: vec![(0, 0); anchors.len()],
        margin: Vec::new(),
    };
    let mut row = Row::new(cols, Style::default());
    let mut order: Vec<_> = (0..anchors.len())
        .filter(|&i| anchors[i].1 >= carry.start)
        .collect();
    order.sort_unstable_by_key(|&i| anchors[i].1);
    let mut pending = order.as_slice();
    let mut continuing = false;
    let mut column = 0;
    for (y, mut source) in source {
        let count = pending.partition_point(|&i| anchors[i].1 <= y);
        let (points, rest) = pending.split_at(count);
        pending = rest;

        if !continuing && source.wrapped.is_none() && points.is_empty() {
            // Independent lines outside the retained window need no layout.
            if y < discard || output.full() {
                continue;
            }
            if source.fits(cols) {
                source.set_width(cols);
                output.push(source);
                continue;
            }
        }
        continuing = source.wrapped.is_some();
        let mut end = source.wrapped.unwrap_or_else(|| source.text_end(&blank));
        for &idx in points {
            end = end.max(anchors[idx].0.min(source.len()));
        }
        if y < carry.end {
            debug_assert!(continuing);
            column = source.wrapped_column(column, end, cols);
            if y + 1 == carry.end && column != 0 {
                row.prepare(column, column);
            }
            continue;
        }
        let mut offset = 0;
        let mut chunks = source.into_chunks(end);
        while offset < end {
            let take = chunks.append(&mut row, offset, end);
            for &idx in points {
                let col = anchors[idx].0;
                if (offset..offset + take).contains(&col) && col < end {
                    output.map(idx, row.occupied + col - offset, cols);
                }
            }
            row.occupied += take;
            offset += take;
            if offset < end {
                row.wrapped = Some(row.occupied);
                row = output.advance(row);
            }
        }
        for &idx in points {
            if anchors[idx].0 == end {
                output.map(idx, row.occupied, cols);
            }
        }
        if !continuing {
            row = output.advance(row);
        }
    }
    if continuing {
        output.push(row);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Terminal;

    #[test]
    fn narrow_screen_keeps_history_and_clamps_displaced_saved_cursor() {
        for (cursor, saved, expected, saved_y) in
            [(100, 2, "VV", 0), (1, 100, "AA", 99)]
        {
            let mut term = Terminal::new(240, 100);
            for y in 0..100 {
                let ch = char::from(b'A' + y % 26);
                let line = ch.to_string().repeat(240);
                term.feed(format!("\x1b[{};1H{line}", y + 1).as_bytes());
            }
            term.feed(
                format!("\x1b[{saved};6H\x1b7\x1b[{cursor};1H").as_bytes(),
            );
            term.resize(2, 100);
            assert_eq!(term.cursor, (0, 0));
            assert!(term.rows.iter().all(|r| r.cells.text(2) == expected));
            assert_eq!(term.rows[98].wrapped, Some(2));
            assert_eq!(term.rows[99].wrapped, None);
            if cursor == 100 {
                assert_eq!(term.history.len(), HISTORY_LIMIT);
                assert_eq!(term.history.front().unwrap().cells.text(2), "PP");
                assert_eq!(term.history.back().unwrap().cells.text(2), "UU");
            } else {
                assert!(term.history.is_empty());
            }
            term.feed(b"\x1b8");
            assert_eq!(term.cursor, (1, saved_y));
            assert!(!term.pending_wrap);
        }
    }

    #[test]
    fn eliding_old_rows_preserves_wrapped_suffix_and_anchors() {
        for line in [
            "0123456789abcdef",
            "ab中😀e\u{301}文",
            "一段略长的文字，续行后换行。\r\n",
            "\x1b[33m12\x1b[0m3456\r\n",
        ] {
            let screen = || {
                let mut term = Terminal::new(15, 3);
                term.feed(line.repeat(45).as_bytes());
                term.history.append(&mut term.rows);
                term.history
            };
            let n = screen().len();
            let anchors = [(1, n - 1), (5, n - 2), (13, 2)];
            for cols in 2..12 {
                let full =
                    reflow(screen().into_iter(), &anchors, cols, 0..0, 0, n);
                for skip in 1..=5 {
                    let rows = screen();
                    let carry = wrapped_prefix(&rows, skip);
                    let tail = reflow(
                        rows.into_iter(),
                        &anchors,
                        cols,
                        carry,
                        skip,
                        n,
                    );
                    let dropped = full.rows.len() - tail.rows.len();
                    assert!(
                        full.rows
                            .iter()
                            .skip(dropped + 1)
                            .eq(tail.rows.iter().skip(1))
                    );
                    for i in 0..2 {
                        let (x, y) = tail.mapped[i];
                        assert_eq!((x, y + dropped), full.mapped[i]);
                    }
                }
            }
        }
    }
}
