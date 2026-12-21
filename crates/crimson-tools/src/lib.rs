//! Crimson's tools: files, search, edits and commands, inside the project fence, with permission
//! modes. Also detects the operating system and shell.

pub mod command;
pub mod diff;
pub mod fence;
pub mod permissions;
pub mod platform;
pub mod shorten;
pub mod tools;

pub use fence::Fence;
pub use permissions::{Decision, Mode, Permissions};
pub use platform::Platform;
pub use tools::{Effect, FileChange, Output, Prepared, Spec, Workspace, prepare, specs};
