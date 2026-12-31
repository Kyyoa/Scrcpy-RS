use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::SCRCPY_VERSION;
use crate::env_clean::scrubbed_command;
use crate::error::{Result, ScrcpyError};

/// Official GitHub release URL and SHA-256 for scrcpy-server v5.2
/// (verified from Genymobile/scrcpy v5.2 `SHA256SUMS.txt`).
pub const SERVER_DOWNLOAD_URL: &str =
    "https://github.com/Genymobile/scrcpy/releases/download/v5.2/scrcpy-server-v5.2";
pub const SERVER_EXPECTED_SHA256: &str =
    "24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56";

pub fn default_server_cache_path() -> Result<PathBuf> {
    let base = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .ok_or_else(|| ScrcpyError::Server("cannot resolve XDG_DATA_HOME or HOME".into()))?;
    Ok(base
        .join("scrcpy-rs")
        .join(format!("scrcpy-server-v{SCRCPY_VERSION}")))
}

pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

pub fn verify_official_server(path: &Path) -> Result<()> {
    let actual = sha256_file_hex(path)?;
    if actual != SERVER_EXPECTED_SHA256 {
        return Err(ScrcpyError::Server(format!(
            "SHA-256 mismatch for {}: got {actual}, expected {SERVER_EXPECTED_SHA256}",
            path.display()
        )));
    }
    Ok(())
}

pub fn ensure_server_binary(explicit: Option<&Path>, verbose: bool) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if !p.is_file() {
            return Err(ScrcpyError::Server(format!(
                "explicit server file not found: {}",
                p.display()
            )));
        }
        if verbose {
            eprintln!("[server] using explicit path: {}", p.display());
        }
        return Ok(p.to_path_buf());
    }

    let cache_path = default_server_cache_path()?;
    if cache_path.is_file() {
        verify_official_server(&cache_path)?;
        if verbose {
            eprintln!("[server] verified cached {}", cache_path.display());
        }
        return Ok(cache_path);
    }

    download_verified_server(&cache_path)
}

pub fn download_verified_server(dest: &Path) -> Result<PathBuf> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("download.tmp");
    eprintln!("[server] downloading official scrcpy-server-v{SCRCPY_VERSION}...");
    let status = scrubbed_command("curl")
        .args(["-fSL", "--retry", "3", "--max-time", "60", "-o"])
        .arg(&tmp)
        .arg(SERVER_DOWNLOAD_URL)
        .status()
        .map_err(|e| ScrcpyError::Server(format!("failed to invoke curl: {e}")))?;

    if !status.success() {
        let _ = fs::remove_file(&tmp);
        return Err(ScrcpyError::Server(format!(
            "curl download failed with status {status}"
        )));
    }

    if let Err(err) = verify_official_server(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    fs::rename(&tmp, dest)?;
    eprintln!(
        "[server] verified SHA-256 and saved to {}",
        dest.display()
    );
    Ok(dest.to_path_buf())
}
