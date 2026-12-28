//! Media transport over an OpenSSH command channel, independent of the PTY.
pub mod terminal;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use terminal::{Server, foreground, output, processes};

pub const LIMIT: usize = 64 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

pub fn runtime() -> Result<PathBuf> {
    // SAFETY: getuid has no arguments or preconditions.
    let uid = unsafe { libc::getuid() };
    let dir = PathBuf::from(format!("/tmp/cryptty-{uid}"));
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir) {
        ensure!(e.kind() == std::io::ErrorKind::AlreadyExists, e);
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "Expected a private Cryptty runtime directory"
    );
    Ok(dir)
}

pub fn wrapper_path(root: &Path) -> Result<std::ffi::OsString> {
    let path = std::env::var_os("PATH").context("Missing PATH")?;
    let bin = root.join("bin");
    Ok(std::env::join_paths(std::iter::once(bin.clone()).chain(
        std::env::split_paths(&path).filter(|p| p != &bin),
    ))?)
}

#[derive(Debug, PartialEq, Eq)]
struct Focus {
    tty: PathBuf,
    pid: u32,
    socket: Option<PathBuf>,
    pane: Option<Pane>,
}

#[derive(Debug, PartialEq, Eq)]
struct Pane {
    server: Server,
    id: String,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Pane {
    fn capture(&self) -> Result<Vec<u8>> {
        let capture = |flag| {
            output(self.server.command().args([
                "capture-pane",
                "-p",
                flag,
                "-t",
                &self.id,
            ]))
        };
        let physical = capture("-N")?;
        let logical = capture("-J")?;
        Ok(format!(
            "{} {} {} {}\n{physical}\0{logical}",
            self.x, self.y, self.width, self.height
        )
        .into_bytes())
    }
}

fn focus(tty: &Path) -> Result<Focus> {
    let mut tty = tty.to_owned();
    let mut pane: Option<Pane> = None;
    for _ in 0..8 {
        let text = processes(&tty)?;
        let jobs: Vec<_> = text.lines().filter_map(foreground).collect();
        if let Some(&(pid, _)) = jobs
            .iter()
            .find(|(_, name)| matches!(*name, "tmux" | "tmux: client"))
        {
            let server = Server::for_pid(pid);
            let format = concat!(
                "#{client_tty}\t#{pane_tty}\t#{pane_id}\t#{pane_left}\t#{pane_top}",
                "\t#{pane_width}\t#{pane_height}\t#{status}\t#{status-position}"
            );
            let clients =
                output(server.command().args(["list-clients", "-F", format]))?;
            let row = clients
                .lines()
                .find(|line| {
                    line.split_once('\t')
                        .is_some_and(|(t, _)| Path::new(t) == tty)
                })
                .context("Cannot identify focused tmux pane")?;
            let fields: Vec<_> = row.split('\t').collect();
            let [_, next, id, x, y, width, height, status, position] =
                fields.as_slice()
            else {
                bail!("Invalid pane metadata")
            };
            let top = match (*position, *status) {
                ("top", "on") => 1,
                ("top", "off") => 0,
                ("top", n) => n.parse::<usize>()?,
                _ => 0,
            };
            tty = PathBuf::from(next);
            pane = Some(Pane {
                server,
                id: id.to_string(),
                x: x.parse::<usize>()? + pane.as_ref().map_or(0, |p| p.x),
                y: y.parse::<usize>()? + top + pane.as_ref().map_or(0, |p| p.y),
                width: width.parse()?,
                height: height.parse()?,
            });
            continue;
        }
        let pid = jobs.first().context("No foreground process")?.0;
        for &(job, name) in &jobs {
            if matches!(name, "ssh" | "cryptty-remote") {
                let socket = runtime()?.join(format!("out-{job}"));
                if socket.exists() {
                    return Ok(Focus {
                        tty,
                        pid: job,
                        socket: Some(socket),
                        pane,
                    });
                }
            }
        }
        ensure!(
            !jobs.iter().any(|(_, name)| *name == "ssh"),
            "SSH media unavailable for this connection"
        );
        return Ok(Focus {
            tty,
            pid,
            socket: None,
            pane,
        });
    }
    bail!("Too many nested tmux clients")
}

fn timeout(socket: &UnixStream) -> Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    Ok(())
}

fn write_frame(out: &mut impl Write, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= LIMIT, "Media exceeds 64 MiB");
    out.write_all(&(data.len() as u32).to_be_bytes())?;
    out.write_all(data)?;
    Ok(())
}

fn read_frame(input: &mut impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    ensure!(len <= limit, "Oversized media frame");
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn request(
    socket: &Path,
    action: u8,
    target: &[u8],
    data: &[u8],
) -> Result<Vec<u8>> {
    let mut stream = UnixStream::connect(socket)?;
    timeout(&stream)?;
    stream.write_all(&[action])?;
    write_frame(&mut stream, target)?;
    write_frame(&mut stream, data)?;
    let mut status = [0];
    stream.read_exact(&mut status)?;
    ensure!(status == [0], "Remote media request failed");
    read_frame(
        &mut stream,
        match action {
            b'G' => LIMIT,
            b'C' => 4 * 1024 * 1024,
            _ => 4096,
        },
    )
}

#[derive(Debug, PartialEq, Eq)]
pub struct Connection {
    socket: PathBuf,
    target: Vec<u8>,
}

pub struct Endpoint(PathBuf);

impl Endpoint {
    pub fn current(tty: &Path) -> Result<Option<Self>> {
        Ok(focus(tty)?.socket.map(Self))
    }

    pub fn resolve(self) -> Result<Connection> {
        let target = request(&self.0, b'I', &[], &[])?;
        ensure!(!target.is_empty(), "Missing SSH session");
        Ok(Connection {
            socket: self.0,
            target,
        })
    }
}

impl Connection {
    pub fn is_local(tty: &Path) -> bool {
        focus(tty).is_ok_and(|focus| focus.socket.is_none())
    }

    pub fn current(tty: &Path) -> Result<Option<Self>> {
        Endpoint::current(tty)?.map(Endpoint::resolve).transpose()
    }

    pub fn pane_capture(&self) -> Result<Vec<String>> {
        if !self.target.contains(&b'@') {
            return Ok(Vec::new());
        }
        let data = request(&self.socket, b'C', &self.target, &[])?;
        let mut remaining = data.as_slice();
        let mut captures = Vec::new();
        while !remaining.is_empty() {
            ensure!(captures.len() < 16, "Too many nested panes");
            captures.push(String::from_utf8(read_frame(
                &mut remaining,
                4 * 1024 * 1024,
            )?)?);
        }
        Ok(captures)
    }

    pub fn download(&self, path: &str) -> Result<tempfile::NamedTempFile> {
        let data = request(&self.socket, b'G', &self.target, path.as_bytes())?;
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(&data)?;
        Ok(file)
    }

    pub fn upload(&self, png: &[u8]) -> Result<String> {
        let data = request(&self.socket, b'P', &self.target, png)?;
        let path = String::from_utf8(data)?;
        ensure!(
            path.starts_with("/tmp/cryptty-")
                && path.ends_with(".png")
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/.-_".contains(&b)),
            "Invalid remote paste path"
        );
        Ok(path)
    }
}

fn local_file(data: &[u8], pid: u32) -> Result<Vec<u8>> {
    let path = Path::new(std::str::from_utf8(data)?);
    let path = if path.is_absolute() {
        path.to_owned()
    } else if let Ok(rest) = path.strip_prefix("~") {
        std::env::home_dir().context("Missing home")?.join(rest)
    } else {
        fs::read_link(format!("/proc/{pid}/cwd"))?.join(path)
    };
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= LIMIT as u64,
        "Invalid media file"
    );
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn handle(stream: &mut impl Read, tty: &Path, dir: &Path) -> Result<Vec<u8>> {
    let mut action = [0];
    stream.read_exact(&mut action)?;
    let action = action[0];
    let target = read_frame(stream, 4096)?;
    let data = read_frame(stream, if action == b'P' { LIMIT } else { 4096 })?;
    let focus = focus(tty)?;
    let pane = focus.pane.as_ref().map_or("", |_| "@");
    let id = format!(
        "{pane}{}:{}:{};",
        dir.display(),
        focus.tty.display(),
        focus.pid
    );
    if action == b'I' {
        let mut result = id.into_bytes();
        if let Some(socket) = focus.socket {
            result.extend(request(&socket, action, &[], &[])?);
        }
        return Ok(result);
    }
    let rest = target
        .strip_prefix(id.as_bytes())
        .context("SSH focus changed")?;
    if action == b'C' {
        let mut result = Vec::new();
        if let Some(pane) = focus.pane {
            write_frame(&mut result, &pane.capture()?)?;
        }
        if let Some(socket) = focus.socket {
            result.extend(request(&socket, action, rest, &[])?);
        }
        return Ok(result);
    }
    if let Some(socket) = focus.socket {
        return request(&socket, action, rest, &data);
    }
    ensure!(rest.is_empty(), "SSH connection closed");
    match action {
        b'G' => local_file(&data, focus.pid),
        b'P' => {
            ensure!(data.starts_with(b"\x89PNG\r\n\x1a\n"), "Expected PNG");
            let mut file =
                tempfile::Builder::new().suffix(".png").tempfile_in(dir)?;
            file.write_all(&data)?;
            let (_, path) = file.keep()?;
            Ok(path.as_os_str().as_encoded_bytes().to_vec())
        }
        _ => bail!("Unknown media request"),
    }
}

pub fn serve(dir: &Path) -> Result<()> {
    let tty = fs::read_to_string(dir.join("tty"))?;
    let mut out = std::io::stdout().lock();
    match handle(&mut std::io::stdin().lock(), Path::new(&tty), dir) {
        Ok(bytes) => {
            out.write_all(&[0])?;
            write_frame(&mut out, &bytes)
        }
        Err(_) => Ok(out.write_all(&[1])?),
    }
}
