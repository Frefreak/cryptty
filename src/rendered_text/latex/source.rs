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
    let mut start = None;
    let mut logical_start = 0;
    for (y, row) in screen.rows.iter().enumerate() {
        if row.wrapped.is_some() && y + 1 < screen.rows.len() {
            continue;
        }
        let logical = logical_start..y + 1;
        logical_start = y + 1;
        let line: String = characters(row, 0, row.len()).collect();
        let standalone = row.wrapped.is_none()
            && (y == 0 || screen.rows[y - 1].wrapped.is_none());
        if standalone && line.trim() == r"\[" {
            start = Some((y, formulas.len()));
        } else if standalone && line.trim() == r"\]" {
            if let Some((top, first_inline)) = start.take()
                && top + 1 < y
            {
                formulas.truncate(first_inline);
                let rows = top..y + 1;
                let left = screen
                    .rows
                    .range(rows.clone())
                    .filter_map(|row| {
                        row.iter().position(|c| {
                            matches!(&c.content, Content::Text { text }
                        if text.chars().any(|ch| ch != ' '))
                        })
                    })
                    .min()
                    .unwrap_or(0);
                let right = screen
                    .rows
                    .range(rows.clone())
                    .map(occupied_width)
                    .max()
                    .unwrap_or(left);
                formulas.push(Formula {
                    top,
                    spans: vec![left..right; rows.len()],
                    style: MathStyle::Display,
                    input: screen.selected_text(TextRange::between(
                        Position {
                            row: top + 1,
                            col: 0,
                        },
                        Position { row: y, col: 0 },
                    )),
                });
            }
        } else {
            inline_formulas(screen, logical, &mut formulas);
        }
    }
    formulas
}

fn inline_formulas(
    screen: &Terminal,
    rows: Range<usize>,
    formulas: &mut Vec<Formula>,
) {
    let mut slash = None;
    let mut opening: Option<(Position, Position)> = None;
    for y in rows {
        let row = &screen.rows[y];
        for (x, cell) in row
            .iter()
            .take(row.wrapped.unwrap_or(row.len()))
            .enumerate()
        {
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
                            let from = if i == left.row { left.col } else { 0 };
                            let to = if i == y {
                                x + 1
                            } else {
                                screen.rows[i].wrapped.unwrap_or(screen.cols())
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

pub(in crate::rendered_text) fn occupied_width(row: &Row) -> usize {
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
