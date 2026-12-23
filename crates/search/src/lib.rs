//! Search over folders, written for Linework from the ground up: the walk, the
//! ignore rules and (next) the matching are this crate's own.
pub mod account;
pub mod hexcode;
pub mod ignore;
pub mod input;
pub mod matcher;
pub mod options;
pub mod pick;
pub mod plan;
pub mod searcher;
pub mod settings;
pub mod crew;
pub mod turns;
#[cfg(windows)]
pub mod pieces;
#[cfg(windows)]
mod read;
#[cfg(windows)]
pub mod walk;
#[cfg(windows)]
pub mod stream;
#[cfg(windows)]
pub mod sweep;
