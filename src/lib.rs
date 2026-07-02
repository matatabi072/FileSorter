//! file_sorter コア。CLI と GUI の 2 バイナリで共有する。

pub mod config;
pub mod config_io;
pub mod datetime;
pub mod engine;
pub mod log;
pub mod rules;
pub mod runner;
pub mod template;
pub mod undo;
pub mod watcher;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
