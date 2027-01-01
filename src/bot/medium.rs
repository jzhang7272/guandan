//! The Medium bot (BOTS_SPEC.md §5.4): the rules bot, plus a search on the
//! decisions that matter.
//!
//! On a big decision (beat an opponent's play or pass, bomb or not, or what
//! to lead once an opponent is close to going out) it lists a few sensible
//! moves, then repeatedly guesses the hidden hands (the unseen cards dealt
//! at random, each seat getting its exact count) and plays each move out to
//! the end of the deal with the rules bot in every seat. The move with the
//! best average result wins; the rules bot's own choice wins ties. Every
//! move is tried on the same guesses, so luck in the deal cancels out.

use std::time::Instant;

use rand::Rng;
use rand::seq::SliceRandom;

use crate::rules::{
    Action, BotPhase, BotView, Card, Combo, SeatId, TrickEntry, beats, full_deck, legal_plays,
};

use super::Style;
use super::easy::{self, choose_play, is_control, strength, without};
use super::plan::{Plan, Planned, plan_hand};
use super::sim::{Sim, score};

/// How much a search may do: at most `playouts` simulated deals, and
/// nothing past `deadline`. It always finishes a round (every candidate on
/// one guess) once started, so it may run over the deadline by one round;
/// with too little budget for one round it plays the rules move.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub playouts: usize,
    pub deadline: Option<Instant>,
}

/// How sure the search must be before overriding the rules move, in
/// standard errors. Measured against Easy at 60 playouts (800 deals each):
/// 0 (plain best average) and 0.5 gained little, 1.0–1.5 most, 2.0 less.
const CONFIDENCE: f64 = 1.5;

/// What the search found, for logs and tests.
#[derive(Clone, Debug, PartialEq)]
pub struct Searched {
    pub action: Action,
    /// Whether a search ran (otherwise it's the rules bot's move).
    pub searched: bool,
    pub playouts: usize,
}

/// Medium's move now, or `None` if it has nothing to do.
pub fn decide(
    view: &BotView,
    style: &Style,
    budget: &Budget,
    rng: &mut impl Rng,
) -> Option<Action> {
    decide_searched(view, style, budget, rng).map(|s| s.action)
}

pub fn decide_searched(
    view: &BotView,
    style: &Style,
    budget: &Budget,
    rng: &mut impl Rng,
) -> Option<Searched> {
    let BotPhase::Playing {
        turn,
        to_beat,
        trick,
        history,
        finish_order,
        card_counts,
        ..
    } = &view.phase
    else {
        return easy::decide(view, style).map(|action| Searched {
            action,
            searched: false,
            playouts: 0,
        });
    };
    if *turn != view.seat {
        return None;
    }
    let seat = view.seat;
    let plan = plan_hand(&view.hand, view.level);
    let current = to_beat.as_ref().map(|(who, combo)| (*who, combo));
    let rules = choose_play(
        seat,
        view.level,
        *card_counts,
        style,
        &view.hand,
        &plan,
        current,
    );
    let plain = |action| {
        Some(Searched {
            action,
            searched: false,
            playouts: 0,
        })
    };

    let opponent_min = [seat.next(), seat.prev()]
        .into_iter()
        .map(|s| card_counts[s.index()])
        .filter(|&n| n > 0)
        .min()
        .unwrap_or(99);
    let worth_it = match current {
        // A partner's trick is theirs to keep.
        Some((owner, _)) => owner != seat.partner(),
        None => opponent_min <= 10,
    };
    if !worth_it {
        return plain(rules);
    }
    let candidates = candidates(view, &plan, current.map(|(_, c)| c), &rules);
    if candidates.len() < 2 {
        return plain(rules);
    }
    let Some(unseen) = unseen_cards(view, history, card_counts) else {
        return plain(rules);
    };

    // Per candidate: the sum of its score minus the rules move's on the
    // same guess, and of that difference squared.
    let mut diffs = vec![(0i64, 0i64); candidates.len()];
    let mut scores = vec![0i32; candidates.len()];
    let mut rounds = 0usize;
    let mut playouts = 0usize;
    let mut world = [const { Vec::new() }; 4];
    while playouts + candidates.len() <= budget.playouts
        && budget.deadline.is_none_or(|d| Instant::now() < d)
    {
        guess_hands(view, &unseen, card_counts, rng, &mut world);
        for (candidate, result) in candidates.iter().zip(&mut scores) {
            let mut sim = Sim::new(
                view.level,
                world.clone(),
                seat,
                *to_beat,
                trick,
                finish_order,
            );
            *result = match sim.apply(candidate) {
                true => score(sim.finish(), seat),
                false => sim.play_out(style, seat),
            };
        }
        for (diff, result) in diffs.iter_mut().zip(&scores) {
            let d = i64::from(result - scores[0]);
            diff.0 += d;
            diff.1 += d * d;
        }
        rounds += 1;
        playouts += candidates.len();
    }
    if rounds == 0 {
        return plain(rules);
    }

    // The rules bot's move is candidate 0. Another replaces it only if it
    // did better by more than the noise: its average gain over the rules
    // move must be at least `CONFIDENCE` standard errors above zero. With
    // few guesses luck decides most differences, and trusting them made
    // Medium weaker than Easy.
    let n = rounds as f64;
    let mut best = 0;
    let mut best_gain = 0.0;
    for (i, &(sum, sum_sq)) in diffs.iter().enumerate().skip(1) {
        let mean = sum as f64 / n;
        let variance = (sum_sq as f64 / n - mean * mean).max(0.0);
        let error = (variance / n).sqrt();
        if mean > best_gain && mean > CONFIDENCE * error {
            best = i;
            best_gain = mean;
        }
    }
    Some(Searched {
        action: candidates[best].clone(),
        searched: true,
        playouts,
    })
}

fn act(cards: &[Card], combo: Combo) -> Action {
    Action::Play {
        cards: cards.to_vec(),
        declared: Some(combo),
    }
}

/// The moves worth comparing, the rules bot's first, without repeats.
fn candidates(view: &BotView, plan: &Plan, current: Option<&Combo>, rules: &Action) -> Vec<Action> {
    let level = view.level;
    let mut out = vec![rules.clone()];
    let mut add = |action: Action| {
        if !out.contains(&action) {
            out.push(action);
        }
    };
    let by_strength = |p: &&Planned| strength(&p.combo, level);
    let bombs = || plan.pieces.iter().filter(|p| p.is_bomb());
    let non_bombs = || plan.pieces.iter().filter(|p| !p.is_bomb());

    match current {
        None => {
            // One lead of each kind: the weakest single, the weakest pair …
            let mut kinds: Vec<&Planned> = Vec::new();
            for piece in non_bombs() {
                let kind = std::mem::discriminant(&piece.combo);
                match kinds
                    .iter_mut()
                    .find(|k| std::mem::discriminant(&k.combo) == kind)
                {
                    Some(k) if by_strength(&piece) < by_strength(k) => *k = piece,
                    Some(_) => {}
                    None => kinds.push(piece),
                }
            }
            for piece in kinds {
                add(act(&piece.cards, piece.combo));
            }
            // … the strongest non-bomb (lead control while it's safe) …
            if let Some(piece) = non_bombs().max_by_key(by_strength) {
                add(act(&piece.cards, piece.combo));
            }
            // … and the smallest bomb.
            if let Some(piece) = bombs().min_by_key(by_strength) {
                add(act(&piece.cards, piece.combo));
            }
        }
        Some(current) => {
            add(Action::Pass);
            let beating = |p: &&Planned| beats(&p.combo, current, level);
            // From the plan: the cheapest and the strongest that beat, and
            // the smallest bomb.
            if let Some(piece) = non_bombs().filter(beating).min_by_key(by_strength) {
                add(act(&piece.cards, piece.combo));
            }
            if let Some(piece) = non_bombs().filter(beating).max_by_key(by_strength) {
                add(act(&piece.cards, piece.combo));
            }
            if let Some(piece) = bombs().filter(beating).min_by_key(by_strength) {
                add(act(&piece.cards, piece.combo));
            }
            // Breaking a combo: the cheapest non-bomb that beats, and the
            // cheapest one that isn't a control card.
            let options = legal_plays(&view.hand, Some(current), level);
            let ordinary = options
                .iter()
                .filter(|p| !matches!(p.combo, Combo::Bomb(_)));
            if let Some(play) = ordinary.clone().min_by_key(|p| strength(&p.combo, level)) {
                add(act(&play.cards, play.combo));
            }
            if let Some(play) = ordinary
                .filter(|p| !is_control(&p.combo, level))
                .min_by_key(|p| (strength(&p.combo, level), p.cards.len()))
            {
                add(act(&play.cards, play.combo));
            }
        }
    }
    out
}

/// The cards this seat hasn't seen: the deck minus its hand and every card
/// played this deal. `None` if that doesn't match the other hands' counts
/// (it always should).
fn unseen_cards(view: &BotView, history: &[TrickEntry], counts: &[u8; 4]) -> Option<Vec<Card>> {
    let mut seen: Vec<Card> = view.hand.clone();
    for entry in history {
        if let TrickEntry::Played { play, .. } = entry {
            seen.extend(play.cards.iter().copied());
        }
    }
    let unseen = without(&full_deck(), &seen);
    let others: usize = SeatId::ALL
        .into_iter()
        .filter(|&s| s != view.seat)
        .map(|s| usize::from(counts[s.index()]))
        .sum();
    (unseen.len() == others).then_some(unseen)
}

/// One guess at every hand: this seat's own, and the unseen cards dealt at
/// random to the others by their counts.
fn guess_hands(
    view: &BotView,
    unseen: &[Card],
    counts: &[u8; 4],
    rng: &mut impl Rng,
    world: &mut [Vec<Card>; 4],
) {
    let mut pool = unseen.to_vec();
    pool.shuffle(rng);
    let mut rest = &pool[..];
    for seat in SeatId::ALL {
        let hand = &mut world[seat.index()];
        hand.clear();
        if seat == view.seat {
            hand.extend_from_slice(&view.hand);
        } else {
            let (mine, others) = rest.split_at(usize::from(counts[seat.index()]));
            hand.extend_from_slice(mine);
            rest = others;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::test_util::cards;
    use crate::rules::{DealStart, Face, Level, Progress, Rank};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn seat(i: u8) -> SeatId {
        SeatId::new(i).unwrap()
    }

    fn budget(playouts: usize) -> Budget {
        Budget {
            playouts,
            deadline: None,
        }
    }

    /// Seat 0 to act at level Two holding `hand`; the other seats' counts;
    /// nothing played yet (so the unseen cards are the rest of the deck,
    /// and the counts must add up to it).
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

    #[test]
    fn the_unseen_cards_are_the_rest_of_the_deck() {
        let v = view("3H 3H 4S", None, [35, 35, 35]);
        let BotPhase::Playing {
            history,
            card_counts,
            ..
        } = &v.phase
        else {
            unreachable!()
        };
        let unseen = unseen_cards(&v, history, card_counts).unwrap();
        assert_eq!(unseen.len(), 105);
        // Both copies of 3♥ are in the bot's hand.
        assert!(!unseen.contains(&cards("3H")[0]));

        let wrong = view("3H 3H 4S", None, [35, 35, 30]);
        assert!(unseen_cards(&wrong, history, card_counts_of(&wrong)).is_none());
    }

    fn card_counts_of(v: &BotView) -> &[u8; 4] {
        match &v.phase {
            BotPhase::Playing { card_counts, .. } => card_counts,
            BotPhase::Tribute { .. } => unreachable!(),
        }
    }

    #[test]
    fn guesses_give_each_seat_its_count_and_keep_the_own_hand() {
        let v = view("3H 3H 4S", None, [35, 35, 35]);
        let BotPhase::Playing {
            history,
            card_counts,
            ..
        } = &v.phase
        else {
            unreachable!()
        };
        let unseen = unseen_cards(&v, history, card_counts).unwrap();
        let mut world = [const { Vec::new() }; 4];
        guess_hands(
            &v,
            &unseen,
            card_counts,
            &mut StdRng::seed_from_u64(1),
            &mut world,
        );
        assert_eq!(world[0], v.hand);
        assert_eq!(
            world.iter().map(Vec::len).collect::<Vec<_>>(),
            [3, 35, 35, 35]
        );
        let mut all: Vec<Card> = world.concat();
        let mut deck = full_deck();
        all.sort();
        deck.sort();
        assert_eq!(all, deck);
    }

    #[test]
    fn candidates_start_with_the_rules_move_and_have_no_repeats() {
        let v = view(
            "3H 3S 5H 6S 7D 8C 9H KH KS BJ",
            Some((1, Combo::Single(Face::Rank(Rank::Four)))),
            [33, 32, 33],
        );
        let plan = plan_hand(&v.hand, v.level);
        let rules = easy::decide(&v, &Style::default()).unwrap();
        let found = candidates(
            &v,
            &plan,
            Some(&Combo::Single(Face::Rank(Rank::Four))),
            &rules,
        );
        assert_eq!(found[0], rules);
        assert!(found.contains(&Action::Pass));
        for (i, a) in found.iter().enumerate() {
            assert!(!found[i + 1..].contains(a), "{a:?} twice");
        }
    }

    /// Partner's trick, or a quiet lead: no search, the rules move.
    #[test]
    fn small_decisions_are_not_searched() {
        let mut rng = StdRng::seed_from_u64(2);
        let style = Style::default();
        let partners = view(
            "3H 3S 5H 6S 7D 8C 9H KH KS BJ",
            Some((2, Combo::Single(Face::Rank(Rank::Four)))),
            [33, 32, 33],
        );
        let found = decide_searched(&partners, &style, &budget(100), &mut rng).unwrap();
        assert!(!found.searched);
        assert_eq!(found.action, Action::Pass);

        let quiet_lead = view("3H 3S 5H 6S 7D 8C 9H KH KS BJ", None, [33, 32, 33]);
        let found = decide_searched(&quiet_lead, &style, &budget(100), &mut rng).unwrap();
        assert!(!found.searched);
    }

    /// An opponent's play with cards to beat it: searched, within budget.
    #[test]
    fn big_decisions_are_searched_within_the_budget() {
        let mut rng = StdRng::seed_from_u64(3);
        let v = view(
            "3H 3S 5H 6S 7D 8C 9H KH KS BJ",
            Some((1, Combo::Single(Face::Rank(Rank::Four)))),
            [33, 32, 33],
        );
        let found = decide_searched(&v, &Style::default(), &budget(40), &mut rng).unwrap();
        assert!(found.searched);
        assert!(found.playouts > 0 && found.playouts <= 40);
    }

    /// With one card that beats the trick, going out is best, and the
    /// search agrees (a deal-ending move is scored without a playout).
    #[test]
    fn goes_out_when_it_can() {
        let mut rng = StdRng::seed_from_u64(4);
        let v = view(
            "BJ",
            Some((1, Combo::Single(Face::Rank(Rank::Ace)))),
            // 107 unseen cards.
            [36, 35, 36],
        );
        let found = decide_searched(&v, &Style::default(), &budget(200), &mut rng).unwrap();
        assert!(found.searched);
        assert_eq!(
            found.action,
            Action::Play {
                cards: cards("BJ"),
                declared: Some(Combo::Single(Face::BigJoker)),
            }
        );
    }
}
