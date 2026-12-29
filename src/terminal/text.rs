use super::{Cell, CellText, Content, Row, Style, Terminal, Underline};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRange {
    pub start: Position,
    pub end: Position,
}

impl TextRange {
    pub fn between(a: Position, b: Position) -> Self {
        Self {
            start: a.min(b),
            end: a.max(b),
        }
    }

    pub fn contains(self, position: Position) -> bool {
        self.start <= position && position < self.end
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub uri: String,
    pub range: TextRange,
}

impl Row {
    fn append_text(&self, output: &mut String, start: usize, end: usize) {
        let end = end.min(self.occupied);
        if start >= end {
            return;
        }
        if start == 0 && end == self.occupied {
            output.push_str(self.cells.text(end));
            return;
        }
        if let Some(bytes) = self.cells.ascii() {
            output.push_str(
                std::str::from_utf8(&bytes[start..end]).expect("ASCII run"),
            );
            return;
        }
        let cells = self.cells.read();
        let continuation =
            matches!(cells[start].content, Content::Continuation);
        let start = start.saturating_sub(usize::from(continuation));
        for cell in &cells[start..end] {
            if let Content::Text { text } = &cell.content {
                text.append_to(output);
            }
        }
    }
}

fn url_separator(ch: char) -> bool {
    ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>' | '"')
}

impl Terminal {
    pub(super) fn scroll_selection(
        &mut self,
        top: usize,
        count: usize,
        up: bool,
    ) {
        let Some(mut range) = self.selection else {
            return;
        };
        let last = range.end.row - usize::from(range.end.col == 0);
        let bottom = self.scroll_bottom;
        if last < top || range.start.row > bottom {
            return;
        }
        if range.start.row < top
            || last > bottom
            || (up && range.start.row < top + count)
            || (!up && last + count > bottom)
        {
            self.selection = None;
        } else {
            if up {
                range.start.row -= count;
                range.end.row -= count;
            } else {
                range.start.row += count;
                range.end.row += count;
            }
            self.selection = Some(range);
        }
    }

    fn logical_rows(&self, row: usize) -> (usize, usize) {
        let mut first = row;
        while first > 0 && self.rows[first - 1].wrapped.is_some() {
            first -= 1;
        }
        let mut last = row;
        while last + 1 < self.rows.len() && self.rows[last].wrapped.is_some() {
            last += 1;
        }
        (first, last)
    }

    pub fn line_selection(&self, position: Position) -> TextRange {
        let (first, last) = self.logical_rows(position.row);
        TextRange::between(
            Position { row: first, col: 0 },
            Position {
                row: last + 1,
                col: 0,
            },
        )
    }

    fn glyph(&self, mut pos: Position) -> Option<(Position, &CellText)> {
        let row = self.rows.get(pos.row)?;
        if matches!(row.get(pos.col)?.content, Content::Continuation) {
            pos.col = pos.col.checked_sub(1)?;
        }
        if pos.col >= row.wrapped.unwrap_or(row.len()) {
            return None;
        }
        match &row[pos.col].content {
            Content::Text { text } => Some((pos, text)),
            Content::Continuation => None,
        }
    }

    fn before(&self, mut pos: Position) -> Option<(Position, &CellText)> {
        while pos.col == 0 {
            pos.row = pos.row.checked_sub(1)?;
            pos.col = self.rows[pos.row].wrapped?;
        }
        pos.col = pos.col.checked_sub(1)?;
        self.glyph(pos)
    }

    pub(crate) fn after(
        &self,
        mut end: Position,
    ) -> Option<(Position, &CellText)> {
        while self
            .rows
            .get(end.row)?
            .wrapped
            .is_some_and(|n| end.col >= n)
        {
            end.row += 1;
            end.col = 0;
        }
        self.glyph(end)
    }

    pub fn word_selection(&self, position: Position) -> TextRange {
        let Some((mut start, text)) = self.glyph(position) else {
            return TextRange::between(position, position);
        };
        let class = |ch: char| {
            if ch.is_whitespace() {
                0
            } else if ch.is_alphanumeric() || self.word_characters.contains(ch)
            {
                1
            } else {
                2
            }
        };
        let target = class(text.base());
        let mut end = Position {
            col: start.col + text.columns(),
            ..start
        };
        while let Some((pos, text)) = self.before(start)
            && class(text.base()) == target
        {
            start = pos;
        }
        while let Some((pos, text)) = self.after(end)
            && class(text.base()) == target
        {
            end = Position {
                col: pos.col + text.columns(),
                ..pos
            };
        }
        let mut range = TextRange { start, end };
        if self.before(end).is_some_and(|(_, t)| t.base() == 'C') {
            let word = self.selected_text(range);
            let suffix = word.len() - word.trim_end_matches("^C").len();
            if suffix > 0
                && word.char_indices().any(|(i, _)| supported_uri(&word[i..]))
            {
                let mut boundary = end;
                for _ in 0..suffix {
                    boundary = self.before(boundary).unwrap().0;
                }
                if position < boundary {
                    let (mut last, text) = self.before(boundary).unwrap();
                    last.col += text.columns();
                    range.end = last;
                } else {
                    range.start = boundary;
                }
            }
        }
        range
    }

    pub fn selection_between(&self, a: Position, b: Position) -> TextRange {
        let mut range = TextRange::between(a, b);
        if a == b {
            return range;
        }
        if let Some(Content::Continuation) = self
            .rows
            .get(range.start.row)
            .and_then(|row| row.get(range.start.col))
            .map(|c| &c.content)
        {
            range.start.col = range.start.col.saturating_sub(1);
        }
        if let Some(Content::Continuation) = self
            .rows
            .get(range.end.row)
            .and_then(|row| row.get(range.end.col))
            .map(|c| &c.content)
        {
            range.end.col += 1;
        }
        range
    }

    pub fn cell_style(&self, x: usize, y: usize) -> Style {
        self.style_at(&self.rows[y][x], x, y)
    }

    pub(crate) fn style_at(&self, cell: &Cell, x: usize, y: usize) -> Style {
        let position = Position { row: y, col: x };
        let mut style = cell.style();
        if self.selection.is_some_and(|r| r.contains(position)) {
            style.inverse = !style.inverse;
        }
        if self.hovered_link.iter().any(|r| r.contains(position)) {
            style.underline = Underline::Single;
        }
        style
    }

    pub fn selected_text(&self, range: TextRange) -> String {
        let mut text = String::new();
        for (y, row) in self
            .rows
            .iter()
            .enumerate()
            .take(range.end.row.saturating_add(1))
            .skip(range.start.row)
        {
            let start = if y == range.start.row {
                range.start.col
            } else {
                0
            };
            let end = if y == range.end.row {
                range.end.col
            } else {
                row.len()
            };
            let end = end.min(row.wrapped.unwrap_or(row.len()));
            let offset = text.len();
            row.append_text(&mut text, start, end);
            if row.wrapped.is_none() && end == row.len() {
                text.truncate(
                    offset + text[offset..].trim_end_matches(' ').len(),
                );
            } else {
                let spaces = end.saturating_sub(start.max(row.occupied));
                text.extend(std::iter::repeat_n(' ', spaces));
            }
            if y < range.end.row && row.wrapped.is_none() {
                text.push('\n');
            }
        }
        text
    }

    fn matches_scheme(&self, start: Position, scheme: &str) -> bool {
        let mut next = self.glyph(start);
        for expected in scheme.chars() {
            let Some((mut pos, text)) = next else {
                return false;
            };
            if !text.base().eq_ignore_ascii_case(&expected) {
                return false;
            }
            pos.col += text.columns();
            next = self.after(pos);
        }
        true
    }

    // Keep the leftmost scheme in the hovered token, even across wraps.
    fn scheme_candidate(&self, position: Position) -> Option<Position> {
        let mut first = None;
        let mut glyph = self.glyph(position);
        while let Some((pos, text)) = glyph {
            if url_separator(text.base()) {
                break;
            }
            if matches!(text.base(), 'h' | 'H' | 'f' | 'F')
                && SCHEMES
                    .iter()
                    .any(|scheme| self.matches_scheme(pos, scheme))
            {
                first = Some(pos);
            }
            glyph = self.before(pos);
        }
        first
    }

    pub fn link_at(&self, position: Position) -> Option<Link> {
        let cell = self.rows.get(position.row)?.get(position.col)?;
        if let Some(uri) = &cell.hyperlink {
            if !supported_uri(uri) {
                return None;
            }
            let cols = self.cols();
            let index = position.row * cols + position.col;
            let matches = |i: usize| {
                self.rows[i / cols][i % cols].hyperlink.as_ref() == Some(uri)
            };
            let mut start = index;
            while start > 0 && matches(start - 1) {
                start -= 1;
            }
            let mut end = index + 1;
            while end < cols * self.rows.len() && matches(end) {
                end += 1;
            }
            return Some(Link {
                uri: uri.to_string(),
                range: TextRange {
                    start: Position {
                        row: start / cols,
                        col: start % cols,
                    },
                    end: Position {
                        row: end / cols,
                        col: end % cols,
                    },
                },
            });
        }
        let first = self.scheme_candidate(position)?;
        let mut text = String::new();
        let mut cells = Vec::new();
        'rows: for (y, row) in self.rows.iter().enumerate().skip(first.row) {
            let start = if y == first.row { first.col } else { 0 };
            for x in start..row.wrapped.unwrap_or(row.len()) {
                if let Content::Text { text: cell } = &row[x].content {
                    if url_separator(cell.base()) {
                        break 'rows;
                    }
                    let start = text.len();
                    cell.append_to(&mut text);
                    cells.push((
                        start..text.len(),
                        Position { row: y, col: x },
                        Position {
                            row: y,
                            col: x + cell.columns(),
                        },
                    ));
                }
            }
            if row.wrapped.is_none() {
                break;
            }
        }
        let hovered = cells
            .iter()
            .find(|(_, start, end)| {
                start.row == position.row
                    && start.col <= position.col
                    && position.col < end.col
            })?
            .0
            .start;
        for (start, _) in text
            .char_indices()
            .filter(|(i, _)| supported_uri(&text[*i..]))
        {
            let tail = &text[start..];
            let end = tail.find(url_separator).unwrap_or(tail.len());
            let uri = trim_url(&tail[..end]);
            if uri.ends_with("://") {
                continue;
            }
            let end = start + uri.len();
            if start <= hovered && hovered < end {
                let first = cells
                    .iter()
                    .find(|(bytes, _, _)| bytes.contains(&start))?;
                let last = cells
                    .iter()
                    .rev()
                    .find(|(bytes, _, _)| bytes.start < end)?;
                return Some(Link {
                    uri: uri.to_owned(),
                    range: TextRange {
                        start: first.1,
                        end: last.2,
                    },
                });
            }
        }
        None
    }
}

const SCHEMES: [&str; 3] = ["https://", "http://", "file://"];

pub fn supported_uri(uri: &str) -> bool {
    SCHEMES.iter().any(|scheme| {
        uri.get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    })
}

fn trim_url(uri: &str) -> &str {
    crate::text_token::trim_url(uri.trim_end_matches("^C"))
}
