use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub mod command_output;
mod control;
mod osc;
mod parser;
mod reflow;
mod sgr;
mod storage;
use storage::{Span, Storage};
mod style;
use style::CellStyle;
#[cfg(test)]
mod tests;
mod text;
pub use style::{
    Blink, Color, CursorShape, CursorStyle, FontStyle, MouseMode, Style,
    Underline,
};
pub use text::{Link, Position, TextRange, supported_uri};

const OSC_LIMIT: usize = 65536;

pub const BACKGROUND: u32 = 0x282a36;
pub const FOREGROUND: u32 = 0xf8f8f2;
pub const PALETTE: [u32; 16] = [
    0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd,
    0xf8f8f2, 0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df,
    0xa4ffff, 0xffffff,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    pub palette: [u32; 16],
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            foreground: FOREGROUND,
            background: BACKGROUND,
            cursor: FOREGROUND,
            palette: PALETTE,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellText(Text);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Text {
    Inline {
        base: char,
        wide: bool,
        mark: Option<char>,
    },
    // Keep string metadata out of ordinary cells.
    #[allow(clippy::box_collection)]
    Multiple {
        base: char,
        wide: bool,
        marks: Box<String>,
    },
}

impl CellText {
    fn new(base: char, wide: bool) -> Self {
        Self(Text::Inline {
            base,
            wide,
            mark: None,
        })
    }

    fn base(&self) -> char {
        match self.0 {
            Text::Inline { base, .. } | Text::Multiple { base, .. } => base,
        }
    }

    fn make_wide(&mut self) {
        match &mut self.0 {
            Text::Inline { wide, .. } | Text::Multiple { wide, .. } => {
                *wide = true
            }
        }
    }

    pub fn columns(&self) -> usize {
        match self.0 {
            Text::Inline { wide, .. } | Text::Multiple { wide, .. } => {
                1 + usize::from(wide)
            }
        }
    }

    pub fn chars(&self) -> impl Iterator<Item = char> + '_ {
        let (mark, rest) = match &self.0 {
            Text::Inline { mark, .. } => (*mark, ""),
            Text::Multiple { marks, .. } => (None, marks.as_str()),
        };
        std::iter::once(self.base()).chain(mark).chain(rest.chars())
    }

    pub(crate) fn append_to(&self, text: &mut String) {
        text.push(self.base());
        match &self.0 {
            Text::Inline { mark: Some(ch), .. } => text.push(*ch),
            Text::Inline { mark: None, .. } => (),
            Text::Multiple { marks, .. } => text.push_str(marks),
        }
    }

    fn push_combining(&mut self, ch: char) {
        match &mut self.0 {
            Text::Inline { base, wide, mark } => {
                if let Some(first) = mark.replace(ch) {
                    self.0 = Text::Multiple {
                        base: *base,
                        wide: *wide,
                        marks: Box::new(String::from_iter([first, ch])),
                    };
                }
            }
            Text::Multiple { base, marks, .. } => {
                if base.len_utf8() + marks.len() < 64 {
                    marks.push(ch);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text { text: CellText },
    Continuation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub content: Content,
    style: CellStyle,
    pub hyperlink: Option<Arc<String>>,
}

impl Cell {
    pub fn style(&self) -> Style {
        self.style.into()
    }

    fn blank(style: impl Into<CellStyle>) -> Self {
        Self {
            content: Content::Text {
                text: CellText::new(' ', false),
            },
            style: style.into().erased(),
            hyperlink: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Row {
    cells: Storage,
    cols: usize,
    // Only the occupied prefix is visible. The suffix reads as `blank`.
    occupied: usize,
    blank: Option<Box<Cell>>,
    pub wrapped: Option<usize>,
}

impl Row {
    fn new(cols: usize, style: impl Into<CellStyle>) -> Self {
        let mut row = Self {
            cells: Storage::Empty,
            cols,
            occupied: 0,
            blank: None,
            wrapped: None,
        };
        row.set_blank(style.into());
        row
    }

    fn blank(&self) -> &Cell {
        Self::blank_cell(self.blank.as_deref())
    }

    fn blank_cell(cell: Option<&Cell>) -> &Cell {
        static DEFAULT: std::sync::LazyLock<Cell> =
            std::sync::LazyLock::new(|| Cell::blank(Style::default()));
        cell.unwrap_or(&DEFAULT)
    }

    fn set_blank(&mut self, style: CellStyle) {
        let colors = Style::from(style);
        if colors.fg == Color::Foreground && colors.bg == Color::Background {
            self.blank = None;
        } else if let Some(cell) = &mut self.blank {
            cell.style = style.erased();
        } else {
            self.blank = Some(Box::new(Cell::blank(style)));
        }
    }

    fn clear(&mut self, style: impl Into<CellStyle>) {
        self.cells.truncate(0);
        self.occupied = 0;
        self.set_blank(style.into());
        self.wrapped = None;
    }

    fn erase(
        &mut self,
        mut range: std::ops::Range<usize>,
        style: impl Into<CellStyle>,
    ) {
        let style = style.into();
        if range.is_empty() {
            return;
        }
        if range == (0..self.len()) {
            self.clear(style);
            return;
        }
        let clears_wrap = range.end == self.len();
        if range.start < self.occupied && self.cells.ascii().is_none() {
            if range.start > 0
                && matches!(self[range.start].content, Content::Continuation)
            {
                range.start -= 1;
            }
            if matches!(
                &self[range.end - 1].content,
                Content::Text { text } if text.columns() == 2
            ) {
                range.end = (range.end + 1).min(self.len());
            }
        }
        if range.end == self.len() {
            if range.start > self.occupied {
                self.prepare(range.start, range.start);
            }
            self.cells.truncate(range.start);
            self.occupied = range.start;
            self.set_blank(style);
        } else {
            self.prepare(range.start, range.end)
                .fill(Cell::blank(style));
        }
        if clears_wrap {
            self.wrapped = None;
        }
    }

    // Fill any gap before the write and expose only the requested slice.
    #[inline(always)]
    fn prepare(&mut self, start: usize, end: usize) -> &mut [Cell] {
        debug_assert!(start <= end && end <= self.cols);
        let cells = self.cells.edit();
        if end > cells.len() {
            let len = end.max((cells.len() * 2).max(8).min(self.cols));
            cells.reserve_exact(len - cells.len());
            cells.resize(len, Self::blank_cell(self.blank.as_deref()).clone());
        }
        if start > self.occupied {
            cells[self.occupied..start]
                .fill(Self::blank_cell(self.blank.as_deref()).clone());
        }
        self.occupied = self.occupied.max(end);
        &mut cells[start..end]
    }

    fn set(&mut self, col: usize, cell: Cell) {
        self.prepare(col, col + 1)[0] = cell;
    }

    #[inline(always)]
    fn write_text(
        &mut self,
        col: usize,
        ch: char,
        wide: bool,
        style: &CellStyle,
        hyperlink: &Option<Arc<String>>,
    ) {
        let cells = self.prepare(col, col + 1 + usize::from(wide));
        let cell = &mut cells[0];
        cell.content = Content::Text {
            text: CellText::new(ch, wide),
        };
        cell.style = *style;
        cell.hyperlink.clone_from(hyperlink);
        if wide {
            cells[1] = Cell {
                content: Content::Continuation,
                style: *style,
                hyperlink: hyperlink.clone(),
            };
        }
    }

    fn cell_mut(&mut self, col: usize) -> &mut Cell {
        if col >= self.occupied {
            self.prepare(col + 1, col + 1);
        }
        &mut self.cells.edit()[col]
    }

    fn materialized_mut(&mut self) -> &mut [Cell] {
        self.prepare(self.len(), self.len());
        self.cells.edit()
    }

    fn fill(&mut self, cell: Cell) {
        self.prepare(0, self.len()).fill(cell);
        self.wrapped = None;
    }

    pub fn len(&self) -> usize {
        self.cols
    }

    pub fn is_empty(&self) -> bool {
        self.cols == 0
    }

    pub fn get(&self, col: usize) -> Option<&Cell> {
        (col < self.len()).then(|| &self[col])
    }

    pub(crate) fn copy_columns(
        &self,
        start: usize,
        len: usize,
    ) -> Option<Self> {
        let end = start.checked_add(len)?;
        if end > self.cols {
            return None;
        }
        if len == self.cols {
            return Some(self.clone());
        }
        // A stale pane boundary can bisect a glyph in the frozen screen.
        if [start, end].into_iter().any(|col| {
            self.get(col)
                .is_some_and(|c| matches!(c.content, Content::Continuation))
        }) {
            return None;
        }
        let occupied = len.min(self.occupied.saturating_sub(start));
        let mut cells = Storage::Empty;
        if occupied != 0 {
            cells
                .edit()
                .extend_from_slice(&self.cells.read()[start..start + occupied]);
        }
        Some(Self {
            cols: len,
            cells,
            occupied,
            blank: self.blank.clone(),
            wrapped: None,
        })
    }

    pub(crate) fn matches_text(&self, source: &Self, col: usize) -> bool {
        if col > source.cols || self.cols > source.cols - col {
            return false;
        }
        // Implicit suffixes always contain spaces, including colored blanks.
        let end = self.occupied.max(source.occupied.saturating_sub(col));
        self.iter()
            .take(end)
            .zip(source.iter().skip(col))
            .all(|(a, b)| a.content == b.content)
    }

    /// Identifies the allocation. Empty rows may share a dangling pointer.
    pub fn storage_id(&self) -> usize {
        self.cells.id()
    }

    pub(crate) fn blinks(&self) -> bool {
        self.cells.blinks(self.occupied)
    }

    pub fn iter(&self) -> RowIter<'_> {
        RowIter {
            cells: &self.cells.read()[..self.occupied],
            blank: self.blank(),
            indices: 0..self.len(),
        }
    }
}

impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        if self.wrapped != other.wrapped || self.len() != other.len() {
            return false;
        }
        if self.occupied == other.occupied && self.blank == other.blank {
            return self.cells.equal(&other.cells, self.occupied);
        }
        self.iter().eq(other.iter())
    }
}

impl Eq for Row {}

impl std::ops::Index<usize> for Row {
    type Output = Cell;

    fn index(&self, col: usize) -> &Cell {
        assert!(col < self.len());
        if col < self.occupied {
            &self.cells.read()[col]
        } else {
            self.blank()
        }
    }
}

impl std::ops::IndexMut<usize> for Row {
    fn index_mut(&mut self, col: usize) -> &mut Cell {
        self.cell_mut(col)
    }
}

pub struct RowIter<'a> {
    cells: &'a [Cell],
    blank: &'a Cell,
    indices: std::ops::Range<usize>,
}

impl<'a> Iterator for RowIter<'a> {
    type Item = &'a Cell;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let col = self.indices.nth(n)?;
        Some(self.cells.get(col).unwrap_or(self.blank))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.indices.size_hint()
    }
}

impl DoubleEndedIterator for RowIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let col = self.indices.next_back()?;
        Some(self.cells.get(col).unwrap_or(self.blank))
    }
}

impl ExactSizeIterator for RowIter<'_> {}

impl<'a> IntoIterator for &'a Row {
    type Item = &'a Cell;
    type IntoIter = RowIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[derive(Clone)]
struct SavedCursor {
    position: (usize, usize),
    style: Style,
    origin: bool,
    auto_wrap: bool,
    pending_wrap: bool,
    charsets: [bool; 2],
    active_charset: usize,
    hyperlink: Option<Arc<String>>,
}

impl Default for SavedCursor {
    fn default() -> Self {
        Self {
            position: (0, 0),
            style: Style::default(),
            origin: false,
            auto_wrap: true,
            pending_wrap: false,
            charsets: [false; 2],
            active_charset: 0,
            hyperlink: None,
        }
    }
}

struct InactiveScreen {
    graphics: crate::graphics::Graphics,
    rows: VecDeque<Row>,
    cursor: (usize, usize),
    saved: SavedCursor,
    pending_wrap: bool,
    keyboard: crate::keyboard::ModeStack,
}

pub enum Effect {
    Clipboard(String),
    Bell,
    Notification(String),
    UnknownOsc {
        command: Option<u32>,
        bytes: usize,
        count: u64,
    },
}

enum SynchronizedUpdate {
    Idle,
    Active(Instant),
    Complete,
}

pub struct Terminal {
    pub preview_warning: Option<String>,
    pub(crate) preview_pane: Option<(Position, usize)>,
    pub(crate) document: Option<Box<crate::rendered_text::Layout>>,
    pub rendered_blocks: Vec<crate::rendered_text::Block>,
    pub graphics: crate::graphics::Graphics,
    image_stream: crate::graphics::stream::Stream,
    pub cell_pixels: (u32, u32),
    pub word_characters: String,
    theme: Theme,
    initial_theme: Theme,
    palette: [u32; 256],
    pub color_revision: u64,
    pub rows: VecDeque<Row>,
    history: VecDeque<Row>,
    pub selection: Option<TextRange>,
    pub hovered_link: Vec<TextRange>,
    pub text_blink_phase: u8,
    pub cursor: (usize, usize),
    pub cursor_visible: bool,
    pub vim_mode: bool,
    pub cursor_style: CursorStyle,
    pub cursor_blink_on: bool,
    pub application_cursor: bool,
    pub application_keypad: bool,
    pub keyboard: crate::keyboard::ModeStack,
    pub modify_other_keys_2: bool,
    pub bracketed_paste: bool,
    pub focus_reporting: bool,
    pub mouse_mode: MouseMode,
    pub mouse_sgr: bool,
    pub alternate_scroll: bool,
    pub title: String,
    pub output_limits: crate::config::OutputLimits,
    command_output: command_output::Capture,
    pub working_directory: Option<std::path::PathBuf>,
    pub effects: Vec<Effect>,
    pub reverse_video: bool,
    style: CellStyle,
    saved: SavedCursor,
    parser: Option<Box<parser::Parser>>,
    cancelling: bool,
    replies: Vec<u8>,
    dcs: Option<Vec<u8>>,
    pending_wrap: bool,
    auto_wrap: bool,
    origin_mode: bool,
    insert_mode: bool,
    newline_mode: bool,
    charsets: [bool; 2],
    active_charset: usize,
    tabs: Vec<bool>,
    scroll_top: usize,
    scroll_bottom: usize,
    inactive: InactiveScreen,
    alternate: bool,
    hyperlink: Option<Arc<String>>,
    preceding: Option<char>,
    unknown_osc: BTreeMap<Option<u32>, u64>,
    sync_update: SynchronizedUpdate,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_theme(cols, rows, Theme::default())
    }

    pub fn with_theme(cols: usize, rows: usize, theme: Theme) -> Self {
        Self::blank_grid(cols.max(2), rows.max(1), theme)
    }

    // A captured pane can occupy just the last column of the parent.
    pub(crate) fn for_capture(cols: usize, rows: usize) -> Option<Self> {
        (cols != 0 && rows != 0)
            .then(|| Self::blank_grid(cols, rows, Theme::default()))
    }

    fn blank_grid(cols: usize, rows: usize, theme: Theme) -> Self {
        let palette = std::array::from_fn(|i| {
            if i < 16 {
                theme.palette[i]
            } else {
                indexed_color(i as u8)
            }
        });
        let rows = vec![Row::new(cols, Style::default()); rows].into();
        Self::from_screen(rows, theme, palette)
    }

    fn from_screen(
        rows: VecDeque<Row>,
        theme: Theme,
        palette: [u32; 256],
    ) -> Self {
        let cols = rows[0].len();
        let style = CellStyle::from(Style::default());
        let inactive = InactiveScreen {
            graphics: Default::default(),
            rows: vec![Row::new(cols, style); rows.len()].into(),
            cursor: (0, 0),
            saved: SavedCursor::default(),
            pending_wrap: false,
            keyboard: crate::keyboard::ModeStack::default(),
        };
        let scroll_bottom = rows.len() - 1;
        Self {
            graphics: Default::default(),
            image_stream: Default::default(),
            preview_warning: None,
            preview_pane: None,
            document: None,
            rendered_blocks: Vec::new(),
            cell_pixels: (8, 16),
            word_characters: crate::config::Selection::default()
                .word_characters,
            theme,
            initial_theme: theme,
            palette,
            color_revision: 0,
            rows,
            history: VecDeque::new(),
            selection: None,
            hovered_link: Vec::new(),
            text_blink_phase: 0,
            cursor: (0, 0),
            cursor_visible: true,
            vim_mode: false,
            cursor_style: CursorStyle::default(),
            cursor_blink_on: true,
            application_cursor: false,
            application_keypad: false,
            keyboard: crate::keyboard::ModeStack::default(),
            modify_other_keys_2: false,
            bracketed_paste: false,
            focus_reporting: false,
            mouse_mode: MouseMode::Off,
            mouse_sgr: false,
            alternate_scroll: true,
            title: "Cryptty".into(),
            output_limits: Default::default(),
            command_output: Default::default(),
            working_directory: None,
            effects: Vec::new(),
            reverse_video: false,
            style,
            saved: SavedCursor::default(),
            parser: None,
            cancelling: false,
            replies: Vec::new(),
            dcs: None,
            pending_wrap: false,
            auto_wrap: true,
            origin_mode: false,
            insert_mode: false,
            newline_mode: false,
            charsets: [false; 2],
            active_charset: 0,
            tabs: (0..cols).map(|i| i % 8 == 0).collect(),
            scroll_top: 0,
            scroll_bottom,
            inactive,
            alternate: false,
            hyperlink: None,
            preceding: None,
            unknown_osc: BTreeMap::new(),
            sync_update: SynchronizedUpdate::Idle,
        }
    }

    /// A renderable copy of the visible screen, without parser or history state.
    pub fn visible_snapshot(&self) -> Self {
        let mut snapshot =
            Self::from_screen(self.rows.clone(), self.theme, self.palette);
        snapshot.color_revision = self.color_revision;
        snapshot.graphics = self.graphics.snapshot();
        snapshot.cell_pixels = self.cell_pixels;
        snapshot.word_characters = self.word_characters.clone();
        snapshot.cursor = self.cursor;
        snapshot.cursor_style = self.cursor_style;
        snapshot.cursor_visible = self.cursor_visible;
        snapshot.reverse_video = self.reverse_video;
        snapshot.title = self.title.clone();
        snapshot.working_directory = self.working_directory.clone();
        snapshot
    }

    pub(crate) fn overlay(
        &mut self,
        position: Position,
        label: Option<char>,
        style: Style,
    ) {
        let row = &mut self.rows[position.row];
        let mut col = position.col;
        if matches!(row[col].content, Content::Continuation) {
            col = col.saturating_sub(1);
        }
        let width = match &row[col].content {
            Content::Text { text } => text.columns(),
            _ => 1,
        };
        for x in col..(col + width).min(row.len()) {
            row[x].style = style.into();
            if let Some(ch) = label {
                row[x].content = Content::Text {
                    text: CellText::new(if x == col { ch } else { ' ' }, false),
                };
            }
        }
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.initial_theme = theme;
        self.palette = std::array::from_fn(|i| {
            if i < 16 {
                theme.palette[i]
            } else {
                indexed_color(i as u8)
            }
        });
        self.color_revision = self.color_revision.wrapping_add(1);
    }

    pub fn cols(&self) -> usize {
        self.tabs.len()
    }

    pub fn color(&self, color: Color) -> u32 {
        match color {
            Color::Foreground => self.theme.foreground,
            Color::Background => self.theme.background,
            Color::Indexed(index) => self.palette[index as usize],
            Color::Rgb(r, g, b) => {
                (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
            }
        }
    }

    pub fn colors(&self, style: Style) -> (u32, u32) {
        let (mut fg, mut bg) = (self.color(style.fg), self.color(style.bg));
        if style.inverse ^ self.reverse_video {
            std::mem::swap(&mut fg, &mut bg);
        }
        if style.dim {
            fg = style::dim(fg);
        }
        (fg, bg)
    }

    pub fn alternate_screen(&self) -> bool {
        self.alternate
    }

    pub fn synchronized_until(&self) -> Option<Instant> {
        match self.sync_update {
            SynchronizedUpdate::Active(until) => Some(until),
            _ => None,
        }
    }

    /// The last input ended at a synchronized frame boundary.
    pub fn synchronized_update_complete(&self) -> bool {
        matches!(self.sync_update, SynchronizedUpdate::Complete)
    }

    pub fn finish_synchronized_update(&mut self) {
        self.sync_update = SynchronizedUpdate::Idle;
    }

    pub fn reset_cursor_blink(&mut self) -> bool {
        let was_drawn = self.cursor_drawn();
        self.cursor_blink_on = true;
        was_drawn != self.cursor_drawn()
    }

    pub fn cursor_drawn(&self) -> bool {
        self.cursor_visible
            && (!self.cursor_style.blinking || self.cursor_blink_on)
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.selection = None;
        self.hovered_link.clear();
        let (cols, rows) = (cols.max(2), rows.max(1));
        if cols == self.cols() && rows == self.rows.len() {
            return;
        }

        if cols != self.cols() {
            // Only a pending automatic wrap advances the reflow anchor.
            self.pending_wrap &= self.auto_wrap;
            self.inactive.pending_wrap &= self.auto_wrap;
            self.saved.pending_wrap &= self.saved.auto_wrap;
            self.inactive.saved.pending_wrap &= self.inactive.saved.auto_wrap;
        }
        if self.alternate {
            Self::resize_screen(&mut self.rows, &mut self.cursor, cols, rows);
            self.pending_wrap = false;
            self.saved.position.0 = self.saved.position.0.min(cols - 1);
            self.saved.position.1 = self.saved.position.1.min(rows - 1);
            self.saved.pending_wrap = false;
            reflow::resize_primary(
                &mut self.inactive.rows,
                &mut self.history,
                &mut self.inactive.cursor,
                &mut self.inactive.pending_wrap,
                &mut self.inactive.saved,
                &mut self.inactive.graphics,
                (cols, rows),
            );
        } else {
            reflow::resize_primary(
                &mut self.rows,
                &mut self.history,
                &mut self.cursor,
                &mut self.pending_wrap,
                &mut self.saved,
                &mut self.graphics,
                (cols, rows),
            );
            Self::resize_screen(
                &mut self.inactive.rows,
                &mut self.inactive.cursor,
                cols,
                rows,
            );
            self.inactive.pending_wrap = false;
            self.inactive.saved.position.0 =
                self.inactive.saved.position.0.min(cols - 1);
            self.inactive.saved.position.1 =
                self.inactive.saved.position.1.min(rows - 1);
            self.inactive.saved.pending_wrap = false;
        }
        let old_cols = self.tabs.len();
        self.tabs.resize(cols, false);
        for (col, stop) in self.tabs.iter_mut().enumerate().skip(old_cols) {
            *stop = col % 8 == 0;
        }
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
    }

    fn resize_screen(
        screen: &mut VecDeque<Row>,
        cursor: &mut (usize, usize),
        cols: usize,
        rows: usize,
    ) {
        if cursor.1 >= rows {
            let remove = cursor.1 + 1 - rows;
            screen.drain(..remove);
            cursor.1 -= remove;
        }
        let blank = Cell::blank(Style::default());
        if screen.len() > rows {
            screen[rows - 1].wrapped = None;
        }
        screen.resize_with(rows, || Row::new(cols, Style::default()));
        for row in screen {
            if row.len() == cols {
                continue;
            }
            row.wrapped = None;
            if row.fits(cols) {
                row.set_width(cols);
                continue;
            }
            row.materialized_mut();
            row.cells.edit().resize(cols, blank.clone());
            row.cols = cols;
            row.occupied = cols;
            Self::repair_row(row.materialized_mut());
        }
        cursor.0 = cursor.0.min(cols - 1);
        cursor.1 = cursor.1.min(rows - 1);
    }

    // A fresh capture can place plain rows without parsing a cursor
    // movement or feeding the same text twice to measure its width.
    pub(crate) fn capture_row(
        &mut self,
        y: usize,
        text: &str,
    ) -> Option<usize> {
        let width = self.cols();
        let plain = self.parser.is_none() && self.rows[y].occupied == 0;
        let row = &mut self.rows[y];
        let span = if !plain {
            None
        } else if parser::printable_prefix(text.as_bytes()).len() == text.len()
        {
            Some(Span::ascii(text))
        } else {
            Span::prefix(text, width)
        };
        let columns = if let Some(span) =
            span.filter(|span| span.byte_len() == text.len())
        {
            if span.cols > width {
                return None;
            }
            if span.cols > 0 {
                row.cells.write_run(0, span, self.style, &self.hyperlink)?;
                row.occupied = span.cols;
            }
            span.cols
        } else {
            // Leave room for a wide glyph that crosses the pane edge.
            let mut probe = Terminal::new(width + 2, 2);
            let local = plain && !text.chars().any(char::is_control);
            if local {
                for ch in text.chars() {
                    probe.put(ch);
                }
            } else {
                probe.feed(text.as_bytes());
            }
            let (columns, line) = probe.cursor;
            if line != 0 || columns > width {
                return None;
            }
            // Controls can carry state into later rows. Complex glyphs
            // alone need only the cells from the width probe.
            if !local {
                self.feed(format!("\x1b[{};1H", y + 1).as_bytes());
                self.feed(text.as_bytes());
                return Some(columns);
            }
            let mut cells = probe.rows.pop_front()?;
            cells.set_width(row.cols);
            *row = cells;
            columns
        };
        if !text.is_empty() {
            self.preceding = text.chars().next_back();
        }
        self.pending_wrap = columns == row.cols;
        self.cursor = (columns - usize::from(self.pending_wrap), y);
        Some(columns)
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let selected = self.selection.map(|range| self.selected_text(range));
        if !bytes.is_empty() {
            if self.synchronized_update_complete() {
                self.finish_synchronized_update();
            }
            self.hovered_link.clear();
        }
        // Detach the parser while it calls back into the terminal model.
        let mut parser = self.parser.take().unwrap_or_default();
        let mut stream = std::mem::take(&mut self.image_stream);
        let mut performer = parser::Buffered::new(self);
        stream.feed(bytes, |event| match event {
            crate::graphics::stream::Event::Text(mut bytes) => {
                while let Some(index) = memchr::memchr2(0x18, 0x1a, bytes) {
                    parser.feed(&mut performer, &bytes[..index]);
                    performer.flush();
                    performer.terminal.cancelling = true;
                    parser.feed(&mut performer, &bytes[index..index + 1]);
                    performer.terminal.cancelling = false;
                    bytes = &bytes[index + 1..];
                }
                parser.feed(&mut performer, bytes);
            }
            crate::graphics::stream::Event::Graphics(command) => {
                performer.flush();
                performer.terminal.graphics_command(command);
            }
        });
        performer.flush();
        self.image_stream = stream;
        self.parser = Some(parser);
        if let (Some(text), Some(range)) = (selected, self.selection)
            && self.selected_text(range) != text
        {
            self.selection = None;
        }
        std::mem::take(&mut self.replies)
    }

    fn graphics_command(&mut self, command: &[u8]) {
        let screen = crate::graphics::Screen {
            cursor: self.cursor,
            cell: self.cell_pixels,
            size: (self.cols(), self.rows.len()),
        };
        let (reply, movement) = self.graphics.command(command, screen);
        self.replies.extend(reply);
        if let Some((cols, rows)) = movement {
            for _ in 1..rows.min(self.rows.len()) {
                self.linefeed();
            }
            let col = self.cursor.0.saturating_add(cols);
            if col >= self.cols() {
                self.cursor.0 = 0;
                self.linefeed();
            } else {
                self.cursor.0 = col;
            }
            self.pending_wrap = false;
        }
    }

    // The erased suffix has no glyphs or decorations. Its background
    // already matches the frame clear color unless it is styled.
    pub(crate) fn paint_columns(&self, y: usize) -> usize {
        let row = &self.rows[y];
        if self.selection.is_none()
            && self.hovered_link.is_empty()
            && !self.reverse_video
            && row.blank.is_none()
        {
            row.occupied
        } else {
            row.len()
        }
    }

    pub fn has_blinking_text(&self) -> bool {
        self.rows.iter().any(Row::blinks)
    }

    pub fn text_visible(&self, style: Style) -> bool {
        !style.hidden && style.blink.visible(self.text_blink_phase)
    }

    fn bell(&mut self) {
        if self.effects.len() < 64
            && !self
                .effects
                .iter()
                .any(|effect| matches!(effect, Effect::Bell))
        {
            self.effects.push(Effect::Bell);
        }
    }

    fn unknown_osc(&mut self, command: Option<u32>, bytes: usize) {
        if self.unknown_osc.len() >= 32
            && !self.unknown_osc.contains_key(&command)
        {
            return;
        }
        let count = self.unknown_osc.entry(command).or_default();
        *count = count.saturating_add(1);
        if count.is_power_of_two() && self.effects.len() < 64 {
            self.effects.push(Effect::UnknownOsc {
                command,
                bytes,
                count: *count,
            });
        }
    }

    fn print_unicode(&mut self, text: &str) -> usize {
        if self.pending_wrap
            || self.insert_mode
            || self.charsets[self.active_charset]
        {
            return 0;
        }
        let mut used = 0;
        while used < text.len() {
            let (x, y) = self.cursor;
            let row = &mut self.rows[y];
            if x != row.occupied {
                break;
            }
            let Some(span) = Span::prefix(&text[used..], row.cols - x) else {
                break;
            };
            if row
                .cells
                .write_run(x, span, self.style, &self.hyperlink)
                .is_none()
            {
                break;
            }
            row.occupied = x + span.cols;
            self.pending_wrap = row.occupied == row.cols;
            self.cursor.0 = row.occupied - usize::from(self.pending_wrap);
            used += span.byte_len();
            if used == text.len() || !self.auto_wrap {
                break;
            }
            self.wrap_line();
        }
        if used > 0 {
            let written = &text[..used];
            self.preceding = written.chars().next_back();
            self.command_output.append(written, self.output_limits);
        }
        used
    }

    fn print_ascii(&mut self, mut text: &str) {
        while let Some(&first) = text.as_bytes().first() {
            let bytes = text.as_bytes();
            if self.pending_wrap && self.auto_wrap {
                self.wrap_line();
            }
            let (x, y) = self.cursor;
            if self.pending_wrap
                || self.insert_mode
                || self.charsets[self.active_charset]
            {
                vte::Perform::print(self, char::from(first));
                text = &text[1..];
                continue;
            }
            let end = (x + bytes.len()).min(self.cols());
            let row = &mut self.rows[y];
            let end = if x >= row.occupied || row.cells.ascii().is_some() {
                end
            } else {
                row.cells.read()[x..end.min(row.occupied)]
                    .iter()
                    .position(|cell| {
                        !matches!(
                            &cell.content,
                            Content::Text { text } if text.columns() == 1
                        )
                    })
                    .map_or(end, |offset| x + offset)
            };
            if end == x {
                vte::Perform::print(self, char::from(first));
                text = &text[1..];
                continue;
            }
            let len = end - x;
            let compact =
                if x == row.occupied || (x == 0 && end >= row.occupied) {
                    row.cells
                        .write_run(
                            x,
                            Span::ascii(&text[..len]),
                            self.style,
                            &self.hyperlink,
                        )
                        .is_some()
                } else {
                    row.cells.overwrite_ascii(
                        x,
                        &text[..len],
                        self.style,
                        &self.hyperlink,
                    )
                };
            if !compact {
                for (cell, &byte) in
                    row.prepare(x, end).iter_mut().zip(&bytes[..len])
                {
                    cell.content = Content::Text {
                        text: CellText::new(char::from(byte), false),
                    };
                    cell.style = self.style;
                    cell.hyperlink.clone_from(&self.hyperlink);
                }
            }
            row.occupied = row.occupied.max(end);

            self.pending_wrap = end == row.len();
            self.cursor.0 = end - usize::from(self.pending_wrap);
            self.preceding = Some(char::from(bytes[len - 1]));
            text = &text[len..];
        }
    }

    #[inline(always)]
    fn put(&mut self, ch: char) {
        let (x, y) = self.cursor;
        let width = ch.width().unwrap_or(0);
        if width > 0
            && !self.pending_wrap
            && !self.insert_mode
            && x + width < self.cols()
            && x >= self.rows[y].occupied
        {
            let row = &mut self.rows[y];
            row.write_text(x, ch, width == 2, &self.style, &self.hyperlink);

            self.cursor.0 += width;
            return;
        }

        if (' '..='~').contains(&ch)
            && !self.pending_wrap
            && !self.insert_mode
            && x + 1 < self.cols()
            && matches!(
                &self.rows[y][x].content,
                Content::Text { text } if text.columns() == 1
            )
        {
            self.rows[y].write_text(x, ch, false, &self.style, &self.hyperlink);

            self.cursor.0 += 1;
            return;
        }
        self.put_slow(ch, width);
    }

    fn put_slow(&mut self, ch: char, width: usize) {
        if width == 0 {
            let (mut x, y) = self.cursor;
            if !self.pending_wrap {
                if x == 0 {
                    return;
                }
                x -= 1;
            }
            if matches!(self.rows[y][x].content, Content::Continuation) {
                x = x.saturating_sub(1);
            }
            let cols = self.cols();
            if let Content::Text { text, .. } =
                &mut self.rows[y].cell_mut(x).content
            {
                text.push_combining(ch);
                if ch == '\u{fe0f}'
                    && text.columns() == 1
                    && text.chars().collect::<String>().width() == 2
                    && cols >= 2
                    && (x + 1 < cols || self.auto_wrap)
                {
                    text.make_wide();
                    let cell = std::mem::replace(
                        self.rows[y].cell_mut(x),
                        Cell::blank(self.style),
                    );
                    // Replay the base and selector as a single wide glyph.

                    self.cursor.0 = x;
                    self.pending_wrap = false;
                    self.put_cell(cell, 2, 1);
                    return;
                }
            }
            return;
        }
        let cell = Cell {
            content: Content::Text {
                text: CellText::new(ch, width == 2),
            },
            style: self.style,
            hyperlink: self.hyperlink.clone(),
        };
        self.put_cell(cell, width, 0);
    }

    fn wrap_line(&mut self) {
        let end = if self.pending_wrap {
            self.cols()
        } else {
            self.cursor.0
        };
        let row = self.cursor.1;
        let wrapped_row = if row == self.scroll_bottom {
            (row > self.scroll_top).then(|| row - 1)
        } else {
            Some(row)
        };
        self.cursor.0 = 0;
        self.linefeed();
        if let Some(row) = wrapped_row {
            self.rows[row].wrapped = Some(end);
        } else if !self.alternate
            && row == 0
            && let Some(row) = self.history.back_mut()
        {
            row.wrapped = Some(end);
        }
    }

    fn put_cell(&mut self, cell: Cell, width: usize, mut inserted: usize) {
        if self.pending_wrap || (width == 2 && self.cursor.0 + 1 == self.cols())
        {
            if self.auto_wrap {
                inserted = 0;
                self.wrap_line();
            }
            self.pending_wrap = false;
        }
        if width > self.cols() || self.cursor.0 + width > self.cols() {
            return;
        }
        let (x, y) = self.cursor;
        if self.insert_mode {
            self.cursor.0 += inserted;
            self.insert_characters(width - inserted);
            self.cursor.0 = x;
        }
        for col in x..x + width {
            if !matches!(
                &self.rows[y][col].content,
                Content::Text { text } if text.columns() == 1
            ) {
                self.clear_cell(col, y);
            }
        }
        let row = &mut self.rows[y];
        if width == 2 {
            row.set(
                x + 1,
                Cell {
                    content: Content::Continuation,
                    style: cell.style,
                    hyperlink: cell.hyperlink.clone(),
                },
            );
        }
        row.set(x, cell);

        if x + width >= self.cols() {
            self.cursor.0 = self.cols() - 1;
            // Combining marks still belong to the last cell with DECAWM off.
            // The next printable character checks auto_wrap before moving.
            self.pending_wrap = true;
        } else {
            self.cursor.0 += width;
        }
    }

    fn clear_cell(&mut self, x: usize, y: usize) {
        if x + 1 == self.cols() {
            self.rows[y].wrapped = None;
        }
        match &self.rows[y][x].content {
            Content::Continuation if x > 0 => {
                self.rows[y].set(x - 1, Cell::blank(self.style));
            }
            Content::Text { text }
                if text.columns() == 2 && x + 1 < self.cols() =>
            {
                self.rows[y].set(x + 1, Cell::blank(self.style));
            }
            _ => (),
        }
        self.rows[y].set(x, Cell::blank(self.style));
    }

    fn repair_row(row: &mut [Cell]) {
        for x in 0..row.len() {
            let valid = match &row[x].content {
                Content::Continuation => {
                    x > 0
                        && matches!(
                            &row[x - 1].content,
                            Content::Text { text } if text.columns() == 2
                        )
                }
                Content::Text { text } if text.columns() == 2 => {
                    x + 1 < row.len()
                        && matches!(row[x + 1].content, Content::Continuation)
                }
                _ => true,
            };
            if !valid {
                row[x] = Cell::blank(row[x].style);
            }
        }
    }

    fn linefeed(&mut self) {
        self.pending_wrap = false;
        if self.cursor.1 == self.scroll_bottom {
            self.scroll_up(self.scroll_top, 1);
        } else {
            self.cursor.1 = (self.cursor.1 + 1).min(self.rows.len() - 1);
        }
    }

    fn reverse_index(&mut self) {
        self.pending_wrap = false;
        if self.cursor.1 == self.scroll_top {
            self.scroll_down(self.scroll_top, 1);
        } else {
            self.cursor.1 = self.cursor.1.saturating_sub(1);
        }
    }

    fn rotate_rows(&mut self, top: usize, count: usize, up: bool) {
        if top == 0 && self.scroll_bottom + 1 == self.rows.len() {
            if up {
                self.rows.rotate_left(count);
            } else {
                self.rows.rotate_right(count);
            }
        } else {
            let region =
                &mut self.rows.make_contiguous()[top..=self.scroll_bottom];
            if up {
                region.rotate_left(count);
            } else {
                region.rotate_right(count);
            }
        }
    }

    fn scroll_up(&mut self, top: usize, count: usize) {
        if top > 0 {
            self.rows[top - 1].wrapped = None;
        }
        let count = count.min(self.scroll_bottom + 1 - top);
        self.graphics.scroll(
            top,
            self.scroll_bottom,
            -(count as isize),
            self.cell_pixels,
            top == 0
                && self.scroll_bottom + 1 == self.rows.len()
                && !self.alternate,
        );
        self.scroll_selection(top, count, true);
        self.rotate_rows(top, count, true);
        let start = self.scroll_bottom + 1 - count;
        if start > top {
            self.rows[start - 1].wrapped = None;
        }
        for row in self.rows.range_mut(start..=self.scroll_bottom) {
            if top == 0 && !self.alternate {
                row.cells.discard_expansion();
                if self.history.len() < reflow::HISTORY_LIMIT {
                    let blank = Row::new(row.cols, self.style);
                    self.history.push_back(std::mem::replace(row, blank));
                    continue;
                }
                let spare = self.history.pop_front().unwrap();
                self.history.push_back(std::mem::replace(row, spare));
            }
            row.clear(self.style);
        }
    }

    fn scroll_down(&mut self, top: usize, count: usize) {
        if top == 0
            && !self.alternate
            && let Some(row) = self.history.back_mut()
        {
            row.wrapped = None;
        }
        if top > 0 {
            self.rows[top - 1].wrapped = None;
        }
        let count = count.min(self.scroll_bottom + 1 - top);
        self.graphics.scroll(
            top,
            self.scroll_bottom,
            count as isize,
            self.cell_pixels,
            false,
        );
        self.scroll_selection(top, count, false);
        self.rotate_rows(top, count, false);
        self.rows[self.scroll_bottom].wrapped = None;
        for row in self.rows.range_mut(top..top + count) {
            row.clear(self.style);
        }
    }

    fn save_cursor(&mut self) {
        self.saved = SavedCursor {
            position: self.cursor,
            style: self.style.into(),
            origin: self.origin_mode,
            auto_wrap: self.auto_wrap,
            pending_wrap: self.pending_wrap,
            charsets: self.charsets,
            active_charset: self.active_charset,
            hyperlink: self.hyperlink.clone(),
        };
    }

    fn restore_cursor(&mut self) {
        self.cursor = (
            self.saved.position.0.min(self.cols() - 1),
            self.saved.position.1.min(self.rows.len() - 1),
        );
        self.style = self.saved.style.into();
        self.origin_mode = self.saved.origin;
        self.auto_wrap = self.saved.auto_wrap;
        self.pending_wrap = self.saved.pending_wrap;
        self.charsets = self.saved.charsets;
        self.active_charset = self.saved.active_charset;
        self.hyperlink = self.saved.hyperlink.clone();
    }

    fn switch_screen(&mut self, alternate: bool, clear: bool) {
        if self.alternate == alternate {
            return;
        }
        self.selection = None;

        std::mem::swap(&mut self.rows, &mut self.inactive.rows);
        std::mem::swap(&mut self.graphics, &mut self.inactive.graphics);
        self.graphics.revision = self
            .graphics
            .revision
            .max(self.inactive.graphics.revision)
            .wrapping_add(1);
        std::mem::swap(&mut self.keyboard, &mut self.inactive.keyboard);
        std::mem::swap(&mut self.cursor, &mut self.inactive.cursor);
        std::mem::swap(&mut self.saved, &mut self.inactive.saved);
        std::mem::swap(&mut self.pending_wrap, &mut self.inactive.pending_wrap);
        self.command_output.unsupported();
        self.alternate = alternate;
        if clear {
            self.graphics
                .clear_visible(self.rows.len(), self.cell_pixels);
            self.pending_wrap = false;
            for row in &mut self.rows {
                row.clear(Style::default());
            }
        }
    }

    fn insert_characters(&mut self, count: usize) {
        let (x, y) = self.cursor;
        let count = count.min(self.cols() - x);

        let row = &mut self.rows[y];
        row.wrapped = None;
        row.materialized_mut()[x..].rotate_right(count);
        row.materialized_mut()[x..x + count].fill(Cell::blank(self.style));
        Self::repair_row(row.materialized_mut());
    }

    fn erase_cells(&mut self, row: usize, range: std::ops::Range<usize>) {
        if !range.is_empty() {
            self.rows[row].erase(range, self.style);
        }
    }

    fn erase_display(&mut self, mode: usize) {
        if mode == 3 {
            self.history.clear();
            self.graphics.clear_history(self.cell_pixels);
            return;
        }
        if mode == 2 {
            self.graphics
                .clear_visible(self.rows.len(), self.cell_pixels);
        }
        if mode == 2
            && !self.alternate
            && let Some(row) = self.history.back_mut()
        {
            row.wrapped = None;
        }
        let (x, y) = self.cursor;
        for row in 0..self.rows.len() {
            let range = match mode {
                0 if row == y => x..self.cols(),
                0 if row > y => 0..self.cols(),
                1 if row == y => 0..x + 1,
                1 if row < y => 0..self.cols(),
                2 => 0..self.cols(),
                _ => 0..0,
            };
            self.erase_cells(row, range);
        }
    }

    fn reset(&mut self) {
        let limits = self.output_limits;
        let word_characters = std::mem::take(&mut self.word_characters);
        let cell_pixels = self.cell_pixels;
        let parser = self.parser.take();
        let replies = std::mem::take(&mut self.replies);
        let effects = std::mem::take(&mut self.effects);
        let revision = self.color_revision.wrapping_add(1);
        *self =
            Self::with_theme(self.cols(), self.rows.len(), self.initial_theme);
        self.output_limits = limits;
        self.parser = parser;
        self.word_characters = word_characters;
        self.cell_pixels = cell_pixels;
        self.replies = replies;
        self.effects = effects;
        self.color_revision = revision;
    }
}

pub fn indexed_color(index: u8) -> u32 {
    match index {
        0..=15 => PALETTE[index as usize],
        16..=231 => {
            let n = (index - 16) as u32;
            let level = |v| if v == 0 { 0 } else { 55 + v * 40 };
            (level(n / 36) << 16) | (level(n / 6 % 6) << 8) | level(n % 6)
        }
        _ => {
            let gray = 8 + (index as u32 - 232) * 10;
            gray * 0x010101
        }
    }
}
