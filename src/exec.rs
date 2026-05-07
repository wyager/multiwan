use std::path::Path;

use anyhow::{Context, Result, anyhow};
use tokio::process::Command;
use tracing::{error, info};

/// Run a script and wait for it to exit. Stderr/stdout inherit so script
/// output goes to the daemon's terminal/journal.
pub async fn run_script(iface: &str, kind: &str, script: &Path) -> Result<()> {
    info!(iface, kind, script = %script.display(), "running script");
    let status = Command::new(script)
        .kill_on_drop(false)
        .status()
        .await
        .with_context(|| format!("spawning {} script {}", kind, script.display()))?;
    if !status.success() {
        let msg = format!(
            "{kind} script for {iface} ({}) exited with {status}",
            script.display()
        );
        error!("{msg}");
        return Err(anyhow!(msg));
    }
    info!(iface, kind, "script ok");
    Ok(())
}
