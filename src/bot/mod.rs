//! Computer players (BOTS_SPEC.md). A bot decides from a `BotView` alone:
//! what a human in its seat could know.

use serde::{Deserialize, Serialize};

use crate::rules::{Action, BotPhase, BotView, TributeTask, legal_plays};

#[cfg(test)]
mod arena;
pub mod easy;
pub mod medium;
pub mod memory;
pub mod plan;
pub mod sim;
pub mod worker;

/// A bot seat's difficulty (BOTS_SPEC.md §1). On the wire a bare string,
/// e.g. `"Easy"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BotLevel {
    Easy,
    Medium,
    Hard,
}

impl BotLevel {
    /// Whether this level can be chosen yet: Easy and Medium; Hard is
    /// BOTS_SPEC.md §8 step 7.
    pub fn is_available(self) -> bool {
        matches!(self, BotLevel::Easy | BotLevel::Medium)
    }
}

/// The rules bot's move now (Easy's, and every level's quick answer), or
/// `None` if it has nothing to do. Medium's search runs on the bot thread
/// (`worker::think`); this is what it plays when the search has no answer
/// in time.
pub fn decide(view: &BotView) -> Option<Action> {
    easy::decide(view, &Style::default())
}

/// Whether `level` thinks on the bot thread.
pub fn searches(level: BotLevel) -> bool {
    matches!(level, BotLevel::Medium | BotLevel::Hard)
}

/// The plainest legal move, for when a bot's own choice was refused (a
/// bug): pass if allowed, else the first legal lead; the first tribute or
/// return option.
pub fn fallback(view: &BotView) -> Option<Action> {
    match &view.phase {
        BotPhase::Tribute { task } => Some(match task.as_ref()? {
            TributeTask::PayTribute { options } => Action::PayTribute { card: options[0] },
            TributeTask::ReturnTribute { options } => Action::ReturnTribute { card: options[0] },
        }),
        BotPhase::Playing { turn, to_beat, .. } => {
            if *turn != view.seat {
                return None;
            }
            if to_beat.is_some() {
                return Some(Action::Pass);
            }
            let play = legal_plays(&view.hand, None, view.level)
                .into_iter()
                .next()?;
            Some(Action::Play {
                cards: play.cards,
                declared: Some(play.combo),
            })
        }
    }
}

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
