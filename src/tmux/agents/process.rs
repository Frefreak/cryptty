use std::collections::HashMap;
use std::path::Path;

use super::Pane;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Process {
    pub pid: u32,
    pub name: String,
}

#[cfg(target_os = "linux")]
pub(super) fn foreground(
    panes: &[Pane],
) -> anyhow::Result<HashMap<u32, Process>> {
    Ok(panes
        .iter()
        .filter(|p| !p.tty.is_empty())
        .filter_map(|pane| Some((pane.pid, job(pane.pid)?)))
        .collect())
}

#[cfg(target_os = "linux")]
fn job(pid: u32) -> Option<Process> {
    use std::io::Read;

    // pane_pid may be the shell. tpgid identifies its foreground job.
    let pid = group(pid)?;
    let name = comm(pid)?;
    let name = match name.as_str() {
        "agentdeck" | "node" | "bun" => {
            let mut argv = Vec::new();
            std::fs::File::open(format!("/proc/{pid}/cmdline"))
                .ok()?
                .take(4096)
                .read_to_end(&mut argv)
                .ok()?;
            wrapped(&name, argv.split(|b| *b == 0).nth(1)?)?
        }
        _ => name,
    };
    Some(Process { pid, name })
}

#[cfg(not(target_os = "linux"))]
pub(super) fn foreground(
    panes: &[Pane],
) -> anyhow::Result<HashMap<u32, Process>> {
    use std::process::{Command, Stdio};

    let devices = panes.iter().map(|p| p.tty).collect::<Vec<_>>().join(",");
    if devices.is_empty() {
        return Ok(HashMap::new());
    }
    let mut command = Command::new("/bin/ps");
    command
        .args(["-ww", "-t", &devices, "-o", "tty=,stat=,pid=,comm=,args="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let text = super::super::client::output(&mut command)?;
    let jobs: HashMap<_, _> = text.lines().filter_map(ps_job).collect();
    Ok(panes
        .iter()
        .filter_map(|pane| {
            let tty = pane.tty.strip_prefix("tty").unwrap_or(pane.tty);
            Some((pane.pid, jobs.get(tty)?.clone()))
        })
        .collect())
}

#[cfg(any(not(target_os = "linux"), test))]
fn ps_job(line: &str) -> Option<(&str, Process)> {
    let mut fields = line.split_ascii_whitespace();
    let device = fields.next()?;
    let tty = device.strip_prefix("tty").unwrap_or(device);
    if !fields.next()?.contains('+') {
        return None;
    }
    let pid = fields.next()?.parse().ok()?;
    let name = Path::new(fields.next()?).file_name()?.to_str()?;
    let name = match name {
        "agentdeck" | "node" | "bun" => {
            wrapped(name, fields.nth(1)?.as_bytes())?
        }
        _ => name.into(),
    };
    Some((tty, Process { pid, name }))
}

#[cfg(target_os = "linux")]
fn group(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_ascii_whitespace().nth(5)?.parse().ok()
}

#[cfg(target_os = "linux")]
fn comm(pid: u32) -> Option<String> {
    let path = format!("/proc/{pid}/comm");
    Some(std::fs::read_to_string(path).ok()?.trim_end().to_owned())
}

#[cfg(target_os = "linux")]
pub(super) fn in_tmux(child: u32) -> bool {
    matches!(
        group(child).and_then(comm).as_deref(),
        Some("tmux" | "tmux: client")
    )
}

fn wrapped(program: &str, arg: &[u8]) -> Option<String> {
    let arg = std::str::from_utf8(arg).ok()?;
    let name = match program {
        "agentdeck" => arg,
        "node" | "bun" => {
            let file = Path::new(arg).file_name()?.to_str()?;
            file.strip_suffix(".js").unwrap_or(file)
        }
        _ => return None,
    };
    Some(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_frontend_without_including_arguments() {
        assert_eq!(wrapped("agentdeck", b"codex").as_deref(), Some("codex"));
        assert_eq!(
            wrapped("node", b"/path/claude.js").as_deref(),
            Some("claude")
        );
        assert_eq!(wrapped("bun", b"./agy").as_deref(), Some("agy"));
        assert_eq!(wrapped("fish", b"codex"), None);
        let row = "ttys003 S+ 42 /bin/agentdeck agentdeck codex --resume";
        let (tty, job) = ps_job(row).unwrap();
        assert_eq!((tty, job.pid, job.name.as_str()), ("s003", 42, "codex"));
        assert!(ps_job("ttys003 Ss 45 fish fish").is_none());
    }
}
