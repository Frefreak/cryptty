use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use anyhow::{Context, Result};
use cryptty::input;
use cryptty_remote::{Connection, Endpoint};

use crate::View;

pub(super) struct Snapshot {
    image: arboard::ImageData<'static>,
    seat: Option<String>,
}

pub(super) enum ImagePaste {
    Checking(mpsc::Receiver<Result<(Snapshot, Connection)>>),
    Confirm {
        snapshot: Snapshot,
        remote: Connection,
        presented: bool,
    },
    Uploading(Upload),
}

impl ImagePaste {
    fn can_accept(&self, seat: &Option<String>) -> bool {
        matches!(self, Self::Confirm { snapshot, presented: true, .. }
            if snapshot.seat == *seat)
    }
}

pub(super) struct Upload {
    result: mpsc::Receiver<Result<String>>,
    active: Arc<AtomicBool>,
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
    }
}

fn upload_image(
    tty: &std::path::Path,
    remote: &Connection,
    image: arboard::ImageData<'_>,
    active: &AtomicBool,
) -> Result<String> {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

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
    anyhow::ensure!(
        Connection::current(tty)?.as_ref() == Some(remote),
        "SSH focus changed"
    );
    anyhow::ensure!(active.load(Ordering::Relaxed), "Paste cancelled");
    let path = remote.upload(&bytes)?;
    anyhow::ensure!(
        Connection::current(tty)?.as_ref() == Some(remote),
        "SSH focus changed"
    );
    Ok(path)
}

fn poll<T>(rx: &mpsc::Receiver<Result<T>>) -> Option<Result<T>> {
    match rx.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => {
            Some(Err(anyhow::anyhow!("Image paste stopped")))
        }
    }
}

impl View {
    pub(crate) fn paste(&mut self) {
        if let Err(error) = self.paste_clipboard() {
            eprintln!("Cryptty: paste failed: {error}");
        }
    }

    fn paste_clipboard(&mut self) -> Result<()> {
        let clipboard = self.interaction.clipboard()?;
        if let Ok(text) = clipboard.get_text() {
            self.clear_selection();
            self.window.request_redraw();
            return self.send_input(input::paste(
                &text,
                self.terminal.bracketed_paste,
            ));
        }
        self.request_image_paste()
    }

    pub(crate) fn request_image_paste(&mut self) -> Result<()> {
        let tty = self.pty.tty_name().context("Missing TTY")?;
        let endpoint =
            Endpoint::current(&tty)?.context("No enhanced SSH connection")?;
        let image = self.interaction.clipboard()?.get_image()?;
        if image.bytes.len() > cryptty_remote::LIMIT {
            self.render_notice("Image exceeds 64 MiB when decoded".into());
            return Ok(());
        }
        let snapshot = Snapshot {
            image,
            seat: self.interaction.input_seat.clone(),
        };
        let (send, result) = mpsc::channel();
        self.interaction.image_paste = Some(ImagePaste::Checking(result));
        self.window.request_redraw();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            if send
                .send(endpoint.resolve().map(|remote| (snapshot, remote)))
                .is_ok()
            {
                let _ = proxy.send_event(());
            }
        });
        Ok(())
    }

    pub(crate) fn image_paste_active(&self) -> bool {
        self.interaction.image_paste.is_some()
    }

    pub(crate) fn uploading_image(&self) -> bool {
        matches!(self.interaction.image_paste, Some(ImagePaste::Uploading(_)))
    }

    pub(crate) fn finish_image_paste(&mut self) {
        let Some(paste) = self.interaction.image_paste.take() else {
            return;
        };
        if matches!(paste, ImagePaste::Uploading(_)) {
            self.window.reset_dead_keys();
            self.window.set_ime_allowed(true);
        }
        self.renderer
            .set_notice(self.notice.as_ref().map(|n| n.0.as_str()));
        self.window.request_redraw();
    }

    pub(crate) fn image_prompt_presented(&mut self) {
        if let Some(ImagePaste::Confirm { presented, .. }) =
            &mut self.interaction.image_paste
        {
            *presented =
                self.terminal.cols() >= 4 && self.terminal.rows.len() >= 2;
        }
    }

    pub(crate) fn confirm_image_paste(&mut self) {
        let seat = &self.interaction.input_seat;
        let Some(ImagePaste::Confirm {
            snapshot, remote, ..
        }) = self
            .interaction
            .image_paste
            .take_if(|paste| paste.can_accept(seat))
        else {
            return;
        };
        let image = snapshot.image;
        let Some(tty) = self.pty.tty_name() else {
            self.render_notice("Image paste failed: missing TTY".into());
            return;
        };
        let (send, result) = mpsc::channel();
        let active = Arc::new(AtomicBool::new(true));
        self.interaction.image_paste = Some(ImagePaste::Uploading(Upload {
            result,
            active: active.clone(),
        }));
        self.preedit.clear();
        self.window.set_ime_allowed(false);
        self.window.request_redraw();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let path = upload_image(&tty, &remote, image, &active);
            if send.send(path).is_ok() {
                let _ = proxy.send_event(());
            }
        });
    }

    pub(crate) fn refresh_image_paste(&mut self) {
        if let Err(error) = self.poll_image_paste() {
            self.finish_image_paste();
            self.render_notice(format!("Image paste failed: {error}"));
        }
    }

    fn poll_image_paste(&mut self) -> Result<()> {
        match &self.interaction.image_paste {
            Some(ImagePaste::Checking(rx)) => {
                let Some(result) = poll(rx) else {
                    return Ok(());
                };
                let (snapshot, remote) = result?;
                self.interaction.image_paste = Some(ImagePaste::Confirm {
                    snapshot,
                    remote,
                    presented: false,
                });
            }
            Some(ImagePaste::Uploading(upload)) => {
                let Some(result) = poll(&upload.result) else {
                    return Ok(());
                };
                let path = result?;
                let bytes = input::paste(&path, self.terminal.bracketed_paste);
                anyhow::ensure!(
                    self.enqueue_input(bytes)?,
                    "Input queue full, path not pasted"
                );
                self.clear_selection();
                self.finish_image_paste();
            }
            _ => return Ok(()),
        }
        self.window.request_redraw();
        Ok(())
    }

    pub(crate) fn draw_image_prompt(&mut self) {
        match &self.interaction.image_paste {
            Some(ImagePaste::Checking(_)) => self.renderer.set_notice(Some(
                "Checking SSH session... Esc: cancel  Ctrl+V: forward key",
            )),
            Some(ImagePaste::Confirm { snapshot, .. }) => {
                self.renderer.set_notice(Some(&format!(
                    "Upload {}x{} PNG over SSH? Enter: upload  \
                     Esc: cancel  Ctrl+V: forward key",
                    snapshot.image.width, snapshot.image.height
                )));
            }
            Some(ImagePaste::Uploading(_)) => self.renderer.set_notice(Some(
                "Uploading PNG over SSH... Input locked  Esc: cancel paste",
            )),
            None => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "run by scripts/test-ssh with an isolated SSH PTY"]
    fn ssh_image_round_trip() {
        use cryptty::{
            rendered_text,
            terminal::{Position, Terminal},
            tmux::PaneText,
        };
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
        let remote =
            cryptty_remote::Connection::current(&tty).unwrap().unwrap();
        let mut prompt = ImagePaste::Confirm {
            snapshot: Snapshot {
                image: image.to_owned_img(),
                seat: Some("first".into()),
            },
            remote,
            presented: false,
        };
        let seat = Some("first".into());
        assert!(!prompt.can_accept(&seat));
        if let ImagePaste::Confirm { presented, .. } = &mut prompt {
            *presented = true;
        }
        assert!(!prompt.can_accept(&Some("second".into())));
        assert!(prompt.can_accept(&seat));
        let ImagePaste::Confirm {
            snapshot, remote, ..
        } = prompt
        else {
            unreachable!()
        };
        let image = snapshot.image;
        let path =
            upload_image(&tty, &remote, image, &AtomicBool::new(true)).unwrap();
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

    #[test]
    fn pending_lookup_cannot_authorize_an_upload() {
        let (send, rx) = mpsc::channel();
        let mut paste = Some(ImagePaste::Checking(rx));
        assert!(paste.take_if(|p| p.can_accept(&None)).is_none());
        drop(paste);
        assert!(send.send(Err(anyhow::anyhow!("cancelled"))).is_err());
    }

    #[test]
    fn dropping_upload_cancels_the_worker() {
        let active = Arc::new(AtomicBool::new(true));
        let (send, result) = mpsc::channel();
        drop(ImagePaste::Uploading(Upload {
            result,
            active: active.clone(),
        }));
        assert!(!active.load(Ordering::Relaxed));
        assert!(send.send(Ok("/tmp/cryptty-late.png".into())).is_err());
    }
}
