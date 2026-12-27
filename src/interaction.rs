use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use anyhow::Result;
use cryptty::{
    input,
    terminal::{Effect, MouseMode, Position, Row, TextRange, supported_uri},
    tmux::{Lookup, ScreenLink},
};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase};
use winit::window::CursorIcon;

use crate::View;

mod hover;

#[derive(Default)]
pub(super) struct Interaction {
    clipboard: Option<(Option<String>, arboard::Clipboard)>,
    pub(super) input_seat: Option<String>,
    pub(super) command_seat: Option<String>,
    selection_seat: Option<String>,
    pointers: std::collections::HashMap<String, (f64, f64)>,
    pub(super) image_paste: Option<ImagePaste>,
    pointer: (f64, f64),
    buttons: [bool; 3],
    last_motion: Option<(usize, usize)>,
    scroll: (f64, f64),
    selection_anchor: Option<SelectionAnchor>,
    clicks: Clicks,
    pointer_inside: bool,
    cursor_icon: Option<CursorIcon>,
    pending_link: Option<PendingLink>,
    hover: hover::Hover,
}

pub(super) struct ImagePaste {
    result: mpsc::Receiver<Result<String>>,
    active: Arc<AtomicBool>,
}

impl Drop for ImagePaste {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
    }
}

struct PendingLink {
    position: Position,
    rows: std::collections::VecDeque<Row>,
}

impl PendingLink {
    fn matches(&self, terminal: &cryptty::terminal::Terminal) -> bool {
        self.rows.len() == terminal.rows.len()
            && self.rows.iter().zip(&terminal.rows).all(|(before, after)| {
                before.len() == after.len()
                    && before.wrapped == after.wrapped
                    && before.iter().zip(after).all(|(a, b)| {
                        a.content == b.content && a.hyperlink == b.hyperlink
                    })
            })
    }
}

#[derive(Clone, Copy)]
enum SelectionAnchor {
    Character(Position),
    Word(TextRange),
    Line(TextRange),
}

#[derive(Default)]
struct Clicks {
    last: Option<(Instant, Position)>,
    count: u8,
}

impl Clicks {
    fn press(&mut self, now: Instant, position: Position) -> u8 {
        self.count = if self.last.is_some_and(|(time, cell)| {
            cell == position
                && now.duration_since(time) < Duration::from_millis(400)
        }) {
            self.count % 3 + 1
        } else {
            1
        };
        self.last = Some((now, position));
        self.count
    }
}

impl Interaction {
    fn move_pointer(&mut self, point: (f64, f64)) -> bool {
        if let Some(seat) = &self.input_seat {
            if let Some(position) = self.pointers.get_mut(seat) {
                *position = point;
            } else {
                self.pointers.insert(seat.clone(), point);
            }
        }
        self.selection_anchor.is_none()
            || self.selection_seat == self.input_seat
    }

    fn left_button(&mut self, state: ElementState) -> bool {
        if self.selection_seat != self.input_seat {
            if !state.is_pressed() {
                return false;
            }
            // A new press can take over if the previous seat disappeared.
            self.cancel_pointer();
            self.selection_seat.clone_from(&self.input_seat);
        }
        if let Some(seat) = &self.input_seat
            && let Some(position) = self.pointers.get(seat)
        {
            self.pointer = *position;
        }
        true
    }

    fn scroll_lines(
        &mut self,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        cell_width: f64,
        cell_height: f64,
    ) -> (i32, i32) {
        let (x, y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (f64::from(x), f64::from(y)),
            MouseScrollDelta::PixelDelta(p) => match phase {
                TouchPhase::Started => {
                    self.scroll = (0.0, 0.0);
                    return (0, 0);
                }
                TouchPhase::Moved => {
                    // Suppress cross-axis drift in touchpad gestures.
                    if p.x.abs() > 0.9 * p.x.hypot(p.y) {
                        (p.x / cell_width, 0.0)
                    } else {
                        (0.0, p.y / cell_height)
                    }
                }
                _ => return (0, 0),
            },
        };
        self.scroll.0 += x;
        self.scroll.1 += y;
        let dx = self.scroll.0.trunc().clamp(-32.0, 32.0) as i32;
        let dy = self.scroll.1.trunc().clamp(-32.0, 32.0) as i32;
        self.scroll.0 -= f64::from(dx);
        self.scroll.1 -= f64::from(dy);
        (dx, dy)
    }

    pub(super) fn reset_buttons(&mut self) {
        self.buttons = [false; 3];
        self.cancel_pointer();
    }

    pub(super) fn cancel_pointer(&mut self) {
        self.last_motion = None;
        self.selection_anchor = None;
        self.clicks = Clicks::default();
        self.pending_link = None;
    }

    fn selection_after_output(
        &mut self,
        previous: Option<TextRange>,
        current: Option<TextRange>,
    ) -> bool {
        if previous == current {
            return false;
        }
        self.clicks = Clicks::default();
        if let (Some(before), Some(after)) = (previous, current) {
            let delta = after.start.row as isize - before.start.row as isize;
            let shift = |position: &mut Position| {
                position.row = position.row.saturating_add_signed(delta);
            };
            match &mut self.selection_anchor {
                Some(SelectionAnchor::Character(position)) => shift(position),
                Some(
                    SelectionAnchor::Word(range) | SelectionAnchor::Line(range),
                ) => {
                    shift(&mut range.start);
                    shift(&mut range.end);
                }
                None => (),
            }
        } else {
            self.selection_anchor = None;
        }
        true
    }

    pub(super) fn clipboard(&mut self) -> Result<&mut arboard::Clipboard> {
        self.clipboard_for(self.input_seat.clone())
    }

    pub(super) fn clipboard_for(
        &mut self,
        seat: Option<String>,
    ) -> Result<&mut arboard::Clipboard> {
        #[cfg(target_os = "linux")]
        anyhow::ensure!(
            seat.as_deref().is_some_and(|name| !name.is_empty()),
            "Unknown Wayland seat"
        );
        self.cached_clipboard(seat)
    }

    fn cached_clipboard(
        &mut self,
        seat: Option<String>,
    ) -> Result<&mut arboard::Clipboard> {
        if self
            .clipboard
            .as_ref()
            .is_none_or(|(name, _)| *name != seat)
        {
            let clipboard = match &seat {
                #[cfg(target_os = "linux")]
                Some(name) => arboard::Clipboard::new_with_wayland_seat(name)?,
                _ => arboard::Clipboard::new()?,
            };
            self.clipboard = Some((seat, clipboard));
        }
        Ok(&mut self.clipboard.as_mut().unwrap().1)
    }
}

impl View {
    pub(super) fn new_window(&self) {
        let result = (|| -> Result<()> {
            let mut launcher = Command::new(std::env::current_exe()?);
            launcher.env_remove(cryptty::pty::NEW_WINDOW_DIRECTORY);
            if let Some(dir) = &self.terminal.working_directory {
                launcher.env(cryptty::pty::NEW_WINDOW_DIRECTORY, dir);
            }
            let mut child = launcher
                .args(std::env::args_os().skip(1).take_while(|arg| arg != "--"))
                .stdin(Stdio::null())
                .spawn()?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("Cryptty: cannot open new window: {error}");
        }
    }

    pub(super) fn clear_selection(&mut self) {
        self.terminal.selection = None;
        self.interaction.selection_anchor = None;
        self.interaction.clicks = Clicks::default();
    }

    pub(super) fn selection_after_output(
        &mut self,
        previous: Option<TextRange>,
    ) {
        self.interaction
            .selection_after_output(previous, self.terminal.selection);
    }

    pub(super) fn pointer_left(&mut self) {
        if let Some(seat) = &self.interaction.input_seat {
            self.interaction.pointers.remove(seat);
        }
        self.interaction.pointer_inside = false;
        self.refresh_pointer();
        self.interaction.cursor_icon = None;
    }

    pub(super) fn video_pointer(&self) -> Option<(usize, usize)> {
        if !self.interaction.pointer_inside {
            return None;
        }
        let (left, top) = self.renderer.cell_origin(0, 0);
        let (x, y) = self.interaction.pointer;
        Some((
            (x as usize).checked_sub(left)?,
            (y as usize).checked_sub(top)?,
        ))
    }

    fn set_pointer_icon(&mut self, icon: CursorIcon) {
        // Repeating set_cursor also sends a Wayland request on each PTY wake.
        if self.interaction.cursor_icon.replace(icon) != Some(icon) {
            self.window.set_cursor(icon);
        }
    }

    pub(super) fn refresh_pointer(&mut self) {
        if self.picker.is_some() || self.preview.is_some() {
            self.tmux.update(
                false,
                (self.terminal.cols(), self.terminal.rows.len()),
                Instant::now(),
            );
        }
        if self.vim.is_some() || self.picker.is_some() || self.preview.is_some()
        {
            self.interaction.hover.clear();
            if self.renderer.set_link_tooltip(None, (0, 0)) {
                self.window.request_redraw();
            }
            self.refresh_vim();
            let pointer = self.video_pointer();
            let mut cursor = CursorIcon::Default;
            if let Some(crate::render_toggle::Preview::Ready {
                screen, ..
            }) = &mut self.preview
            {
                let (hover, changed) = screen.hover_video(pointer);
                if hover {
                    cursor = CursorIcon::Pointer;
                }
                if changed {
                    self.window.request_redraw();
                }
            }
            self.set_pointer_icon(cursor);
            return;
        }
        let available = self.terminal.mouse_mode == MouseMode::Off
            || self.modifiers.shift_key()
            || self.interaction.selection_anchor.is_some();
        self.tmux.update(
            self.interaction.pending_link.is_some()
                || self.interaction.pointer_inside,
            (self.terminal.cols(), self.terminal.rows.len()),
            Instant::now(),
        );
        let (x, y) = self.pointer_cell();
        let position = Position { row: y, col: x };
        if let Some(pending) = &self.interaction.pending_link {
            let clicked = pending.position;
            if !pending.matches(&self.terminal) {
                self.interaction.pending_link = None;
            } else {
                match self.lookup_link(clicked) {
                    Lookup::Pending => (),
                    result => {
                        self.interaction.pending_link = None;
                        if let Lookup::Ready(Some(link)) = result {
                            open_link(&link.uri);
                        }
                    }
                }
            }
            if self.interaction.pending_link.is_none()
                && !self.interaction.pointer_inside
            {
                self.tmux.update(
                    false,
                    (self.terminal.cols(), self.terminal.rows.len()),
                    Instant::now(),
                );
            }
        }
        let link = if self.interaction.pointer_inside {
            self.lookup_link(position)
        } else {
            Lookup::Ready(None)
        };
        let link =
            self.interaction
                .hover
                .update(link, position, &self.terminal);
        let hovered = link
            .as_ref()
            .map(|link| link.ranges.clone())
            .unwrap_or_default();
        let tooltip_changed = self.renderer.set_link_tooltip(
            link.as_ref()
                .filter(|_| self.modifiers.control_key())
                .map(|link| link.uri.as_str()),
            (x, y),
        );
        if self.terminal.hovered_link != hovered || tooltip_changed {
            self.terminal.hovered_link = hovered;
            self.window.request_redraw();
        }
        let icon =
            if available && link.is_some() && self.modifiers.control_key() {
                CursorIcon::Pointer
            } else if available {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            };
        self.set_pointer_icon(icon);
    }

    fn lookup_link(&self, position: Position) -> Lookup {
        let explicit = self.terminal.rows[position.row][position.col]
            .hyperlink
            .is_some();
        if !explicit {
            match self.tmux.lookup(&self.terminal, position) {
                Lookup::Unavailable => (),
                result => return result,
            }
        }
        Lookup::Ready(self.terminal.link_at(position).map(ScreenLink::from))
    }

    fn selection_position(&self) -> Position {
        let (left, _) = self.renderer.cell_origin(0, 0);
        let col = ((self.interaction.pointer.0 - left as f64)
            / self.renderer.cell_width as f64)
            .round()
            .max(0.0) as usize;
        Position {
            row: self.pointer_cell().1,
            col: col.min(self.terminal.cols()),
        }
    }

    fn update_selection(&mut self, anchor: SelectionAnchor) {
        let (col, row) = self.pointer_cell();
        let position = Position { row, col };
        let range = match anchor {
            SelectionAnchor::Character(start) => self
                .terminal
                .selection_between(start, self.selection_position()),
            SelectionAnchor::Word(start) => {
                let end = self.terminal.word_selection(position);
                TextRange::between(
                    start.start.min(end.start),
                    start.end.max(end.end),
                )
            }
            SelectionAnchor::Line(start) => {
                let end = self.terminal.line_selection(position);
                TextRange::between(
                    start.start.min(end.start),
                    start.end.max(end.end),
                )
            }
        };
        let selection = (range.start != range.end).then_some(range);
        if self.terminal.selection != selection {
            self.terminal.selection = selection;
            self.window.request_redraw();
        }
    }

    fn copy_selection(&mut self) {
        let Some(range) = self.terminal.selection else {
            return;
        };
        let text = self.terminal.selected_text(range);
        if text.is_empty() {
            return;
        }
        if let Err(error) = self
            .interaction
            .clipboard()
            .and_then(|clipboard| Ok(clipboard.set_text(text)?))
        {
            eprintln!("Cryptty: selection copy failed: {error}");
        }
    }

    pub(super) fn paste(&mut self) {
        let result = (|| -> Result<()> {
            let clipboard = self.interaction.clipboard()?;
            if let Ok(text) = clipboard.get_text() {
                self.clear_selection();
                self.window.request_redraw();
                return self.send_input(input::paste(
                    &text,
                    self.terminal.bracketed_paste,
                ));
            }
            let image = clipboard.get_image()?.to_owned_img();
            let tty = self
                .pty
                .tty_name()
                .ok_or_else(|| anyhow::anyhow!("Missing TTY"))?;
            let (send, result) = mpsc::channel();
            let active = Arc::new(AtomicBool::new(true));
            self.interaction.image_paste = Some(ImagePaste {
                result,
                active: active.clone(),
            });
            let proxy = self.proxy.clone();
            std::thread::spawn(move || {
                if send.send(upload_image(&tty, image, &active)).is_ok() {
                    let _ = proxy.send_event(());
                }
            });
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("Cryptty: paste failed: {error}");
        }
    }

    pub(super) fn refresh_image_paste(&mut self) {
        let Some(rx) = &self.interaction.image_paste else {
            return;
        };
        let result = match rx.result.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(anyhow::anyhow!("Upload stopped")),
        };
        self.interaction.image_paste = None;
        if let Err(error) = result.and_then(|path| {
            self.clear_selection();
            self.send_input(input::paste(&path, self.terminal.bracketed_paste))
        }) {
            let message = format!("Image paste failed: {error}");
            self.renderer.set_notice(Some(&message));
            self.notice =
                Some((message, Instant::now() + Duration::from_secs(3)));
        }
        self.window.request_redraw();
    }

    pub(super) fn apply_effects(&mut self) {
        for effect in std::mem::take(&mut self.terminal.effects) {
            let result = match effect {
                // OSC 52 has no input seat. Preserve broadcast writes.
                Effect::Clipboard(text) => self
                    .interaction
                    .cached_clipboard(None)
                    .and_then(|clipboard| Ok(clipboard.set_text(text)?)),
                Effect::Bell => {
                    self.notifications.notify(&self.window, None);
                    Ok(())
                }
                Effect::Notification(message) => {
                    self.notifications.notify(&self.window, Some(message));
                    Ok(())
                }
                Effect::UnknownOsc {
                    command,
                    bytes,
                    count,
                } => {
                    crate::diagnostics::unknown_osc(command, bytes, count);
                    Ok(())
                }
            };
            if let Err(error) = result {
                eprintln!("Cryptty: clipboard write failed: {error}");
            }
        }
    }

    fn pointer_cell(&self) -> (usize, usize) {
        let (left, top) = self.renderer.cell_origin(0, 0);
        let (x, y) = self.interaction.pointer;
        let x = (x - left as f64).max(0.0) as usize / self.renderer.cell_width;
        let y = (y - top as f64).max(0.0) as usize / self.renderer.cell_height;
        (
            x.min(self.terminal.cols() - 1),
            y.min(self.terminal.rows.len() - 1),
        )
    }

    pub(super) fn pointer_moved(&mut self, x: f64, y: f64) -> Result<()> {
        if !self.interaction.move_pointer((x, y)) {
            return Ok(());
        }
        if self.interaction.pointer != (x, y) {
            self.interaction.hover.clear();
        }
        self.interaction.pointer = (x, y);
        self.interaction.pointer_inside = true;
        self.refresh_pointer();
        if self.vim.is_some() || self.picker.is_some() || self.preview.is_some()
        {
            return Ok(());
        }
        if let Some(anchor) = self.interaction.selection_anchor {
            let (col, row) = self.pointer_cell();
            if self
                .interaction
                .clicks
                .last
                .is_some_and(|(_, cell)| cell != Position { row, col })
            {
                self.interaction.clicks = Clicks::default();
            }
            self.update_selection(anchor);
            return Ok(());
        }
        if self.modifiers.shift_key() {
            return Ok(());
        }
        let position = self.pointer_cell();
        let button = self.interaction.buttons.iter().position(|b| *b);
        let report = match self.terminal.mouse_mode {
            MouseMode::Motion => true,
            MouseMode::Drag => button.is_some(),
            _ => false,
        };
        if report && self.interaction.last_motion != Some(position) {
            self.send_mouse(button.unwrap_or(3) as u8 + 32, false)?;
        }
        self.interaction.last_motion = Some(position);
        Ok(())
    }

    pub(super) fn mouse_button(
        &mut self,
        button: MouseButton,
        state: ElementState,
    ) -> Result<()> {
        if self.vim.is_some() {
            return Ok(());
        }
        let index = match button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => return Ok(()),
        };
        if index == 0 && !self.interaction.left_button(state) {
            return Ok(());
        }
        let released = state == ElementState::Released;
        let available = self.terminal.mouse_mode == MouseMode::Off
            || self.modifiers.shift_key();
        if released
            && index == 0
            && let Some(anchor) = self.interaction.selection_anchor.take()
        {
            self.update_selection(anchor);
            self.copy_selection();
            return Ok(());
        }
        if !released && index == 0 && available && self.modifiers.control_key()
        {
            let (col, row) = self.pointer_cell();
            let position = Position { row, col };
            self.interaction.clicks = Clicks::default();
            match self.lookup_link(position) {
                Lookup::Ready(Some(link)) => {
                    open_link(&link.uri);
                    return Ok(());
                }
                Lookup::Pending => {
                    self.interaction.pending_link = Some(PendingLink {
                        position,
                        rows: self.terminal.rows.clone(),
                    });
                    return Ok(());
                }
                _ => (),
            }
        }

        if !released && index == 0 && available {
            let (col, row) = self.pointer_cell();
            let position = Position { row, col };
            let count = self.interaction.clicks.press(Instant::now(), position);
            let anchor = match count {
                2 => SelectionAnchor::Word(
                    self.terminal.word_selection(position),
                ),
                3 => SelectionAnchor::Line(
                    self.terminal.line_selection(position),
                ),
                _ => SelectionAnchor::Character(self.selection_position()),
            };
            self.interaction.selection_anchor = Some(anchor);
            self.update_selection(anchor);
            return Ok(());
        }
        if !released && index == 1 && available {
            self.paste();
            return Ok(());
        }
        if !released && available {
            return Ok(());
        }
        if released && !self.interaction.buttons[index] {
            return Ok(());
        }
        self.interaction.buttons[index] = !released;
        if self.terminal.mouse_mode != MouseMode::Off
            && (released || !self.modifiers.shift_key())
        {
            self.send_mouse(index as u8, released)?;
        }
        Ok(())
    }

    pub(super) fn mouse_wheel(
        &mut self,
        delta: MouseScrollDelta,
        phase: TouchPhase,
    ) -> Result<()> {
        if self.vim.is_some() {
            return Ok(());
        }
        let alternate_scroll =
            self.terminal.alternate_screen() && self.terminal.alternate_scroll;
        if (self.terminal.mouse_mode == MouseMode::Off && !alternate_scroll)
            || self.modifiers.shift_key()
        {
            return Ok(());
        }
        let (dx, dy) = self.interaction.scroll_lines(
            delta,
            phase,
            self.renderer.cell_width as f64,
            self.renderer.cell_height as f64,
        );
        if self.terminal.mouse_mode == MouseMode::Off {
            return self.send_input(input::alternate_scroll(dx, dy));
        }
        for _ in 0..dx.unsigned_abs() {
            self.send_mouse(if dx > 0 { 66 } else { 67 }, false)?;
        }
        for _ in 0..dy.unsigned_abs() {
            self.send_mouse(if dy > 0 { 64 } else { 65 }, false)?;
        }
        Ok(())
    }

    fn send_mouse(&mut self, button: u8, released: bool) -> Result<()> {
        self.send_input(input::mouse(
            button,
            released,
            self.pointer_cell(),
            self.modifiers,
            self.terminal.mouse_sgr,
        ))
    }
}

fn upload_image(
    tty: &std::path::Path,
    image: arboard::ImageData<'_>,
    active: &AtomicBool,
) -> Result<String> {
    use cryptty_remote::Connection;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    let remote = Connection::current(tty)?
        .ok_or_else(|| anyhow::anyhow!("No enhanced SSH connection"))?;
    anyhow::ensure!(
        image.bytes.len() <= cryptty_remote::LIMIT,
        "Image too large"
    );
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        &image.bytes,
        image.width.try_into()?,
        image.height.try_into()?,
        ExtendedColorType::Rgba8,
    )?;
    anyhow::ensure!(active.load(Ordering::Relaxed), "Paste cancelled");
    let path = remote.upload(&bytes)?;
    anyhow::ensure!(
        Connection::current(tty)?.as_ref() == Some(&remote),
        "SSH focus changed"
    );
    Ok(path)
}

fn open_link(uri: &str) {
    if !supported_uri(uri) {
        return;
    }
    open_external(uri.as_ref());
}

pub(crate) fn open_external(uri: &std::ffi::OsStr) {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match Command::new(program).arg(uri).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => eprintln!("Cryptty: cannot open resource: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_input_seat_never_opens_the_default_clipboard() {
        let mut state = Interaction::default();
        assert!(state.clipboard().is_err());
        assert!(state.clipboard_for(Some(String::new())).is_err());
        assert!(state.clipboard.is_none());
    }

    #[test]
    fn another_seat_can_start_but_not_finish_a_drag() {
        let mut state = Interaction::default();
        let cell = Position { row: 1, col: 2 };
        let now = Instant::now();
        state.input_seat = Some("first".into());
        assert!(state.move_pointer((10.0, 12.0)));
        state.input_seat = Some("second".into());
        assert!(state.move_pointer((20.0, 22.0)));
        state.input_seat = Some("first".into());
        assert!(state.left_button(ElementState::Pressed));
        assert_eq!(state.pointer, (10.0, 12.0));
        assert_eq!(state.clicks.press(now, cell), 1);
        state.selection_anchor = Some(SelectionAnchor::Character(cell));

        state.input_seat = Some("second".into());
        assert!(!state.move_pointer((30.0, 32.0)));
        assert!(!state.left_button(ElementState::Released));
        assert!(state.selection_anchor.is_some());
        assert!(state.left_button(ElementState::Pressed));
        assert_eq!(state.pointer, (30.0, 32.0));
        assert!(state.selection_anchor.is_none());
        assert_eq!(state.clicks.press(now, cell), 1);
    }

    #[test]
    #[ignore = "run by scripts/test-ssh with an isolated SSH PTY"]
    fn ssh_image_round_trip() {
        use cryptty::{rendered_text, terminal::Terminal, tmux::PaneText};
        let tty = std::path::PathBuf::from(
            std::env::var_os("CRYPTTY_TEST_TTY").unwrap(),
        );
        let rgba: Vec<u8> = (0..512 * 512 * 4u32)
            .map(|i| (i.wrapping_mul(0x9e3779b9) >> (i % 24)) as u8)
            .collect();
        let image = arboard::ImageData {
            width: 512,
            height: 512,
            bytes: (&rgba[..]).into(),
        };
        let path = upload_image(&tty, image, &AtomicBool::new(true)).unwrap();
        let remote =
            cryptty_remote::Connection::current(&tty).unwrap().unwrap();
        let file = remote.download(&path).unwrap();
        let bytes = std::fs::read(file.path()).unwrap();
        assert_eq!(
            image::load_from_memory(&bytes)
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &rgba
        );
        let mut terminal = Terminal::new(100, 24);
        terminal.feed(format!("@media({path})").as_bytes());
        let pane = PaneText {
            origin: Position { row: 0, col: 0 },
            terminal: terminal.visible_snapshot(),
        };
        assert!(
            rendered_text::prepare_with_remote(
                terminal,
                pane,
                &Default::default(),
                &|| true,
                Some(&remote)
            )
            .unwrap()
            .is_some()
        );
        let captures = remote.pane_capture().unwrap();
        if std::env::var_os("CRYPTTY_TEST_SPLIT").is_some() {
            assert_eq!(captures.len(), 1);
            assert!(captures[0].contains("FOCUSED"));
            assert!(!captures[0].contains("NEIGHBOR"));
        }
    }

    fn pixels(x: f64, y: f64) -> MouseScrollDelta {
        MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(x, y))
    }

    #[test]
    fn vertical_touchpad_scroll_does_not_pan_the_pager() {
        let mut interaction = Interaction::default();
        let mut bytes = Vec::new();
        for _ in 0..12 {
            let (x, y) = interaction.scroll_lines(
                pixels(-10.0, -20.0),
                TouchPhase::Moved,
                10.0,
                20.0,
            );
            bytes.extend(input::alternate_scroll(x, y));
        }
        assert_eq!(bytes, b"\x1bOB".repeat(12));
    }

    #[test]
    fn horizontal_touchpad_scroll_preserves_intentional_panning() {
        let mut interaction = Interaction::default();
        for direction in [-1.0, 1.0] {
            assert_eq!(
                interaction.scroll_lines(
                    pixels(20.0 * direction, 4.0),
                    TouchPhase::Moved,
                    10.0,
                    20.0,
                ),
                (2 * direction as i32, 0)
            );
        }
    }

    #[test]
    fn touchpad_gestures_reset_fractional_scroll() {
        let mut interaction = Interaction::default();
        let half_line = pixels(0.0, 10.0);
        let moved = TouchPhase::Moved;
        assert_eq!(
            interaction.scroll_lines(half_line, moved, 10.0, 20.0),
            (0, 0)
        );
        assert_eq!(
            interaction.scroll_lines(half_line, moved, 10.0, 20.0),
            (0, 1)
        );
        interaction.scroll_lines(half_line, moved, 10.0, 20.0);
        interaction.scroll_lines(
            pixels(0.0, 0.0),
            TouchPhase::Started,
            10.0,
            20.0,
        );
        assert_eq!(
            interaction.scroll_lines(half_line, moved, 10.0, 20.0),
            (0, 0)
        );
        for phase in [TouchPhase::Ended, TouchPhase::Cancelled] {
            assert_eq!(
                interaction.scroll_lines(half_line, phase, 10.0, 20.0),
                (0, 0)
            );
        }
    }

    #[test]
    fn discrete_wheel_preserves_both_axes() {
        let mut interaction = Interaction::default();
        assert_eq!(
            interaction.scroll_lines(
                MouseScrollDelta::LineDelta(2.0, -3.0),
                TouchPhase::Moved,
                10.0,
                20.0,
            ),
            (2, -3)
        );
    }

    #[test]
    fn output_preserves_pending_drag_and_double_clicks() {
        let mut interaction = Interaction::default();
        let cell = Position { row: 1, col: 2 };
        let now = Instant::now();
        assert_eq!(interaction.clicks.press(now, cell), 1);
        interaction.selection_anchor = Some(SelectionAnchor::Character(cell));
        assert!(!interaction.selection_after_output(None, None));
        assert!(matches!(
            interaction.selection_anchor,
            Some(SelectionAnchor::Character(position)) if position == cell
        ));
        assert_eq!(
            interaction
                .clicks
                .press(now + Duration::from_millis(100), cell),
            2
        );
    }

    #[test]
    fn output_moves_an_active_word_drag_with_the_selection() {
        let before = TextRange::between(
            Position { row: 2, col: 1 },
            Position { row: 2, col: 5 },
        );
        let after = TextRange::between(
            Position { row: 1, col: 1 },
            Position { row: 1, col: 5 },
        );
        let mut interaction = Interaction {
            selection_anchor: Some(SelectionAnchor::Word(before)),
            ..Interaction::default()
        };
        assert!(interaction.selection_after_output(Some(before), Some(after)));
        let Some(SelectionAnchor::Word(anchor)) = interaction.selection_anchor
        else {
            panic!("Word drag must remain active");
        };
        assert_eq!(anchor, after);
        assert!(interaction.selection_after_output(Some(after), None));
        assert!(interaction.selection_anchor.is_none());
    }

    #[test]
    fn multiple_clicks_require_the_same_cell_and_a_short_interval() {
        let mut clicks = Clicks::default();
        let now = Instant::now();
        let cell = Position { row: 1, col: 2 };
        assert_eq!(clicks.press(now, cell), 1);
        assert_eq!(clicks.press(now + Duration::from_millis(100), cell), 2);
        assert_eq!(clicks.press(now + Duration::from_millis(200), cell), 3);
        assert_eq!(clicks.press(now + Duration::from_millis(300), cell), 1);
        assert_eq!(clicks.press(now + Duration::from_secs(1), cell), 1);
        assert_eq!(
            clicks.press(
                now + Duration::from_millis(1100),
                Position { row: 1, col: 3 }
            ),
            1
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "interaction/tmux_tests.rs"]
mod tmux_tests;
