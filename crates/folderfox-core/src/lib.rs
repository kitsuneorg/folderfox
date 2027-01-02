//! `folderfox-core`: pure, platform-independent domain logic for FolderFox.
//!
//! Nothing in this crate performs blocking shell calls, network I/O, or UI work.
//! Every module is fast to compile and thoroughly unit-tested.

pub mod addrcmd;
pub mod aliases;
pub mod batch_rename;
#[cfg(any(test, feature = "test-util"))]
pub mod bench;
pub mod cloud_attr;
pub mod compare;
pub mod config;
pub mod custom_actions;
pub mod fsmove;
pub mod group;
pub mod hash;
pub mod i18n;
pub mod layouts;
pub mod log;
pub mod mime;
pub mod nlq;
pub mod organize;
pub mod perf;
pub mod propcols;
pub mod sessions;
pub mod shelf;
pub mod smart_collections;
pub mod split_tree;
pub mod tags;
pub mod toolbar;
pub mod transfer;
pub mod treemap;
pub mod ui_config;
pub mod util;
pub mod vpath;
pub mod window_id;
