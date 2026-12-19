mod ssh;

use std::env;
use std::io::IsTerminal;
use std::path::Path;
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, ensure};
use cryptty_remote::{runtime, serve, wrapper_path};

const VERSION: &str = "1";

fn shell(dir: &Path, policy: &str) -> Result<u8> {
    let tty = env::var("SSH_TTY").context("Missing SSH_TTY")?;
    let root = env::current_exe()?.parent().unwrap().to_owned();
    let _cleanup = tempfile::Builder::new()
        .prefix(dir.file_name().unwrap())
        .rand_bytes(0)
        .tempdir_in(dir.parent().unwrap())?;
    std::fs::write(dir.join("tty"), tty)?;
    let status = Command::new(env::var_os("SHELL").context("Missing SHELL")?)
        .env("PATH", wrapper_path(&root)?)
        .env("CRYPTTY_REMOTE", "1")
        .env("CRYPTTY_SSH_INSTALL", policy)
        .arg("-l")
        .status();
    Ok(status?.code().unwrap_or(1) as u8)
}

fn main() -> Result<ExitCode> {
    let mut args = env::args_os();
    let program = args.next().unwrap();
    if Path::new(&program).file_name().unwrap() == "ssh" {
        let args: Vec<_> = args.collect();
        if std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && (env::var_os("CRYPTTY_REMOTE").is_some()
                || env::var("TERM_PROGRAM").as_deref() == Ok("cryptty"))
            && let Some(host) = ssh::interactive(&args)
        {
            match ssh::login(&args, host) {
                Ok(Some(code)) => return Ok(ExitCode::from(code)),
                Ok(None) => (),
                Err(e) => eprintln!("Cryptty SSH unavailable: {e:#}"),
            }
        }
        use std::os::unix::process::CommandExt;
        return Err(Command::new(ssh::SSH).args(args).exec().into());
    }
    match args.next().as_deref().and_then(|a| a.to_str()) {
        Some("version") => println!("{VERSION}"),
        Some(cmd @ ("shell" | "serve")) => {
            let id = args.next().context("Missing connection ID")?;
            let id = id.to_str().context("Invalid ID")?;
            ensure!(
                id.starts_with("mux")
                    && id.len() <= 32
                    && id.bytes().all(|b| b.is_ascii_alphanumeric()),
                "Invalid connection ID"
            );
            let dir = runtime()?.join(format!("in-{id}"));
            if cmd == "shell" {
                let policy = args.next().unwrap_or_default();
                let policy = if policy == "auto" { "auto" } else { "ask" };
                return Ok(ExitCode::from(shell(&dir, policy)?));
            }
            serve(&dir)?;
        }
        _ => anyhow::bail!("Use the ssh wrapper or cryptty-remote version"),
    }
    Ok(ExitCode::SUCCESS)
}
