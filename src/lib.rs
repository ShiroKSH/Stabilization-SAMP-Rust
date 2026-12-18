#![deny(unsafe_op_in_unsafe_fn)]
#![cfg(windows)]

pub mod counters;
pub mod edition;
pub mod executor;
#[cfg(target_arch = "x86")]
mod game_device;
pub mod geometry;
pub mod hardware;
pub mod renderer;
#[cfg(any(test, target_arch = "x86"))]
mod renderware;
pub mod settings;
#[cfg(target_arch = "x86")]
mod startup;
