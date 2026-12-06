use std::sync::mpsc::{self, Receiver};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use cryptty::rendered_text::{self, Block};
use cryptty::tmux;

use crate::View;

pub(super) struct Request {
    result: Receiver<anyhow::Result<Vec<Block>>>,
    active: Arc<AtomicBool>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
    }
}

impl View {
    pub(super) fn clear_rendered_text(&mut self) {
        self.render_request = None;
        self.terminal.rendered_blocks.clear();
        self.renderer.invalidate();
    }

    pub(super) fn toggle_rendered_text(&mut self) {
        if self.render_request.is_some()
            || !self.terminal.rendered_blocks.is_empty()
        {
            self.clear_rendered_text();
            return;
        }
        if self.render_options.enabled.is_empty() {
            return;
        }
        let screen = self.terminal.visible_snapshot();
        let tty = self.pty.tty_name();
        let options = self.render_options.clone();
        let (foreground, _) = screen.colors(Default::default());
        let style = rendered_text::Style {
            cell: screen.cell_pixels,
            foreground,
        };
        let proxy = self.proxy.clone();
        let (send, receive) = mpsc::channel();
        let active = Arc::new(AtomicBool::new(true));
        self.render_request = Some(Request {
            result: receive,
            active: active.clone(),
        });
        std::thread::spawn(move || {
            let current = || active.load(Ordering::Relaxed);
            let result = tmux::focused_text(tty.as_deref(), screen, &current)
                .and_then(|pane| {
                    rendered_text::render(pane, &options, style, &current)
                });
            if send.send(result).is_ok() {
                let _ = proxy.send_event(());
            }
        });
    }

    pub(super) fn refresh_rendered_text(&mut self, changed: bool) {
        let result = self.render_request.as_ref().and_then(|r| {
            match r.result.try_recv() {
                Ok(value) => Some(value),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(anyhow::anyhow!("Math rendering stopped")))
                }
            }
        });
        let received = result.is_some();
        if let Some(result) = result {
            self.render_request = None;
            match result {
                Ok(blocks) => self.terminal.rendered_blocks = blocks,
                Err(error) => {
                    let message = format!("Render failed: {error}");
                    self.renderer.set_notice(Some(&message));
                    self.notice = Some((
                        message,
                        Instant::now() + Duration::from_secs(3),
                    ));
                }
            }
        }
        if (changed || received) && !self.terminal.rendered_blocks.is_empty() {
            let mut blocks = std::mem::take(&mut self.terminal.rendered_blocks);
            let old = blocks.len();
            blocks.retain(|b| b.matches(&self.terminal));
            if old != blocks.len() {
                self.renderer.invalidate();
            }
            self.terminal.rendered_blocks = blocks;
        }
        if received {
            self.renderer.invalidate();
            self.window.request_redraw();
        }
    }
}
