//! In-app updates against the repo's GitHub Releases.
//!
//! One small button in the subject-panel footer drives the whole flow:
//! check (GitHub API) → download (the bare `Mpt.exe` asset) → self-swap.
//! The swap exploits the one thing Windows allows on a running exe — a
//! rename — so nothing but the app itself is involved: no browser, no
//! second installer. Everything slow runs on a worker thread; the UI only
//! reads a mutex-protected state value.

use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const RELEASES_API: &str = "https://api.github.com/repos/moonkip18/Mpt/releases/latest";
const EXE_ASSET: &str = "Mpt.exe";

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    /// Nothing checked yet.
    Idle,
    Checking,
    /// The latest release is not newer than this build.
    UpToDate,
    /// A newer release is published; `url` points at its bare exe asset.
    Available {
        version: String,
        url: String,
        size: u64,
        /// SHA-256 hex digest from the GitHub release asset, when provided.
        sha256: Option<String>,
    },
    /// Downloading: 0..1 fraction plus live transfer rate and byte counters
    /// for the inline progress readout. `total` is 0 when unknown.
    Downloading {
        progress: f32,
        speed: f64,
        done: u64,
        total: u64,
    },
    /// Downloaded and staged next to the exe; a click restarts into it.
    Ready,
    Failed(String),
}

/// Human-readable transfer rate for the inline download readout.
pub fn format_speed(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1_000_000.0 {
        format!("{:.1} MB/s", bytes_per_sec / 1_000_000.0)
    } else if bytes_per_sec >= 1_000.0 {
        format!("{:.0} KB/s", bytes_per_sec / 1_000.0)
    } else if bytes_per_sec > 0.0 {
        format!("{:.0} B/s", bytes_per_sec)
    } else {
        "…".into()
    }
}

/// Human-readable byte count for the download tooltip.
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Where the worker stands for the UI to poll each frame.
pub type UpdateShared = Arc<Mutex<UpdateState>>;

/// Compare "v1.2.3" against the running build's Cargo version.
fn parse_version(s: &str) -> Vec<u64> {
    s.trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.trim().parse::<u64>().unwrap_or(0))
        .collect()
}

/// True when the published release is strictly newer than this build.
/// Versions are compared component-wise after dropping trailing zeros (so
/// 1.0.0 equals 1.0); a downgrade or an unparseable/all-zero tag never
/// lights the update control.
fn is_newer(release: &str, current: &str) -> bool {
    let mut a = parse_version(release);
    // `all` on an empty slice is vacuously true, so an unparseable or
    // all-zero tag is rejected here as well.
    if a.iter().all(|&n| n == 0) {
        return false;
    }
    let mut b = parse_version(current);
    while a.last() == Some(&0) {
        a.pop();
    }
    while b.last() == Some(&0) {
        b.pop();
    }
    let len = a.len().max(b.len());
    for i in 0..len {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Paths used by download and swap, both derived from the running exe.
fn staging_paths() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    Some((
        exe,
        dir.join("mpt.exe.new"),
        dir.join("mpt.exe.old"),
    ))
}

/// Spawn the check thread. Never blocks the UI; failures surface on the
/// control (used by the retry click).
pub fn check(state: UpdateShared) {
    spawn_check(state, false)
}

/// Startup probe: a newer release lights the control up; anything else —
/// including a failed request — stays invisible.
pub fn check_quiet(state: UpdateShared) {
    spawn_check(state, true)
}

fn spawn_check(state: UpdateShared, quiet: bool) {
    std::thread::spawn(move || {
        set(&state, UpdateState::Checking);
        match check_blocking() {
            Ok(Some((version, url, size, sha256))) => set(
                &state,
                UpdateState::Available { version, url, size, sha256 },
            ),
            Ok(None) => set(&state, UpdateState::UpToDate),
            Err(e) => set(
                &state,
                if quiet {
                    UpdateState::Idle
                } else {
                    UpdateState::Failed(e)
                },
            ),
        }
    });
}

fn check_blocking() -> Result<Option<(String, String, u64, Option<String>)>, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("mpt-updater")
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let release: serde_json::Value = client
        .get(RELEASES_API)
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let tag = release["tag_name"].as_str().unwrap_or_default().to_string();
    if tag.is_empty() {
        return Err("release had no tag".into());
    }
    if !is_newer(&tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    for asset in release["assets"].as_array().into_iter().flatten() {
        if asset["name"].as_str() == Some(EXE_ASSET) {
            let url = asset["browser_download_url"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if !url.is_empty() {
                let size = asset["size"].as_u64().unwrap_or(0);
                // GitHub publishes `digest` as "sha256:<hex>"; use it to
                // verify the downloaded exe before replacing the running one.
                let sha256 = asset["digest"]
                    .as_str()
                    .and_then(|d| d.strip_prefix("sha256:"))
                    .map(str::to_string);
                return Ok(Some((tag, url, size, sha256)));
            }
        }
    }
    Err("latest release has no Mpt.exe asset".into())
}

/// Spawn the download thread: streams the new exe to `mpt.exe.new` with
/// progress published as a 0..1 float.
pub fn download(state: UpdateShared, url: String, sha256: Option<String>) {
    std::thread::spawn(move || {
        let Some((_, new_path, _)) = staging_paths() else {
            set(&state, UpdateState::Failed("could not locate the exe".into()));
            return;
        };
        set(
            &state,
            UpdateState::Downloading {
                progress: 0.0,
                speed: 0.0,
                done: 0,
                total: 0,
            },
        );
        match download_blocking(&url, &new_path, &state, sha256.as_deref()) {
            Ok(()) => set(&state, UpdateState::Ready),
            Err(e) => {
                let _ = std::fs::remove_file(&new_path);
                set(&state, UpdateState::Failed(e));
            }
        }
    });
}

fn download_blocking(
    url: &str,
    dest: &std::path::Path,
    state: &UpdateShared,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("mpt-updater")
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let total = resp.content_length().unwrap_or(0);

    let mut file = std::fs::File::create(dest)
        .map_err(|e| format!("could not write next to the exe: {e}"))?;
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;
    // Rolling ~0.4 s window for a smooth, real-time speed readout.
    let mut window_start = std::time::Instant::now();
    let mut window_done: u64 = 0;
    let mut speed: f64 = 0.0;
    use std::io::{Read, Write};
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        hasher.update(&buffer[..n]);
        done += n as u64;
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(window_start).as_secs_f64();
        if elapsed >= 0.35 {
            let instant = (done - window_done) as f64 / elapsed;
            // Exponential moving average so the number does not jitter wildly.
            speed = if speed <= 0.0 {
                instant
            } else {
                speed * 0.45 + instant * 0.55
            };
            window_start = now;
            window_done = done;
        }
        let progress = if total > 0 {
            (done as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        set(
            state,
            UpdateState::Downloading {
                progress,
                speed,
                done,
                total,
            },
        );
    }
    file.flush().ok();
    drop(file);
    if let Some(expected) = expected_sha256 {
        let actual = format!("{:x}", hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err("downloaded update failed checksum verification".into());
        }
    }
    Ok(())
}

/// Stage the swap and restart. Windows refuses to delete or overwrite a
/// running exe but allows renaming it: current → `.old`, staged → current,
/// spawn the new exe, exit. The fresh instance clears `.old` on start.
pub fn apply(state: UpdateShared) {
    let Some((exe, new_path, old_path)) = staging_paths() else {
        return;
    };
    if !new_path.exists() {
        set(&state, UpdateState::Failed("staged update is gone".into()));
        return;
    }
    let _ = std::fs::remove_file(&old_path);
    if std::fs::rename(&exe, &old_path).is_err() {
        set(&state, UpdateState::Failed("could not move the running exe".into()));
        return;
    }
    if std::fs::rename(&new_path, &exe).is_err() {
        // Put the running exe back rather than leave it renamed.
        let _ = std::fs::rename(&old_path, &exe);
        set(&state, UpdateState::Failed("could not place the new exe".into()));
        return;
    }
    if let Err(e) = std::process::Command::new(&exe).spawn() {
        // The running exe is at `.old` and the staged copy at `exe`. Roll back
        // so the app still starts next time, and surface the failure.
        if std::fs::remove_file(&exe).is_ok() {
            let _ = std::fs::rename(&old_path, &exe);
        }
        set(
            &state,
            UpdateState::Failed(format!("could not start the new version: {e}")),
        );
        return;
    }
    std::process::exit(0);
}

/// Best-effort cleanup of the previous version's exe, retried briefly
/// because the old process may still hold the file for a moment.
pub fn cleanup_old() {
    let Some((_, _, old_path)) = staging_paths() else {
        return;
    };
    if !old_path.exists() {
        return;
    }
    for _ in 0..10 {
        if std::fs::remove_file(&old_path).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn set(state: &UpdateShared, s: UpdateState) {
    *state.lock().unwrap_or_else(|e| e.into_inner()) = s;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(is_newer("v1.0.0", "0.9"));
        assert!(is_newer("0.5", "0.4"));
        assert!(is_newer("1.2.1", "1.2.0"));
        assert!(is_newer("1.3", "1.2.9"));
        assert!(!is_newer("v1.0.0", "1.0"));
        assert!(!is_newer("1.0", "v1.0.0"));
        assert!(!is_newer("1.1.0", "1.2.0"));
        assert!(!is_newer("1.2.0", "1.2.0"));
        assert!(!is_newer("", "1.0"));
    }
}
