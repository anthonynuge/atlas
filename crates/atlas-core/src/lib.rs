//! Atlas core: undo journal, trash management, hashing, and deterministic
//! file operations. Everything here is offline, deterministic, and
//! independent of any AI component.
//!
//! Safety invariant: any function that mutates the filesystem records an
//! intent row in the journal *before* touching a file, and marks it `done`
//! after. `atlas undo` replays the journal in reverse.

pub mod db;
pub mod dupes;
pub mod error;
pub mod fsops;
pub mod hash;
pub mod index;
pub mod journal;
pub mod locks;
pub mod meta;
pub mod organize;
pub mod paths;
pub mod rename;
pub mod trash;
pub mod watch;

pub use error::{AtlasError, Result};
pub use paths::AtlasPaths;
