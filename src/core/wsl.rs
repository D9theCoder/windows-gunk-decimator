use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use serde::{Deserialize, Serialize};

use crate::core::system::decode_wsl_output;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Opt-in configuration for WSL cache cleanup.
#[derive(Debug, Clone)]
pub struct WslCleanupOptions {
    pub distro: Option<String>,
    pub clean_user_caches: bool, // npm, npx, uv, t3code, ~/.t3/userdata/logs/*
    pub clean_root_maintenance: bool, // journalctl --vacuum-size=50M, apt-get clean
}

/// Alias kept for clarity where callers refer to a cleanup plan.
pub type WslCleanupPlan = WslCleanupOptions;

/// Single allowlisted command step executed inside WSL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslStep {
    pub label: String,
    pub as_root: bool,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslStepResult {
    pub label: String,
    pub as_root: bool,
    pub exit_code: Option<i32>,
    pub lines: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WslCleanupSummary {
    pub steps: Vec<WslStepResult>,
    pub succeeded: usize,
    pub failed: usize,
}

/// Strict allowlisted WSL command builder.
/// Never emits commands touching `.vhdx`, `diskpart`, `--unregister`,
/// `~/.claude/projects`, `~/.codex/sessions`, or `tesis`.
pub fn build_wsl_commands(opts: &WslCleanupOptions) -> Vec<WslStep> {
    let mut steps = Vec::new();
    if opts.clean_user_caches {
        steps.push(WslStep {
            label: "WSL user caches".to_string(),
            as_root: false,
            command: r#"npm cache clean --force 2>/dev/null || true; rm -rf ~/.npm/_cacache ~/.npm/_npx ~/.cache/uv ~/.cache/t3code ~/.t3/userdata/logs/* && echo "WSL user caches cleaned.""#.to_string(),
        });
    }
    if opts.clean_root_maintenance {
        steps.push(WslStep {
            label: "WSL system logs and apt cache".to_string(),
            as_root: true,
            command: r#"journalctl --vacuum-size=50M 2>/dev/null || true; apt-get clean 2>/dev/null || true; echo "WSL system logs and apt cache cleaned.""#.to_string(),
        });
    }
    steps
}

/// Abstraction over `wsl.exe` invocation so cleanup logic is unit-tested via a mock.
pub trait WslExecutor {
    fn run_step(
        &self,
        distro: Option<&str>,
        step: &WslStep,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<i32, String>;

    /// Stops all distros and the WSL virtual machine.
    fn shutdown(&self) -> Result<(), String>;
}

/// Real Windows `wsl.exe` executor with hidden console window and live stdout/stderr streaming.
pub struct RealWslExecutor;

fn spawn_stream_reader<R: std::io::Read + Send + 'static>(
    stream: R,
    tx: mpsc::Sender<String>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    // If wsl.exe emits UTF-16LE, a 0x0A newline is followed by a 0x00 high byte.
                    // Consume any trailing 0x00 byte so UTF-16LE code units stay 2-byte aligned.
                    if let Ok(avail) = reader.fill_buf() {
                        if avail.first() == Some(&0) {
                            reader.consume(1);
                            buf.push(0);
                        }
                    }
                    let decoded = decode_wsl_output(&buf);
                    let line = decoded
                        .trim_end_matches(&['\r', '\n', '\0'][..])
                        .to_string();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    })
}

impl WslExecutor for RealWslExecutor {
    fn run_step(
        &self,
        distro: Option<&str>,
        step: &WslStep,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        let mut cmd = Command::new("wsl.exe");
        cmd.creation_flags(CREATE_NO_WINDOW);

        if let Some(d) = distro {
            let trimmed = d.trim();
            if !trimmed.is_empty() {
                cmd.args(["-d", trimmed]);
            }
        }
        if step.as_root {
            cmd.args(["-u", "root"]);
        }
        cmd.args(["--", "sh", "-lc", &step.command]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn wsl.exe for '{}': {e}", step.label))?;

        let (tx, rx) = mpsc::channel::<String>();
        let stdout_handle = child
            .stdout
            .take()
            .map(|stdout| spawn_stream_reader(stdout, tx.clone()));
        let stderr_handle = child
            .stderr
            .take()
            .map(|stderr| spawn_stream_reader(stderr, tx.clone()));
        drop(tx);

        for line in rx {
            on_line(&line);
        }

        if let Some(h) = stdout_handle {
            let _ = h.join();
        }
        if let Some(h) = stderr_handle {
            let _ = h.join();
        }

        let status = child
            .wait()
            .map_err(|e| format!("Failed waiting for wsl.exe step '{}': {e}", step.label))?;
        Ok(status.code().unwrap_or(-1))
    }

    fn shutdown(&self) -> Result<(), String> {
        let output = Command::new("wsl.exe")
            .arg("--shutdown")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to start wsl.exe: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        let text = decode_wsl_output(&output.stdout);
        Err(format!("wsl --shutdown failed: {}", text.trim()))
    }
}

/// Executes opt-in allowlisted WSL cleanup steps, streaming each output line live via `on_line`.
pub fn execute_wsl_cleanup<E: WslExecutor>(
    exec: &E,
    opts: &WslCleanupOptions,
    mut on_line: impl FnMut(&str),
) -> WslCleanupSummary {
    let steps = build_wsl_commands(opts);
    let mut summary = WslCleanupSummary::default();

    for step in steps {
        let mut lines = Vec::new();
        let mut forward = |line: &str| {
            lines.push(line.to_string());
            on_line(line);
        };

        match exec.run_step(opts.distro.as_deref(), &step, &mut forward) {
            Ok(code) => {
                if code == 0 {
                    summary.succeeded += 1;
                } else {
                    summary.failed += 1;
                }
                summary.steps.push(WslStepResult {
                    label: step.label,
                    as_root: step.as_root,
                    exit_code: Some(code),
                    lines,
                    error: if code == 0 {
                        None
                    } else {
                        Some(format!("Exited with code {code}"))
                    },
                });
            }
            Err(err) => {
                summary.failed += 1;
                on_line(&format!("ERROR: {err}"));
                summary.steps.push(WslStepResult {
                    label: step.label,
                    as_root: step.as_root,
                    exit_code: None,
                    lines,
                    error: Some(err),
                });
            }
        }
    }

    summary
}
