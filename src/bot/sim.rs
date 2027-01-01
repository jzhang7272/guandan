//! Playing out the rest of a deal quickly (BOTS_SPEC.md §5.4): the engine
//! behind Medium's and Hard's search.
//!
//! The real `Match` keeps everything a table needs (undo points, history,
//! views); a simulation needs only the hands and the trick, so it has its
//! own small copy of the play rules (TECH_SPEC.md §3.8: turns, passing, the
//! end of a trick, 接风, going out, the end of the deal). The rules bot
//! plays every seat. Each seat's plan is kept between turns: playing a
//! planned combo just drops it from the plan, and only an unplanned play
//! (breaking a combo) makes the seat plan again.

use crate::rules::{Action, Card, Combo, Level, SeatId, TrickEntry};

use super::Style;
use super::easy::{choose_play, without};
use super::plan::{Plan, plan_hand};

/// A deal in progress, as a simulation sees it: every hand known.
#[derive(Clone, Debug)]
pub struct Sim {
    level: Level,
    hands: [Vec<Card>; 4],
    plans: [Option<Plan>; 4],
    turn: SeatId,
    /// The play to beat and who made it; `None` before the lead.
    best: Option<(SeatId, Combo)>,
    /// Who has passed since `best` was played.
    passed: [bool; 4],
    finish: Vec<SeatId>,
}

impl Sim {
    /// The deal at `turn`'s move: `best` is the trick's play to beat, and
    /// `trick` the trick so far (for who has passed since that play).
    pub fn new(
        level: Level,
        hands: [Vec<Card>; 4],
        turn: SeatId,
        best: Option<(SeatId, Combo)>,
        trick: &[TrickEntry],
        finish: &[SeatId],
    ) -> Sim {
        let mut passed = [false; 4];
        for entry in trick {
            match entry {
                TrickEntry::Played { .. } => passed = [false; 4],
                TrickEntry::Passed { seat } => passed[seat.index()] = true,
            }
        }
        Sim {
            level,
            hands,
            plans: Default::default(),
            turn,
            best,
            passed,
            finish: finish.to_vec(),
        }
    }

    /// Who has gone out so far, in order.
    pub fn finish(&self) -> &[SeatId] {
        &self.finish
    }

    fn counts(&self) -> [u8; 4] {
        self.hands.clone().map(|h| h.len() as u8)
    }

    fn is_active(&self, seat: SeatId) -> bool {
        !self.hands[seat.index()].is_empty()
    }

    fn next_active_after(&self, seat: SeatId) -> SeatId {
        let mut next = seat.next();
        while !self.is_active(next) {
            next = next.next();
        }
        next
    }

    /// The rules bot's move for the seat whose turn it is.
    pub fn rules_move(&mut self, style: &Style) -> Action {
        let seat = self.turn;
        let i = seat.index();
        if self.plans[i].is_none() {
            self.plans[i] = Some(plan_hand(&self.hands[i], self.level));
        }
        let plan = self.plans[i].as_ref().expect("just planned");
        let to_beat = self.best.as_ref().map(|(who, combo)| (*who, combo));
        choose_play(
            seat,
            self.level,
            self.counts(),
            style,
            None,
            &self.hands[i],
            plan,
            to_beat,
        )
    }

    /// Makes `action` for the seat whose turn it is. The caller must only
    /// pass legal moves (the rules bot's, or from `legal_plays`). Returns
    /// whether the deal is over.
    pub fn apply(&mut self, action: &Action) -> bool {
        let seat = self.turn;
        let i = seat.index();
        match action {
            Action::Play { cards, declared } => {
                let combo = declared.expect("simulated plays always declare a combo");
                debug_assert!(
                    self.best
                        .is_none_or(|(_, best)| crate::rules::beats(&combo, &best, self.level)),
                    "{combo:?} doesn't beat {:?}",
                    self.best
                );
                self.hands[i] = without(&self.hands[i], cards);
                self.plans[i] = self.plans[i].take().and_then(|mut plan| {
                    let at = plan.pieces.iter().position(|p| &p.cards == cards)?;
                    plan.pieces.swap_remove(at);
                    Some(plan)
                });
                self.best = Some((seat, combo));
                self.passed = [false; 4];
                if self.hands[i].is_empty() {
                    self.finish.push(seat);
                    if self.finish.contains(&seat.partner()) {
                        return true;
                    }
                }
                self.turn = self.next_active_after(seat);
            }
            Action::Pass => {
                let (best_seat, _) = self.best.expect("passing needs a play to beat");
                self.passed[i] = true;
                let over = crate::rules::SeatId::ALL
                    .into_iter()
                    .filter(|&s| s != best_seat && self.is_active(s))
                    .all(|s| self.passed[s.index()]);
                if over {
                    self.turn = if self.is_active(best_seat) {
                        best_seat
                    } else {
                        best_seat.partner()
                    };
                    self.best = None;
                    self.passed = [false; 4];
                } else {
                    self.turn = self.next_active_after(seat);
                }
            }
            other => panic!("not a play-phase move: {other:?}"),
        }
        false
    }

    /// Plays the deal to its end with the rules bot in every seat and
    /// scores it for `seat`'s team (`score`).
    pub fn play_out(mut self, style: &Style, seat: SeatId) -> i32 {
        loop {
            let action = self.rules_move(style);
            if self.apply(&action) {
                return score(&self.finish, seat);
            }
        }
    }
}

/// A finished deal for `seat`'s team: the levels the winners go up (3 for
/// first and second place, 2 for first and third, 1 otherwise), positive
/// if `seat`'s team went out first.
pub fn score(finish: &[SeatId], seat: SeatId) -> i32 {
    let first = finish[0];
    let points = match finish.iter().position(|&s| s == first.partner()) {
        Some(1) => 3,
        Some(2) => 2,
        _ => 1,
    };
    if first.team() == seat.team() {
        points
    } else {
        -points
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{DealMode, Level, Rank, deal_for};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn seat(i: u8) -> SeatId {
        SeatId::new(i).unwrap()
    }

    fn fresh(seed: u64) -> Sim {
        let mut rng = StdRng::seed_from_u64(seed);
        let level = Level(Rank::Two);
        let hands = deal_for(DealMode::Random, level, &mut rng).map(|h| h.cards().to_vec());
        Sim::new(level, hands, seat(0), None, &[], &[])
    }

    #[test]
    fn scores_follow_the_finishing_places() {
        let [a, b, c, d] = SeatId::ALL;
        assert_eq!(score(&[a, c], a), 3);
        assert_eq!(score(&[a, b, c], c), 2);
        assert_eq!(score(&[a, b, d], b), -1);
        assert_eq!(score(&[b, a, d], a), -2);
    }

    /// Whole deals run to an end, every seat's cards go, and the plans
    /// the simulation keeps stay true to the hands.
    #[test]
    fn simulated_deals_finish() {
        for seed in 0..40 {
            let mut sim = fresh(seed);
            let style = Style::default();
            let mut steps = 0;
            loop {
                steps += 1;
                assert!(steps < 1000, "a simulated deal that never ends");
                let action = sim.rules_move(&style);
                if sim.apply(&action) {
                    break;
                }
                for (hand, plan) in sim.hands.iter().zip(&sim.plans) {
                    if let Some(plan) = plan {
                        let mut planned: Vec<Card> =
                            plan.pieces.iter().flat_map(|p| p.cards.clone()).collect();
                        let mut held = hand.clone();
                        planned.sort();
                        held.sort();
                        assert_eq!(planned, held);
                    }
                }
            }
            let out = &sim.finish;
            let last = *out.last().unwrap();
            assert!(out.contains(&last.partner()));
        }
    }

    /// How fast whole deals play out; run with
    /// `cargo test --release sim_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn sim_speed() {
        let deals: u64 = std::env::var("SIM_DEALS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300);
        let start = std::time::Instant::now();
        let mut total = 0;
        for seed in 0..deals {
            total += fresh(seed).play_out(&Style::default(), seat(0));
        }
        let each = start.elapsed() / deals as u32;
        println!("{deals} whole deals, {each:?} each (score sum {total})");
    }
}
