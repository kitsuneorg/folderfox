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

/// Parses `value` only when it is the stored reference of `profile_id`.
#[allow(dead_code)]
pub fn ref_for_profile<'a>(value: &'a str, profile_id: &str) -> Option<&'a str> {
    parse_ref(value).filter(|id| *id == profile_id)
}

/// Whether `secret` needs to be stored in the keychain (empty = no secret).
/// Never inspects the value as a reference: a user password may start with
/// `secret-tool:` literally.
#[allow(dead_code)]
fn needs_store(secret: &str) -> bool {
    !secret.is_empty()
}

/// Spawned helpers must never hang forever on a locked keyring.
#[cfg(target_os = "linux")]
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(target_os = "linux")]
fn wait_with_timeout(child: &mut std::process::Child, what: &str) -> Result<std::process::ExitStatus, String> {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let msg = format!("{what} timed out after {}s", TIMEOUT.as_secs());
                return Err(msg);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let msg = format!("{what} wait failed: {e}");
                return Err(msg);
            }
        }
    }
}

/// Stores `secret` in the Linux Secret Service under `application=folderfox`, `profile=<id>`
/// and returns the opaque reference token `secret-tool:<id>`.
#[cfg(target_os = "linux")]
pub fn protect_secret(profile_id: &str, secret: &str) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    if !needs_store(secret) {
        return Ok(String::new());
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
    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = stdin.write_all(secret.as_bytes())
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("secret-tool write failed: {e}"));
    }
    let status = wait_with_timeout(&mut child, "secret-tool store")?;
    if status.success() {
        Ok(format_ref(profile_id))
    } else {
        Err(format!("secret-tool store exited with {status}"))
    }
}

/// Resolves the `secret-tool:<profile_id>` reference from the Linux Secret
/// Service. Non-prefixed values (legacy plaintext profiles) pass through
/// untouched. A reference for another profile is refused.
#[cfg(target_os = "linux")]
pub fn unprotect_secret(profile_id: &str, stored: &str) -> Result<String, String> {
    use std::process::{Command, Stdio};

    let Some(id) = parse_ref(stored) else {
        return Ok(stored.to_string());
    };
    if id != profile_id {
        let msg = format!("secret reference belongs to profile {id}, not {profile_id}");
        return Err(msg);
    }
    let mut child = Command::new("secret-tool")
        .args(["lookup", "application", "folderfox", "profile", profile_id])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("secret-tool lookup unavailable: {e}"))?;
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut out) = stdout {
            let _ = std::io::Read::read_to_end(out, &mut buf);
        }
        buf
    });
    let waited = wait_with_timeout(&mut child, "secret-tool lookup");
    let out = reader.join().unwrap_or_default();
    let status = waited?;
    if status.success() {
        return Ok(String::from_utf8_lossy(&out).into_owned());
    }
    Err(format!("secret-tool lookup exited with {status}"))
}

/// Deletes the stored Secret Service entry for `profile_id` when a profile is removed.
#[cfg(target_os = "linux")]
pub fn clear_secret(profile_id: &str) {
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new("secret-tool")
        .args(["clear", "application", "folderfox", "profile", profile_id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let _ = wait_with_timeout(&mut child, "secret-tool clear");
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
        assert_eq!(ref_for_profile(&token, "nextcloud-1"), Some("nextcloud-1"));
        assert_eq!(ref_for_profile(&token, "nextcloud-2"), None);
    }

    #[test]
    fn passwords_that_look_like_references_are_still_stored() {
        assert!(needs_store("secret-tool:nextcloud-1"));
        assert!(needs_store("plain-password"));
        assert!(!needs_store(""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mismatched_reference_is_refused_plaintext_passes_through() {
        assert!(unprotect_secret("mine", "secret-tool:other").is_err());
        assert_eq!(unprotect_secret("mine", "plain-password").unwrap(), "plain-password");
    }
}
