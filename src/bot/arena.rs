//! Bot-vs-bot games, for tests (BOTS_SPEC.md §7): checks that bots only
//! make legal moves, and measures how strong one kind is against another.
//!
//! Deals follow each other like a real match (levels, tribute, a new match
//! after a win), using the real rules. Each bot only gets its `BotView`.

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use crate::rules::{
    Action, ActionOutcome, BotPhase, BotView, Card, DealEnd, DealLog, DealMode, DealResult, Match,
    Progress, SeatId, TributeTask, bot_view_for, deal_for, legal_plays,
};

use super::Style;
use super::easy;
use super::hard;
use super::medium::{self, Budget};

/// A bot: what it does given its view, or `None` with nothing to do.
pub type Policy = fn(&BotView, &mut StdRng) -> Option<Action>;

pub fn easy_policy(view: &BotView, _rng: &mut StdRng) -> Option<Action> {
    easy::decide(view, &Style::default())
}

/// Medium with a fixed number of playouts per searched decision (no clock,
/// so games are repeatable).
pub fn medium_policy<const PLAYOUTS: usize>(view: &BotView, rng: &mut StdRng) -> Option<Action> {
    let budget = Budget {
        playouts: PLAYOUTS,
        deadline: None,
    };
    medium::decide(view, &Style::default(), &budget, rng)
}

/// Hard, which needs no randomness.
pub fn hard_policy(view: &BotView, _rng: &mut StdRng) -> Option<Action> {
    hard::decide(view)
}

/// The baseline: any legal move, at random (passing counts as one).
pub fn random_policy(view: &BotView, rng: &mut StdRng) -> Option<Action> {
    match &view.phase {
        BotPhase::Tribute { task } => {
            let (TributeTask::PayTribute { options } | TributeTask::ReturnTribute { options }) =
                task.as_ref()?;
            let card = options[rng.random_range(0..options.len())];
            Some(match task.as_ref()? {
                TributeTask::PayTribute { .. } => Action::PayTribute { card },
                TributeTask::ReturnTribute { .. } => Action::ReturnTribute { card },
            })
        }
        BotPhase::Playing { turn, to_beat, .. } => {
            if *turn != view.seat {
                return None;
            }
            let current = to_beat.map(|(_, combo)| combo);
            let plays = legal_plays(&view.hand, current.as_ref(), view.level);
            let choices = plays.len() + usize::from(current.is_some());
            let pick = rng.random_range(0..choices);
            Some(match plays.get(pick) {
                Some(play) => Action::Play {
                    cards: play.cards.clone(),
                    declared: Some(play.combo),
                },
                None => Action::Pass,
            })
        }
    }
}

/// A simple-minded bot with no plan: always the smallest legal play (by
/// how many cards it uses, then strength), passing on a partner's trick,
/// never breaking into a bomb unless it has nothing else.
pub fn greedy_policy(view: &BotView, rng: &mut StdRng) -> Option<Action> {
    let BotPhase::Playing { turn, to_beat, .. } = &view.phase else {
        return random_policy(view, rng);
    };
    if *turn != view.seat {
        return None;
    }
    if let Some((who, _)) = to_beat
        && *who == view.seat.partner()
    {
        return Some(Action::Pass);
    }
    let current = to_beat.map(|(_, combo)| combo);
    let plays = legal_plays(&view.hand, current.as_ref(), view.level);
    let is_bomb = |p: &&crate::rules::Play| matches!(p.combo, crate::rules::Combo::Bomb(_));
    let pick = plays
        .iter()
        .filter(|p| !is_bomb(p))
        .min_by_key(|p| (current.is_none().then_some(p.cards.len()), p.cards.clone()))
        .or_else(|| plays.iter().find(is_bomb).filter(|_| current.is_none()));
    Some(match pick {
        Some(play) => Action::Play {
            cards: play.cards.clone(),
            declared: Some(play.combo),
        },
        None => Action::Pass,
    })
}

/// How a series of deals went, for team A (seats 0, 2) against team B.
#[derive(Debug, Default)]
pub struct Tally {
    pub deals: usize,
    /// Deals whose first player out was on team A.
    pub a_won: usize,
    /// Levels the winning team went up, summed: + for A, − for B.
    pub a_points: i64,
}

/// Plays `deals` deals with `policies[seat]` in each seat. Panics if a bot
/// makes an illegal move or has nothing to do when it must act.
pub fn play(policies: [Policy; 4], deals: usize, seed: u64) -> Tally {
    play_with(policies, deals, seed, |_, _, _| {})
}

/// `play`, giving `on_deal` each finished deal: the hands as dealt, how it
/// ended, and what happened.
pub fn play_with(
    policies: [Policy; 4],
    deals: usize,
    seed: u64,
    mut on_deal: impl FnMut([Vec<Card>; 4], &DealEnd, DealLog),
) -> Tally {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut tally = Tally::default();
    let mut progress = Progress::default();
    let mut last: Option<DealResult> = None;

    for _ in 0..deals {
        let hands = deal_for(DealMode::Random, progress.deal_level(), &mut rng);
        let dealt = hands.each_ref().map(|hand| hand.cards().to_vec());
        let mut m = Match::from_deal(progress.clone(), last.clone(), hands, &mut rng);
        let mut steps = 0;
        let (end, log) = loop {
            steps += 1;
            assert!(steps < 5000, "a deal that never ends");
            let (seat, view) = next_to_act(&m);
            let action = policies[seat.index()](&view, &mut rng)
                .unwrap_or_else(|| panic!("seat {seat:?} must act but didn't: {view:?}"));
            match m.apply(seat, action.clone()) {
                Ok(ActionOutcome::Applied) => {}
                Ok(ActionOutcome::DealOver(end, log)) => break (end, log),
                Ok(ActionOutcome::NeedsDeclaration { .. }) => {
                    panic!("{action:?} by {seat:?} didn't declare a reading")
                }
                Err(error) => panic!("illegal {action:?} by {seat:?} ({error}): {view:?}"),
            }
        };

        on_deal(dealt, &end, log);

        let order = &end.summary.result.order;
        let winner = order[0];
        let partner_place = order
            .iter()
            .position(|&s| s == winner.partner())
            .unwrap_or(3);
        let points = match partner_place {
            1 => 3,
            2 => 2,
            _ => 1,
        };
        tally.deals += 1;
        if winner.team() == SeatId::ALL[0].team() {
            tally.a_won += 1;
            tally.a_points += points;
        } else {
            tally.a_points -= points;
        }

        if end.summary.match_winner.is_some() {
            progress = Progress::default();
            last = None;
        } else {
            progress = end.summary.after.clone();
            last = Some(end.summary.result.clone());
        }
    }
    tally
}

/// `play`, split over the Mac's cores: `chunks` independent runs of
/// `deals / chunks` deals each, with seeds derived from `seed`.
pub fn play_parallel(policies: [Policy; 4], deals: usize, seed: u64, chunks: usize) -> Tally {
    let per = deals / chunks;
    std::thread::scope(|scope| {
        let runs: Vec<_> = (0..chunks)
            .map(|i| scope.spawn(move || play(policies, per, seed * 1000 + i as u64)))
            .collect();
        let mut total = Tally::default();
        for run in runs {
            let t = run.join().expect("an arena run panicked");
            total.deals += t.deals;
            total.a_won += t.a_won;
            total.a_points += t.a_points;
        }
        total
    })
}

/// The seat that must act now, and its view: the player whose turn it is,
/// or, during tribute, the first seat that owes a card.
fn next_to_act(m: &Match) -> (SeatId, BotView) {
    for seat in SeatId::ALL {
        let view = bot_view_for(m, seat);
        let acts = match &view.phase {
            BotPhase::Tribute { task } => task.is_some(),
            BotPhase::Playing { turn, .. } => *turn == seat,
        };
        if acts {
            return (seat, view);
        }
    }
    panic!("nobody can act")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Many deals with tribute in between; any illegal move panics.
    #[test]
    fn easy_bots_play_legal_moves_through_many_deals() {
        let tally = play([easy_policy; 4], 30, 1);
        assert_eq!(tally.deals, 30);
    }

    #[test]
    fn medium_bots_play_legal_moves() {
        play([medium_policy::<8>; 4], 6, 6);
    }

    #[test]
    fn hard_bots_play_legal_moves() {
        play([hard_policy; 4], 10, 8);
    }

    #[test]
    fn random_bots_play_legal_moves() {
        play([random_policy; 4], 30, 2);
    }

    /// Win rate of `a` against `b` over `deals` deals in each seating.
    fn head_to_head(a: Policy, b: Policy, deals: usize) -> f64 {
        let first = play([a, b, a, b], deals, 3);
        let second = play([b, a, b, a], deals, 4);
        let won = first.a_won + (deals - second.a_won);
        let rate = won as f64 / (2 * deals) as f64;
        println!(
            "won {:.1}% of deals ({won} / {}); points per deal {:+.2}",
            100.0 * rate,
            2 * deals,
            (first.a_points - second.a_points) as f64 / (2 * deals) as f64
        );
        rate
    }

    /// How much CPU Easy's decisions take (BOTS_SPEC.md §6, §8 step 5):
    /// times every decision over many deals. Run with `cargo test --release
    /// easy_cpu -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn easy_cpu() {
        use std::time::{Duration, Instant};
        let mut rng = StdRng::seed_from_u64(9);
        let mut times: Vec<Duration> = Vec::new();
        let mut progress = Progress::default();
        let mut last: Option<DealResult> = None;
        let deals = 300;
        for _ in 0..deals {
            let hands = deal_for(DealMode::Random, progress.deal_level(), &mut rng);
            let mut m = Match::from_deal(progress.clone(), last.clone(), hands, &mut rng);
            let end = loop {
                let (seat, view) = next_to_act(&m);
                let start = Instant::now();
                let action = easy_policy(&view, &mut rng).unwrap();
                times.push(start.elapsed());
                if let ActionOutcome::DealOver(end, _) = m.apply(seat, action).unwrap() {
                    break end;
                }
            };
            progress = end.summary.after.clone();
            last = Some(end.summary.result.clone());
            if end.summary.match_winner.is_some() {
                progress = Progress::default();
                last = None;
            }
        }
        let total: Duration = times.iter().sum();
        times.sort();
        let pct = |p: f64| times[((times.len() - 1) as f64 * p) as usize];
        println!(
            "{} decisions over {deals} deals ({:.0} per deal)",
            times.len(),
            times.len() as f64 / deals as f64
        );
        println!(
            "per decision: mean {:?}, median {:?}, 99th pct {:?}, max {:?}",
            total / times.len() as u32,
            pct(0.5),
            pct(0.99),
            times[times.len() - 1]
        );
        println!("bot CPU per deal (all 4 seats): {:?}", total / deals);
    }

    /// Easy must clearly beat a planless greedy bot. Slow in a debug build:
    /// `cargo test --release easy_beats_greedy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn easy_beats_greedy() {
        let rate = head_to_head(easy_policy, greedy_policy, 400);
        assert!(rate > 0.6, "Easy won only {:.1}%", 100.0 * rate);
    }

    #[test]
    fn greedy_bots_play_legal_moves() {
        play([greedy_policy; 4], 30, 5);
    }

    /// Easy must clearly beat random moves (BOTS_SPEC.md §7). Slow in a
    /// debug build: `cargo test --release easy_beats_random -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn easy_beats_random() {
        let deals = 400;
        let a = play(
            [easy_policy, random_policy, easy_policy, random_policy],
            deals,
            3,
        );
        let b = play(
            [random_policy, easy_policy, random_policy, easy_policy],
            deals,
            4,
        );
        let easy_rate = (a.a_won + (deals - b.a_won)) as f64 / (2 * deals) as f64;
        println!(
            "Easy won {:.1}% of deals ({} / {}); points per deal {:.2}",
            100.0 * easy_rate,
            a.a_won + deals - b.a_won,
            2 * deals,
            (a.a_points - b.a_points) as f64 / (2 * deals) as f64
        );
        assert!(easy_rate > 0.8, "Easy won only {:.1}%", 100.0 * easy_rate);
    }

    /// Medium against Easy, each team in both seatings on the same seeds.
    /// `cargo test --release medium_beats_easy -- --ignored --nocapture`;
    /// `MEDIUM_DEALS` sets the deals per seating (default 400).
    fn medium_vs_easy(medium: Policy) -> f64 {
        let deals = std::env::var("MEDIUM_DEALS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400);
        let chunks = 8;
        let first = play_parallel([medium, easy_policy, medium, easy_policy], deals, 7, chunks);
        let second = play_parallel([easy_policy, medium, easy_policy, medium], deals, 7, chunks);
        let n = first.deals + second.deals;
        let won = first.a_won + (second.deals - second.a_won);
        let rate = won as f64 / n as f64;
        println!(
            "Medium won {:.1}% of deals ({won} / {n}); points per deal {:+.3}",
            100.0 * rate,
            (first.a_points - second.a_points) as f64 / n as f64
        );
        rate
    }

    #[test]
    #[ignore]
    fn medium_beats_easy() {
        for (playouts, policy) in [
            (20, medium_policy::<20> as Policy),
            (60, medium_policy::<60>),
            (150, medium_policy::<150>),
        ] {
            print!("{playouts} playouts: ");
            medium_vs_easy(policy);
        }
    }

    /// One budget only, for quick tuning: `cargo test --release
    /// medium_60_beats_easy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn medium_60_beats_easy() {
        medium_vs_easy(medium_policy::<60>);
    }

    /// Hard against Medium at about what 0.1 s buys on a fast core, in both
    /// seatings. `cargo test --release hard_beats_medium -- --ignored
    /// --nocapture`; `HARD_DEALS` sets the deals per seating (default 160).
    #[test]
    #[ignore]
    fn hard_beats_medium() {
        let deals = std::env::var("HARD_DEALS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(160);
        let medium = medium_policy::<150> as Policy;
        let first = play_parallel([hard_policy, medium, hard_policy, medium], deals, 11, 8);
        let second = play_parallel([medium, hard_policy, medium, hard_policy], deals, 12, 8);
        let n = first.deals + second.deals;
        let won = first.a_won + (second.deals - second.a_won);
        let rate = won as f64 / n as f64;
        println!(
            "Hard won {:.1}% of deals ({won} / {n}); points per deal {:+.3}",
            100.0 * rate,
            (first.a_points - second.a_points) as f64 / n as f64
        );
        assert!(rate > 0.55);
    }

    /// How much CPU Medium's decisions take: 3 Medium bots and an Easy one
    /// (standing in for the human), timing every Medium decision.
    /// `cargo test --release medium_cpu -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn medium_cpu() {
        use std::time::{Duration, Instant};
        let mut rng = StdRng::seed_from_u64(10);
        let mut all: Vec<Duration> = Vec::new();
        let mut searched: Vec<Duration> = Vec::new();
        let mut playouts = 0usize;
        let mut progress = Progress::default();
        let mut last: Option<DealResult> = None;
        let deals = 60;
        let budget = Budget {
            playouts: 60,
            deadline: None,
        };
        for _ in 0..deals {
            let hands = deal_for(DealMode::Random, progress.deal_level(), &mut rng);
            let mut m = Match::from_deal(progress.clone(), last.clone(), hands, &mut rng);
            let end = loop {
                let (seat, view) = next_to_act(&m);
                let action = if seat.index() == 0 {
                    easy_policy(&view, &mut rng).unwrap()
                } else {
                    let start = Instant::now();
                    let found =
                        medium::decide_searched(&view, &Style::default(), &budget, &mut rng)
                            .unwrap();
                    let took = start.elapsed();
                    all.push(took);
                    if found.searched {
                        searched.push(took);
                        playouts += found.playouts;
                    }
                    found.action
                };
                if let ActionOutcome::DealOver(end, _) = m.apply(seat, action).unwrap() {
                    break end;
                }
            };
            progress = end.summary.after.clone();
            last = Some(end.summary.result.clone());
            if end.summary.match_winner.is_some() {
                progress = Progress::default();
                last = None;
            }
        }
        let total: Duration = all.iter().sum();
        let search_total: Duration = searched.iter().sum();
        searched.sort();
        let pct = |p: f64| searched[((searched.len() - 1) as f64 * p) as usize];
        println!(
            "{} Medium decisions over {deals} deals, {} searched ({:.0}%)",
            all.len(),
            searched.len(),
            100.0 * searched.len() as f64 / all.len() as f64
        );
        println!(
            "searched: mean {:?}, median {:?}, 99th pct {:?}, max {:?}; {:?} per playout",
            search_total / searched.len() as u32,
            pct(0.5),
            pct(0.99),
            searched[searched.len() - 1],
            search_total / playouts as u32
        );
        println!("Medium CPU per deal (3 seats): {:?}", total / deals);
    }
}
