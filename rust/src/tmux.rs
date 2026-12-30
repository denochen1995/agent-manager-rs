use anyhow::{bail, Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct TmuxDriver {
    pub socket: String,
}

impl Default for TmuxDriver {
    fn default() -> Self {
        let socket = std::env::var("AGENT_MANAGER_TMUX_SOCKET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "agentmgr-rs".to_string());
        Self { socket }
    }
}

impl TmuxDriver {
    pub fn new(socket: impl Into<String>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new("tmux");
        // Never leak outer $TMUX into our isolated socket calls.
        c.env_remove("TMUX");
        c.arg("-L").arg(&self.socket);
        c.args(args);
        c
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = self
            .cmd(args)
            .output()
            .with_context(|| format!("running tmux {:?}", args))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("tmux {:?} failed: {}", args, stderr.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub fn ensure_server_options(&self) {
        let _ = self.run(&["set-option", "-g", "base-index", "0"]);
        let _ = self.run(&["set-option", "-g", "pane-base-index", "0"]);
        let _ = self.run(&["set-option", "-g", "extended-keys", "on"]);
    }

    pub fn new_session(&self, session_name: &str, cwd: &str, command: &str) -> Result<()> {
        self.run(&[
            "new-session",
            "-d",
            "-s",
            session_name,
            "-c",
            cwd,
            "-x",
            "120",
            "-y",
            "36",
            command,
        ])?;
        self.ensure_server_options();
        Ok(())
    }

    pub fn kill_session(&self, session_name: &str) -> Result<()> {
        self.run(&["kill-session", "-t", session_name])?;
        Ok(())
    }

    pub fn has_session(&self, session_name: &str) -> bool {
        self.cmd(&["has-session", "-t", session_name])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn list_sessions(&self) -> Vec<String> {
        match self.run(&["list-sessions", "-F", "#{session_name}"]) {
            Ok(out) => out
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Capture plain text from the active pane (no ANSI escapes so blinking markers don't flap).
    pub fn capture_pane(&self, session_name: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-t", session_name])
    }

    /// Capture ANSI-styled text from the active pane for colored Preview rendering.
    pub fn capture_pane_styled(&self, session_name: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-e", "-t", session_name])
    }

    pub fn send_key(&self, session_name: &str, key: &str) -> Result<()> {
        self.run(&["send-keys", "-t", session_name, key])?;
        Ok(())
    }

    pub fn send_literal_char(&self, session_name: &str, ch: char) -> Result<()> {
        let s = ch.to_string();
        self.run(&["send-keys", "-t", session_name, "-l", "--", &s])?;
        Ok(())
    }

    pub fn resize_window(&self, session_name: &str, cols: u16, rows: u16) -> Result<()> {
        let w = cols.max(20).to_string();
        let h = rows.max(8).to_string();
        let _ = self.run(&["resize-window", "-t", session_name, "-x", &w, "-y", &h]);
        Ok(())
    }

    /// Send arbitrary text safely via load-buffer + paste-buffer (avoids tmux send-keys 1024-byte limit),
    /// followed by Enter.
    pub fn send_text(&self, session_name: &str, text: &str) -> Result<()> {
        let buf_name = format!("amrs-{}", std::process::id());
        let mut child = self
            .cmd(&["load-buffer", "-b", &buf_name, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("spawning tmux load-buffer")?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            bail!("tmux load-buffer failed");
        }

        let res = self.run(&["paste-buffer", "-b", &buf_name, "-t", session_name, "-d"]);
        if res.is_err() {
            let _ = self.run(&["delete-buffer", "-b", &buf_name]);
            res?;
        }
        self.send_key(session_name, "Enter")?;
        Ok(())
    }

    pub fn attach_interactive(&self, session_name: &str) -> Result<()> {
        let status = self
            .cmd(&["attach-session", "-t", session_name])
            .status()
            .with_context(|| format!("attaching to tmux session {session_name}"))?;
        if !status.success() {
            bail!("tmux attach-session exited with {status}");
        }
        Ok(())
    }
}
