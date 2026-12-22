//! The CLI's own background service: a systemd user unit that runs `sharezone-cli daemon`.
//! It manages only this unit, never the ShareZone server.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::{Config, Paths, UNIT};

/// `(enabled at login, running)`, as systemd words them. "unknown" where systemd isn't asked.
pub fn state(paths: &Paths) -> (String, String) {
    if paths.test {
        return ("test mode".into(), "test mode".into());
    }
    let enabled = ctl(paths, &["is-enabled", UNIT]).map(|(_, t)| t).unwrap_or_else(|_| "unknown".into());
    let active = ctl(paths, &["is-active", UNIT]).map(|(_, t)| t).unwrap_or_else(|_| "unknown".into());
    (enabled, active)
}

/// Run `systemctl --user ...`. Returns success and the output (stdout, then stderr).
fn ctl(paths: &Paths, args: &[&str]) -> Result<(bool, String)> {
    if paths.test {
        return Ok((true, "test mode: systemctl not called".into()));
    }
    let out = Command::new("systemctl").arg("--user").args(args).output().context("running systemctl")?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok((out.status.success(), text))
}

fn unit_text(exe: &Path, test_home: Option<&str>) -> String {
    let mut s = format!(
        "[Unit]\nDescription=ShareZone device (sharezone-cli)\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart=\"{}\" daemon\nRestart=on-failure\nRestartSec=15\n",
        exe.display()
    );
    if let Some(home) = test_home {
        s.push_str(&format!("Environment=SHAREZONE_CLI_HOME={home}\n"));
    }
    s.push_str("\n[Install]\nWantedBy=default.target\n");
    s
}

/// Write the unit, then enable and start it.
pub fn install(paths: &Paths, cfg: &Config) -> Result<Vec<String>> {
    if cfg.username.is_none() {
        bail!("sign in first (sharezone-cli login)");
    }
    let exe = std::env::current_exe()?;
    let test_home = if paths.test { std::env::var("SHAREZONE_CLI_HOME").ok() } else { None };
    std::fs::create_dir_all(&paths.systemd_dir)?;
    std::fs::write(paths.unit_file(), unit_text(&exe, test_home.as_deref()))?;
    let mut lines = vec![format!("wrote {}", paths.unit_file().display())];
    let (ok, out) = ctl(paths, &["daemon-reload"])?;
    if !ok {
        bail!("systemctl daemon-reload failed: {out}");
    }
    let (ok, out) = ctl(paths, &["enable", "--now", UNIT])?;
    if !ok {
        bail!("starting the service failed: {out}");
    }
    lines.push("enabled and started".into());
    if !paths.test && !linger_on() {
        lines.push("It stops when you log out. To keep it running without a login: loginctl enable-linger $USER".into());
    }
    Ok(lines)
}

pub fn uninstall(paths: &Paths) -> Result<Vec<String>> {
    let _ = ctl(paths, &["disable", "--now", UNIT]);
    let _ = std::fs::remove_file(paths.unit_file());
    let _ = ctl(paths, &["daemon-reload"]);
    Ok(vec!["stopped, disabled and removed the service".into()])
}

/// start | stop | restart
pub fn control(paths: &Paths, verb: &str) -> Result<Vec<String>> {
    let (ok, out) = ctl(paths, &[verb, UNIT])?;
    if !ok {
        bail!("{verb} failed: {out}");
    }
    Ok(vec![format!("{verb}: done")])
}

pub fn logs(paths: &Paths) -> Result<Vec<String>> {
    if paths.test {
        return Ok(vec!["no logs in test mode".into()]);
    }
    let out = Command::new("journalctl").args(["--user", "-u", UNIT, "-n", "60", "--no-pager"]).output().context("running journalctl")?;
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
}

fn linger_on() -> bool {
    let user = std::env::var("USER").unwrap_or_default();
    Command::new("loginctl")
        .args(["show-user", &user, "--property=Linger", "--value"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
        .unwrap_or(false)
}
