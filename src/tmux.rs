//! Pane-local text snapshots and agent sessions on a local tmux server.

use std::path::Path;

use anyhow::{Context, Result};

use crate::terminal::{Link, Position, Terminal, TextRange};

pub mod agents;
mod client;
mod command_output;
pub use command_output::last_command_output;
mod integration;
#[cfg(test)]
mod tests;

use client::{ClientServer, Control, quote};
pub use integration::Integration;

const CLIENT_FORMAT: &str = concat!(
    "#{client_tty}\t#{session_id}\t#{window_id}\t",
    "#{client_width}\t#{client_height}\t",
    "#{window_width}\t#{window_height}\t",
    "#{status}\t#{status-position}\t#{pane-border-status}\t",
    "#{window_zoomed_flag}\t#{pane_id}",
);
const PANE_FORMAT: &str = concat!(
    "#{pane_id}\t#{pane_left}\t#{pane_top}\t",
    "#{pane_width}\t#{pane_height}\t#{pane_mode}\t#{pane_active}\t",
    "#{scroll_position}\t#{?pane_active,#{pane_current_path},}",
);

#[derive(Debug, PartialEq, Eq)]
struct Client {
    session: String,
    window: String,
    cols: usize,
    rows: usize,
    window_cols: usize,
    window_rows: usize,
    status_rows: usize,
    status_top: bool,
    border_status: bool,
    zoomed: bool,
    pane: String,
}

impl Client {
    fn find(text: &str, tty: &Path) -> Option<Self> {
        let fields = text.lines().find_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            (fields.len() == 12 && Path::new(fields[0]) == tty)
                .then_some(fields)
        })?;
        Some(Self {
            session: identifier(fields[1], '$')?,
            window: identifier(fields[2], '@')?,
            cols: fields[3].parse().ok()?,
            rows: fields[4].parse().ok()?,
            window_cols: fields[5].parse().ok()?,
            window_rows: fields[6].parse().ok()?,
            status_rows: match fields[7] {
                "on" => 1,
                "off" => 0,
                value => value.parse().ok()?,
            },
            status_top: fields[8] == "top",
            border_status: fields[9] != "off",
            zoomed: fields[10] == "1",
            pane: identifier(fields[11], '%')?,
        })
    }

    fn fits(&self, size: (usize, usize)) -> bool {
        (self.cols, self.rows) == size
            && self.window_cols == self.cols
            && self.window_rows.checked_add(self.status_rows) == Some(self.rows)
            && !self.border_status
    }
}

fn identifier(value: &str, prefix: char) -> Option<String> {
    let digits = value.strip_prefix(prefix)?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
pub struct ScreenLink {
    pub uri: String,
    pub ranges: Vec<TextRange>,
}

impl From<Link> for ScreenLink {
    fn from(link: Link) -> Self {
        Self {
            uri: link.uri,
            ranges: vec![link.range],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SnapshotPolicy {
    RequireMatch,
    UseFrozenRows,
    FocusedRows,
}

pub enum TextSnapshot {
    Pending,
    Unavailable,
    Changed(String),
    Failed(String),
    Ready(Vec<PaneText>),
}

pub enum Lookup {
    Pending,
    Unavailable,
    Ready(Option<ScreenLink>),
}

/// Resolve a shortcut against the client attached to this terminal.
pub fn focused_text(
    tty: Option<&Path>,
    display: &Terminal,
    current: &impl Fn() -> bool,
) -> Result<PaneText> {
    if let Some(tty) = tty
        && let Some(server) = client::Server::discover(tty)
    {
        let mut connection = server.connect(tty, current)?;
        let size = (display.cols(), display.rows.len());
        let snapshot =
            Snapshot::capture_panes(&mut connection, tty, size, current, true)?;
        if let TextSnapshot::Ready(mut panes) =
            snapshot.text(display, SnapshotPolicy::RequireMatch)
            && panes.len() == 1
        {
            let mut pane = panes.remove(0);
            pane.terminal.working_directory =
                snapshot.focused.map(|(_, dir)| dir);
            return Ok(pane);
        }
        anyhow::bail!("Focused tmux pane changed during capture");
    }
    Ok(PaneText {
        origin: Position { row: 0, col: 0 },
        terminal: display.visible_snapshot(),
    })
}

pub struct PaneText {
    pub origin: Position,
    pub terminal: Terminal,
}

impl PaneText {
    /// Restrict remote captures to cells already visible in the frozen pane.
    pub fn remote_pane(&self, capture: &str) -> Option<Self> {
        let (bounds, text) = capture.split_once('\n')?;
        let mut fields = bounds.split_whitespace();
        let col: usize = fields.next()?.parse().ok()?;
        let row: usize = fields.next()?.parse().ok()?;
        let width: usize = fields.next()?.parse().ok()?;
        let height: usize = fields.next()?.parse().ok()?;
        if width == 0
            || height == 0
            || col.checked_add(width)? > self.terminal.cols()
            || row.checked_add(height)? > self.terminal.rows.len()
        {
            return None;
        }
        let (physical, logical) = text.split_once('\0')?;
        if text.contains('\x1b') {
            return None;
        }
        let terminal = pane_terminal(width, height, physical, logical)?;
        let pane = PaneText {
            origin: Position { row, col },
            terminal,
        };
        let mut visible =
            CapturedPane::Application(pane).visible(&self.terminal)?;
        visible.origin.col += self.origin.col;
        visible.origin.row += self.origin.row;
        Some(visible)
    }

    fn local_position(&self, position: Position) -> Option<Position> {
        let row = position.row.checked_sub(self.origin.row)?;
        let col = position.col.checked_sub(self.origin.col)?;
        (row < self.terminal.rows.len() && col < self.terminal.cols())
            .then_some(Position { row, col })
    }

    fn matches(&self, display: &Terminal) -> bool {
        self.terminal.rows.iter().enumerate().all(|(y, row)| {
            display.rows.get(self.origin.row + y).is_some_and(|screen| {
                row.iter().enumerate().all(|(x, cell)| {
                    screen
                        .get(self.origin.col + x)
                        .is_some_and(|other| cell.content == other.content)
                })
            })
        })
    }

    fn screen_link(&self, link: Link) -> ScreenLink {
        let mut ranges = Vec::new();
        for row in link.range.start.row..=link.range.end.row {
            let start = if row == link.range.start.row {
                link.range.start.col
            } else {
                0
            };
            let end = if row == link.range.end.row {
                link.range.end.col
            } else {
                self.terminal.rows[row]
                    .wrapped
                    .unwrap_or(self.terminal.cols())
            };
            if start < end {
                ranges.push(TextRange::between(
                    Position {
                        row: self.origin.row + row,
                        col: self.origin.col + start,
                    },
                    Position {
                        row: self.origin.row + row,
                        col: self.origin.col + end,
                    },
                ));
            }
        }
        ScreenLink {
            uri: link.uri,
            ranges,
        }
    }
}

enum CapturedPane {
    Application(PaneText),
    CopyMode(PaneText),
}

impl CapturedPane {
    fn pane(&self) -> &PaneText {
        match self {
            Self::Application(pane) | Self::CopyMode(pane) => pane,
        }
    }

    fn visible(&self, display: &Terminal) -> Option<PaneText> {
        let pane = self.pane();
        let mut terminal = pane.terminal.visible_snapshot();
        let mut matching = Vec::new();
        for (y, row) in terminal.rows.iter_mut().enumerate() {
            let source = display.rows.get(pane.origin.row + y)?;
            let mut same = true;
            for x in 0..row.len() {
                let visible = source.get(pane.origin.col + x)?;
                same &= row[x].content == visible.content;
                row[x].clone_from(visible);
            }
            matching.push(same);
        }
        // A wrap is reliable only when both rows match the frozen screen.
        for (y, row) in terminal.rows.iter_mut().enumerate() {
            if !matching[y] || !matching.get(y + 1).copied().unwrap_or(false) {
                row.wrapped = None;
            }
        }
        Some(PaneText {
            origin: pane.origin,
            terminal,
        })
    }
}

pub struct Snapshot {
    focused: Option<(usize, std::path::PathBuf)>,
    incomplete: Option<String>,
    size: (usize, usize),
    panes: Vec<CapturedPane>,
}

impl Snapshot {
    fn text(&self, display: &Terminal, policy: SnapshotPolicy) -> TextSnapshot {
        if policy != SnapshotPolicy::FocusedRows
            && let Some(reason) = &self.incomplete
        {
            return TextSnapshot::Changed(reason.clone());
        }
        let size = (display.cols(), display.rows.len());
        if self.size != size || self.panes.is_empty() {
            return TextSnapshot::Changed(format!(
                "snapshot grid={:?}, display grid={size:?}, panes={}",
                self.size,
                self.panes.len(),
            ));
        }
        if policy == SnapshotPolicy::FocusedRows {
            let Some((index, cwd)) = &self.focused else {
                return TextSnapshot::Changed("missing focused pane".into());
            };
            let Some(mut pane) = self.panes[*index].visible(display) else {
                return TextSnapshot::Changed("focused pane changed".into());
            };
            pane.terminal.working_directory = Some(cwd.clone());
            return TextSnapshot::Ready(vec![pane]);
        }
        let mut panes = Vec::new();
        for captured in &self.panes {
            let visible = match captured {
                CapturedPane::Application(pane)
                    if policy == SnapshotPolicy::RequireMatch
                        && !pane.matches(display) =>
                {
                    None
                }
                _ => captured.visible(display),
            };
            let Some(pane) = visible else {
                let pane = captured.pane();
                return TextSnapshot::Changed(format!(
                    "pane at col={} row={} size={}x{} differs from display",
                    pane.origin.col,
                    pane.origin.row,
                    pane.terminal.cols(),
                    pane.terminal.rows.len(),
                ));
            };
            panes.push(pane);
        }
        TextSnapshot::Ready(panes)
    }

    fn capture(
        connection: &mut Control,
        tty: &Path,
        size: (usize, usize),
        current: &impl Fn() -> bool,
    ) -> Result<Self> {
        Self::capture_panes(connection, tty, size, current, false)
    }

    fn capture_panes(
        connection: &mut Control,
        tty: &Path,
        size: (usize, usize),
        current: &impl Fn() -> bool,
        focused: bool,
    ) -> Result<Self> {
        anyhow::ensure!(current(), "tmux request canceled");
        let clients = format!("list-clients -F {}", quote(CLIENT_FORMAT));
        let text = connection.query(std::slice::from_ref(&clients))?.remove(0);
        let client =
            Client::find(&text, tty).context("tmux client detached")?;
        anyhow::ensure!(client.fits(size), "unsupported tmux viewport");
        let pane_command = format!(
            "list-panes -t {} -F {}",
            quote(&client.window),
            quote(PANE_FORMAT),
        );
        anyhow::ensure!(current(), "tmux request canceled");
        let metadata = connection
            .query(std::slice::from_ref(&pane_command))?
            .remove(0);
        let mut incomplete = None;
        let mut active = None;
        let mut bounds = Vec::new();
        let mut commands = Vec::new();
        for line in metadata.lines() {
            let fields: Vec<_> = line.splitn(9, '\t').collect();
            anyhow::ensure!(fields.len() == 9, "invalid tmux pane metadata");
            if (focused && fields[0] != client.pane)
                || (client.zoomed && fields[6] != "1")
            {
                continue;
            }
            let in_mode = match fields[5] {
                "" => false,
                "copy-mode" => true,
                _ => {
                    incomplete = Some(format!(
                        "pane {} has unsupported mode {:?}",
                        fields[0], fields[5],
                    ));
                    continue;
                }
            };
            let id = identifier(fields[0], '%').context("invalid pane id")?;
            let left: usize = fields[1].parse()?;
            let top: usize = fields[2].parse()?;
            let width: usize = fields[3].parse()?;
            let height: usize = fields[4].parse()?;
            anyhow::ensure!(
                width > 0
                    && height > 0
                    && left.checked_add(width).is_some_and(|n| n <= size.0)
                    && top
                        .checked_add(height)
                        .is_some_and(|n| n <= client.window_rows),
                "invalid tmux pane bounds",
            );
            let status = if client.status_top {
                client.status_rows
            } else {
                0
            };
            bounds.push((
                Position {
                    row: top + status,
                    col: left,
                },
                width,
                height,
                in_mode,
                (fields[0] == client.pane).then(|| fields[8].into()),
            ));
            let mode = if in_mode {
                let scroll = if fields[7].is_empty() {
                    0
                } else {
                    fields[7].parse::<u32>()?
                };
                let first = -i64::from(scroll);
                let last = first + height as i64 - 1;
                format!(" -M -S {first} -E {last}")
            } else {
                String::new()
            };
            commands.push(format!("capture-pane -p -N{mode} -t {id}"));
            commands.push(format!("capture-pane -p -J{mode} -t {id}"));
        }
        commands.push(pane_command);
        commands.push(clients);
        anyhow::ensure!(current(), "tmux request canceled");
        let mut replies = connection.query(&commands)?;
        let latest = replies.pop().unwrap();
        anyhow::ensure!(
            Client::find(&latest, tty).as_ref() == Some(&client)
                && replies.pop().as_ref() == Some(&metadata),
            "tmux layout changed during capture",
        );
        let mut panes = Vec::new();
        for ((origin, width, height, in_mode, cwd), captures) in
            bounds.into_iter().zip(replies.chunks_exact(2))
        {
            if let Some(terminal) =
                pane_terminal(width, height, &captures[0], &captures[1])
            {
                if let Some(cwd) = cwd {
                    active = Some((panes.len(), cwd));
                }
                let pane = PaneText { origin, terminal };
                panes.push(if in_mode {
                    CapturedPane::CopyMode(pane)
                } else {
                    CapturedPane::Application(pane)
                });
            } else {
                incomplete = Some(format!(
                    "pane at col={} row={} size={width}x{height}: \
                     cannot reconstruct physical and joined captures",
                    origin.col, origin.row,
                ));
            }
        }
        Ok(Self {
            focused: active,
            size,
            panes,
            incomplete,
        })
    }

    pub fn lookup(&self, display: &Terminal, position: Position) -> Lookup {
        if self.size != (display.cols(), display.rows.len()) {
            return Lookup::Unavailable;
        }
        for captured in &self.panes {
            let pane = captured.pane();
            if let Some(local) = pane.local_position(position) {
                let visible;
                let pane = match captured {
                    CapturedPane::Application(pane) => {
                        if !pane.matches(display) {
                            return Lookup::Unavailable;
                        }
                        pane
                    }
                    CapturedPane::CopyMode(_) => {
                        let Some(text) = captured.visible(display) else {
                            return Lookup::Unavailable;
                        };
                        visible = text;
                        &visible
                    }
                };
                return Lookup::Ready(
                    pane.terminal
                        .link_at(local)
                        .map(|link| pane.screen_link(link)),
                );
            }
        }
        Lookup::Unavailable
    }
}

fn pane_terminal(
    width: usize,
    height: usize,
    physical: &str,
    logical: &str,
) -> Option<Terminal> {
    let mut terminal = Terminal::new(width, height);
    let mut logical = logical.strip_suffix('\n')?.split('\n');
    let mut remaining = logical.next()?;
    let lines: Vec<_> = physical.strip_suffix('\n')?.split('\n').collect();
    if lines.len() != height {
        return None;
    }
    for (y, line) in lines.iter().enumerate() {
        let trimmed = line.trim_end_matches(' ');
        let ends_line = remaining.trim_end_matches(' ') == trimmed
            && remaining.len() <= line.len();
        let content = if ends_line {
            trimmed
        } else if remaining.starts_with(line) {
            line
        } else {
            trimmed
        };
        let rest = remaining.strip_prefix(content)?;
        // Copy mode can retain wraps from a narrower pane after a resize.
        let mut row = Terminal::new(width + 2, 2);
        row.feed(content.as_bytes());
        let (columns, row_index) = row.cursor;
        if row_index != 0 || columns > width {
            return None;
        }
        terminal.feed(format!("\x1b[{};1H", y + 1).as_bytes());
        terminal.feed(content.as_bytes());
        terminal.rows[y].wrapped = (!ends_line).then_some(columns);
        if ends_line {
            match logical.next() {
                Some(next) => remaining = next,
                None if y + 1 == height => return Some(terminal),
                None => return None,
            }
        } else {
            remaining = rest;
        }
    }
    None
}
