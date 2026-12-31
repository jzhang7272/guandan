//! Computer players (BOTS_SPEC.md). A bot decides from a `BotView` alone:
//! what a human in its seat could know.

// Nothing outside the tests uses the bots until they join rooms
// (BOTS_SPEC.md §8 step 4); remove this then.
#![allow(dead_code)]

#[cfg(test)]
mod arena;
pub mod easy;
pub mod plan;

/// How a bot likes to play (BOTS_SPEC.md §5.5). Every setting runs 0–1 and
/// is neutral at 0.5; personalities, later, are presets of these.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Higher: bombs sooner, and feels threatened by an opponent's shrinking
    /// hand earlier.
    pub bomb_eagerness: f32,
    /// Higher: works harder to get the partner out.
    pub partner_support: f32,
    /// Higher: spends strong cards on ordinary tricks instead of saving them.
    pub risk: f32,
    /// Higher: leads long combos first; lower: singles and pairs first.
    pub combo_preference: f32,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            bomb_eagerness: 0.5,
            partner_support: 0.5,
            risk: 0.5,
            combo_preference: 0.5,
        }
    }
}
