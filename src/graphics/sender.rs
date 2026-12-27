use std::ffi::OsString;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};

use super::{DIACRITICS, MAX_BYTES, Raster};

pub fn open_pane(paths: &[OsString]) -> Result<()> {
    ensure!(
        !paths.is_empty(),
        "Usage: cryptty image --pane FILE [FILE...]"
    );
    ensure!(
        std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()),
        "Image --pane requires a tmux session"
    );
    let pane = std::env::var_os("TMUX_PANE")
        .filter(|pane| !pane.is_empty())
        .context("TMUX_PANE is required to open an image preview")?;
    let paths = paths
        .iter()
        .map(|path| {
            std::fs::canonicalize(path)
                .with_context(|| format!("Open {}", Path::new(path).display()))
        })
        .collect::<Result<Vec<_>>>()?;
    let layout = Command::new("tmux")
        .args(["display-message", "-p", "-t"])
        .arg(&pane)
        .arg("#{window_layout}")
        .stdin(Stdio::null())
        .output()
        .context("Read tmux layout before image preview")?;
    ensure!(
        layout.status.success(),
        "Read tmux layout: {}",
        String::from_utf8_lossy(&layout.stderr).trim()
    );
    let layout = String::from_utf8(layout.stdout)?;
    let selected = Command::new("tmux")
        .args(["select-window", "-t"])
        .arg(&pane)
        .stdin(Stdio::null())
        .output()
        .context("Show tmux window for image preview")?;
    ensure!(
        selected.status.success(),
        "Show tmux window: {}",
        String::from_utf8_lossy(&selected.stderr).trim()
    );
    let output = Command::new("tmux")
        .args(["split-window", "-h", "-f", "-l", "35%", "-t"])
        .arg(&pane)
        .args(["-P", "-F", "#{pane_id}", "/bin/sh", "-c"])
        .arg(concat!(
            "source_pane=$1; layout=$2; shift 2; ",
            "tmux set -p -t \"$TMUX_PANE\" remain-on-exit off || exit; ",
            "CRYPTTY_IMAGE_PREVIEW=1 \"$@\"; ",
            "printf '\\nPress Enter to close preview.\\n'; ",
            "read -r reply; ",
            "tmux kill-pane -t \"$TMUX_PANE\" \\; ",
            "select-layout -t \"$source_pane\" \"$layout\""
        ))
        .arg("cryptty-preview")
        .arg(pane)
        .arg(layout.trim())
        .arg(std::env::current_exe()?)
        .args(["image", "--"])
        .args(paths)
        .stdin(Stdio::null())
        .output()
        .context("Open tmux image preview pane")?;
    ensure!(
        output.status.success(),
        "Open tmux image preview pane: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    println!(
        "Opened image preview in pane {}",
        String::from_utf8_lossy(&output.stdout).trim()
    );
    Ok(())
}

pub fn run(paths: &[OsString]) -> Result<()> {
    ensure!(!paths.is_empty(), "Usage: cryptty image FILE [FILE...]");
    let stdout = io::stdout();
    ensure!(stdout.is_terminal(), "Image output requires a terminal");
    let mut size: nix::libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe {
        nix::libc::ioctl(stdout.as_raw_fd(), nix::libc::TIOCGWINSZ, &mut size)
    };
    ensure!(
        result == 0 && size.ws_col > 1 && size.ws_row > 1,
        "Cannot determine terminal dimensions"
    );
    let cell = if size.ws_xpixel > 0 && size.ws_ypixel > 0 {
        (
            u32::from(size.ws_xpixel) / u32::from(size.ws_col),
            u32::from(size.ws_ypixel) / u32::from(size.ws_row),
        )
    } else {
        (8, 16)
    };
    let tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let mut out = stdout.lock();
    if tmux {
        enable_tmux_passthrough("on")?;
    }
    let depth = super::probe::detect(&mut out)?;
    if tmux
        && std::env::var_os("CRYPTTY_IMAGE_PREVIEW").as_deref()
            == Some(std::ffi::OsStr::new("1"))
    {
        // Preview output must pass through during tmux split redraws.
        enable_tmux_passthrough("all")?;
    }
    for (index, path) in paths.iter().enumerate() {
        let mut bytes = Vec::new();
        File::open(path)
            .with_context(|| format!("Open {}", Path::new(path).display()))?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        let format = image::guess_format(&bytes)?;
        let image = super::decode_file(&bytes, format)?;
        drop(bytes);
        let seed = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let id = ((seed as u32 ^ std::process::id() ^ index as u32) & 0xffffff)
            .max(1);
        let max_cols = u32::from(size.ws_col - 1).min(296);
        let max_rows = u32::from(size.ws_row - 1).min(296);
        let scale = (max_cols as f64 * f64::from(cell.0.max(1))
            / f64::from(image.width))
        .min(
            max_rows as f64 * f64::from(cell.1.max(1))
                / f64::from(image.height),
        )
        .min(1.0);
        let cols = (f64::from(image.width) * scale / f64::from(cell.0.max(1)))
            .ceil() as u32;
        let rows = (f64::from(image.height) * scale / f64::from(cell.1.max(1)))
            .ceil() as u32;
        let image = if scale < 1.0 {
            let rgba = image::RgbaImage::from_raw(
                image.width,
                image.height,
                image.rgba,
            )
            .context("Invalid image buffer")?;
            let resized = image::imageops::resize(
                &rgba,
                (f64::from(rgba.width()) * scale).ceil().max(1.0) as u32,
                (f64::from(rgba.height()) * scale).ceil().max(1.0) as u32,
                image::imageops::FilterType::Triangle,
            );
            Raster {
                width: resized.width(),
                height: resized.height(),
                rgba: resized.into_raw(),
            }
        } else {
            image
        };
        emit_depth(&mut out, &image, id, cols.max(1), rows.max(1), depth)?;
    }
    out.flush()?;
    Ok(())
}

fn enable_tmux_passthrough(mode: &str) -> Result<()> {
    let pane = std::env::var_os("TMUX_PANE")
        .filter(|pane| !pane.is_empty())
        .context("TMUX_PANE is required to enable image passthrough")?;
    let output = Command::new("tmux")
        .args(["set", "-p", "-t"])
        .arg(pane)
        .args(["allow-passthrough", mode])
        .stdin(Stdio::null())
        .output()
        .context("Enable tmux image passthrough for the current pane")?;
    ensure!(
        output.status.success(),
        "Enable tmux image passthrough for the current pane: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub fn emit(
    out: &mut impl Write,
    image: &Raster,
    id: u32,
    cols: u32,
    rows: u32,
    tmux: bool,
) -> io::Result<()> {
    emit_depth(out, image, id, cols, rows, usize::from(tmux))
}

// Observe the output size between writes without interrupting the encoder.
#[derive(Default)]
struct PngBuffer(std::cell::RefCell<Vec<u8>>);

impl Write for &PngBuffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn smaller_png(image: &Raster) -> io::Result<Option<Vec<u8>>> {
    let png = PngBuffer::default();
    let mut encoder = png::Encoder::new(&png, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header()?;
    let size = image.rgba.len().clamp(1024, 128 * 1024);
    let mut stream = writer.stream_writer_with_size(size)?;
    for part in image.rgba.chunks(size) {
        stream.write_all(part)?;
        if png.0.borrow().len() >= image.rgba.len() {
            return Ok(None);
        }
    }
    stream.finish()?;
    writer.finish()?;
    let bytes = png.0.into_inner();
    Ok((bytes.len() < image.rgba.len()).then_some(bytes))
}

fn emit_depth(
    out: &mut impl Write,
    image: &Raster,
    id: u32,
    cols: u32,
    rows: u32,
    depth: usize,
) -> io::Result<()> {
    let pixels = u64::from(image.width) * u64::from(image.height);
    if pixels == 0 || pixels.checked_mul(4) != Some(image.rgba.len() as u64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Inconsistent RGBA dimensions",
        ));
    }
    let png = smaller_png(image)?;
    let (format, payload) = match png.as_deref() {
        Some(bytes) => (100, bytes),
        None => (32, image.rgba.as_slice()),
    };
    // Three source bytes form four Base64 bytes. Only the final packet
    // can have padding.
    let chunks = payload.chunks(3072);
    let last = chunks.len().saturating_sub(1);
    let mut sequence = Vec::with_capacity(4096 + 128);
    let mut encoded = [0; 4096];
    for (index, chunk) in chunks.enumerate() {
        sequence.clear();
        let more = u8::from(index != last);
        if index == 0 {
            write!(
                sequence,
                "\x1b_Ga=T,U=1,q=2,f={format},s={},v={},\
                 i={id},c={cols},r={rows},m={more};",
                image.width, image.height
            )?;
        } else {
            write!(sequence, "\x1b_Gm={more};")?;
        }
        let n = STANDARD
            .encode_slice(chunk, &mut encoded)
            .map_err(io::Error::other)?;
        sequence.extend_from_slice(&encoded[..n]);
        sequence.extend_from_slice(b"\x1b\\");
        super::probe::write_sequence(out, &sequence, depth)?;
    }
    write!(
        out,
        "\r\x1b[38;2;{};{};{}m",
        id >> 16 & 255,
        id >> 8 & 255,
        id & 255
    )?;
    for row in 0..rows {
        for col in 0..cols {
            write!(
                out,
                "{}{}{}",
                super::MARKER,
                DIACRITICS[row as usize],
                DIACRITICS[col as usize]
            )?;
        }
        out.write_all(b"\r\n")?;
    }
    out.write_all(b"\x1b[39m")
}
