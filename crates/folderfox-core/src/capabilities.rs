//! Operation-aware Capability API for FolderFox file sources (FEN-014.1).
//!
//! Provides a thin, backend-agnostic capability query used by the UI, Command
//! Registry, Operation Dock, and Local API without introducing a heavy VFS.
//!
//! Important: a `Support::Supported` answer is advisory for UI/routing;
//! executors must still re-check permissions, collisions, and live state at
//! execution time.

/// File or source operation whose availability is queried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    List,
    Read,
    Write,
    Rename,
    Copy,
    Move,
    Trash,
    Watch,
    RandomAccess,
    AtomicMove,
    Resume,
    Metadata,
}

/// High-level source backend category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    LocalFs,
    NetworkShare,
    Archive { writable: bool },
    Cloud { supports_rename: bool, supports_trash: bool },
    Mtp,
}

/// Result of a capability query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Supported,
    Unsupported(&'static str),
    Unknown(&'static str),
}

impl Support {
    pub fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Supported => None,
            Self::Unsupported(r) | Self::Unknown(r) => Some(r),
        }
    }
}

/// Context describing the source, target item, and optional destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapabilityContext {
    pub source: SourceKind,
    pub destination: Option<SourceKind>,
    pub read_only: bool,
    pub disconnected: bool,
    pub same_volume: Option<bool>,
}

impl CapabilityContext {
    pub fn local() -> Self {
        Self {
            source: SourceKind::LocalFs,
            destination: None,
            read_only: false,
            disconnected: false,
            same_volume: None,
        }
    }
}

/// Queries whether `op` is supported for `ctx`.
pub fn capability(op: Operation, ctx: &CapabilityContext) -> Support {
    if ctx.disconnected {
        return Support::Unsupported("source is disconnected or offline");
    }

    let is_mutating = matches!(
        op,
        Operation::Write | Operation::Rename | Operation::Move | Operation::Trash | Operation::AtomicMove
    );
    if ctx.read_only && is_mutating {
        return Support::Unsupported("source is read-only");
    }

    match ctx.source {
        SourceKind::LocalFs => match op {
            Operation::List
            | Operation::Read
            | Operation::Write
            | Operation::Rename
            | Operation::Copy
            | Operation::Move
            | Operation::Trash
            | Operation::Watch
            | Operation::RandomAccess
            | Operation::Resume
            | Operation::Metadata => Support::Supported,
            Operation::AtomicMove => match (ctx.destination, ctx.same_volume) {
                (Some(SourceKind::LocalFs) | None, Some(true)) => Support::Supported,
                (Some(SourceKind::LocalFs) | None, Some(false)) => {
                    Support::Unsupported("cross-volume move is not atomic")
                }
                (Some(_), _) => Support::Unsupported("cross-backend move is not atomic"),
                (None, None) => Support::Unknown("destination volume unknown"),
            },
        },
        SourceKind::NetworkShare => match op {
            Operation::List
            | Operation::Read
            | Operation::Write
            | Operation::Rename
            | Operation::Copy
            | Operation::Move
            | Operation::RandomAccess
            | Operation::Metadata => Support::Supported,
            Operation::Watch => Support::Unknown("network share watch depends on server"),
            Operation::Trash => Support::Unsupported("network shares do not guarantee Recycle Bin"),
            Operation::Resume => Support::Unknown("resume depends on SMB/server stability"),
            Operation::AtomicMove => match (ctx.destination, ctx.same_volume) {
                (Some(SourceKind::NetworkShare), Some(true)) => {
                    Support::Unknown("server-side atomic rename depends on share")
                }
                _ => Support::Unsupported("cross-volume or remote move is not atomic"),
            },
        },
        SourceKind::Archive { writable } => match op {
            Operation::List | Operation::Read | Operation::Copy | Operation::Metadata => {
                Support::Supported
            }
            Operation::Write | Operation::Rename | Operation::Move => {
                if writable {
                    Support::Supported
                } else {
                    Support::Unsupported("archive format is read-only")
                }
            }
            Operation::Trash => Support::Unsupported("archives do not support Recycle Bin"),
            Operation::Watch => Support::Unsupported("archive contents cannot be watched directly"),
            Operation::RandomAccess => Support::Unknown("depends on archive compression format"),
            Operation::AtomicMove => Support::Unsupported("archive operations are not atomic"),
            Operation::Resume => Support::Unsupported("archive streaming does not support resume"),
        },
        SourceKind::Cloud { supports_rename, supports_trash } => match op {
            Operation::List | Operation::Read | Operation::Write | Operation::Copy | Operation::Metadata => {
                Support::Supported
            }
            Operation::Rename | Operation::Move => {
                if supports_rename {
                    Support::Supported
                } else {
                    Support::Unsupported("cloud backend does not support rename/move")
                }
            }
            Operation::Trash => {
                if supports_trash {
                    Support::Supported
                } else {
                    Support::Unsupported("cloud backend does not support remote trash")
                }
            }
            Operation::Watch => Support::Unsupported("cloud sources use polling, not FS watch"),
            Operation::RandomAccess | Operation::Resume => {
                Support::Unknown("depends on cloud HTTP Range / protocol support")
            }
            Operation::AtomicMove => Support::Unsupported("cloud move is not atomic"),
        },
        SourceKind::Mtp => match op {
            Operation::List | Operation::Read | Operation::Copy | Operation::Metadata => {
                Support::Supported
            }
            Operation::Write | Operation::Rename | Operation::Move => {
                Support::Unknown("depends on MTP device permissions and state")
            }
            Operation::Trash => Support::Unsupported("MTP devices do not have a Recycle Bin"),
            Operation::Watch => Support::Unsupported("MTP watch is not reliably supported"),
            Operation::RandomAccess | Operation::Resume | Operation::AtomicMove => {
                Support::Unsupported("MTP protocol does not support this operation")
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_fs_read_only_blocks_mutations_only() {
        let mut ctx = CapabilityContext::local();
        ctx.read_only = true;
        assert!(capability(Operation::List, &ctx).is_supported());
        assert!(capability(Operation::Read, &ctx).is_supported());
        assert!(capability(Operation::Copy, &ctx).is_supported());
        assert!(!capability(Operation::Write, &ctx).is_supported());
        assert!(!capability(Operation::Rename, &ctx).is_supported());
        assert!(!capability(Operation::Trash, &ctx).is_supported());
    }

    #[test]
    fn cross_volume_move_is_not_atomic() {
        let mut same = CapabilityContext::local();
        same.destination = Some(SourceKind::LocalFs);
        same.same_volume = Some(true);
        assert_eq!(capability(Operation::AtomicMove, &same), Support::Supported);

        let mut cross = same;
        cross.same_volume = Some(false);
        assert!(matches!(capability(Operation::AtomicMove, &cross), Support::Unsupported(_)));
    }

    #[test]
    fn archive_and_cloud_and_mtp_respect_backend_limits() {
        let ro_arc = CapabilityContext {
            source: SourceKind::Archive { writable: false },
            destination: None,
            read_only: false,
            disconnected: false,
            same_volume: None,
        };
        assert!(capability(Operation::List, &ro_arc).is_supported());
        assert!(matches!(capability(Operation::Write, &ro_arc), Support::Unsupported(_)));
        assert!(matches!(capability(Operation::Trash, &ro_arc), Support::Unsupported(_)));

        let webdav_no_rename = CapabilityContext {
            source: SourceKind::Cloud { supports_rename: false, supports_trash: false },
            destination: None,
            read_only: false,
            disconnected: false,
            same_volume: None,
        };
        assert!(matches!(capability(Operation::Rename, &webdav_no_rename), Support::Unsupported(_)));
        assert!(matches!(capability(Operation::Resume, &webdav_no_rename), Support::Unknown(_)));

        let mtp_offline = CapabilityContext {
            source: SourceKind::Mtp,
            destination: None,
            read_only: false,
            disconnected: true,
            same_volume: None,
        };
        assert!(matches!(capability(Operation::List, &mtp_offline), Support::Unsupported(_)));
    }
}
