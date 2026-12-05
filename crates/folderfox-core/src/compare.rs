//! Pure Quick Compare engine for two directories/file sets (`FEN-031.2`).
//!
//! Strictly distinguishes metadata equality (`UnverifiedSameSizeMtime`) from
//! content-verified equality (`VerifiedEqual`): matching timestamps and sizes
//! are never reported as proven identical without a hash/byte check.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    pub rel_path: String,
    pub size: u64,
    pub mtime_secs: Option<u64>,
    pub content_hash: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareStatus {
    OnlyLeft,
    OnlyRight,
    DifferentSize,
    SameSizeDiffMtime,
    /// Size and mtime match, but content bytes have NOT been verified.
    UnverifiedSameSizeMtime,
    VerifiedEqual,
    VerifiedDifferent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareRow {
    pub rel_path: String,
    pub status: CompareStatus,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
}

/// Compares `left` and `right` file sets by relative path. Never mutates or syncs files.
pub fn compare_sets(
    left: &[FileFingerprint],
    right: &[FileFingerprint],
    case_insensitive: bool,
) -> Vec<CompareRow> {
    let key_of = |s: &str| if case_insensitive { s.to_lowercase() } else { s.to_string() };
    let mut map: BTreeMap<String, (Option<&FileFingerprint>, Option<&FileFingerprint>)> =
        BTreeMap::new();
    for f in left {
        map.entry(key_of(&f.rel_path)).or_default().0 = Some(f);
    }
    for f in right {
        map.entry(key_of(&f.rel_path)).or_default().1 = Some(f);
    }

    map.into_values()
        .map(|(l, r)| match (l, r) {
            (Some(a), None) => CompareRow {
                rel_path: a.rel_path.clone(),
                status: CompareStatus::OnlyLeft,
                left_size: Some(a.size),
                right_size: None,
            },
            (None, Some(b)) => CompareRow {
                rel_path: b.rel_path.clone(),
                status: CompareStatus::OnlyRight,
                left_size: None,
                right_size: Some(b.size),
            },
            (Some(a), Some(b)) => {
                let status = if a.size != b.size {
                    CompareStatus::DifferentSize
                } else if let (Some(ha), Some(hb)) = (a.content_hash, b.content_hash) {
                    if ha == hb {
                        CompareStatus::VerifiedEqual
                    } else {
                        CompareStatus::VerifiedDifferent
                    }
                } else if a.mtime_secs.is_some() && a.mtime_secs == b.mtime_secs {
                    CompareStatus::UnverifiedSameSizeMtime
                } else {
                    CompareStatus::SameSizeDiffMtime
                };
                CompareRow {
                    rel_path: a.rel_path.clone(),
                    status,
                    left_size: Some(a.size),
                    right_size: Some(b.size),
                }
            }
            (None, None) => unreachable!(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_size_and_mtime_is_unverified_until_hashed() {
        let a = FileFingerprint {
            rel_path: "doc.pdf".into(),
            size: 100,
            mtime_secs: Some(1_700_000_000),
            content_hash: None,
        };
        let rows = compare_sets(std::slice::from_ref(&a), std::slice::from_ref(&a), true);
        assert_eq!(rows[0].status, CompareStatus::UnverifiedSameSizeMtime);

        let mut h1 = a.clone();
        h1.content_hash = Some([1u8; 32]);
        let mut h2 = a;
        h2.content_hash = Some([2u8; 32]);
        assert_eq!(compare_sets(&[h1.clone()], &[h1.clone()], true)[0].status, CompareStatus::VerifiedEqual);
        assert_eq!(compare_sets(&[h1], &[h2], true)[0].status, CompareStatus::VerifiedDifferent);
    }
}
