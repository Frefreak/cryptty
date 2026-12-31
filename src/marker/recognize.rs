use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::{Options, Segment, Target};
use crate::terminal::{Color, Content, Position, Style, Terminal};
use crate::tmux::PaneText;

struct Glyph {
    bytes: Range<usize>,
    position: Position,
    columns: usize,
    style: Style,
}

#[derive(Default)]
struct Line {
    text: String,
    glyphs: Vec<Glyph>,
}

impl Line {
    fn glyphs_in(&self, range: &Range<usize>) -> &[Glyph] {
        let first = self.glyphs.partition_point(|g| g.bytes.end <= range.start);
        let last = self.glyphs.partition_point(|g| g.bytes.start < range.end);
        &self.glyphs[first..last]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Command,
    Url,
    Path,
    Address,
    Uuid,
    Hash,
    Styled,
}

struct Candidate {
    range: Range<usize>,
    kind: Kind,
}

fn patterns() -> &'static [(Kind, Regex)] {
    static PATTERNS: OnceLock<Vec<(Kind, Regex)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            (Kind::Url, r"(?i-u)\b(?:https?|ftp|file|ssh)://"),
            (Kind::Path, concat!(
                r#"(?:[~.]?/|\b[A-Za-z]:[\\/]|[A-Za-z0-9_.@-]+/)"#,
                r#"[[:graph:]--[<>"'|]]+"#,
            )),
            (Kind::Address, r"\b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b|[0-9A-Fa-f:]*:[0-9A-Fa-f:]+(?:\.[0-9]+)*"),
            (Kind::Uuid, r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"),
            (Kind::Hash, r"\b[0-9a-fA-F]+\b"),
        ].into_iter().map(|(kind, pattern)| {
            (kind, Regex::new(pattern).unwrap())
        }).collect()
    })
}

pub(super) fn targets(
    pane: &PaneText,
    display: &Terminal,
    options: &Options,
    history: &HashSet<String>,
) -> Vec<Target> {
    scan(pane, true, |line| {
        recognize(line, display, options, history)
    })
}

fn scan(
    pane: &PaneText,
    join_commands: bool,
    collect: impl Fn(&Line) -> Vec<Target>,
) -> Vec<Target> {
    let mut result = Vec::new();
    let mut line = Line::default();
    for (row, cells) in pane.terminal.rows.iter().enumerate() {
        let end = cells.wrapped.unwrap_or(cells.len());
        for (col, cell) in cells.iter().enumerate().take(end) {
            if let Content::Text { text } = &cell.content {
                let start = line.text.len();
                text.append_to(&mut line.text);
                line.glyphs.push(Glyph {
                    bytes: start..line.text.len(),
                    position: Position {
                        row: pane.origin.row + row,
                        col: pane.origin.col + col,
                    },
                    columns: text.columns(),
                    style: cell.style(),
                });
            }
        }
        if cells.wrapped.is_none() {
            let end = line.text.trim_end_matches([' ', '\t']).len();
            if join_commands
                && row + 1 < pane.terminal.rows.len()
                && continues_command(&line.text[..end])
            {
                line.text.truncate(end);
                line.glyphs.retain(|glyph| glyph.bytes.end <= end);
                line.text.push('\n');
                continue;
            }
            result.extend(collect(&line));
            line.text.clear();
            line.glyphs.clear();
        }
    }
    result.extend(collect(&line));
    result
}

fn continues_command(text: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    let mut word_start = true;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            if ch != '\n' {
                word_start = false;
            }
            continue;
        } else if ch == '#' && quote.is_none() && word_start {
            return false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        } else if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        }
        word_start = quote.is_none()
            && (ch.is_whitespace()
                || matches!(ch, ';' | '|' | '&' | '(' | ')'));
    }
    escaped
}

fn recognize(
    line: &Line,
    display: &Terminal,
    options: &Options,
    history: &HashSet<String>,
) -> Vec<Target> {
    let mut candidates = Vec::new();
    if let Some(range) = command_range(line, display, options, history) {
        candidates.push(Candidate {
            range,
            kind: Kind::Command,
        });
    }
    candidates.extend(token_candidates(line, options));
    let mut styled = styled_candidates(line, display, options);
    styled.retain(|candidate| {
        let text = &line.text[candidate.range.clone()];
        !candidates.iter().any(|token| {
            matches!(token.kind, Kind::Url | Kind::Path)
                && token.range.start == candidate.range.start
                && token.range.end
                    == candidate.range.start
                        + trim_token(
                            text,
                            token.kind,
                            &line.text[..candidate.range.start],
                        )
                        .len()
                && token.range.end < candidate.range.end
        })
    });
    candidates.extend(styled);
    candidates
        .retain(|c| !line.glyphs_in(&c.range).iter().any(|g| g.style.hidden));
    resolve(candidates, options.overlap_max.get())
        .into_iter()
        .filter_map(|candidate| target(line, candidate.range))
        .collect()
}

fn token_candidates(line: &Line, options: &Options) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    for (kind, pattern) in patterns() {
        let mut url_end = 0;
        for hit in pattern.find_iter(&line.text) {
            let mut range = hit.range();
            let text = hit.as_str();
            match kind {
                Kind::Url => {
                    // The pattern finds schemes, including nested redirects.
                    if range.start < url_end {
                        continue;
                    }
                    let rest = &line.text[range.start..];
                    let url = crate::text_token::trim_url(rest);
                    range.end = range.start + url.len();
                    url_end = range.end;
                }
                Kind::Path => {
                    let before = &line.text[..range.start];
                    let path = crate::text_token::trim_path(text, before);
                    if path.len() < 2 || path == "//" {
                        continue;
                    }
                    range.end = range.start + path.len();
                }
                Kind::Address => {
                    if !address_boundaries(&line.text, &range)
                        || text.parse::<std::net::IpAddr>().is_err()
                    {
                        continue;
                    }
                }
                Kind::Hash => {
                    if text.len() < options.hash_min_length.get()
                        || !text.bytes().any(|b| b.is_ascii_alphabetic())
                    {
                        continue;
                    }
                }
                _ => (),
            }
            if range.is_empty() {
                continue;
            }
            candidates.push(Candidate { range, kind: *kind });
        }
    }
    candidates
}

fn styled_candidates(
    line: &Line,
    display: &Terminal,
    options: &Options,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let mut start = 0;
    while start < line.glyphs.len() {
        let style = line.glyphs[start].style;
        let mut end = start + 1;
        while end < line.glyphs.len() && line.glyphs[end].style == style {
            end += 1;
        }
        let emphasized = style.bold
            || display.color(style.fg) != display.color(Color::Foreground);
        if !style.hidden && emphasized {
            let range =
                line.glyphs[start].bytes.start..line.glyphs[end - 1].bytes.end;
            let text = &line.text[range.clone()];
            let trimmed = text.trim();
            if trimmed.chars().count() >= options.styled_min_length.get() {
                let left = text.len() - text.trim_start().len();
                candidates.push(Candidate {
                    range: range.start + left
                        ..range.start + left + trimmed.len(),
                    kind: Kind::Styled,
                });
            }
        }
        start = end;
    }
    candidates
}

#[derive(Clone, Copy)]
enum CommandContext {
    LineStart,
    AfterPrefix,
}

fn command_range(
    line: &Line,
    display: &Terminal,
    options: &Options,
    history: &HashSet<String>,
) -> Option<Range<usize>> {
    if let Some(range) = command_from(
        line,
        display,
        0,
        CommandContext::LineStart,
        options,
        history,
    ) {
        return Some(range);
    }
    let mut previous_color = None;
    for glyph in &line.glyphs {
        if line.text[glyph.bytes.clone()].trim().is_empty() {
            continue;
        }
        let color = display.color(glyph.style.fg);
        let begins_color = previous_color != Some(color);
        previous_color = Some(color);
        if !begins_color || color == display.color(Color::Foreground) {
            continue;
        }
        let start = glyph.bytes.start;
        let boundary = line.text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
        if boundary
            && let Some(range) = command_from(
                line,
                display,
                start,
                CommandContext::AfterPrefix,
                options,
                history,
            )
        {
            return Some(range);
        }
    }
    None
}

fn command_from(
    line: &Line,
    display: &Terminal,
    offset: usize,
    context: CommandContext,
    options: &Options,
    history: &HashSet<String>,
) -> Option<Range<usize>> {
    let text = &line.text;
    let suffix = &text[offset..];
    let trimmed = suffix.trim();
    let (command, prompted) = match trimmed.strip_prefix("$ ") {
        Some(command) => (command.trim_start(), true),
        None => (trimmed, false),
    };
    let start = offset + suffix.len() - suffix.trim_start().len()
        + trimmed.len()
        - command.len();
    let range = start..start + command.len();
    let highlighted = highlighted_executable(line, display, range.clone());
    if matches!(context, CommandContext::AfterPrefix) && !highlighted {
        return None;
    }
    let words = shell_words::split(command).ok()?;
    if !plausible_executable(words.first()?) {
        return None;
    }
    let executable = words[0].split(['|', '<', '>', ';', '&']).next()?;
    let color_eligible = executable.contains('/')
        || executable.len() <= options.command_name_max_length.get()
        || super::commands::predefined_commands().contains(executable)
        || options.known_commands.contains(executable)
        || history.contains(executable);
    let highlighted = color_eligible && highlighted;
    let accepted = match context {
        CommandContext::LineStart => {
            prompted || highlighted || has_command_structure(command, &words)
        }
        CommandContext::AfterPrefix => highlighted,
    };
    accepted.then_some(range)
}

pub(super) fn plausible_executable(word: &str) -> bool {
    let executable = word.split(['|', '<', '>', ';', '&']).next().unwrap();
    let name = executable.rsplit('/').next().unwrap();
    name.starts_with(|ch: char| ch.is_ascii_lowercase())
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
        })
        && (executable == name
            || executable.starts_with('/')
            || executable.starts_with("./")
            || executable.starts_with("~/"))
}

fn has_command_structure(command: &str, words: &[String]) -> bool {
    let has_option = words.iter().skip(1).any(|word| {
        word.strip_prefix("--")
            .or_else(|| word.strip_prefix('-'))
            .is_some_and(|option| {
                option.starts_with(|ch: char| ch.is_ascii_alphanumeric())
            })
    });
    let has_glob = words.iter().skip(1).any(|word| {
        word.contains('*')
            && word.chars().any(|ch| ch.is_ascii_alphanumeric())
            && !word.chars().any(char::is_whitespace)
    });
    has_option || has_glob || has_shell_operator(command)
}

fn highlighted_executable(
    line: &Line,
    display: &Terminal,
    range: Range<usize>,
) -> bool {
    let text = &line.text;
    let command = &text[range.clone()];
    let start = range.start;
    let token_end = start
        + command
            .find(|ch: char| {
                ch.is_whitespace() || matches!(ch, '|' | '<' | '>' | ';' | '&')
            })
            .unwrap_or(command.len());
    let mut last = None;
    let glyphs = &line.glyphs;
    let first = glyphs.partition_point(|g| g.bytes.start < start);
    let end = glyphs.partition_point(|g| g.bytes.start < token_end);
    for glyph in &glyphs[first..end] {
        let color = display.color(glyph.style.fg);
        if color == display.color(Color::Foreground) {
            return false;
        }
        last = Some((glyph.position.row, color));
    }
    let Some((row, color)) = last else {
        return false;
    };
    let rest = &glyphs[end..];
    let Some(arg) = rest
        .iter()
        .take_while(|g| g.bytes.start < range.end)
        .find(|g| !text[g.bytes.clone()].trim().is_empty())
    else {
        return false;
    };
    // A full row of padding separates unrelated text even on a soft wrap.
    let blank_row = rest
        .iter()
        .take_while(|g| g.position.row < arg.position.row)
        .any(|g| g.position.row > row);
    !blank_row && display.color(arg.style.fg) != color
}

fn has_shell_operator(command: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    for (index, ch) in command.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if matches!(ch, '|' | '<' | '>' | ';')
            || (ch == '&' && command[index..].starts_with("&&"))
        {
            let left = command[..index].trim();
            let right = command[index..]
                .trim_start_matches(['|', '<', '>', ';', '&'])
                .trim();
            if !left.is_empty() && !right.is_empty() {
                return true;
            }
        }
    }
    false
}

fn address_boundaries(text: &str, range: &Range<usize>) -> bool {
    let continues = |ch: char| {
        ch.is_alphanumeric() || matches!(ch, '_' | ':' | '.' | '-' | '%')
    };
    if text[..range.start]
        .chars()
        .next_back()
        .is_some_and(continues)
    {
        return false;
    }
    let mut after = &text[range.end..];
    if text[range.clone()].contains('.')
        && !text[range.clone()].contains(':')
        && let Some(port) = after.strip_prefix(':')
    {
        let digits = port.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        after = &port[digits..];
    }
    if let Some(rest) = after.strip_prefix('.') {
        after = rest;
    }
    !after.chars().next().is_some_and(continues)
}

fn trim_token<'a>(text: &'a str, kind: Kind, before: &str) -> &'a str {
    match kind {
        Kind::Url => crate::text_token::trim_url(text),
        Kind::Path => crate::text_token::trim_path(text, before),
        _ => text,
    }
}

fn resolve(mut candidates: Vec<Candidate>, max: usize) -> Vec<Candidate> {
    candidates.sort_by_key(|c| {
        (c.range.start, std::cmp::Reverse(c.range.len()), c.kind)
    });
    candidates.dedup_by_key(|c| c.range.start);
    // Only intersecting candidates can affect each other's priority.
    let mut chosen = Vec::with_capacity(candidates.len());
    let mut group = Vec::new();
    let mut end = 0;
    for candidate in candidates {
        if candidate.range.start >= end && !group.is_empty() {
            resolve_group(&mut group, max, &mut chosen);
        }
        end = end.max(candidate.range.end);
        group.push(candidate);
    }
    resolve_group(&mut group, max, &mut chosen);
    chosen
}

fn resolve_group(
    group: &mut Vec<Candidate>,
    max: usize,
    output: &mut Vec<Candidate>,
) {
    if group.len() <= 1 {
        output.append(group);
        return;
    }
    let start = output.len();
    group.sort_unstable_by_key(|c| (c.kind, c.range.start));
    for candidate in group.drain(..) {
        let chosen = &output[start..];
        if chosen.iter().any(|other| {
            let suppresses_nested = match other.kind {
                Kind::Command => candidate.kind == Kind::Styled,
                Kind::Url => true,
                Kind::Styled => false,
                _ => candidate.kind != Kind::Styled,
            };
            other.range == candidate.range
                || (other.kind == Kind::Url
                    && candidate.kind == Kind::Path
                    && other.range.contains(&candidate.range.start))
                || (suppresses_nested
                    && other.range.start <= candidate.range.start
                    && other.range.end >= candidate.range.end)
        }) {
            continue;
        }
        let mut boundaries = std::iter::once(candidate.range.start).chain(
            chosen
                .iter()
                .map(|c| c.range.start)
                .filter(|&start| candidate.range.contains(&start)),
        );
        if chosen.len() >= max
            && boundaries.any(|point| {
                chosen
                    .iter()
                    .filter(|c| c.range.contains(&point))
                    .nth(max - 1)
                    .is_some()
            })
        {
            continue;
        }
        output.push(candidate);
    }
    output[start..].sort_unstable_by_key(|c| c.range.start);
}

fn target(line: &Line, range: Range<usize>) -> Option<Target> {
    let mut segments: Vec<Segment> = Vec::new();
    for glyph in line.glyphs_in(&range) {
        if glyph.style.hidden {
            return None;
        }
        if let Some(last) = segments.last_mut()
            && last.start.row == glyph.position.row
            && last.start.col + last.columns == glyph.position.col
        {
            last.columns += glyph.columns;
        } else {
            segments.push(Segment {
                start: glyph.position,
                columns: glyph.columns,
            });
        }
    }
    (!segments.is_empty()).then(|| Target {
        text: line.text[range].into(),
        segments,
        label: String::new(),
    })
}

pub(super) fn media(pane: &PaneText) -> Vec<Target> {
    static PATHS: OnceLock<Regex> = OnceLock::new();
    let paths = PATHS.get_or_init(|| {
        Regex::new(r#""([^"]+)"|'([^']+)'|(?:\\ |[^\s"'<>|\\，。：；])+"#)
            .unwrap()
    });
    let cwd = pane.terminal.working_directory.as_deref();
    scan(pane, false, |line| {
        let media_path = |text: &str, start: usize| {
            if text.contains("://") {
                return None;
            }
            let decoded = text.replace("\\ ", " ");
            let path = std::path::Path::new(&decoded);
            match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "avif"
                | "tif" | "tiff" | "heic" | "mp4" | "mkv" | "mov" | "webm"
                | "avi" | "m4v" | "mpg" | "mpeg" => (),
                _ => return None,
            }
            let absolute = if path.is_absolute() {
                path.to_owned()
            } else if let Ok(rest) = path.strip_prefix("~") {
                std::env::home_dir()?.join(rest)
            } else {
                cwd.filter(|dir| dir.is_absolute())?.join(path)
            };
            let mut result = target(line, start..start + text.len())?;
            result.text = absolute.to_str()?.to_owned();
            Some(result)
        };
        if let Some(path) = crate::rendered_text::reference(&line.text)
            && let Some(start) = line.text.rfind(path)
            && let Some(hit) = media_path(path, start)
        {
            return vec![hit];
        }
        paths
            .captures_iter(&line.text)
            .filter_map(|caps| {
                let quoted = caps.get(1).or_else(|| caps.get(2));
                let token = quoted.unwrap_or(caps.get(0)?);
                let mut text = token.as_str();
                if quoted.is_none() {
                    text = text.trim_matches([
                        '‘', '’', '“', '”', '(', ')', '[', ']', '<', '>',
                        '\x60', ',', ';', ':', '!', '。', '，',
                    ]);
                    if let Some((_, path)) = text.split_once("](") {
                        text = path;
                    }
                    text = text.trim_end_matches('.');
                }
                let start = token.start() + token.as_str().rfind(text)?;
                media_path(text, start)
            })
            .collect()
    })
}
