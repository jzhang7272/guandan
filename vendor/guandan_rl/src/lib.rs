//! Parts of guandan-rl (MIT, see LICENSE and README.md): a Guandan rules
//! engine and the trained network that the Hard bot plays with.

// Kept close to the original, so not held to this project's lints.
#![allow(dead_code, clippy::all)]

pub mod cards;
pub mod features;
pub mod game;
pub mod moves;
pub mod net;
