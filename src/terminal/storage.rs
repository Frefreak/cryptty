use std::sync::{Arc, OnceLock};

use unicode_width::UnicodeWidthChar;

use super::{Cell, CellStyle, CellText, Content, Row};

#[derive(Debug)]
pub(super) enum Storage {
    Empty,
    Grid(Arc<Grid>),
    Run(Box<Run>),
}

#[derive(Debug, Default)]
pub(super) struct Grid {
    cells: Vec<Cell>,
    text: OnceLock<String>,
    blink: OnceLock<bool>,
}

impl Clone for Grid {
    fn clone(&self) -> Self {
        Self {
            cells: self.cells.clone(),
            ..Self::default()
        }
    }
}

impl Grid {
    fn invalidate(&mut self) {
        self.text.take();
        self.blink.take();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    start: usize,
    style: CellStyle,
    link: Option<Arc<String>>,
}

// Lines often scroll into history before their cells are read. Keep the
// first style inline, allocating additional styles only when needed.
#[derive(Debug)]
pub(super) struct Run {
    text: String,
    cols: usize,
    ascii: bool,
    style: CellStyle,
    link: Option<Arc<String>>,
    changes: Vec<Change>,
    expanded: OnceLock<Arc<Grid>>,
}

#[derive(Clone, Copy)]
pub(super) struct Span<'a> {
    text: &'a str,
    pub cols: usize,
    ascii: bool,
}

impl<'a> Span<'a> {
    pub fn ascii(text: &'a str) -> Self {
        debug_assert!(text.is_ascii());
        Self {
            text,
            cols: text.len(),
            ascii: true,
        }
    }

    pub fn byte_len(self) -> usize {
        self.text.len()
    }

    // Keep only glyphs that can be replayed without terminal state.
    // A partial span ends immediately before a glyph that needs a wrap.
    pub fn prefix(text: &'a str, limit: usize) -> Option<Self> {
        let mut cols = 0;
        let mut marked = false;
        for (i, ch) in text.char_indices() {
            match ch.width()? {
                0 if cols > 0 && !marked && ch != '\u{fe0f}' => marked = true,
                width @ (1 | 2) => {
                    if cols + width > limit {
                        return (i > 0).then_some(Self {
                            text: &text[..i],
                            cols,
                            ascii: text[..i].is_ascii(),
                        });
                    }
                    cols += width;
                    marked = false;
                }
                _ => return None,
            }
        }
        Some(Self {
            text,
            cols,
            ascii: text.is_ascii(),
        })
    }
}

impl Run {
    fn copy_span(&self, row: &mut Row, start: usize, span: Span<'_>) {
        let from = self.changes.partition_point(|c| c.start <= start);
        let (style, link) = self.changes[..from]
            .last()
            .map_or((self.style, &self.link), |c| (c.style, &c.link));
        let end = start + span.cols;
        let col = row.occupied;
        if let Some(out) = row.cells.write_run(col, span, style, link) {
            for c in self.changes[from..].iter().take_while(|c| c.start < end) {
                out.changes.push(Change {
                    start: col + (c.start - start),
                    ..c.clone()
                });
            }
        } else {
            let grid = self.expanded.get_or_init(|| self.expand());
            row.cells.edit().extend_from_slice(&grid.cells[start..end]);
        }
    }

    fn expand(&self) -> Arc<Grid> {
        let mut cells = self.base_cells();
        let mut end = cells.len();
        for change in self.changes.iter().rev() {
            for cell in &mut cells[change.start..end] {
                cell.style = change.style;
                cell.hyperlink.clone_from(&change.link);
            }
            end = change.start;
        }
        Arc::new(Grid {
            cells,
            ..Grid::default()
        })
    }

    fn base_cells(&self) -> Vec<Cell> {
        if self.ascii {
            return self
                .text
                .bytes()
                .map(|b| Cell {
                    content: Content::Text {
                        text: CellText::new(b.into(), false),
                    },
                    style: self.style,
                    hyperlink: self.link.clone(),
                })
                .collect();
        }
        let mut cells = Vec::with_capacity(self.cols);
        let mut chars = self.text.chars().peekable();
        while let Some(ch) = chars.next() {
            let wide = ch.width() == Some(2);
            let mut text = CellText::new(ch, wide);
            if let Some(mark) = chars.next_if(|c| c.width() == Some(0)) {
                text.push_combining(mark);
            }
            cells.push(Cell {
                content: Content::Text { text },
                style: self.style,
                hyperlink: self.link.clone(),
            });
            if wide {
                cells.push(Cell {
                    content: Content::Continuation,
                    style: self.style,
                    hyperlink: self.link.clone(),
                });
            }
        }
        debug_assert_eq!(cells.len(), self.cols);
        cells
    }
}

// Share expanded cells with snapshots. Later edits detach just that row.
impl Clone for Storage {
    fn clone(&self) -> Self {
        self.grid()
            .map_or(Self::Empty, |grid| Self::Grid(grid.clone()))
    }
}

impl Storage {
    pub fn id(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Grid(grid) => grid.cells.as_ptr() as usize,
            Self::Run(run) => run.text.as_ptr() as usize,
        }
    }

    pub fn ascii(&self) -> Option<&[u8]> {
        match self {
            Self::Run(run) if run.ascii => Some(run.text.as_bytes()),
            _ => None,
        }
    }

    fn grid(&self) -> Option<&Arc<Grid>> {
        match self {
            Self::Empty => None,
            Self::Grid(grid) => Some(grid),
            Self::Run(run) => Some(run.expanded.get_or_init(|| run.expand())),
        }
    }

    pub fn read(&self) -> &[Cell] {
        self.grid().map_or(&[], |grid| &grid.cells)
    }

    #[inline(always)]
    pub fn edit(&mut self) -> &mut Vec<Cell> {
        match self {
            Self::Grid(_) => (),
            Self::Empty => *self = Self::Grid(Arc::default()),
            Self::Run(run) => {
                *self = Self::Grid(
                    run.expanded.take().unwrap_or_else(|| run.expand()),
                );
            }
        }
        let Self::Grid(grid) = self else {
            unreachable!()
        };
        let grid = Arc::make_mut(grid);
        grid.invalidate();
        &mut grid.cells
    }

    pub fn discard_expansion(&mut self) {
        match self {
            Self::Run(run) => {
                run.expanded.take();
            }
            Self::Grid(grid) => {
                if let Some(grid) = Arc::get_mut(grid) {
                    grid.invalidate();
                }
            }
            Self::Empty => (),
        }
    }

    pub fn truncate(&mut self, len: usize) {
        match self {
            Self::Grid(grid) if grid.cells.len() > len => {
                if len == 0 && Arc::get_mut(grid).is_none() {
                    *self = Self::Empty;
                } else {
                    let grid = Arc::make_mut(grid);
                    grid.invalidate();
                    grid.cells.truncate(len);
                }
            }
            Self::Run(run) if run.cols > len => {
                if len != 0 && !run.ascii {
                    self.edit().truncate(len);
                    return;
                }
                run.text.truncate(len);
                run.cols = len;
                if len == 0 {
                    run.ascii = true;
                    run.link = None;
                    run.changes.clear();
                } else {
                    run.changes.retain(|c| c.start < len);
                }
                run.expanded.take();
            }
            _ => (),
        }
    }

    #[inline]
    pub fn write_run(
        &mut self,
        start: usize,
        span: Span<'_>,
        style: CellStyle,
        link: &Option<Arc<String>>,
    ) -> Option<&mut Run> {
        match self {
            Self::Empty | Self::Grid(_) => {
                if start != 0 {
                    return None;
                }
                *self = Self::Run(Box::new(Run {
                    text: span.text.to_owned(),
                    cols: span.cols,
                    ascii: span.ascii,
                    style,
                    link: link.clone(),
                    changes: Vec::new(),
                    expanded: OnceLock::new(),
                }));
            }
            Self::Run(run) => {
                if start == 0 {
                    run.text.clear();
                    run.changes.clear();
                    run.style = style;
                    run.link.clone_from(link);
                } else if start != run.cols {
                    return None;
                } else {
                    let last = run
                        .changes
                        .last()
                        .map_or((run.style, &run.link), |c| (c.style, &c.link));
                    if last != (style, link) {
                        run.changes.push(Change {
                            start,
                            style,
                            link: link.clone(),
                        });
                    }
                }
                run.expanded.take();
                run.ascii = (start == 0 || run.ascii) && span.ascii;
                run.text.push_str(span.text);
                run.cols = start + span.cols;
            }
        }
        let Self::Run(run) = self else { unreachable!() };
        Some(run)
    }

    pub fn overwrite_ascii(
        &mut self,
        start: usize,
        text: &str,
        style: CellStyle,
        link: &Option<Arc<String>>,
    ) -> bool {
        let Self::Run(run) = self else {
            return false;
        };
        if start >= run.cols
            || !run.changes.is_empty()
            || run.style != style
            || &run.link != link
            || !run.ascii
        {
            return false;
        }
        run.expanded.take();
        let end = run.cols.min(start + text.len());
        run.text.replace_range(start..end, text);
        run.cols = run.text.len();
        true
    }

    pub fn equal(&self, other: &Self, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        let a = self.grid().expect("occupied cells");
        let b = other.grid().expect("occupied cells");
        Arc::ptr_eq(a, b) || a.cells[..len] == b.cells[..len]
    }

    pub fn blinks(&self, len: usize) -> bool {
        match self {
            Self::Run(run) => {
                len > 0
                    && (run.style.blinks()
                        || run.changes.iter().any(|c| c.style.blinks()))
            }
            Self::Empty => false,
            Self::Grid(grid) => *grid.blink.get_or_init(|| {
                grid.cells[..len].iter().any(|c| c.style.blinks())
            }),
        }
    }

    pub fn text(&self, len: usize) -> &str {
        match self {
            Self::Empty => "",
            Self::Run(run) => &run.text,
            Self::Grid(grid) => grid.text.get_or_init(|| {
                let mut output = String::with_capacity(len);
                for cell in &grid.cells[..len] {
                    if let Content::Text { text } = &cell.content {
                        text.append_to(&mut output);
                    }
                }
                output
            }),
        }
    }
}

// Consume a row in chunks without splitting wide glyphs or expanding
// text that can keep its compact representation after wrapping.
pub(super) enum Chunks {
    Cells(std::vec::IntoIter<Cell>),
    Text { run: Box<Run>, byte: usize },
}

impl Row {
    pub(super) fn text_end(&self, blank: &Cell) -> usize {
        if self.occupied < self.len() && self.blank() != blank {
            return self.len();
        }
        match &self.cells {
            Storage::Run(run) => {
                let spaces = run
                    .text
                    .as_bytes()
                    .iter()
                    .rev()
                    .take_while(|&&b| b == b' ')
                    .count();
                let last = self.occupied - spaces;
                let mut end = self.occupied;
                for change in run.changes.iter().rev() {
                    if change.style != blank.style || change.link.is_some() {
                        return end;
                    }
                    end = change.start;
                    if end <= last {
                        return last;
                    }
                }
                if run.style != blank.style || run.link.is_some() {
                    end
                } else {
                    last
                }
            }
            _ => self.cells.read()[..self.occupied]
                .iter()
                .rposition(|cell| cell != blank)
                .map_or(0, |i| i + 1),
        }
    }

    pub(super) fn wrapped_column(
        &self,
        mut x: usize,
        end: usize,
        cols: usize,
    ) -> usize {
        if self.occupied == 0 || self.cells.ascii().is_some() {
            return (x + end) % cols;
        }
        let mut advance = |width: usize| {
            if x + width > cols {
                x = 0;
            }
            x += width;
        };
        if let Storage::Run(run) = &self.cells
            && end == run.cols
        {
            for ch in run.text.chars() {
                advance(ch.width().unwrap_or(0));
            }
        } else {
            for cell in self.iter().take(end) {
                if let Content::Text { text } = &cell.content {
                    advance(text.columns());
                }
            }
        }
        x % cols
    }

    pub(super) fn into_chunks(mut self, end: usize) -> Chunks {
        if end <= self.occupied
            && let Storage::Run(run) = self.cells
        {
            if run.ascii || end == self.occupied {
                return Chunks::Text { run, byte: 0 };
            }
            // A stale wrap point might cut a wide glyph in half.
            self.cells = Storage::Run(run);
        }
        self.cells.truncate(self.occupied);
        let cells = self.cells.edit();
        let trailing = matches!(
            cells.get(end).map(|c| &c.content),
            Some(Content::Continuation)
        );
        cells.resize(
            end + usize::from(trailing),
            Self::blank_cell(self.blank.as_deref()).clone(),
        );
        Chunks::Cells(std::mem::take(cells).into_iter())
    }
}

impl Chunks {
    pub(super) fn append(
        &mut self,
        row: &mut Row,
        offset: usize,
        end: usize,
    ) -> usize {
        let space = row.cols - row.occupied;
        if space == 0 {
            return 0;
        }
        match self {
            Self::Text { run, byte } => {
                let len = space.min(end - offset);
                let tail = &run.text[*byte..];
                let span = if run.ascii {
                    Span::ascii(&tail[..len])
                } else if offset + len == run.cols {
                    Span {
                        text: tail,
                        cols: len,
                        ascii: tail.is_ascii(),
                    }
                } else if let Some(span) = Span::prefix(tail, len) {
                    span
                } else {
                    return 0;
                };
                run.copy_span(row, offset, span);
                *byte += span.byte_len();
                span.cols
            }
            Self::Cells(cells) => {
                let mut take = space.min(cells.len());
                if let Some(cell) = cells.as_slice().get(take)
                    && matches!(cell.content, Content::Continuation)
                {
                    take -= 1;
                }
                row.cells.edit().extend(cells.by_ref().take(take));
                take
            }
        }
    }
}
