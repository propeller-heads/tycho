//! Algebra Integral: the parts every DEX built on it shares.
//!
//! A DEX reaches these through its own protocol system and lists the plugin implementations it
//! deploys in a file of [`plugin::deployments`], which registers them in [`plugin::registry`].

mod decoder;
pub mod plugin;
pub mod state;
mod swap_math;
