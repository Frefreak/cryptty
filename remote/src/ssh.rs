use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use cryptty_remote::runtime;

pub const SSH: &str = "/usr/bin/ssh";

// Only handle ordinary interactive logins. Preserve forwarding, commands,
// subsystems and options that control multiplexing for native OpenSSH.
pub fn interactive(args: &[OsString]) -> Option<&OsStr> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let s = arg.to_str()?;
        if !s.starts_with('-') {
            return (args.len() == 0 && !s.is_empty()).then_some(arg);
        }
        let mut flags = s[1..].chars();
        while let Some(flag) = flags.next() {
            match flag {
                '4' | '6' | 'a' | 'A' | 'C' | 'q' | 't' | 'x' | 'X' | 'Y' => (),
                'p' | 'l' | 'i' | 'F' | 'J' | 'b' | 'o' => {
                    let value = if flags.as_str().is_empty() {
                        args.next()?.to_str()?
                    } else {
                        flags.as_str()
                    };
                    if flag == 'o' {
                        let name = value
                            .split(['=', ' '])
                            .next()?
                            .to_ascii_lowercase();
                        if !matches!(
                            name.as_str(),
                            "port"
                                | "user"
                                | "identityfile"
                                | "identitiesonly"
                                | "proxyjump"
                                | "connecttimeout"
                                | "stricthostkeychecking"
                                | "userknownhostsfile"
                        ) {
                            return None;
                        }
                    }
                    break;
                }
                _ => return None,
            }
        }
    }
    None
}

struct Master<'a> {
    args: &'a [OsString],
    dir: tempfile::TempDir,
}

impl Master<'_> {
    fn ssh(&self, options: &[&str]) -> Command {
        let mut cmd = Command::new(SSH);
        cmd.arg("-S")
            .arg(self.dir.path().join("mux"))
            .args(&self.args[..self.args.len() - 1])
            .args(options)
            .arg(self.args.last().unwrap());
        cmd
    }

    fn install(&self, arch: &str) -> Result<()> {
        let exe = env::current_exe()?;
        let base = exe.parent().unwrap();
        let mut tar = Command::new("tar")
            .current_dir(base)
            .args(["-cf", "-", "aarch64", "x86_64"])
            .stdout(Stdio::piped())
            .spawn()?;
        let script = format!(
            r#"sh -c 'set -eu
umask 077
base="$HOME/.local/lib/cryptty"
mkdir -p "$base/bin"
dir=$(mktemp -d "$base/stage.XXXXXXXX")
trap "rm -rf \"\$dir\"" EXIT
tar -xf - -C "$dir"
chmod 755 "$dir/aarch64" "$dir/x86_64"
ln -s ../cryptty-remote "$dir/ssh"
ln -s {arch} "$dir/cryptty-remote"
mv -f "$dir/aarch64" "$dir/x86_64" "$base/"
mv -f "$dir/cryptty-remote" "$base/cryptty-remote"
mv -f "$dir/ssh" "$base/bin/ssh"
"$base/cryptty-remote" version'"#
        );
        let install = self
            .ssh(&["-T"])
            .arg(script)
            .stdin(tar.stdout.take().unwrap())
            .output();
        let tar_status = tar.wait()?;
        let out = install?;
        ensure!(
            tar_status.success()
                && out.status.success()
                && out.stdout.trim_ascii() == crate::VERSION.as_bytes(),
            "Remote installation failed"
        );
        Ok(())
    }
}

impl Drop for Master<'_> {
    fn drop(&mut self) {
        let _ = self.ssh(&["-O", "exit"]).output();
    }
}

fn native_session(config: &str) -> bool {
    config.lines().any(|line| match line.split_once(' ') {
        Some(("remotecommand", value)) => value != "none",
        Some(("sessiontype", value)) => value != "default",
        Some(("requesttty", "false" | "no")) => true,
        Some(("stdinnull" | "forkafterauthentication", "yes")) => true,
        Some(("localforward" | "remoteforward" | "dynamicforward", _)) => true,
        _ => false,
    })
}

fn decision_file(args: &[OsString]) -> Result<Option<PathBuf>> {
    let out = Command::new(SSH).arg("-G").args(args).output()?;
    ensure!(out.status.success(), "Cannot resolve SSH destination");
    let text = String::from_utf8(out.stdout)?;
    if native_session(&text) {
        return Ok(None);
    }
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .context("Missing SSH destination")
    };
    let name = format!(
        "{}@{}-{}",
        field("user ")?,
        field("hostname ")?,
        field("port ")?
    );
    ensure!(
        !name.contains('/') && !name.chars().any(char::is_control),
        "Invalid SSH destination"
    );
    Ok(Some(
        env::home_dir()
            .context("Missing HOME")?
            .join(".local/state/cryptty/hosts")
            .join(name),
    ))
}

fn approve(file: &Path, host: &OsStr) -> Result<bool> {
    eprint!(
        "Cryptty: install or update the remote helper on {:?} and \
             remember this choice? [y/N] ",
        host
    );
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let yes = matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    let parent = file.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(if yes { b"auto" } else { b"never" })?;
    tmp.persist(file)?;
    Ok(yes)
}

const PROBE: &str = r#"sh -c 'test "$(uname -s)" = Linux || exit 1
printf "cryptty %s " "$(uname -m)"
helper="$HOME/.local/lib/cryptty/cryptty-remote"
if test -x "$helper"; then "$helper" version; else echo missing; fi'"#;

pub fn login(args: &[OsString], host: &OsStr) -> Result<Option<u8>> {
    let policy =
        env::var("CRYPTTY_SSH_INSTALL").unwrap_or_else(|_| "ask".into());
    if policy == "never" {
        return Ok(None);
    }
    let Some(file) = decision_file(args)? else {
        return Ok(None);
    };
    let saved = fs::read_to_string(&file).unwrap_or_default();
    if policy != "auto" && saved == "never" {
        return Ok(None);
    }
    let nested = if policy == "auto" { "auto" } else { "ask" };
    let master = Master {
        args,
        dir: tempfile::Builder::new()
            .prefix("mux")
            .tempdir_in(runtime()?)?,
    };
    let probe = master
        .ssh(&["-M", "-oControlPersist=60", "-T"])
        .arg(PROBE)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?
        .wait_with_output()?;
    if probe.status.code() == Some(255) {
        return Ok(Some(255));
    }
    let report = std::str::from_utf8(&probe.stdout)?;
    let fields: Vec<_> = report
        .lines()
        .last()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    let ["cryptty", arch @ ("aarch64" | "x86_64"), version] = fields.as_slice()
    else {
        return Ok(None);
    };
    if *version != crate::VERSION {
        if *version != "missing"
            && version.parse::<u32>()? > crate::VERSION.parse()?
        {
            return Ok(None);
        }
        if policy != "auto" && saved != "auto" && !approve(&file, host)? {
            return Ok(None);
        }
        master.install(arch)?;
    }
    let id = master.dir.path().file_name().unwrap().to_str().unwrap();
    let link = runtime()?.join(format!("out-{}", std::process::id()));
    let listener = UnixListener::bind(&link)?;
    let mut data = master.ssh(&["-T", "-oBatchMode=yes"]);
    data.arg(format!(
        "exec \"$HOME/.local/lib/cryptty/cryptty-remote\" serve {id}"
    ));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Ok(input) = stream.try_clone() else {
                continue;
            };
            let _ = data
                .stdin(OwnedFd::from(input))
                .stdout(OwnedFd::from(stream))
                .stderr(Stdio::null())
                .status();
            data.stdin(Stdio::null()).stdout(Stdio::null());
        }
    });
    let command = format!(
        "exec \"$HOME/.local/lib/cryptty/cryptty-remote\" shell {id} {nested}"
    );
    let status = master.ssh(&["-tt"]).arg(command).status();
    let _ = fs::remove_file(link);
    Ok(Some(status?.code().unwrap_or(1) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_commands_and_forwarding_bypass_the_wrapper() {
        for option in [
            "remotecommand tmux attach",
            "sessiontype none",
            "stdinnull yes",
            "requesttty false",
            "localforward 1 2",
        ] {
            assert!(native_session(option));
        }
        assert!(!native_session(
            "sessiontype default\nrequesttty auto\nstdinnull no"
        ));
    }

    #[test]
    fn only_interactive_destinations() {
        for s in ["dev", "-p 22 dev", "-J bastion user@dev", "-Ai/id dev"] {
            let args: Vec<_> =
                s.split_whitespace().map(OsString::from).collect();
            assert_eq!(
                interactive(&args),
                Some(args.last().unwrap().as_os_str())
            );
        }
        for s in [
            "-N -L 5000:x:5 dev",
            "dev ls",
            "-T git",
            "-O check dev",
            "-oControlPath=auto dev",
            "-s dev sftp",
            "-W x:22 host",
        ] {
            let args: Vec<_> =
                s.split_whitespace().map(OsString::from).collect();
            assert!(interactive(&args).is_none());
        }
    }
}
