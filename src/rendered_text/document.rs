use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, ensure};
use image::{RgbaImage, imageops};

use super::{Format, Options, Style, video};
use crate::graphics::{MAX_BYTES, Raster, decode_file};
use crate::terminal::{Content, Row, Terminal};
use crate::tmux::PaneText;

pub(crate) struct Picture {
    pub top: usize,
    pub image: Arc<Raster>,
    pub clip: Option<video::Clip>,
}

/// Positions are in pixels relative to the terminal grid, before padding.
pub(crate) struct Layout {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
    pub rows: Vec<Option<usize>>,
    pub pictures: Vec<Picture>,
    pub playback: Option<video::Playback>,
    pub selected_video: Option<usize>,
    pub hover: Option<usize>,
    pub offset: usize,
    pub limit: usize,
}

impl Terminal {
    pub fn scroll_preview(&mut self, pixels: isize) -> bool {
        let Some(layout) = self.document.as_mut() else {
            return false;
        };
        let old = layout.offset;
        layout.offset = old.saturating_add_signed(pixels).min(layout.limit);
        if old == layout.offset {
            return false;
        }
        layout.pause_hidden();
        true
    }

    pub fn preview_height(&self) -> usize {
        self.document.as_ref().map_or(0, |layout| layout.height)
    }
}

pub fn prepare(
    screen: Terminal,
    pane: PaneText,
    options: &Options,
    current: &impl Fn() -> bool,
) -> Result<Option<Terminal>> {
    prepare_with_remote(screen, pane, options, current, None)
}

pub fn prepare_with_remote(
    mut screen: Terminal,
    pane: PaneText,
    options: &Options,
    current: &impl Fn() -> bool,
    remote: Option<&cryptty_remote::Connection>,
) -> Result<Option<Terminal>> {
    let style = Style {
        cell: screen.cell_pixels,
        foreground: screen.colors(Default::default()).0,
    };
    if options
        .enabled
        .iter()
        .any(|f| matches!(f, Format::Image | Format::Video))
    {
        let mut warning = None;
        screen.document =
            layout(&pane, &screen, options, current, remote, &mut warning)
                .map(Box::new);
        screen.preview_warning = warning;
    }
    match super::render(&pane, options, style, current) {
        Ok(blocks) => screen.rendered_blocks = blocks,
        Err(error) if screen.document.is_none() => return Err(error),
        Err(_) => (),
    }
    if screen.document.is_none() && screen.rendered_blocks.is_empty() {
        if let Some(message) = screen.preview_warning {
            anyhow::bail!(message);
        }
        return Ok(None);
    }
    screen.preview_pane = Some((pane.origin, pane.terminal.cols()));
    screen.cursor_visible = false;
    Ok(Some(screen))
}

pub(crate) fn reference(line: &str) -> Option<&str> {
    let line = line.trim().strip_suffix(')')?;
    let path = if let Some(path) = line.strip_prefix("@media(") {
        path
    } else {
        let (alt, path) = line.strip_prefix("![")?.split_once("](")?;
        if alt.contains(']') || path.contains("](") {
            return None;
        }
        path
    };
    if path.contains("://") || path.trim().is_empty() {
        return None;
    }
    let mut depth = 0usize;
    for c in path.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ => (),
        }
    }
    (depth == 0).then_some(path)
}

pub(super) fn fit(w: f64, h: f64, bounds: (usize, usize)) -> (u32, u32) {
    let scale = (bounds.0 as f64 / w).min(bounds.1 as f64 / h).min(1.);
    let pixels = |n: f64| (n * scale).round().max(1.) as u32;
    (pixels(w), pixels(h))
}

fn load(
    path: &str,
    cwd: Option<&Path>,
    remote: Option<&cryptty_remote::Connection>,
    bounds: (usize, usize),
    budget: usize,
    options: &Options,
    current: &impl Fn() -> bool,
) -> Result<(Raster, Option<video::Clip>)> {
    ensure!(budget > 0, "Preview memory limit reached");
    let format = video::format(Path::new(path));
    let kind = if format.is_some() {
        Format::Video
    } else {
        Format::Image
    };
    ensure!(
        options.enabled.contains(&kind),
        "{kind:?} disabled in rendered_text.enabled"
    );
    let download = remote.map(|conn| conn.download(path)).transpose()?;
    let path = Path::new(path);
    let path = if let Some(file) = &download {
        file.path().to_owned()
    } else if path.is_absolute() {
        path.to_owned()
    } else if let Ok(rest) = path.strip_prefix("~") {
        std::env::home_dir()
            .ok_or_else(|| anyhow::anyhow!("No home"))?
            .join(rest)
    } else {
        cwd.filter(|p| p.is_absolute())
            .ok_or_else(|| anyhow::anyhow!("No working directory"))?
            .join(path)
    };
    let (image, clip) = if let Some(format) = format {
        let (image, mut clip) = video::poster(path, format, bounds, current)?;
        clip.download = download;
        (image, Some(clip))
    } else {
        (load_image(&path, bounds)?, None)
    };
    ensure!(image.rgba.len() <= budget, "Preview memory limit reached");
    Ok((image, clip))
}

fn load_image(path: &Path, bounds: (usize, usize)) -> Result<Raster> {
    let file = File::options()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Expected a regular image file");
    ensure!(meta.len() <= MAX_BYTES as u64, "Image file exceeds 64 MiB");
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let image = decode_file(&bytes, image::guess_format(&bytes)?)?;
    let (width, height) = fit(image.width.into(), image.height.into(), bounds);
    if (width, height) == (image.width, image.height) {
        return Ok(image);
    }
    let pixels =
        RgbaImage::from_raw(image.width, image.height, image.rgba).unwrap();
    let resized = imageops::resize(&pixels, width, height, imageops::Triangle);
    Ok(Raster {
        width: resized.width(),
        height: resized.height(),
        rgba: resized.into_raw(),
    })
}

fn blank_row(row: &Row) -> bool {
    row.iter().all(|cell| {
        !cell.style().hidden
            && matches!(&cell.content, Content::Text { text }
                if text.chars().all(|c| c == ' '))
    })
}

fn layout(
    pane: &PaneText,
    screen: &Terminal,
    options: &Options,
    current: &impl Fn() -> bool,
    remote: Option<&cryptty_remote::Connection>,
    warning: &mut Option<String>,
) -> Option<Layout> {
    let cell = screen.cell_pixels;
    let (cw, ch) = (cell.0 as usize, cell.1 as usize);
    let terminal = &pane.terminal;
    let width = terminal.cols() * cw;
    let height = terminal.rows.len() * ch;
    let left = pane.origin.col * cw;
    let top = pane.origin.row * ch;
    let mut rows = vec![None; terminal.rows.len()];
    let mut pictures = Vec::new();
    let mut line = String::new();
    let mut start = 0;
    let mut y = 0;
    let mut bottom = 0;
    let mut budget = 2 * MAX_BYTES;
    for (end, row) in terminal.rows.iter().enumerate() {
        if !current() {
            return None;
        }
        for cell in row.iter().take(row.wrapped.unwrap_or(row.len())) {
            if let Content::Text { text } = &cell.content {
                if cell.style().hidden {
                    line.push('\0');
                } else {
                    line.extend(text.chars());
                }
            }
        }
        // Full-screen apps can leave tmux wrap flags across blank rows.
        // Keep those separators in the layout, even between joined lines.
        if row.wrapped.is_some()
            && !blank_row(row)
            && terminal
                .rows
                .get(end + 1)
                .is_some_and(|next| !blank_row(next))
        {
            continue;
        }
        let media = reference(&line)
            .filter(|path| !path.contains('\0'))
            .and_then(|path| {
                load(
                    path,
                    terminal.working_directory.as_deref(),
                    remote,
                    (width, height),
                    budget,
                    options,
                    current,
                )
                .inspect_err(|error| {
                    warning
                        .get_or_insert_with(|| format!("{error:#} ({path})"));
                })
                .ok()
            });
        if let Some((image, clip)) = media {
            budget -= image.rgba.len();
            let h = image.height as usize;
            let slot = h.max(ch);
            pictures.push(Picture {
                top: y + (slot - h) / 2,
                image: Arc::new(image),
                clip,
            });
            y += slot;
            bottom = y;
        } else {
            for target in &mut rows[start..=end] {
                *target = Some(y);
                y += ch;
            }
            if !line.trim().is_empty() {
                bottom = y;
            }
        }
        start = end + 1;
        line.clear();
    }
    if pictures.is_empty() {
        return None;
    }
    for placement in &screen.graphics.positioned {
        let Some(image) = screen.graphics.images.get(&placement.image) else {
            continue;
        };
        let [x, y, right, end] = placement.bounds(image, cell);
        if x >= (left + width) as f32 || right <= left as f32 {
            continue;
        }
        for (i, dest) in rows.iter().enumerate() {
            let source = top + i * ch;
            if let Some(dest) = dest
                && y < (source + ch) as f32
                && end > source as f32
            {
                bottom = bottom.max(dest + ch);
            }
        }
    }
    Some(Layout {
        left,
        top,
        width,
        height,
        rows,
        pictures,
        playback: None,
        selected_video: None,
        hover: None,
        offset: 0,
        limit: bottom.saturating_sub(height),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Position;

    fn preview(t: &Terminal) -> Option<Terminal> {
        let pane = PaneText {
            origin: Position { row: 0, col: 0 },
            terminal: t.visible_snapshot(),
        };
        prepare(t.visible_snapshot(), pane, &Options::default(), &|| true)
            .unwrap()
    }

    #[test]
    fn requires_one_complete_reference_on_its_own_line() {
        assert_eq!(reference("  ![plot](a (1).png) "), Some("a (1).png"));
        assert_eq!(reference("  @media(a (1).png) "), Some("a (1).png"));
        for line in [
            "@media()",
            "@media(  )",
            "see @media(a.png)",
            "@media(a.png) more",
            "@media(a.png) @media(b.png)",
            "@media(a (1.png)",
            "@media(https://example.com/clip.mp4)",
            "/tmp/plot.png",
            "see ![](a)",
            "![](a) text",
            "![](a) ![](b)",
            "![](https://example.com/a.png)",
            "![a](a)other)",
            "![]()",
            "![plot](a.png",
        ] {
            assert_eq!(reference(line), None, "{line}");
        }
        let mut screen = Terminal::new(60, 3);
        screen.feed(b"ordinary text");
        assert!(preview(&screen).is_none());
    }

    #[test]
    fn media_errors_survive_with_or_without_a_valid_preview() {
        let dir = tempfile::tempdir().unwrap();
        let mut screen = Terminal::new(40, 4);
        screen.working_directory = Some(dir.path().into());
        screen.feed(b"@media(missing.png)");
        let pane = PaneText {
            origin: Position { row: 0, col: 0 },
            terminal: screen.visible_snapshot(),
        };
        let error = prepare(
            screen.visible_snapshot(),
            pane,
            &Options::default(),
            &|| true,
        )
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("missing.png"));
        assert!(error.contains("No such file"));
        image::RgbaImage::new(10, 10)
            .save(dir.path().join("ok.png"))
            .unwrap();
        screen.feed(b"\r\n@media(ok.png)");
        let frozen = preview(&screen).unwrap();
        assert_eq!(frozen.preview_warning.as_deref(), Some(error.as_str()));
        assert_eq!(frozen.document.unwrap().pictures[0].image.width, 10);
    }

    #[test]
    fn frozen_math_retains_positions_after_live_output() {
        let mut screen = Terminal::new(40, 4);
        screen.feed(br"alpha \(x^2\) omega");
        let frozen = preview(&screen).unwrap();
        assert_eq!(screen.rows, frozen.rows);
        assert_eq!(frozen.rendered_blocks.len(), 1);
        assert!(frozen.document.is_none());
        assert_eq!(frozen.preview_pane.unwrap().1, 40);
        screen.feed(b"\x1b[2J");
        assert_ne!(screen.rows, frozen.rows);
        assert_eq!(frozen.rendered_blocks[0].origin.col, 6);
    }

    #[test]
    fn blank_rows_separate_media_even_when_tmux_joins_them() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["dark.png", "light.png"] {
            image::RgbaImage::new(20, 160)
                .save(dir.path().join(name))
                .unwrap();
        }
        let mut screen = Terminal::new(24, 7);
        screen.working_directory = Some(dir.path().into());
        for line in [
            " @media(dark.png)",
            "",
            "Light theme",
            "",
            " @media(light.png)",
            "",
            "Footer",
        ] {
            screen.feed(format!("{line:24}").as_bytes());
        }
        let mut frozen = preview(&screen).unwrap();
        assert!(frozen.scroll_preview(isize::MAX));
        let layout = frozen.document.unwrap();
        assert_eq!(layout.pictures.len(), 2);
        assert_eq!(layout.rows[0], None);
        assert_eq!(layout.rows[2], Some(128));
        assert_eq!(layout.rows[4], None);
        assert_eq!(layout.rows[6], Some(288));
        assert_eq!(layout.offset, 304 - layout.height);
    }

    #[test]
    fn wrapped_images_fit_without_changing_source_or_trailing_blank_space() {
        let directory = tempfile::tempdir().unwrap();
        image::RgbaImage::new(160, 400)
            .save(directory.path().join("图 1.png"))
            .unwrap();
        let mut screen = Terminal::new(10, 8);
        screen.working_directory = Some(directory.path().into());
        screen
            .feed("![example](图 1.png)\r\n@media(图 1.png)\r\nend".as_bytes());
        let mut frozen = preview(&screen).unwrap();
        let layout = frozen.document.as_ref().unwrap();
        assert_eq!(layout.pictures.len(), 2);
        assert_eq!(layout.pictures[0].image.width, 51);
        assert_eq!(layout.pictures[1].top, 128);
        assert_eq!(layout.limit, 256 + 16 - 128);
        assert_eq!(layout.rows[4], Some(256));
        assert!(frozen.scroll_preview(7));
        assert!(frozen.scroll_preview(isize::MAX));
        assert!(!frozen.scroll_preview(1));
        assert!(frozen.scroll_preview(isize::MIN));
        assert!(!frozen.scroll_preview(-1));
        assert_eq!(screen.rows, frozen.rows);
    }
}
