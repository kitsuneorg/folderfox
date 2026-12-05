//! Linux Secret Service credential storage for `folderfox-cloud` (`FEN-014.3`).
//!
//! Uses the standard `libsecret` CLI (`secret-tool`) when a FreeDesktop Secret
//! Service daemon (GNOME Keyring / KWallet / KeePassXC) is running, storing only
//! an opaque reference token `secret-tool:<profile_id>` inside `clouds.json`.
//! Falls back gracefully if no Secret Service daemon is available (e.g. headless
//! or minimal sessions).

#[allow(dead_code)]
pub const REF_PREFIX: &str = "secret-tool:";

#[allow(dead_code)]
pub fn format_ref(profile_id: &str) -> String {
    format!("{REF_PREFIX}{profile_id}")
}

#[allow(dead_code)]
pub fn parse_ref(value: &str) -> Option<&str> {
    value.strip_prefix(REF_PREFIX).filter(|id| !id.is_empty())
}

/// Stores `secret` in the Linux Secret Service under `application=folderfox`, `profile=<id>`
/// and returns the opaque reference token `secret-tool:<id>`.
#[cfg(target_os = "linux")]
pub fn protect_secret(profile_id: &str, secret: &str) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    if secret.is_empty() || parse_ref(secret).is_some() {
        return Ok(secret.to_string());
    }
    let label = format!("FolderFox Cloud ({profile_id})");
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label",
            &label,
            "application",
            "folderfox",
            "profile",
            profile_id,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("secret-tool unavailable: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(secret.as_bytes())
            .map_err(|e| format!("secret-tool write failed: {e}"))?;
    }
    let status = child
        .wait()
        .map_err(|e| format!("secret-tool wait failed: {e}"))?;
    if status.success() {
        Ok(format_ref(profile_id))
    } else {
        Err(format!("secret-tool store exited with {status}"))
    }
}

/// Resolves a `secret-tool:<id>` reference from the Linux Secret Service.
/// Non-prefixed values (legacy plaintext profiles) pass through untouched.
#[cfg(target_os = "linux")]
pub fn unprotect_secret(stored: &str) -> Result<String, String> {
    use std::process::Command;

    let Some(profile_id) = parse_ref(stored) else {
        return Ok(stored.to_string());
    };
    let lookup = |app: &str| {
        Command::new("secret-tool")
            .args(["lookup", "application", app, "profile", profile_id])
            .output()
            .map_err(|e| format!("secret-tool lookup unavailable: {e}"))
    };
    let out = lookup("folderfox")?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!("secret-tool lookup exited with {}", out.status))
}

/// Deletes the stored Secret Service entry for `profile_id` when a profile is removed.
#[cfg(target_os = "linux")]
pub fn clear_secret(profile_id: &str) {
    let _ = std::process::Command::new("secret-tool")
        .args(["clear", "application", "folderfox", "profile", profile_id])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_token_roundtrip() {
        let token = format_ref("nextcloud-1");
        assert_eq!(token, "secret-tool:nextcloud-1");
        assert_eq!(parse_ref(&token), Some("nextcloud-1"));
        assert_eq!(parse_ref("secret-tool:"), None);
        assert_eq!(parse_ref("dpapi:abc"), None);
        assert_eq!(parse_ref("plaintext"), None);
    }
}
