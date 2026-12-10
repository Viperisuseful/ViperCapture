//! Local service lifecycle: health checks and on-demand startup.

use std::process::Stdio;
use std::time::{Duration, Instant};

pub fn health() -> bool {
    ureq::get("http://127.0.0.1:8787/health")
        .call()
        .is_ok()
}

/// Start the local server if it is not already running, waiting for readiness.
pub fn spawn_local() -> bool {
    if health() {
        return true;
    }
    let binary = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join("vipercapture")))
        .filter(|candidate| candidate.exists())
        .unwrap_or_else(|| PathBuf::from("vipercapture"));
    use std::path::PathBuf;
    let spawned = std::process::Command::new(binary)
        .arg("serve")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if health() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}
