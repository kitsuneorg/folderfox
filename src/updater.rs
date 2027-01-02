//! The updater (`folderfox_services::updater`) in the running program: the daily
//! check, the redraws while it goes on and the restart.

use std::time::Duration;

use gpui_kit::{App, AppContext as _};

pub use folderfox_services::updater::*;

/// Release track used when selecting updates from GitHub Releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

/// Compares two SemVer 2.0 version strings, ignoring leading `v` and build
/// metadata (`+...`) and ordering prerelease identifiers per SemVer 2.0 §11.
fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn split(v: &str) -> ([u64; 3], Option<Vec<&str>>) {
        let v = v.trim().trim_start_matches(['v', 'V']);
        let v = v.split('+').next().unwrap_or(v);
        let (core_s, pre_s) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (v, None),
        };
        let mut core = [0u64; 3];
        for (slot, part) in core.iter_mut().zip(core_s.split('.')) {
            *slot = part.parse::<u64>().unwrap_or(0);
        }
        let pre = pre_s.filter(|p| !p.is_empty()).map(|p| p.split('.').collect());
        (core, pre)
    }
    let (core_a, pre_a) = split(a);
    let (core_b, pre_b) = split(b);
    let ord = core_a.cmp(&core_b);
    if ord != Ordering::Equal {
        return ord;
    }
    match (pre_a, pre_b) {
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(pa), Some(pb)) => {
            for (ia, ib) in pa.iter().zip(pb.iter()) {
                let a_num = !ia.is_empty() && ia.bytes().all(|b| b.is_ascii_digit());
                let b_num = !ib.is_empty() && ib.bytes().all(|b| b.is_ascii_digit());
                let id_ord = match (a_num, b_num) {
                    (true, true) => match (ia.parse::<u64>(), ib.parse::<u64>()) {
                        (Ok(na), Ok(nb)) => na.cmp(&nb),
                        _ => ia.len().cmp(&ib.len()).then_with(|| ia.cmp(ib)),
                    },
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => ia.cmp(ib),
                };
                if id_ord != Ordering::Equal {
                    return id_ord;
                }
            }
            pa.len().cmp(&pb.len())
        }
    }
}

/// Selects the newest eligible GitHub release object for `channel` strictly
/// newer than `current_ver`.
///
/// Drafts are always ignored. `Stable` ignores prereleases; `Beta` considers
/// both stable and prerelease builds and picks the highest version.
pub fn pick_release_for_channel<'a>(
    releases: &'a [serde_json::Value],
    current_ver: &str,
    channel: UpdateChannel,
) -> Option<&'a serde_json::Value> {
    let mut best: Option<(&'a serde_json::Value, &str)> = None;
    for release in releases {
        if release.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let is_prerelease = release.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false);
        if channel == UpdateChannel::Stable && is_prerelease {
            continue;
        }
        let Some(tag) = release.get("tag_name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let ver = tag.trim_start_matches('v');
        if ver.is_empty() || !compare_semver(ver, current_ver).is_gt() {
            continue;
        }
        match best {
            None => best = Some((release, ver)),
            Some((_, best_ver)) if compare_semver(ver, best_ver).is_gt() => {
                best = Some((release, ver));
            }
            Some(_) => {}
        }
    }
    best.map(|(release, _)| release)
}

/// Looks for an update once a day, 30 s after the start at the earliest.
pub fn start_background(cx: &mut App) {
    let mut daily = Daily::start();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(30)).await;
        loop {
            if cx.update(|cx| crate::settings::General::get(cx).auto_update) && daily.due() {
                cx.update(|cx| check(false, cx));
            }
            // The program can stay in the tray for weeks.
            cx.background_executor().timer(Duration::from_secs(3600)).await;
        }
    })
    .detach();
}

/// Checks in the background; the windows are redrawn as it goes on.
pub fn check(force: bool, cx: &mut App) {
    let Some(turn) = Turn::take() else { return };
    let mirror = crate::settings::General::get(cx).update_mirror;
    let work = cx.background_spawn(async move {
        let _turn = turn;
        check_and_stage(&mirror, force)
    });
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        while progress().is_some() {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        publish(&work.await, force);
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// Ends the program and starts the new version.
pub fn restart(cx: &mut App) -> Result<(), String> {
    restart_guard(crate::has_active_jobs())?;
    crate::settings_file::restart(cx)
}

#[cfg(test)]
mod tests {
    use super::{UpdateChannel, pick_release_for_channel};
    use serde_json::json;

    #[test]
    fn stable_ignores_prereleases_and_drafts() {
        let releases = vec![
            json!({ "tag_name": "v0.13.0-beta.1", "prerelease": true, "draft": false }),
            json!({ "tag_name": "v0.14.0", "prerelease": false, "draft": true }),
            json!({ "tag_name": "v0.12.1", "prerelease": false, "draft": false }),
            json!({ "tag_name": "v0.12.0", "prerelease": false, "draft": false }),
        ];
        let picked = pick_release_for_channel(&releases, "0.12.0", UpdateChannel::Stable);
        assert_eq!(picked.and_then(|r| r["tag_name"].as_str()), Some("v0.12.1"));
        assert!(pick_release_for_channel(&releases, "0.12.1", UpdateChannel::Stable).is_none());
    }

    #[test]
    fn beta_picks_newest_prerelease_or_stable() {
        let releases = vec![
            json!({ "tag_name": "v0.12.0-beta.2", "prerelease": true, "draft": false }),
            json!({ "tag_name": "v0.12.0-beta.10", "prerelease": true, "draft": false }),
            json!({ "tag_name": "v0.13.0", "prerelease": false, "draft": true }),
            json!({ "tag_name": "v0.11.9", "prerelease": false, "draft": false }),
        ];
        let picked = pick_release_for_channel(&releases, "0.12.0-beta.1", UpdateChannel::Beta);
        assert_eq!(picked.and_then(|r| r["tag_name"].as_str()), Some("v0.12.0-beta.10"));

        // Stable release of the same core version outranks prerelease.
        let mut with_stable = releases.clone();
        with_stable.push(json!({ "tag_name": "v0.12.0", "prerelease": false, "draft": false }));
        let picked = pick_release_for_channel(&with_stable, "0.12.0-beta.10", UpdateChannel::Beta);
        assert_eq!(picked.and_then(|r| r["tag_name"].as_str()), Some("v0.12.0"));

        assert!(pick_release_for_channel(&with_stable, "0.12.0", UpdateChannel::Beta).is_none());
    }

    #[test]
    fn prerelease_ordering_follows_semver() {
        let releases = vec![
            json!({ "tag_name": "v0.12.0-alpha.5", "prerelease": true, "draft": false }),
            json!({ "tag_name": "v0.12.0-beta.2", "prerelease": true, "draft": false }),
            json!({ "tag_name": "v0.12.0-rc.1", "prerelease": true, "draft": false }),
        ];
        assert_eq!(
            pick_release_for_channel(&releases, "0.12.0-alpha.5", UpdateChannel::Beta)
                .and_then(|r| r["tag_name"].as_str()),
            Some("v0.12.0-rc.1")
        );
        assert_eq!(
            pick_release_for_channel(&releases, "0.12.0-beta.2", UpdateChannel::Beta)
                .and_then(|r| r["tag_name"].as_str()),
            Some("v0.12.0-rc.1")
        );
        assert!(pick_release_for_channel(&releases, "0.12.0-rc.1", UpdateChannel::Beta).is_none());

        let mut with_stable = releases;
        with_stable.push(json!({ "tag_name": "v0.12.0", "prerelease": false, "draft": false }));
        assert_eq!(
            pick_release_for_channel(&with_stable, "0.12.0-rc.1", UpdateChannel::Beta)
                .and_then(|r| r["tag_name"].as_str()),
            Some("v0.12.0")
        );
    }

    #[test]
    fn update_channel_defaults_to_stable_and_roundtrips() {
        assert_eq!(UpdateChannel::default(), UpdateChannel::Stable);
        let json = serde_json::to_string(&UpdateChannel::Beta).unwrap();
        let parsed: UpdateChannel = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, UpdateChannel::Beta);
    }
}
