use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use cryptty::input::kitty::KeyInput;
use cryptty::{rendered_text, terminal::Terminal, tmux};
use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::{Key, NamedKey};

use crate::View;

pub(super) enum Preview {
    Pending(Request),
    Ready {
        screen: Box<Terminal>,
        first_g: bool,
        fraction: f64,
    },
}

pub(super) struct Request {
    result: Receiver<anyhow::Result<Option<Terminal>>>,
    active: Arc<AtomicBool>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
    }
}

fn preview_connection(
    tty: &std::path::Path,
    pane: &mut tmux::PaneText,
) -> anyhow::Result<Option<cryptty_remote::Connection>> {
    let remote = cryptty_remote::Connection::current(tty)?;
    if let Some(remote) = &remote {
        for capture in remote.pane_capture()? {
            *pane = pane
                .remote_pane(&capture)
                .ok_or_else(|| anyhow::anyhow!("Remote pane changed"))?;
        }
    }
    Ok(remote)
}

impl View {
    pub(super) fn preview_screen(&self) -> Option<&Terminal> {
        match &self.preview {
            Some(Preview::Ready { screen, .. }) => Some(screen),
            _ => None,
        }
    }

    pub(super) fn clear_rendered_text(&mut self) {
        if self.preview.take().is_some() {
            self.window.set_ime_allowed(true);
            self.renderer.invalidate();
            self.window.request_redraw();
        }
    }

    pub(super) fn toggle_rendered_text(&mut self) {
        if self.preview.is_some() {
            self.clear_rendered_text();
            return;
        }
        if self.render_options.enabled.is_empty() {
            self.render_notice(
                "Previews disabled in rendered_text.enabled".into(),
            );
            return;
        }
        let screen = self.terminal.visible_snapshot();
        let tty = self.pty.tty_name();
        let mut options = self.render_options.clone();
        let proxy = self.proxy.clone();
        let (send, receive) = mpsc::channel();
        let active = Arc::new(AtomicBool::new(true));
        self.preview = Some(Preview::Pending(Request {
            result: receive,
            active: active.clone(),
        }));
        self.window.set_ime_allowed(false);
        self.interaction.cancel_pointer();
        self.refresh_pointer();
        std::thread::spawn(move || {
            let current = || active.load(Ordering::Relaxed);
            let result = tmux::focused_text(tty.as_deref(), &screen, &current)
                .and_then(|mut pane| {
                    let media = options
                        .enabled
                        .iter()
                        .any(|f| *f != rendered_text::Format::Latex);
                    let lookup = tty
                        .as_deref()
                        .filter(|_| media)
                        .map(|tty| preview_connection(tty, &mut pane))
                        .transpose()
                        .map(Option::flatten);
                    let mut warning = None;
                    let remote = lookup.unwrap_or_else(|error| {
                        warning =
                            Some(format!("Media lookup failed: {error:#}"));
                        options
                            .enabled
                            .retain(|f| *f == rendered_text::Format::Latex);
                        None
                    });
                    let mut preview = rendered_text::prepare_with_remote(
                        screen,
                        pane,
                        &options,
                        &current,
                        remote.as_ref(),
                    )?;
                    if let Some(message) = warning {
                        let Some(screen) = &mut preview else {
                            anyhow::bail!(message);
                        };
                        screen.preview_warning = Some(message);
                    }
                    Ok(preview)
                });
            if send.send(result).is_ok() {
                let _ = proxy.send_event(());
            }
        });
    }

    pub(super) fn refresh_rendered_text(&mut self) {
        if let Some(Preview::Ready { screen, .. }) = &mut self.preview {
            if screen.receive_video() {
                self.window.request_redraw();
            }
            return;
        }
        let Some(Preview::Pending(request)) = &self.preview else {
            return;
        };
        let result = match request.result.try_recv() {
            Ok(value) => value,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("Rendering stopped"))
            }
        };
        match result {
            Ok(Some(mut screen)) => {
                if let Some(message) = screen.preview_warning.take() {
                    self.render_notice(message);
                }
                self.preview = Some(Preview::Ready {
                    screen: Box::new(screen),
                    first_g: false,
                    fraction: 0.,
                });
                self.renderer.invalidate();
                self.window.request_redraw();
            }
            Ok(None) => {
                self.clear_rendered_text();
                let message = if self
                    .render_options
                    .enabled
                    .iter()
                    .all(|f| *f == rendered_text::Format::Latex)
                {
                    "No visible formula. Media disabled in rendered_text.enabled."
                } else {
                    "No complete preview found in the visible pane. \
                     Keep @media(path) on its own line in view."
                };
                self.render_notice(message.into());
            }
            Err(error) => {
                self.clear_rendered_text();
                self.render_notice(format!("Render failed: {error:#}"));
            }
        }
    }

    pub(super) fn render_notice(&mut self, message: String) {
        self.renderer.set_notice(Some(&message));
        self.notice = Some((message, Instant::now() + Duration::from_secs(3)));
        self.window.request_redraw();
    }

    pub(super) fn preview_input(&mut self, input: &KeyInput<'_>) -> bool {
        if self.preview.is_none() {
            return false;
        }
        if input.state != ElementState::Pressed {
            return true;
        }
        let pause = matches!(input.key, Key::Named(NamedKey::Space))
            || matches!(input.key, Key::Character(ch) if ch=="p" || ch==" ");
        if pause && input.modifiers.is_empty() {
            if !input.repeat {
                self.preview_video(None);
            }
            return true;
        }
        let quit = input.modifiers.is_empty()
            && matches!(input.key, Key::Character(c) if c == "q");
        if quit
            || input.key == &Key::Named(NamedKey::Escape)
            || self
                .keyboard
                .toggles_rendered_text(&input.unmodified, input.modifiers)
        {
            if !input.repeat {
                self.clear_rendered_text();
            }
            return true;
        }
        if let Some(Preview::Ready {
            screen, first_g, ..
        }) = &mut self.preview
        {
            let last_g = std::mem::take(first_g);
            let line = screen.cell_pixels.1 as isize;
            let page = (screen.preview_height() as isize - line).max(line);
            let pixels = match input.key {
                Key::Named(NamedKey::PageUp) => -page,
                Key::Named(NamedKey::PageDown) => page,
                Key::Character(c) if c == "j" => line,
                Key::Character(c) if c == "k" => -line,
                Key::Character(c) if c == "G" => isize::MAX,
                Key::Character(c) if c == "g" && last_g => isize::MIN,
                Key::Character(c) if c == "g" => {
                    *first_g = true;
                    0
                }
                _ => 0,
            };
            self.scroll_rendered(pixels as f64);
        }
        true
    }

    pub(super) fn preview_video(&mut self, pointer: Option<(usize, usize)>) {
        if let Some(Preview::Ready {
            screen, first_g, ..
        }) = &mut self.preview
        {
            *first_g = false;
            let proxy = self.proxy.clone();
            if screen.video_input(pointer, move || {
                let _ = proxy.send_event(());
            }) {
                self.window.request_redraw();
            }
        }
    }

    pub(super) fn preview_wheel(&mut self, delta: MouseScrollDelta) {
        self.scroll_rendered(match delta {
            MouseScrollDelta::LineDelta(_, y) => {
                -f64::from(y) * 3. * self.renderer.cell_height as f64
            }
            MouseScrollDelta::PixelDelta(p) => -p.y,
        });
    }

    fn scroll_rendered(&mut self, pixels: f64) {
        if let Some(Preview::Ready {
            screen, fraction, ..
        }) = &mut self.preview
        {
            let delta = pixels + *fraction;
            *fraction = delta.fract();
            if screen.scroll_preview(delta as isize) {
                self.refresh_pointer();
                self.renderer.invalidate();
                self.window.request_redraw();
            }
        }
    }
}
