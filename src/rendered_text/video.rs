mod mpv;

use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

use anyhow::{Result, ensure};

use super::Layout;
use crate::graphics::Raster;
use crate::terminal::Terminal;
use mpv::Player;

pub(super) fn format(path: &Path) -> Option<&'static CStr> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" | "mov" | "m4v" => c"mov",
            "webm" | "mkv" => c"matroska",
            "avi" => c"avi",
            "mpg" | "mpeg" => c"mpeg",
            _ => return None,
        },
    )
}

pub(crate) struct Clip {
    pub(super) download: Option<tempfile::NamedTempFile>,
    path: PathBuf,
    format: &'static CStr,
    duration: f64,
    pub progress: f64,
}

pub(super) fn poster(
    path: PathBuf,
    format: &'static CStr,
    bounds: (usize, usize),
    current: &impl Fn() -> bool,
) -> Result<(Raster, Clip)> {
    let mut player = Player::open(&path, format)?;
    player.wait_ready(current)?;
    let duration = player.duration;
    let w = player.width;
    let h = player.height;
    ensure!(
        duration.is_finite() && duration > 0. && w > 0. && h > 0.,
        "Expected a finite video"
    );
    let size =
        super::document::fit(w, h, (bounds.0.min(1920), bounds.1.min(1920)));
    let frame = player.frame(size.0, size.1)?;
    Ok((
        frame,
        Clip {
            download: None,
            path,
            format,
            duration,
            progress: 0.,
        },
    ))
}

struct Frame {
    image: Raster,
    progress: f64,
}

pub(crate) struct Playback {
    pub index: usize,
    pub playing: bool,
    active: Arc<AtomicBool>,
    frames: mpsc::Receiver<Frame>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
    }
}

impl Clip {
    fn start(
        &self,
        index: usize,
        size: (u32, u32),
        progress: f64,
        playing: bool,
        wake: impl Fn() + Send + 'static,
    ) -> Playback {
        let active = Arc::new(AtomicBool::new(true));
        let running = Arc::clone(&active);
        let (send, frames) = mpsc::sync_channel(1);
        let (path, format, duration) =
            (self.path.clone(), self.format, self.duration);
        std::thread::spawn(move || {
            let current = || running.load(Ordering::Relaxed);
            let run = || -> Result<()> {
                let mut player = Player::open(&path, format)?;
                player.wait_ready(&current)?;
                if progress > 0. {
                    player.seek(progress * duration)?;
                    player.wait_ready(&current)?;
                }
                if playing {
                    player.command(&[c"cycle", c"pause"])?;
                }
                let mut first = true;
                while current() {
                    player.poll()?;
                    let ended = player.ended;
                    if !first && !ended && !player.updated() {
                        std::thread::sleep(Duration::from_millis(8));
                        continue;
                    }
                    first = false;
                    let image = player.frame(size.0, size.1)?;
                    let progress = if ended {
                        1.
                    } else {
                        (player.position / duration).clamp(0., 1.)
                    };
                    if send.send(Frame { image, progress }).is_err() {
                        break;
                    }
                    wake();
                    if !playing || ended {
                        break;
                    }
                }
                Ok(())
            };
            if let Err(err) = run()
                && current()
            {
                eprintln!("Cryptty: video playback failed: {err:#}");
            }
            drop(send);
            if current() {
                wake();
            }
        });
        Playback {
            index,
            playing,
            active,
            frames,
        }
    }
}

impl Layout {
    fn visible_video(&self, index: usize) -> usize {
        let pic = &self.pictures[index];
        if pic.clip.is_none() {
            return 0;
        }
        let bottom = (pic.top + pic.image.height as usize)
            .min(self.offset + self.height);
        bottom.saturating_sub(pic.top.max(self.offset))
            * pic.image.width as usize
    }

    pub(super) fn pause_hidden(&mut self) {
        if let Some(player) = &self.playback
            && self.visible_video(player.index) == 0
        {
            self.playback = None;
        }
    }

    fn hit(&self, x: usize, y: usize) -> Option<(usize, Option<f64>)> {
        let x = x.checked_sub(self.left)?;
        let y = y.checked_sub(self.top)?;
        if y >= self.height {
            return None;
        }
        self.pictures.iter().enumerate().find_map(|(i, p)| {
            p.clip.as_ref()?;
            let dy = (y + self.offset).checked_sub(p.top)?;
            let (w, h) = (p.image.width as usize, p.image.height as usize);
            if x >= w || dy >= h {
                return None;
            }
            let seek = (h - dy <= 12.min(h / 3)).then_some(x as f64 / w as f64);
            Some((i, seek))
        })
    }
}

impl Terminal {
    pub fn hover_video(
        &mut self,
        pointer: Option<(usize, usize)>,
    ) -> (bool, bool) {
        let Some(doc) = self.document.as_mut() else {
            return (false, false);
        };
        let hit = pointer.and_then(|(x, y)| doc.hit(x, y)).map(|(i, _)| i);
        let changed = doc.hover != hit;
        doc.hover = hit;
        (hit.is_some(), changed)
    }

    pub fn video_input(
        &mut self,
        pointer: Option<(usize, usize)>,
        wake: impl Fn() + Send + 'static,
    ) -> bool {
        let Some(doc) = self.document.as_mut() else {
            return false;
        };
        let (index, seek) = if let Some((x, y)) = pointer {
            let Some(hit) = doc.hit(x, y) else {
                return false;
            };
            hit
        } else if let Some(i) = doc.selected_video
            && doc.visible_video(i) > 0
        {
            (i, None)
        } else {
            let Some((i, _)) = doc
                .pictures
                .iter()
                .enumerate()
                .filter(|(i, _)| doc.visible_video(*i) > 0)
                .max_by_key(|(i, _)| {
                    (doc.visible_video(*i), std::cmp::Reverse(*i))
                })
            else {
                return false;
            };
            (i, None)
        };
        doc.selected_video = Some(index);
        let playing = doc
            .playback
            .as_ref()
            .is_some_and(|p| p.index == index && p.playing);
        doc.playback = None;
        if playing && seek.is_none() {
            return true;
        }
        let pic = &doc.pictures[index];
        let Some(clip) = &pic.clip else { return false };
        let position = seek.unwrap_or(if clip.progress >= 1. {
            0.
        } else {
            clip.progress
        });
        doc.playback = Some(clip.start(
            index,
            (pic.image.width, pic.image.height),
            position,
            playing || seek.is_none(),
            wake,
        ));
        true
    }

    pub fn receive_video(&mut self) -> bool {
        let Some(doc) = self.document.as_mut() else {
            return false;
        };
        let Some(player) = &doc.playback else {
            return false;
        };
        match player.frames.try_recv() {
            Ok(frame) => {
                let pic = &mut doc.pictures[player.index];
                pic.image = Arc::new(frame.image);
                if let Some(clip) = &mut pic.clip {
                    clip.progress = frame.progress;
                }
                if !player.playing || frame.progress >= 1. {
                    doc.playback = None;
                }
            }
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => doc.playback = None,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    #[ignore = "requires ffmpeg and libmpv 2"]
    fn muted_video_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local clip.mp4");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=320x180:r=15:d=3",
                    "-c:v",
                    "mpeg4",
                    "-threads",
                    "1",
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let (first, clip) =
            poster(path.clone(), c"mov", (160, 80), &|| true).unwrap();
        assert_eq!((first.width, first.height), (142, 80));
        assert!(first.rgba.chunks_exact(4).any(|p| p[0] > 120));
        assert!((clip.duration - 3.).abs() < 0.05);
        let mut source = Terminal::new(20, 5);
        source.working_directory = Some(dir.path().into());
        source.feed(b"@media(local clip.mp4)\r\n![](local clip.mp4)\r\nfooter");
        let pane = crate::tmux::PaneText {
            origin: crate::terminal::Position { row: 0, col: 0 },
            terminal: source.visible_snapshot(),
        };
        let mut view = crate::rendered_text::prepare(
            source,
            pane,
            &Default::default(),
            &|| true,
        )
        .unwrap()
        .unwrap();
        let doc = view.document.as_ref().unwrap();
        assert_eq!(doc.pictures.len(), 2);
        let frame = &doc.pictures[0].image;
        assert_eq!((frame.width, frame.height), (142, 80));
        assert!(!view.video_input(Some((161, 5)), || {}));
        let (tx, rx) = mpsc::channel();
        let wake = move || {
            let _ = tx.send(());
        };
        let progress = |t: &Terminal, i: usize| {
            t.document.as_ref().unwrap().pictures[i]
                .clip
                .as_ref()
                .unwrap()
                .progress
        };
        let wait = |view: &mut Terminal, i: usize, minimum: f64| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while progress(view, i) < minimum {
                rx.recv_timeout(
                    deadline
                        .saturating_duration_since(std::time::Instant::now()),
                )
                .unwrap();
                view.receive_video();
            }
        };
        assert!(view.video_input(None, wake.clone()));
        wait(&mut view, 0, 0.08);
        assert!(view.video_input(Some((10, 10)), wake.clone()));
        assert!(view.document.as_ref().unwrap().playback.is_none());
        assert!(view.scroll_preview(20));
        assert!(view.video_input(Some((71, 54)), wake.clone()));
        wait(&mut view, 0, 0.45);
        assert!((progress(&view, 0) - 0.5).abs() < 0.05);
        assert_ne!(
            first.rgba,
            view.document.as_ref().unwrap().pictures[0].image.rgba
        );
        assert!(view.video_input(None, wake.clone()));
        wait(&mut view, 0, 0.56);
        // Keep the selected clip even when more of the other one shows.
        assert!(view.scroll_preview(50));
        assert!(view.video_input(None, wake.clone()));
        assert!(view.document.as_ref().unwrap().playback.is_none());
        assert!(view.video_input(None, wake.clone()));
        assert_eq!(
            view.document
                .as_ref()
                .unwrap()
                .playback
                .as_ref()
                .unwrap()
                .index,
            0
        );
        assert!(view.scroll_preview(isize::MAX));
        assert!(view.document.as_ref().unwrap().playback.is_none());
        assert!(view.video_input(None, wake));
        wait(&mut view, 1, 0.08);
        assert_eq!(
            view.document
                .as_ref()
                .unwrap()
                .playback
                .as_ref()
                .unwrap()
                .index,
            1
        );
    }
}
