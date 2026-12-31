use std::time::{Duration, Instant};

use cryptty::input::kitty::KeyInput;
use cryptty::terminal::Terminal;
use cryptty::tmux::{SnapshotPolicy, TextSnapshot};
use cryptty::vim::{Action, Key, Session};
use winit::event::ElementState;
use winit::keyboard::{Key as WindowKey, ModifiersState, NamedKey};

use crate::View;

pub(super) enum Mode {
    Loading {
        screen: Box<Terminal>,
        keys: Vec<(Key, Option<String>)>,
        deadline: Instant,
        kind: Kind,
    },
    Capture(Box<crate::capture::Preview>),
    Active(Box<Session>),
    Marker(Box<cryptty::marker::Session>),
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Vim,
    Marker,
    Media,
}

impl Mode {
    fn key(self, key: Key, seat: Option<&str>) -> (Self, Action) {
        let mut mode = match self {
            Self::Marker(session) if session.starts_leap(key) => {
                return (
                    Self::Active(Box::new(session.into_vim())),
                    Action::Stay,
                );
            }
            mode => mode,
        };
        let action = match &mut mode {
            Self::Loading { keys, .. } => {
                if key == Key::Escape {
                    Action::Exit
                } else {
                    if keys.len() < 64 {
                        keys.push((key, seat.map(str::to_owned)));
                    }
                    Action::Stay
                }
            }
            Self::Capture(_) => Action::Stay,
            Self::Active(session) => session.key(key, Instant::now()),
            Self::Marker(session) => session.key(key),
        };
        (mode, action)
    }

    pub fn screen(&self) -> &Terminal {
        match self {
            Self::Loading { screen, .. } => screen,
            Self::Capture(preview) => &preview.screen,
            Self::Active(session) => &session.screen,
            Self::Marker(session) => &session.screen,
        }
    }

    pub fn status(&self) -> String {
        match self {
            Self::Loading { kind, .. } => match kind {
                Kind::Vim => "VIM — preparing".into(),
                Kind::Marker => "MARK — preparing".into(),
                Kind::Media => "MEDIA — preparing".into(),
            },
            Self::Capture(preview) => preview.status(),
            Self::Active(session) => session.status(),
            Self::Marker(session) => session.status(),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Loading { deadline, .. } => Some(*deadline),
            Self::Active(_) | Self::Marker(_) | Self::Capture(_) => None,
        }
    }
}

fn mode_key(input: &KeyInput<'_>) -> Option<Key> {
    if input
        .modifiers
        .intersects(ModifiersState::ALT | ModifiersState::SUPER)
    {
        return None;
    }
    if input.modifiers.control_key() {
        if input.modifiers != ModifiersState::CONTROL {
            return None;
        }
        return match &input.unmodified {
            WindowKey::Character(text) if text.eq_ignore_ascii_case("v") => {
                Some(Key::Control('v'))
            }
            _ => None,
        };
    }
    match input.key {
        WindowKey::Character(text) => {
            let mut chars = text.chars();
            let ch = chars.next()?;
            chars.next().is_none().then_some(Key::Char(ch))
        }
        WindowKey::Named(key) => match key {
            NamedKey::Escape => Some(Key::Escape),
            NamedKey::Enter => Some(Key::Enter),
            NamedKey::Backspace => Some(Key::Backspace),
            NamedKey::Space => Some(Key::Char(' ')),
            NamedKey::ArrowLeft => Some(Key::Left),
            NamedKey::ArrowRight => Some(Key::Right),
            NamedKey::ArrowUp => Some(Key::Up),
            NamedKey::ArrowDown => Some(Key::Down),
            _ => None,
        },
        _ => None,
    }
}

impl View {
    pub(super) fn vim_input(&mut self, input: &KeyInput<'_>) -> bool {
        if self.capture_input(input) {
            return true;
        }
        let marker = self
            .keyboard
            .enters_marker(&input.unmodified, input.modifiers);
        let media = self
            .keyboard
            .enters_media(&input.unmodified, input.modifiers);
        if (marker || media) && self.preedit.is_empty() {
            if input.state == ElementState::Pressed
                && !input.repeat
                && self.vim.is_none()
            {
                self.enter_mode(if media { Kind::Media } else { Kind::Marker });
            }
            return true;
        }
        let trigger = self.preedit.is_empty()
            && (!input.repeat || self.vim.is_some())
            && self.keyboard.enters_vim(&input.unmodified, input.modifiers);
        if trigger {
            if input.state == ElementState::Pressed && !input.repeat {
                if matches!(
                    self.vim,
                    Some(Mode::Marker(_))
                        | Some(Mode::Loading {
                            kind: Kind::Marker | Kind::Media,
                            ..
                        })
                ) {
                    return true;
                }
                if self.vim.is_some() {
                    self.vim_key(Key::Char('s'));
                } else {
                    self.enter_mode(Kind::Vim);
                }
            }
            return true;
        }
        if self.vim.is_none() {
            return false;
        }
        if input.state == ElementState::Pressed {
            if !self.preedit.is_empty() {
                if input.key == &WindowKey::Named(NamedKey::Escape) {
                    self.preedit.clear();
                    self.renderer.invalidate();
                    self.window.request_redraw();
                }
                return true;
            }
            if let Some(key) = mode_key(input) {
                self.vim_key(key);
            }
        }
        true
    }

    pub(super) fn freeze_screen(&mut self) -> Terminal {
        self.renderer.set_link_tooltip(None, (0, 0));
        self.interaction.reset_buttons();
        self.clear_selection();
        self.preedit.clear();
        self.redraw.cancel_input();
        let mut screen = self.terminal.visible_snapshot();
        screen.cursor_visible = false;
        screen.vim_mode = true;
        screen
    }

    fn enter_mode(&mut self, kind: Kind) {
        let screen = self.freeze_screen();
        self.vim = Some(Mode::Loading {
            screen: Box::new(screen),
            keys: Vec::new(),
            deadline: Instant::now() + Duration::from_secs(3),
            kind,
        });
        self.tmux.request_snapshot();
        self.refresh_vim();
        self.update_title();
        self.renderer.invalidate();
        self.window.request_redraw();
    }

    pub(super) fn leave_vim(&mut self) {
        if let Some(mode) = self.vim.take() {
            if matches!(mode, Mode::Capture(_)) {
                self.renderer.set_notice(
                    self.notice.as_ref().map(|(text, _)| text.as_str()),
                );
            }
            // A new session may start before the next redraw.
            self.renderer.set_markers(Vec::new());
            self.preedit.clear();
            self.window.set_ime_allowed(true);
            self.interaction.reset_buttons();
            self.tmux.update(
                false,
                (self.terminal.cols(), self.terminal.rows.len()),
                Instant::now(),
            );
            self.renderer.invalidate();
            self.update_title();
            self.window.request_redraw();
        }
    }

    pub(super) fn refresh_vim(&mut self) {
        let Some(mode) = &self.vim else {
            return;
        };
        let now = Instant::now();
        let loading = matches!(mode, Mode::Loading { .. });
        self.tmux.update(
            loading,
            (self.terminal.cols(), self.terminal.rows.len()),
            now,
        );
        let Mode::Loading { kind, .. } = mode else {
            return;
        };
        if mode.deadline().is_some_and(|t| t <= now) {
            self.fail_mode_capture("capture timed out after 3 seconds");
            return;
        }
        let policy = match kind {
            Kind::Vim => SnapshotPolicy::RequireMatch,
            Kind::Marker => SnapshotPolicy::UseFrozenRows,
            Kind::Media => SnapshotPolicy::FocusedRows,
        };
        let panes = match self.tmux.text(mode.screen(), policy) {
            TextSnapshot::Pending => return,
            TextSnapshot::Unavailable => Vec::new(),
            TextSnapshot::Failed(reason) | TextSnapshot::Changed(reason) => {
                self.fail_mode_capture(&reason);
                return;
            }
            TextSnapshot::Ready(panes) => panes,
        };
        let Some(Mode::Loading {
            screen, keys, kind, ..
        }) = self.vim.take()
        else {
            unreachable!();
        };
        self.vim = Some(match kind {
            Kind::Vim => Mode::Active(Box::new(Session::new(*screen, panes))),
            Kind::Media => {
                let pane = panes.into_iter().next().unwrap_or_else(|| {
                    cryptty::tmux::PaneText {
                        origin: cryptty::terminal::Position { row: 0, col: 0 },
                        terminal: screen.visible_snapshot(),
                    }
                });
                Mode::Marker(Box::new(cryptty::marker::Session::media(
                    *screen, pane,
                )))
            }
            Kind::Marker => {
                Mode::Marker(Box::new(cryptty::marker::Session::with_history(
                    *screen,
                    panes,
                    &self.markers,
                    &self.command_history.snapshot(),
                )))
            }
        });
        self.tmux.update(
            false,
            (self.terminal.cols(), self.terminal.rows.len()),
            now,
        );
        for (key, seat) in keys {
            if self.vim.is_none() {
                break;
            }
            self.vim_key_on(key, seat);
        }
        self.update_title();
        self.renderer.invalidate();
        self.window.request_redraw();
    }

    fn fail_mode_capture(&mut self, reason: &str) {
        let Some(Mode::Loading { kind, screen, .. }) = &self.vim else {
            return;
        };
        let mode = match kind {
            Kind::Vim => "Vim",
            Kind::Marker => "Marker",
            Kind::Media => "Media",
        };
        crate::diagnostics::mode_failure(
            mode,
            (screen.cols(), screen.rows.len()),
            reason,
        );
        eprintln!("Cryptty: {mode} capture failed: {reason}");
        self.leave_vim();
    }

    pub(super) fn vim_key(&mut self, key: Key) {
        self.vim_key_on(key, self.interaction.input_seat.clone());
    }

    fn vim_key_on(&mut self, key: Key, seat: Option<String>) {
        let Some(mode) = self.vim.take() else { return };
        let (mode, action) = mode.key(key, seat.as_deref());
        self.vim = Some(mode);
        match action {
            Action::Exit => self.leave_vim(),
            Action::OpenMedia(path) => {
                self.leave_vim();
                if let Some(tty) = self.pty.tty_name()
                    && !cryptty_remote::Connection::is_local(&tty)
                {
                    let message = "Use Ctrl+Shift+L for remote @media previews";
                    self.renderer.set_notice(Some(message));
                    self.notice = Some((
                        message.into(),
                        Instant::now() + Duration::from_secs(3),
                    ));
                } else if path.is_absolute() && path.is_file() {
                    crate::interaction::open_external(path.as_os_str());
                } else {
                    eprintln!(
                        "Cryptty: media file unavailable: {}",
                        path.display()
                    );
                }
            }
            Action::Copy(text) => {
                match self
                    .interaction
                    .clipboard_for(seat)
                    .and_then(|clipboard| Ok(clipboard.set_text(text)?))
                {
                    Ok(()) => self.leave_vim(),
                    Err(error) => {
                        eprintln!("Cryptty: Vim copy failed: {error}")
                    }
                }
            }
            Action::Stay => (),
        }
        self.update_title();
        self.renderer.invalidate();
        self.window.request_redraw();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
