//! The rules bot (BOTS_SPEC.md §5.3): Easy on its own, and the player in
//! every Medium/Hard simulation.
//!
//! It plans its hand (`plan_hand`) and plays from the plan: the weakest
//! combo when leading, the cheapest combo that beats when following. It
//! keeps strong cards (control) for when they matter, beats its partner only
//! to go out or to shed a weak combo on a weak play, and bombs when it can still finish afterwards or an
//! opponent is close to going out. It looks only at its own hand and the
//! table: it doesn't remember which cards have been played.

use crate::rules::{
    Action, BotPhase, BotView, Card, Combo, Face, Level, Play, SeatId, TributeTask, beats,
    bomb_tier, face_value, legal_plays, natural_value,
};

use super::Style;
use super::memory::Memory;
use super::plan::{Plan, Planned, plan_hand};

/// What the bot does now, or `None` if it has nothing to do (not its turn,
/// no tribute owed).
pub fn decide(view: &BotView, style: &Style) -> Option<Action> {
    match &view.phase {
        BotPhase::Tribute { task } => match task.as_ref()? {
            TributeTask::PayTribute { options } => Some(Action::PayTribute {
                card: best_to_give(view, options, false),
            }),
            TributeTask::ReturnTribute { options } => Some(Action::ReturnTribute {
                card: best_to_give(view, options, true),
            }),
        },
        BotPhase::Playing {
            turn,
            to_beat,
            card_counts,
            ..
        } => {
            if *turn != view.seat {
                return None;
            }
            let plan = plan_hand(&view.hand, view.level);
            let to_beat = to_beat.as_ref().map(|(who, combo)| (*who, combo));
            Some(choose_play(
                view.seat,
                view.level,
                *card_counts,
                style,
                None,
                &view.hand,
                &plan,
                to_beat,
            ))
        }
    }
}

/// The rules bot's play for `seat` holding `hand` (planned as `plan`):
/// `to_beat` is the trick's play to beat and who made it. The core of
/// `decide`, also used by Medium (with its `memory`) and the simulations,
/// which keep plans between turns.
#[allow(clippy::too_many_arguments)]
pub(super) fn choose_play(
    seat: SeatId,
    level: Level,
    counts: [u8; 4],
    style: &Style,
    memory: Option<&Memory>,
    hand: &[Card],
    plan: &Plan,
    to_beat: Option<(SeatId, &Combo)>,
) -> Action {
    let table = Table {
        seat,
        level,
        counts,
        style,
        memory,
    };
    match to_beat {
        None => table.lead(plan),
        Some((who, combo)) => table.follow(hand, plan, who, combo),
    }
}

/// Which tribute or return card hurts the hand least: the one whose loss
/// leaves the best plan (for a return, ties go to the lowest card).
fn best_to_give(view: &BotView, options: &[Card], prefer_low: bool) -> Card {
    let mut best: Option<(i32, u8, Card)> = None;
    for &card in options {
        let rest = without(&view.hand, &[card]);
        let score = plan_hand(&rest, view.level).score();
        let value = if prefer_low {
            face_value(card.face(), view.level)
        } else {
            0
        };
        if best.is_none_or(|(s, v, _)| (score, value) < (s, v)) {
            best = Some((score, value, card));
        }
    }
    best.expect("the rules always offer at least one card").2
}

/// `hand` minus one copy of each card in `cards`.
pub(super) fn without(hand: &[Card], cards: &[Card]) -> Vec<Card> {
    let mut rest = hand.to_vec();
    for card in cards {
        if let Some(at) = rest.iter().position(|c| c == card) {
            rest.swap_remove(at);
        }
    }
    rest
}

fn play_planned(piece: &Planned) -> Action {
    Action::Play {
        cards: piece.cards.clone(),
        declared: Some(piece.combo),
    }
}

fn play_legal(play: &Play) -> Action {
    Action::Play {
        cards: play.cards.clone(),
        declared: Some(play.combo),
    }
}

/// How strong a combo is within its type, roughly 0–14 (bombs above all).
/// Only for choosing among the bot's own options.
pub(super) fn strength(combo: &Combo, level: Level) -> u8 {
    match *combo {
        Combo::Single(face) | Combo::Pair(face) => face_value(face, level),
        Combo::Triple(rank) | Combo::FullHouse { triple: rank } => {
            face_value(Face::Rank(rank), level)
        }
        Combo::Straight { top } | Combo::Tube { top } | Combo::Plate { top } => {
            natural_value(top) - 2
        }
        Combo::Bomb(bomb) => 100 + bomb_tier(&bomb),
    }
}

/// Strong enough that the bot expects to win the trick with it: bombs,
/// jokers and level cards, and runs topped by an Ace.
pub(super) fn is_control(combo: &Combo, level: Level) -> bool {
    matches!(combo, Combo::Bomb(_)) || strength(combo, level) >= 12
}

/// A partner's play up to this `strength` (about a Ten, or a run topped
/// by a Nine) probably won't win the trick …
const WEAK_PLAY: u8 = 7;
/// … so this bot may shed a combo up to this one (about a King) on it.
/// Measured over 40,000 deals against always passing: 50.4% won. Shedding
/// Aces too won 50.7%, within the noise, and looks wasteful to a partner.
const SPARE_COMBO: u8 = 10;

struct Table<'a> {
    seat: SeatId,
    level: Level,
    counts: [u8; 4],
    style: &'a Style,
    /// Medium's memory of the deal; Easy has none.
    memory: Option<&'a Memory>,
}

impl Table<'_> {
    /// Control for this bot: `is_control`, or, with a memory, a single or
    /// pair that nothing left can beat without a bomb.
    fn is_control(&self, combo: &Combo) -> bool {
        is_control(combo, self.level) || self.memory.is_some_and(|m| m.is_boss(combo))
    }

    fn count(&self, seat: SeatId) -> u8 {
        self.counts[seat.index()]
    }

    /// The fewest cards an opponent still in the deal holds (99 if none).
    fn opponent_min(&self) -> u8 {
        [self.seat.next(), self.seat.partner().next()]
            .into_iter()
            .map(|s| self.count(s))
            .filter(|&n| n > 0)
            .min()
            .unwrap_or(99)
    }

    /// An opponent is close enough to going out that tricks must be fought.
    fn under_threat(&self, owner: Option<SeatId>) -> bool {
        // 4–8 cards, 6 at neutral: more bomb-eager bots feel threatened
        // sooner.
        let limit = 4.0 + 4.0 * self.style.bomb_eagerness;
        let owner_close = owner.is_some_and(|s| f32::from(self.count(s)) <= limit);
        owner_close || self.opponent_min() <= 3
    }

    fn lead(&self, plan: &Plan) -> Action {
        if plan.pieces.len() == 1 {
            return play_planned(&plan.pieces[0]);
        }
        let mut non_bombs: Vec<&Planned> = plan.pieces.iter().filter(|p| !p.is_bomb()).collect();
        if non_bombs.is_empty() {
            let smallest = plan
                .pieces
                .iter()
                .min_by_key(|p| strength(&p.combo, self.level))
                .expect("a hand with cards has a plan");
            return play_planned(smallest);
        }

        // Help a partner who is nearly out: lead what they can follow.
        let partner = self.seat.partner();
        let partner_count = self.count(partner);
        let support = self.style.partner_support >= 0.25;
        if support && (1..=2).contains(&partner_count) && self.opponent_min() > 2 {
            let wanted = |p: &&&Planned| match p.combo {
                Combo::Single(_) => partner_count == 1,
                Combo::Pair(_) => partner_count == 2,
                _ => false,
            };
            if let Some(piece) = non_bombs
                .iter()
                .filter(wanted)
                .min_by_key(|p| strength(&p.combo, self.level))
            {
                return play_planned(piece);
            }
        }

        // Don't lead what an opponent about to go out can finish with.
        let opponent_min = self.opponent_min();
        let risky = |p: &&Planned| match p.combo {
            Combo::Single(_) => opponent_min == 1,
            Combo::Pair(_) => opponent_min == 2,
            _ => false,
        };
        if non_bombs.iter().any(|p| !risky(p)) {
            non_bombs.retain(|p| !risky(p));
        } else if opponent_min <= 2 {
            // Only risky ones left: lead the strongest, the hardest to beat.
            let strongest = non_bombs
                .iter()
                .max_by_key(|p| strength(&p.combo, self.level))
                .expect("not empty");
            return play_planned(strongest);
        }

        // Lead the weakest, keeping control for later; among equals, the
        // one that sheds the most cards (or the fewest, for a bot that
        // prefers small combos).
        let long_first = self.style.combo_preference >= 0.5;
        let weak: Vec<&&Planned> = non_bombs
            .iter()
            .filter(|p| !self.is_control(&p.combo))
            .collect();
        let pool: Vec<&&Planned> = if weak.is_empty() {
            non_bombs.iter().collect()
        } else {
            weak
        };
        let choice = pool
            .into_iter()
            .min_by_key(|p| {
                let size = p.cards.len() as i32;
                (
                    strength(&p.combo, self.level),
                    if long_first { -size } else { size },
                )
            })
            .expect("not empty");
        play_planned(choice)
    }

    /// The partner holds the trick with `current`. Leave it to them if it
    /// may well win. A weak play won't get past the next opponent anyway, so
    /// use it to shed the cheapest planned combo that beats it, but never
    /// break up the plan or spend control or a bomb on it.
    fn follow_partner(&self, plan: &Plan, current: &Combo) -> Action {
        // With the next opponent out, nobody is left to beat the partner.
        let wins_anyway = self.count(self.seat.next()) == 0;
        if wins_anyway || strength(current, self.level) > WEAK_PLAY {
            return Action::Pass;
        }
        plan.pieces
            .iter()
            .filter(|p| strength(&p.combo, self.level) <= SPARE_COMBO)
            .filter(|p| !self.is_control(&p.combo) && beats(&p.combo, current, self.level))
            .min_by_key(|p| strength(&p.combo, self.level))
            .map_or(Action::Pass, play_planned)
    }

    fn follow(&self, hand: &[Card], plan: &Plan, owner: SeatId, current: &Combo) -> Action {
        // Going out beats every other consideration.
        if plan.pieces.len() == 1 && beats(&plan.pieces[0].combo, current, self.level) {
            return play_planned(&plan.pieces[0]);
        }
        if owner == self.seat.partner() {
            return self.follow_partner(plan, current);
        }
        let threat = self.under_threat(Some(owner));
        // Keep control for when it matters, unless this bot likes risk.
        let save_control = !threat && plan.non_bombs() > 2 && self.style.risk <= 0.5;

        // 1. A combo from the plan that beats it.
        let planned = plan
            .pieces
            .iter()
            .filter(|p| !p.is_bomb() && beats(&p.combo, current, self.level))
            .min_by_key(|p| strength(&p.combo, self.level));
        if let Some(piece) = planned
            && !(save_control && self.is_control(&piece.combo))
        {
            return play_planned(piece);
        }

        // 2. Break up the plan, if it costs little.
        let options = legal_plays(hand, Some(current), self.level);
        let mut best_break: Option<(i32, u8, &Play)> = None;
        let ordinary = |p: &&Play| {
            let bomb = matches!(p.combo, Combo::Bomb(_));
            let saved = save_control && self.is_control(&p.combo);
            !bomb && !saved
        };
        for play in options.iter().filter(ordinary) {
            let rest = plan_hand(&without(hand, &play.cards), self.level);
            if rest.bombs() < plan.bombs() {
                continue; // never break a bomb for an ordinary play
            }
            let extra = (rest.non_bombs() as i32 + 1) - plan.non_bombs() as i32;
            let acceptable = extra <= 0 || (threat && extra <= 1);
            let key = (extra, strength(&play.combo, self.level));
            if acceptable && best_break.is_none_or(|(e, s, _)| key < (e, s)) {
                best_break = Some((key.0, key.1, play));
            }
        }
        if let Some((_, _, play)) = best_break {
            return play_legal(play);
        }

        // 3. A bomb, if it's worth it.
        let bomb = plan
            .pieces
            .iter()
            .filter(|p| p.is_bomb() && beats(&p.combo, current, self.level))
            .min_by_key(|p| strength(&p.combo, self.level));
        if let Some(bomb) = bomb {
            // After bombing the bot leads: can it still finish? Count the
            // plays it might lose against those it expects to win.
            let rest = plan.pieces.iter().filter(|p| *p != bomb);
            let (strong, weak): (Vec<&Planned>, Vec<&Planned>) =
                rest.partition(|p| self.is_control(&p.combo));
            let slack = (self.style.bomb_eagerness * 2.0).round() as usize;
            let can_finish = weak.len() <= strong.len() + slack;
            if threat || can_finish {
                return play_planned(bomb);
            }
        }
        Action::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::test_util::cards;
    use crate::rules::{DealStart, Progress, Rank};

    fn seat(i: u8) -> SeatId {
        SeatId::new(i).unwrap()
    }

    /// Seat 0 to act at level Two, holding `hand`; `to_beat` from `owner`;
    /// card counts for seats 1–3.
    fn view(hand: &str, to_beat: Option<(u8, Combo)>, counts: [u8; 3]) -> BotView {
        let hand = cards(hand);
        BotView {
            seat: seat(0),
            level: Level(Rank::Two),
            progress: Progress::default(),
            phase: BotPhase::Playing {
                turn: seat(0),
                to_beat: to_beat.map(|(who, combo)| (seat(who), combo)),
                trick: vec![],
                history: vec![],
                finish_order: vec![],
                card_counts: [hand.len() as u8, counts[0], counts[1], counts[2]],
                deal_start: DealStart::AntiTribute { leader: seat(0) },
            },
            hand,
        }
    }

    fn act(view: &BotView) -> Action {
        decide(view, &Style::default()).expect("seat 0 must act")
    }

    fn played(action: &Action) -> Option<Combo> {
        match action {
            Action::Play { declared, .. } => *declared,
            _ => None,
        }
    }

    fn single(rank: Rank) -> Combo {
        Combo::Single(Face::Rank(rank))
    }

    #[test]
    fn leads_the_weakest_combo() {
        let v = view("3S 9D 9C KS KD KC QH", None, [20, 20, 20]);
        assert_eq!(played(&act(&v)), Some(single(Rank::Three)));
    }

    #[test]
    fn goes_out_when_it_can() {
        let v = view(
            "8S 8D",
            Some((1, Combo::Pair(Face::Rank(Rank::Five)))),
            [20, 20, 20],
        );
        assert_eq!(played(&act(&v)), Some(Combo::Pair(Face::Rank(Rank::Eight))));
    }

    #[test]
    fn sheds_a_weak_card_on_the_partners_weak_play() {
        let v = view("4S 9D KC", Some((2, single(Rank::Three))), [20, 20, 20]);
        assert_eq!(played(&act(&v)), Some(single(Rank::Four)));
    }

    #[test]
    fn leaves_the_partners_strong_play_alone() {
        let v = view("3S 9D KC", Some((2, single(Rank::Queen))), [20, 20, 20]);
        assert_eq!(act(&v), Action::Pass);
    }

    #[test]
    fn leaves_the_partners_trick_alone_when_it_wins_anyway() {
        // Seat 1, the only player left to act, is out.
        let v = view("4S 9D KC", Some((2, single(Rank::Three))), [0, 20, 20]);
        assert_eq!(act(&v), Action::Pass);
    }

    #[test]
    fn spends_nothing_good_to_beat_the_partner() {
        // Only a pair to break, an Ace, a joker and a bomb beat the Nine.
        let hand = "3S 4D TS TD AC BJ 6S 6D 6C 6H";
        let v = view(hand, Some((2, single(Rank::Nine))), [20, 20, 20]);
        assert_eq!(act(&v), Action::Pass);
    }

    #[test]
    fn beats_an_opponent_with_the_cheapest_planned_combo() {
        let v = view(
            "3S 7D QC KH KD",
            Some((1, single(Rank::Five))),
            [20, 20, 20],
        );
        assert_eq!(played(&act(&v)), Some(single(Rank::Seven)));
    }

    #[test]
    fn saves_jokers_early_but_not_against_a_threat() {
        // Only a joker beats the Ace; plenty of other plays left.
        let hand = "BJ 3S 5D 7C 9H JS";
        let early = view(hand, Some((1, single(Rank::Ace))), [20, 20, 20]);
        assert_eq!(act(&early), Action::Pass);
        let threat = view(hand, Some((1, single(Rank::Ace))), [2, 20, 20]);
        assert_eq!(played(&act(&threat)), Some(Combo::Single(Face::BigJoker)));
    }

    #[test]
    fn bombs_an_opponent_about_to_go_out() {
        let hand = "6S 6D 6C 6H 3S 5D 8C TD QS";
        let calm = view(
            hand,
            Some((1, Combo::Pair(Face::Rank(Rank::Ace)))),
            [20, 20, 20],
        );
        assert_eq!(act(&calm), Action::Pass);
        let threat = view(
            hand,
            Some((1, Combo::Pair(Face::Rank(Rank::Ace)))),
            [3, 20, 20],
        );
        assert!(matches!(played(&act(&threat)), Some(Combo::Bomb(_))));
    }

    #[test]
    fn bombs_early_when_it_can_still_finish() {
        // Two bombs and one weak pair: bombing now wins the lead, the pair
        // goes out next, and the other bomb is spare.
        let hand = "6S 6D 6C 6H 9S 9D 9C 9H 3S 3D";
        let v = view(
            hand,
            Some((1, Combo::Pair(Face::Rank(Rank::Ace)))),
            [20, 20, 20],
        );
        assert!(matches!(played(&act(&v)), Some(Combo::Bomb(_))));
    }

    #[test]
    fn avoids_leading_a_single_into_a_one_card_opponent() {
        let v = view("3S 8D 8C", None, [1, 20, 20]);
        assert_eq!(played(&act(&v)), Some(Combo::Pair(Face::Rank(Rank::Eight))));
    }

    #[test]
    fn helps_a_partner_with_one_card_left() {
        let v = view("3S 8D 8C 9S 9D", None, [20, 1, 20]);
        assert_eq!(played(&act(&v)), Some(single(Rank::Three)));
    }

    #[test]
    fn not_its_turn() {
        let mut v = view("3S", None, [20, 20, 20]);
        if let BotPhase::Playing { turn, .. } = &mut v.phase {
            *turn = seat(1);
        }
        assert_eq!(decide(&v, &Style::default()), None);
    }
}
