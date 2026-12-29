use crate::terminal::{Content, Position, Row, Terminal, TextRange};
use ratex_types::math_style::MathStyle;
use std::ops::Range;

pub(in crate::rendered_text) struct Formula {
    pub(in crate::rendered_text) top: usize,
    pub(in crate::rendered_text) spans: Vec<Range<usize>>,
    pub(in crate::rendered_text) input: String,
    pub(in crate::rendered_text) style: MathStyle,
}

enum DisplayOpen {
    Bracket(TextRange),
    Dollars(TextRange),
}

pub(in crate::rendered_text) fn formulas(screen: &Terminal) -> Vec<Formula> {
    let mut formulas = Vec::new();
    let mut opening = None;
    let mut inline_start = Position { row: 0, col: 0 };
    let mut line = String::new();
    let mut first_row = 0;
    for (y, row) in screen.rows.iter().enumerate() {
        if y == 0 || screen.rows[y - 1].wrapped.is_none() {
            line.clear();
            first_row = y;
        }
        let offset = line.len();
        for cell in row.iter().take(row.wrapped.unwrap_or(row.len())) {
            if let Content::Text { text } = &cell.content {
                text.append_to(&mut line);
            }
        }
        let trimmed = line[offset..].trim();
        let dollars = row.wrapped.is_none() && line.trim() == "$$";
        let closes_bracket = first_row == y && trimmed.starts_with(r"\]");
        if (dollars || closes_bracket)
            && let Some(mark) = leading_marker(screen, first_row, y)
        {
            let open = match opening.take() {
                Some(DisplayOpen::Bracket(open)) if closes_bracket => {
                    Some(open)
                }
                Some(DisplayOpen::Dollars(open)) if dollars => Some(open),
                _ if dollars => {
                    opening = Some(DisplayOpen::Dollars(mark));
                    continue;
                }
                _ => None,
            };
            if let Some(open) = open
                && open.end.row + 1 < mark.start.row
            {
                let formula =
                    display_formula(screen, open, mark, trimmed.len() > 2);
                if dollars && formula.input.trim().is_empty() {
                    continue;
                }
                inline_formulas(
                    screen,
                    inline_start,
                    open.start,
                    &mut formulas,
                );
                formulas.push(formula);
                inline_start = mark.end;
            }
        }
        if row.wrapped.is_none()
            && let Some(prefix) = trimmed.strip_suffix(r"\[")
            && prefix.chars().rev().take_while(|&c| c == '\\').count() % 2 == 0
        {
            let col = occupied_width(row);
            opening = Some(DisplayOpen::Bracket(TextRange {
                start: Position {
                    row: y,
                    col: col - 2,
                },
                end: Position { row: y, col },
            }));
        }
    }
    let end = Position {
        row: screen.rows.len(),
        col: 0,
    };
    inline_formulas(screen, inline_start, end, &mut formulas);
    formulas
}

// A two-character delimiter can straddle a terminal soft wrap.
fn leading_marker(
    screen: &Terminal,
    first: usize,
    last: usize,
) -> Option<TextRange> {
    let start = (first..=last).find_map(|row| {
        first_column(&screen.rows[row]).map(|col| Position { row, col })
    })?;
    let mut next = start;
    next.col += 1;
    let (mut end, _) = screen.after(next)?;
    end.col += 1;
    Some(TextRange { start, end })
}

fn display_formula(
    screen: &Terminal,
    open: TextRange,
    close: TextRange,
    has_suffix: bool,
) -> Formula {
    let top = open.start.row;
    let bottom = close.end.row;
    let left = screen
        .rows
        .range(top + 1..=bottom)
        .filter_map(first_column)
        .fold(open.start.col, usize::min);
    let right = screen
        .rows
        .range(top..bottom)
        .map(occupied_width)
        .fold(close.end.col, usize::max);
    let mut spans = vec![left..right; bottom - top + 1];
    spans[0].start = open.start.col;
    if has_suffix {
        spans[bottom - top].end = close.end.col;
    }
    Formula {
        top,
        spans,
        style: MathStyle::Display,
        input: screen.selected_text(TextRange::between(
            Position {
                row: open.end.row + 1,
                col: 0,
            },
            Position {
                row: close.start.row,
                col: 0,
            },
        )),
    }
}

enum Previous {
    Space,
    Backslash(Position),
    Dollar,
    Other,
}

fn inline_formulas(
    screen: &Terminal,
    start: Position,
    end: Position,
    formulas: &mut Vec<Formula>,
) {
    let mut previous = Previous::Space;
    let mut paren = None;
    let mut dollar = None;
    for y in start.row..(end.row + 1).min(screen.rows.len()) {
        let row = &screen.rows[y];
        if y > 0 && screen.rows[y - 1].wrapped.is_none() {
            previous = Previous::Space;
            dollar = None;
            if row.wrapped.is_none() && occupied_width(row) == 0 {
                paren = None;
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
                continue;
            };
            let before = std::mem::replace(&mut previous, Previous::Other);
            let mut chars = text.chars();
            let ch = chars.next().unwrap();
            if chars.next().is_some() {
                continue;
            }
            let after = Position { row: y, col: x + 1 };
            match (before, ch) {
                (Previous::Backslash(left), '(') => {
                    paren =
                        Some((TextRange::between(left, after), formulas.len()));
                    dollar = None;
                }
                (Previous::Backslash(right), ')') => {
                    if let Some((open, index)) = paren.take() {
                        // A matched parenthesis pair owns its entire contents.
                        formulas.truncate(index);
                        dollar = None;
                        let close = TextRange::between(right, after);
                        formulas.extend(inline_formula(screen, open, close));
                    }
                }
                (_, c) if c.is_whitespace() => previous = Previous::Space,
                (Previous::Backslash(_), _) => (),
                (_, '\\') => previous = Previous::Backslash(pos),
                (before, '$') => {
                    previous = Previous::Dollar;
                    let mark = TextRange::between(pos, after);
                    let next =
                        screen.after(after).and_then(|(_, t)| t.chars().next());
                    let (can_open, can_close) = dollar_roles(before, next);
                    if let Some(open) = dollar.take()
                        && can_close
                    {
                        formulas.extend(inline_formula(screen, open, mark));
                    } else if can_open {
                        dollar = Some(mark);
                    }
                }
                _ => (),
            }
        }
    }
}

fn dollar_roles(before: Previous, after: Option<char>) -> (bool, bool) {
    if matches!(before, Previous::Dollar) || after == Some('$') {
        return (false, false);
    }
    let opens = after.is_some_and(|c| !c.is_whitespace());
    // Avoid closing at the start of a price or shell expansion.
    let closes = !matches!(before, Previous::Space)
        && !after.is_some_and(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '{' | '(')
        });
    (opens, closes)
}

fn inline_formula(
    screen: &Terminal,
    open: TextRange,
    close: TextRange,
) -> Option<Formula> {
    let input = screen.selected_text(TextRange::between(open.end, close.start));
    if input.trim().is_empty() {
        return None;
    }
    let spans = (open.start.row..=close.end.row)
        .map(|y| {
            let row = &screen.rows[y];
            let from = if y == open.start.row {
                open.start.col
            } else if screen.rows[y - 1].wrapped.is_none() {
                first_column(row).unwrap_or(0)
            } else {
                0
            };
            let to = if y == close.end.row {
                close.end.col
            } else {
                row.wrapped.unwrap_or_else(|| occupied_width(row))
            };
            from..to
        })
        .collect();
    Some(Formula {
        top: open.start.row,
        spans,
        style: MathStyle::Text,
        input,
    })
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
