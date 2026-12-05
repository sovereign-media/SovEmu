//! Whether a session's worker runs sandboxed here: `sovemu-worker sandbox`, asked once at
//! startup, enters a session's sandbox and says how much of it the kernel enforces. The sandbox
//! itself is the worker's (`SovEmu.Worker/src/sandbox.rs`): Landlock, which a kernel may lack.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;

/// How much of a session's sandbox this kernel enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforced {
    /// All of it.
    Full,
    /// Files, but not every other rule: an older Landlock has no TCP rule (before Linux 6.7)
    /// or no signal rule (before 6.12).
    Partial,
    /// None: the kernel has no Landlock, or it is not enabled.
    None,
}

/// What the worker said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct SandboxStatus {
    pub enforced: Enforced,
    /// The kernel's Landlock version (0: none).
    pub abi: u32,
}

/// Asks the worker (with the workers' cleared environment); the error says why it could not.
pub async fn check(worker: &Path, env: &[(String, String)]) -> Result<SandboxStatus, String> {
    let mut command = tokio::process::Command::new(worker);
    command
        .arg("sandbox")
        .env_clear()
        .envs(env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(Duration::from_secs(10), command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("running the sandbox check: {e}")),
        Err(_) => return Err("the sandbox check timed out".into()),
    };
    serde_json::from_slice(&output.stdout).map_err(|e| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        format!("the sandbox check failed ({e}): {}", stderr.lines().last().unwrap_or_default())
    })
}

/// Says at startup whether sessions are sandboxed, and if not, why.
pub fn log(enabled: bool, status: Result<SandboxStatus, String>) {
    if !enabled {
        tracing::warn!("sessions are not sandboxed: SovEmu__Sessions__Sandbox is off");
        return;
    }
    match status {
        Ok(SandboxStatus { enforced: Enforced::Full, abi }) => {
            tracing::info!(landlock = abi, "sessions are sandboxed")
        }
        Ok(SandboxStatus { enforced: Enforced::Partial, abi }) => tracing::info!(
            landlock = abi,
            "sessions are sandboxed to their files; this kernel's Landlock lacks some of the \
             other rules (TCP needs Linux 6.7, signals 6.12)"
        ),
        Ok(SandboxStatus { enforced: Enforced::None, .. }) => tracing::warn!(
            "sessions are not sandboxed: this kernel has no Landlock (Linux 5.13 or later, with \
             Landlock among its security modules), so a core could read the server's files"
        ),
        Err(e) => tracing::warn!(error = %e, "sessions may not be sandboxed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_workers_report() {
        let json = r#"{"enforced":"partial","abi":3,"readable":[]}"#;
        let status: SandboxStatus = serde_json::from_str(json).unwrap();
        assert_eq!(status, SandboxStatus { enforced: Enforced::Partial, abi: 3 });
    }
}
