//! The platform-free heart of Fract. Nothing in this crate talks to macOS, so
//! every rule about windows can be tested with plain data on any machine.
//!
//! - [`model`]: what Fract knows about apps and windows.
//! - [`classify`]: decides whether a window is tiled, floated or ignored.
//! - [`reactor`]: turns events from macOS into model changes and effects.
//! - [`ipc`]: the line-based JSON protocol spoken over the control socket.

pub mod classify;
pub mod ipc;
pub mod model;
pub mod reactor;
