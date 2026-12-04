//! The platform-free heart of Fract. Nothing in this crate talks to macOS, so
//! every rule about windows can be tested with plain data on any machine.
//!
//! - [`model`]: what Fract knows about apps and windows.
//! - [`classify`]: decides whether a window is tiled, floated or ignored.
//! - [`layout`]: the tiling tree and the frames it gives each window.
//! - [`command`]: the command language shared by the CLI and key bindings.
//! - [`keys`]: key binding names and matching them against key presses.
//! - [`config`]: the TOML config file.
//! - [`tidy`]: rewrites a config in the short form.
//! - [`tiling`]: keeps the tree in step with the windows and runs commands.
//! - [`reactor`]: turns events from macOS into model changes and effects.
//! - [`ipc`]: the line-based JSON protocol spoken over the control socket.

pub mod classify;
pub mod command;
pub mod config;
pub mod ipc;
pub mod keys;
pub mod layout;
pub mod model;
pub mod reactor;
pub mod tidy;
pub mod tiling;
