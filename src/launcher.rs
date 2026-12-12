//! Interactive entry points: `vipercapture` with no arguments, `kill`, `gui`
//! and `update`.
//!
//! Running `vipercapture` on its own sets up whatever is missing (data
//! directory, browsers), starts the local service, opens the web console and
//! keeps the terminal attached until Ctrl+C, the same flow as the 1.1 Python
//! launcher. Every local server writes a runtime record so `vipercapture kill`
//! finds it whatever port it listens on.

use crate::cli::{CliError, CliResult};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const REPO_URL: &str = "https://github.com/Viperisuseful/ViperCapture";
const INSTALL_SH: &str =
    "https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.sh";
const INSTALL_PS1: &str =
    "https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.ps1";
const GUI_BINARY: &str = if cfg!(windows) {
    "vipercapture-gui.exe"
} else {
    "vipercapture-gui"
};

fn say(message: impl AsRef<str>) {
    eprintln!("vipercapture: {}", message.as_ref());
}

/// `~/.vipercapture`, the directory every ViperCapture release has used.
pub fn default_data_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".vipercapture")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("VIPERCAPTURE_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir)
}

/// Pin VIPERCAPTURE_DATA_DIR to an absolute directory so jobs, schedules,
/// the cache and the shutdown token do not depend on the working directory.
/// Must run before any thread is started.
pub fn prepare_process_env() {
    let dir = data_dir();
    let dir = if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&dir))
            .unwrap_or(dir)
    };
    // SAFETY: called at the top of main, before the async runtime or any
    // other thread exists.
    unsafe { std::env::set_var("VIPERCAPTURE_DATA_DIR", &dir) };
    // playwright-rs otherwise installs a SIGINT handler that exits with 130
    // at once, skipping the server's graceful shutdown. It still restores
    // the terminal when the Playwright handle drops.
    if std::env::var_os("PLAYWRIGHT_NO_SIGNAL_HANDLER").is_none() {
        // SAFETY: as above, no other thread exists yet.
        unsafe { std::env::set_var("PLAYWRIGHT_NO_SIGNAL_HANDLER", "1") };
    }
}

// ── Runtime records ─────────────────────────────────────────────────────

fn runtime_dir() -> PathBuf {
    data_dir().join("runtime")
}

fn record_path(pid: u32) -> PathBuf {
    runtime_dir().join(format!("rust-server-{pid}.json"))
}

fn write_private(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut file| file.write_all(contents));
        let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::write(path, contents);
    }
}

/// Persist the shutdown token and where this server listens.
pub fn record_server(host: &str, port: u16, token: &str) {
    write_private(&data_dir().join("shutdown-token"), token.as_bytes());
    let connect_host = match host {
        "0.0.0.0" | "" => "127.0.0.1",
        "::" => "::1",
        other => other,
    };
    let record = json!({
        "service": "vipercapture",
        "pid": std::process::id(),
        "host": connect_host,
        "port": port,
        "token": token,
    });
    write_private(
        &record_path(std::process::id()),
        record.to_string().as_bytes(),
    );
}

pub fn clear_server_record() {
    let _ = std::fs::remove_file(record_path(std::process::id()));
}

struct Record {
    path: PathBuf,
    pid: Option<u32>,
    url: Option<String>,
    token: Option<String>,
    legacy_python: bool,
}

fn host_url(host: &str, port: u64) -> String {
    if host.contains(':') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

fn read_records() -> Vec<Record> {
    let Ok(entries) = std::fs::read_dir(runtime_dir()) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let legacy_python = name.starts_with("server-");
        if !(legacy_python || name.starts_with("rust-server-")) || !name.ends_with(".json") {
            continue;
        }
        let Some(value) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            continue;
        };
        let pid = value["pid"].as_u64().map(|p| p as u32);
        let url = match (value["host"].as_str(), value["port"].as_u64()) {
            (Some(host), Some(port)) => Some(host_url(host, port)),
            _ => None,
        };
        records.push(Record {
            path,
            pid,
            url,
            token: value["token"].as_str().map(str::to_string),
            legacy_python,
        });
    }
    records
}

// ── Process helpers ─────────────────────────────────────────────────────

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks for existence and permission.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

/// The command line of a process, used to confirm a pid from a runtime
/// record still belongs to ViperCapture before signalling it.
fn pid_command(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(String::from_utf8_lossy(&raw).replace('\0', " "))
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let out = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        text.contains(&pid.to_string()).then_some(text)
    }
}

fn is_vipercapture_process(pid: u32) -> bool {
    pid != std::process::id()
        && pid_command(pid).is_some_and(|cmd| {
            let cmd = cmd.to_ascii_lowercase();
            cmd.contains("vipercapture") || cmd.contains("launch.py") || cmd.contains("uvicorn")
        })
}

/// Ask a process to stop: SIGINT (handled as a graceful shutdown), then
/// SIGTERM, then SIGKILL.
fn terminate(pid: u32) -> bool {
    #[cfg(unix)]
    {
        for (signal, wait) in [
            (libc::SIGINT, Duration::from_secs(8)),
            (libc::SIGTERM, Duration::from_secs(4)),
            (libc::SIGKILL, Duration::from_secs(2)),
        ] {
            // SAFETY: plain kill(2) on a pid verified to be ViperCapture.
            unsafe { libc::kill(pid as libc::pid_t, signal) };
            if wait_for_exit(pid, wait) {
                return true;
            }
        }
        false
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
        wait_for_exit(pid, Duration::from_secs(5))
    }
}

fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !pid_alive(pid)
}

// ── HTTP helpers ────────────────────────────────────────────────────────

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .expect("HTTP client")
}

/// The pid of the ViperCapture server answering at `base`, if any.
async fn identity(base: &str) -> Option<u32> {
    let url = format!("{}/__vipercapture__/identity", base.trim_end_matches('/'));
    let value: Value = http().get(url).send().await.ok()?.json().await.ok()?;
    (value["service"] == "vipercapture").then(|| value["pid"].as_u64().unwrap_or(0) as u32)
}

async fn reachable(base: &str) -> bool {
    let url = format!("{}/health", base.trim_end_matches('/'));
    http().get(url).send().await.is_ok()
}

async fn ready(base: &str) -> bool {
    let url = format!("{}/ready", base.trim_end_matches('/'));
    matches!(http().get(url).send().await, Ok(r) if r.status().is_success())
}

async fn request_shutdown(base: &str, token: &str) -> bool {
    let url = format!("{}/__vipercapture__/shutdown", base.trim_end_matches('/'));
    matches!(
        http().post(url).header("x-vipercapture-shutdown-token", token.trim()).send().await,
        Ok(r) if r.status().is_success()
    )
}

async fn wait_until_down(base: &str, pid: Option<u32>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let process_gone = pid.is_none_or(|p| p == 0 || !pid_alive(p));
        if process_gone && !reachable(base).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    false
}

pub fn open_browser(url: &str) -> bool {
    if std::env::var_os("VIPERCAPTURE_NO_BROWSER").is_some() {
        return false;
    }
    let mut command = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

// ── kill ────────────────────────────────────────────────────────────────

/// Stop every local ViperCapture server: ones this build started (any port),
/// ones the 1.2.0/1.2.1 builds started, and 1.1 Python servers.
pub async fn cmd_kill(server: &str) -> CliResult<()> {
    let mut tokens: Vec<String> = Vec::new();
    let push_token = |tokens: &mut Vec<String>, token: Option<String>| {
        if let Some(token) = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        {
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
    };
    push_token(
        &mut tokens,
        std::fs::read_to_string(data_dir().join("shutdown-token")).ok(),
    );
    // 1.2.0 and 1.2.1 wrote the token under the platform data directory.
    if let Some(dirs) = directories::BaseDirs::new() {
        let legacy = dirs.data_dir().join("vipercapture").join("shutdown-token");
        push_token(&mut tokens, std::fs::read_to_string(legacy).ok());
    }
    push_token(
        &mut tokens,
        std::env::var("VIPERCAPTURE_SHUTDOWN_TOKEN").ok(),
    );

    let records = read_records();
    let mut urls: Vec<String> = vec![server.trim_end_matches('/').to_string()];
    for record in &records {
        push_token(&mut tokens, record.token.clone());
        if let Some(url) = &record.url {
            if !urls.contains(url) {
                urls.push(url.clone());
            }
        }
    }

    let mut stopped: Vec<u32> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for url in &urls {
        let Some(pid) = identity(url).await else {
            continue;
        };
        if pid != 0 && stopped.contains(&pid) {
            continue;
        }
        let mut accepted = false;
        for token in &tokens {
            if request_shutdown(url, token).await {
                accepted = true;
                break;
            }
        }
        let down = if accepted {
            wait_until_down(url, Some(pid), Duration::from_secs(15)).await
        } else {
            false
        };
        let down = down
            || (pid != 0
                && is_vipercapture_process(pid)
                && tokio::task::spawn_blocking(move || terminate(pid))
                    .await
                    .unwrap_or(false));
        if down {
            println!("Stopped ViperCapture at {url} (pid {pid}).");
            stopped.push(pid);
        } else {
            failures.push(format!("the server at {url} (pid {pid}) did not stop"));
        }
    }

    // Records whose server no longer answers HTTP: stop the process if it
    // is still a ViperCapture process, then drop the stale record.
    for record in &records {
        if let Some(pid) = record.pid {
            if !stopped.contains(&pid) && pid_alive(pid) && is_vipercapture_process(pid) {
                if tokio::task::spawn_blocking(move || terminate(pid))
                    .await
                    .unwrap_or(false)
                {
                    let kind = if record.legacy_python { " 1.1" } else { "" };
                    println!("Stopped ViperCapture{kind} server (pid {pid}).");
                    stopped.push(pid);
                } else {
                    failures.push(format!("pid {pid} did not stop"));
                    continue;
                }
            }
        }
        let _ = std::fs::remove_file(&record.path);
    }

    if !failures.is_empty() {
        return Err(CliError::new(format!(
            "Some ViperCapture servers could not be stopped: {}",
            failures.join("; ")
        )));
    }
    if stopped.is_empty() {
        println!("No ViperCapture server is running.");
    }
    Ok(())
}

// ── Browsers ────────────────────────────────────────────────────────────

fn browsers_stamp() -> PathBuf {
    data_dir().join(format!(".browsers-{}", env!("CARGO_PKG_VERSION")))
}

/// Install the Playwright browsers once per ViperCapture version.
pub async fn ensure_browsers() -> CliResult<()> {
    let stamp = browsers_stamp();
    if stamp.is_file() {
        return Ok(());
    }
    say("installing browsers (one-time setup, this takes a minute)...");
    install_browsers().await?;
    Ok(())
}

pub async fn install_browsers() -> CliResult<()> {
    playwright_rs::install_browsers(None)
        .await
        .map_err(|e| CliError::new(format!("Browser installation failed: {e}")))?;
    write_private(&browsers_stamp(), b"ok");
    Ok(())
}

// ── vipercapture (no arguments) ─────────────────────────────────────────

/// Start the local service in this terminal, open the web console, and stay
/// attached until Ctrl+C.
pub async fn cmd_launch(host: String, port: u16) -> CliResult<()> {
    let display_host = if host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        host.as_str()
    };
    let url = format!("{}/", host_url(display_host, port as u64));
    let base = url.trim_end_matches('/').to_string();

    println!();
    println!("  ViperCapture {}", env!("CARGO_PKG_VERSION"));
    println!("  ------------------");
    println!();

    if identity(&base).await.is_some() {
        println!("  Already running at {url}");
        println!("  Opening it in your browser. Stop it with: vipercapture kill");
        open_browser(&url);
        return Ok(());
    }
    if reachable(&base).await || std::net::TcpListener::bind((host.as_str(), port)).is_err() {
        return Err(CliError::new(format!(
            "Port {port} on {host} is already in use by another program. Start ViperCapture on another port with: vipercapture serve --port <PORT>"
        )));
    }

    ensure_browsers().await?;

    println!("  Starting server at {url}");
    let config = crate::server::ServerConfig::from_env(host.clone(), port);
    let mut server = tokio::spawn(async move {
        crate::server::serve(config)
            .await
            .map_err(|e| e.to_string())
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let mut announced = false;
    loop {
        if server.is_finished() {
            let outcome = (&mut server).await;
            let message = match outcome {
                Ok(Ok(())) => "The server exited during startup.".to_string(),
                Ok(Err(e)) => format!("The server did not start: {e}"),
                Err(e) => format!("The server did not start: {e}"),
            };
            return Err(CliError::new(message));
        }
        if ready(&base).await {
            break;
        }
        if Instant::now() > deadline {
            if !announced {
                println!("  The browsers are still starting; the console will report when ready.");
            }
            break;
        }
        if !announced && reachable(&base).await {
            print!("  Waiting for the browsers to start");
            announced = true;
        } else if announced {
            print!(".");
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if announced {
        println!();
    }

    println!();
    println!("  Ready: {url}");
    if open_browser(&url) {
        println!("  Opened the console in your browser.");
    } else {
        println!("  Open {url} in your browser.");
    }
    println!("  Press Ctrl+C to stop (or run `vipercapture kill` from another terminal).");
    println!();

    let outcome = server.await;
    println!();
    match outcome {
        Ok(Ok(())) => {
            println!("  Server stopped.");
            Ok(())
        }
        Ok(Err(e)) => Err(CliError::new(format!(
            "The server stopped with an error: {e}"
        ))),
        Err(e) => Err(CliError::new(format!(
            "The server stopped with an error: {e}"
        ))),
    }
}

// ── gui ─────────────────────────────────────────────────────────────────

fn own_bin_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(&p).ok().or(Some(p)))
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn find_gui() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = own_bin_dir() {
        candidates.push(dir.join(GUI_BINARY));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join(GUI_BINARY)));
    }
    candidates.into_iter().find(|c| c.is_file())
}

/// Start `vipercapture serve` detached, logging to <data>/server.log.
fn spawn_background_server(port: u16) -> CliResult<()> {
    let exe = std::env::current_exe().map_err(|e| CliError::new(e.to_string()))?;
    let log_path = data_dir().join("server.log");
    let _ = std::fs::create_dir_all(data_dir());
    let log = std::fs::File::create(&log_path).map_err(|e| CliError::new(e.to_string()))?;
    let log_err = log.try_clone().map_err(|e| CliError::new(e.to_string()))?;
    let mut command = std::process::Command::new(exe);
    command
        .args(["serve", "--port", &port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log_err);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| CliError::new(format!("The server could not be started: {e}")))
}

/// Make sure a local server is answering, starting one in the background.
async fn ensure_background_server(base: &str, port: u16) -> CliResult<()> {
    if identity(base).await.is_some() {
        return Ok(());
    }
    ensure_browsers().await?;
    say("starting the local server in the background...");
    spawn_background_server(port)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if ready(base).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if reachable(base).await {
        return Ok(());
    }
    Err(CliError::new(format!(
        "The local server did not start; see {}",
        data_dir().join("server.log").display()
    )))
}

/// Open the desktop capture studio. A missing studio is built once from the
/// release source; when that is not possible the web console opens instead.
pub async fn cmd_gui(server: &str) -> CliResult<()> {
    let base = server.trim_end_matches('/').to_string();
    let port = url::Url::parse(&base)
        .ok()
        .and_then(|u| u.port_or_known_default())
        .unwrap_or(8787);
    let local = url::Url::parse(&base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1"));

    let mut gui = find_gui();
    if gui.is_none() && std::env::var_os("VIPERCAPTURE_NO_GUI_BUILD").is_none() {
        match build_gui().await {
            Ok(()) => gui = find_gui(),
            Err(e) => say(format!(
                "the desktop studio could not be built: {}",
                e.message
            )),
        }
    }

    if let Some(gui) = gui {
        if local {
            ensure_background_server(&base, port).await?;
        }
        let mut command = std::process::Command::new(&gui);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
            .spawn()
            .map_err(|e| CliError::new(format!("The capture studio could not be started: {e}")))?;
        println!("Opened the ViperCapture capture studio.");
        return Ok(());
    }

    say("opening the web capture studio in your browser instead.");
    if local {
        ensure_background_server(&base, port).await?;
    }
    let url = format!("{base}/");
    if !open_browser(&url) {
        println!("Open {url} in your browser.");
    } else {
        println!("Opened {url} in your browser. Stop the server with: vipercapture kill");
    }
    Ok(())
}

// ── Building and updating ───────────────────────────────────────────────

/// The `--root` cargo installed this binary into (`<root>/bin/vipercapture`).
fn install_root() -> Option<PathBuf> {
    let bin = own_bin_dir()?;
    (bin.file_name()? == "bin").then(|| bin.parent().map(Path::to_path_buf))?
}

fn cargo_home_bin() -> PathBuf {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".cargo")))
        .unwrap_or_else(|| PathBuf::from(".cargo"))
        .join("bin")
}

/// A cargo that actually runs. A version-manager shim (mise, asdf) earlier
/// on PATH may exist without a configured toolchain, so every candidate is
/// probed rather than trusted.
fn find_cargo() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "cargo.exe" } else { "cargo" };
    let mut candidates = vec![cargo_home_bin().join(exe)];
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join(exe)));
    }
    candidates.into_iter().find(|candidate| {
        candidate.is_file()
            && std::process::Command::new(candidate)
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

fn cargo_command(cargo: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(cargo);
    // Put the toolchain that owns this cargo first so rustc resolves to it
    // and not to a broken shim.
    if let Some(dir) = cargo.parent() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![dir.to_path_buf()];
        dirs.extend(std::env::split_paths(&path));
        if let Ok(joined) = std::env::join_paths(dirs) {
            command.env("PATH", joined);
        }
    }
    command
}

fn git_ref() -> String {
    std::env::var("VIPERCAPTURE_REF").unwrap_or_else(|_| "master".into())
}

async fn build_gui() -> CliResult<()> {
    let root = install_root().ok_or_else(|| {
        CliError::new("this vipercapture was not installed by cargo; build the studio with `cargo build --release -p vipercapture-gui`")
    })?;
    let cargo = find_cargo().ok_or_else(|| {
        CliError::new("Rust is not installed; run `vipercapture update` to set it up")
    })?;
    say("building the desktop capture studio (one-time, this takes a few minutes)...");
    let mut command = cargo_command(&cargo);
    command.args(["install", "--locked", "--force", "--root"]);
    command.arg(&root);
    command.args([
        "--git",
        REPO_URL,
        "--branch",
        &git_ref(),
        "vipercapture-gui",
    ]);
    let status = tokio::task::spawn_blocking(move || command.status())
        .await
        .map_err(|e| CliError::new(e.to_string()))?
        .map_err(|e| CliError::new(e.to_string()))?;
    if !status.success() {
        return Err(CliError::new(
            "cargo could not build vipercapture-gui; the output above has the details",
        ));
    }
    Ok(())
}

/// Rebuild ViperCapture (CLI and desktop studio) from the latest release
/// source by re-running the one-command installer, which also sets up Rust
/// when it is missing.
pub async fn cmd_update(check: bool) -> CliResult<()> {
    if check {
        println!(
            "ViperCapture {} installed. Run `vipercapture update` to rebuild from the latest {} source.",
            env!("CARGO_PKG_VERSION"),
            git_ref()
        );
        return Ok(());
    }
    let root = install_root().unwrap_or_else(default_data_dir);
    let mut command = if cfg!(windows) {
        // The running exe cannot be overwritten on Windows; move it aside.
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::rename(&exe, exe.with_extension("old.exe"));
        }
        let mut c = std::process::Command::new("powershell");
        c.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!("irm {INSTALL_PS1} | iex"),
        ]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", &format!("curl -fsSL {INSTALL_SH} | bash")]);
        c
    };
    command.env("VIPERCAPTURE_HOME", &root);
    if let Some(bin_dir) = launcher_dir() {
        command.env("VIPERCAPTURE_BIN_DIR", bin_dir);
    }
    say(format!(
        "updating ViperCapture from {REPO_URL} ({})...",
        git_ref()
    ));
    let status = tokio::task::spawn_blocking(move || command.status())
        .await
        .map_err(|e| CliError::new(e.to_string()))?
        .map_err(|e| CliError::new(format!("the installer could not be started: {e}")))?;
    if !status.success() {
        return Err(CliError::new(
            "the update did not finish; the output above has the details",
        ));
    }
    say("update complete.");
    Ok(())
}

/// The directory holding the `vipercapture` command on PATH, when it is not
/// this binary's own directory.
fn launcher_dir() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "vipercapture.exe"
    } else {
        "vipercapture"
    };
    let own = own_bin_dir();
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .find(|dir| dir.join(name).exists())
        .filter(|dir| Some(dir) != own.as_ref())
}

/// A 1.1.x install upgraded through `launch.py` leaves a shell shim that runs
/// Python before every command. Point it straight at this binary once the
/// binary exists, so commands start instantly and `update` uses this build.
pub fn migrate_legacy_shim() {
    #[cfg(unix)]
    {
        let Some(own_dir) = own_bin_dir() else { return };
        let Ok(exe) = std::env::current_exe().and_then(std::fs::canonicalize) else {
            return;
        };
        let Some(path) = std::env::var_os("PATH") else {
            return;
        };
        for dir in std::env::split_paths(&path) {
            if dir == own_dir {
                continue;
            }
            let shim = dir.join("vipercapture");
            let Ok(text) = std::fs::read_to_string(&shim) else {
                continue;
            };
            if text.len() > 4096 || !text.starts_with("#!") || !text.contains("/app/launch.py") {
                continue;
            }
            let script = format!(
                "#!/bin/sh\nexec '{}' \"$@\"\n",
                exe.display().to_string().replace('\'', "'\\''")
            );
            let temp = dir.join(".vipercapture.tmp");
            if std::fs::write(&temp, script).is_ok() {
                let _ = std::fs::set_permissions(
                    &temp,
                    std::os::unix::fs::PermissionsExt::from_mode(0o755),
                );
                let _ = std::fs::rename(&temp, &shim);
            }
        }
    }
}
