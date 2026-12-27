use crate::terminal::{Content, Position, Row, Terminal, TextRange};
use ratex_types::math_style::MathStyle;
use std::ops::Range;

pub(in crate::rendered_text) struct Formula {
    pub(in crate::rendered_text) top: usize,
    pub(in crate::rendered_text) spans: Vec<Range<usize>>,
    pub(in crate::rendered_text) input: String,
    pub(in crate::rendered_text) style: MathStyle,
}

pub(in crate::rendered_text) fn formulas(screen: &Terminal) -> Vec<Formula> {
    let mut formulas = Vec::new();
    let mut opening: Option<Position> = None;
    let mut inline_start = Position { row: 0, col: 0 };
    for (y, row) in screen.rows.iter().enumerate() {
        let line: String = characters(row, 0, row.len()).collect();
        let trimmed = line.trim();
        let begins_line = y == 0 || screen.rows[y - 1].wrapped.is_none();
        if begins_line
            && trimmed.starts_with(r"\]")
            && let Some(open) = opening.take()
            && open.row + 1 < y
        {
            let close = Position {
                row: y,
                col: first_column(row).unwrap(),
            };
            inline_formulas(screen, inline_start, open, &mut formulas);
            formulas.push(display_formula(
                screen,
                open,
                close,
                trimmed.len() > 2,
            ));
            inline_start = Position {
                row: y,
                col: close.col + 2,
            };
        }
        if row.wrapped.is_none()
            && let Some(prefix) = trimmed.strip_suffix(r"\[")
            && prefix.chars().rev().take_while(|&c| c == '\\').count() % 2 == 0
        {
            opening = Some(Position {
                row: y,
                col: occupied_width(row) - 2,
            });
        }
    }
    let end = Position {
        row: screen.rows.len(),
        col: 0,
    };
    inline_formulas(screen, inline_start, end, &mut formulas);
    formulas
}

fn display_formula(
    screen: &Terminal,
    open: Position,
    close: Position,
    has_suffix: bool,
) -> Formula {
    let body = open.row + 1..close.row;
    let left = screen
        .rows
        .range(body.clone())
        .filter_map(first_column)
        .fold(open.col.min(close.col), usize::min);
    let right = screen
        .rows
        .range(body)
        .map(occupied_width)
        .fold(open.col.max(close.col) + 2, usize::max);
    let mut spans = vec![left..right; close.row - open.row + 1];
    spans[0].start = open.col;
    if has_suffix {
        spans[close.row - open.row].end = close.col + 2;
    }
    Formula {
        top: open.row,
        spans,
        style: MathStyle::Display,
        input: screen.selected_text(TextRange::between(
            Position {
                row: open.row + 1,
                col: 0,
            },
            Position {
                row: close.row,
                col: 0,
            },
        )),
    }
}

fn inline_formulas(
    screen: &Terminal,
    start: Position,
    end: Position,
    formulas: &mut Vec<Formula>,
) {
    let mut slash = None;
    let mut opening: Option<(Position, Position)> = None;
    for y in start.row..(end.row + 1).min(screen.rows.len()) {
        let row = &screen.rows[y];
        if y > 0 && screen.rows[y - 1].wrapped.is_none() {
            slash = None;
            if row.wrapped.is_none() && occupied_width(row) == 0 {
                opening = None;
            }
        }
        let first = if y == start.row { start.col } else { 0 };
        let last = if y == end.row {
            end.col
        } else {
            row.wrapped.unwrap_or(row.len())
        };
        for (x, cell) in row.iter().take(last).enumerate().skip(first) {
            let pos = Position { row: y, col: x };
            let Content::Text { text } = &cell.content else {
                slash = None;
                continue;
            };
            let mut chars = text.chars();
            let ch = chars.next();
            if chars.next().is_some() {
                slash = None;
                continue;
            }
            match (slash.take(), ch) {
                (None, Some('\\')) => slash = Some(pos),
                (Some(left), Some('(')) => {
                    opening = Some((left, Position { row: y, col: x + 1 }))
                }
                (Some(right), Some(')')) => {
                    let Some((left, input_start)) = opening.take() else {
                        continue;
                    };
                    let input = screen
                        .selected_text(TextRange::between(input_start, right));
                    if input.trim().is_empty() {
                        continue;
                    }
                    let spans = (left.row..=y)
                        .map(|i| {
                            let from = if i == left.row {
                                left.col
                            } else if screen.rows[i - 1].wrapped.is_none() {
                                first_column(&screen.rows[i]).unwrap_or(0)
                            } else {
                                0
                            };
                            let to = if i == y {
                                x + 1
                            } else {
                                screen.rows[i].wrapped.unwrap_or_else(|| {
                                    occupied_width(&screen.rows[i])
                                })
                            };
                            from..to
                        })
                        .collect();
                    formulas.push(Formula {
                        top: left.row,
                        spans,
                        style: MathStyle::Text,
                        input,
                    });
                }
                _ => (),
            }
        }
    }
}

fn first_column(row: &Row) -> Option<usize> {
    row.iter().position(|cell| {
        matches!(&cell.content, Content::Text { text }
        if text.chars().any(|c| !c.is_whitespace()))
    })
}

pub(in crate::rendered_text) fn occupied_width(row: &Row) -> usize {
    row.iter()
        .enumerate()
        .filter_map(|(x, cell)| match &cell.content {
            Content::Text { text }
                if text.chars().any(|c| !c.is_whitespace()) =>
            {
                Some(x + text.columns())
            }
            _ => None,
        })
        .next_back()
        .unwrap_or(0)
        .min(row.len())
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
