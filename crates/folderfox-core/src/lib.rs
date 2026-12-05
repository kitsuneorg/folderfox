//! `folderfox-core`: pure, platform-independent domain logic for FolderFox.
//!
//! Nothing in this crate performs blocking shell calls, network I/O, or UI work.
//! Every module is fast to compile and thoroughly unit-tested.

pub mod addrcmd;
pub mod aliases;
pub mod batch_rename;
pub mod capabilities;
pub mod compare;
pub mod config;
pub mod custom_actions;
pub mod fsmove;
pub mod group;
pub mod layouts;
pub mod openrules;
pub mod organize;
pub mod propcols;
pub mod scheduler;
pub mod sessions;
pub mod shelf;
pub mod smart_collections;
pub mod split_tree;
pub mod tags;
pub mod thumbcache;
pub mod toolbar;
pub mod transfer;
pub mod treemap;
