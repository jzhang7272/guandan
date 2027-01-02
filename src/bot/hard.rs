//! The Hard bot (HARD_BOT_SPEC.md): a neural network trained by someone
//! else (guandan-rl, MIT, in `vendor/guandan_rl`) scores every legal move,
//! and the bot plays the best one. No search.
//!
//! This file translates. The network reads the game in guandan-rl's own
//! format, so each decision rebuilds the deal there from the `BotView`,
//! replaying the history through guandan-rl's rules. Any disagreement is an
//! error, and the Room then plays the rules move. During tribute Hard makes
//! Easy's choices.

use std::sync::OnceLock;

use guandan_rl::cards::{BJ, SJ, ctype, hand_to_vec, strength};
use guandan_rl::game::{Game, Phase, Rules, TributeRec};
use guandan_rl::moves::{Kind, Move};
use guandan_rl::net::Net;

use crate::rules::{
    Action, Bomb, BotPhase, BotView, Card, Combo, DealStart, Face, JokerColor, Rank, SeatId, Suit,
    TrickEntry, beats, full_deck, natural_value, readings,
};

use super::{Style, easy};

static WEIGHTS: &[u8] = include_bytes!("../../vendor/guandan_rl/net.f16");

/// The network, loaded on first use (about 30 ms) and shared by every room.
fn net() -> &'static Net {
    static NET: OnceLock<Net> = OnceLock::new();
    NET.get_or_init(|| Net::from_bytes(WEIGHTS).expect("the built-in weights load (tested)"))
}

/// Hard's move now, or `None` if it has nothing to do or the translation
/// failed (a bug; logged).
pub fn decide(view: &BotView) -> Option<Action> {
    let BotPhase::Playing { turn, .. } = &view.phase else {
        return easy::decide(view, &Style::default());
    };
    if *turn != view.seat {
        return None;
    }
    match choose(view) {
        Ok(action) => Some(action),
        Err(error) => {
            tracing::error!(error, seat = ?view.seat, "the Hard bot couldn't read the game");
            None
        }
    }
}

fn choose(view: &BotView) -> Result<Action, String> {
    let game = rebuild(view, |_| {})?;
    let moves = game.legal_moves();
    if let [only] = &moves[..] {
        // Nothing to choose (usually a pass): skip the network.
        return action_for(only, view).ok_or("the only move isn't legal here".into());
    }
    let (moves, scores) = net().evaluate(&game);
    let mut order: Vec<usize> = (0..moves.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    order
        .into_iter()
        .find_map(|i| action_for(&moves[i], view))
        .ok_or("no move is legal here".into())
}

/// The deal in guandan-rl's format. The other hands are made up from the
/// unseen cards, in the right numbers: replaying the history needs cards
/// there, but the network only reads how many each seat holds.
/// `arrange_unseen` may reorder the unseen cards (the tests check that it
/// changes nothing).
fn rebuild(view: &BotView, arrange_unseen: impl FnOnce(&mut Vec<u8>)) -> Result<Game, String> {
    let BotPhase::Playing {
        history,
        card_counts,
        deal_start,
        turn,
        ..
    } = &view.phase
    else {
        return Err("not in the play phase".into());
    };
    let level = rank_index(view.level.0);

    // What each seat held when play began: what it has played since, plus
    // what it holds now.
    let mut hands = [[0u8; 54]; 4];
    let mut unseen = [2u8; 54];
    let mut see = |seat: SeatId, card: &Card| {
        let c = usize::from(card_index(*card));
        hands[seat.index()][c] += 1;
        unseen[c] = unseen[c].checked_sub(1).ok_or("a card seen 3 times")?;
        Ok::<(), String>(())
    };
    for card in &view.hand {
        see(view.seat, card)?;
    }
    for entry in history {
        if let TrickEntry::Played { seat, play } = entry {
            for card in &play.cards {
                see(*seat, card)?;
            }
        }
    }
    let mut unseen = hand_to_vec(&unseen);
    arrange_unseen(&mut unseen);
    for seat in SeatId::ALL.into_iter().filter(|&s| s != view.seat) {
        for _ in 0..card_counts[seat.index()] {
            let card = unseen.pop().ok_or("more cards held than unseen")?;
            hands[seat.index()][usize::from(card)] += 1;
        }
    }
    if !unseen.is_empty() {
        return Err("more cards unseen than held".into());
    }

    let mut game = Game::new(0, Rules::default());
    game.level = level;
    game.team_level = view.progress.team_levels.map(|l| rank_index(l.0));
    game.banker = view.progress.declaring.map_or(-1, |t| t.index() as i8);
    game.a_fail = view.progress.a_attempts;
    game.hands = hands;
    game.dealt = hands;
    game.phase = Phase::Play;
    match deal_start {
        DealStart::FirstDeal { .. } => {}
        DealStart::AntiTribute { .. } => game.anti_tribute = true,
        DealStart::Tribute { exchanges, .. } => {
            for e in exchanges {
                let (payer, receiver) = (seat_index(e.payer), seat_index(e.receiver));
                game.tribute.push(TributeRec {
                    from: payer,
                    to: receiver,
                    card: card_index(e.tribute),
                    is_return: false,
                });
                game.tribute.push(TributeRec {
                    from: receiver,
                    to: payer,
                    card: card_index(e.returned),
                    is_return: true,
                });
            }
        }
    }
    let first = match history.first() {
        Some(TrickEntry::Played { seat, .. } | TrickEntry::Passed { seat }) => *seat,
        None => *turn,
    };
    game.current = seat_index(first);
    for entry in history {
        let (seat, m) = match entry {
            TrickEntry::Passed { seat } => (*seat, Move::pass()),
            TrickEntry::Played { seat, play } => {
                let (kind, key) = kind_and_key(&play.combo, level);
                let cards = play.cards.iter().map(|&c| card_index(c)).collect();
                (*seat, Move::new(kind, key, cards))
            }
        };
        if game.current != seat_index(seat) {
            return Err(format!("{seat:?} acted out of turn"));
        }
        game.apply(&m)?;
    }
    if game.phase != Phase::Play || game.current != seat_index(view.seat) {
        return Err("it isn't this seat's turn".into());
    }
    Ok(game)
}

/// `m` as an action, or `None` if our rules don't allow it: guandan-rl lets
/// five hearts with a wildcard be a plain straight, and we don't.
fn action_for(m: &Move, view: &BotView) -> Option<Action> {
    let BotPhase::Playing { to_beat, .. } = &view.phase else {
        return None;
    };
    if m.is_pass() {
        return to_beat.is_some().then_some(Action::Pass);
    }
    let level = rank_index(view.level.0);
    let cards: Vec<Card> = m.cards.iter().map(|&c| card_from(c)).collect();
    let combo = readings(&cards, view.level)
        .into_iter()
        .map(|play| play.combo)
        .find(|combo| kind_and_key(combo, level) == (m.kind, m.key))?;
    let legal = match to_beat {
        Some((_, current)) => beats(&combo, current, view.level),
        None => true,
    };
    legal.then_some(Action::Play {
        cards,
        declared: Some(combo),
    })
}

fn seat_index(seat: SeatId) -> u8 {
    seat.index() as u8
}

/// Two = 0 … Ace = 12.
fn rank_index(rank: Rank) -> u8 {
    natural_value(rank) - 2
}

/// guandan-rl numbers cards 0–53: four suits per rank from Two up, then the
/// jokers.
fn card_index(card: Card) -> u8 {
    match card {
        Card::Joker(JokerColor::Small) => SJ,
        Card::Joker(JokerColor::Big) => BJ,
        Card::Standard { rank, suit } => {
            let suit = match suit {
                Suit::Spade => 0,
                Suit::Heart => 1,
                Suit::Club => 2,
                Suit::Diamond => 3,
            };
            ctype(rank_index(rank), suit)
        }
    }
}

fn card_from(index: u8) -> Card {
    static CARDS: OnceLock<Vec<Card>> = OnceLock::new();
    CARDS.get_or_init(|| {
        let mut cards = full_deck();
        cards.sort_by_key(|&c| card_index(c));
        cards.dedup();
        cards
    })[usize::from(index)]
}

/// A combo as guandan-rl names it: its kind, and a key to compare it by. For
/// runs that's where they start, counting a low Ace as 0 and Two as 1.
fn kind_and_key(combo: &Combo, level: u8) -> (Kind, u8) {
    let of_rank = |rank: Rank| strength(rank_index(rank), level);
    let of_face = |face: Face| match face {
        Face::SmallJoker => 14,
        Face::BigJoker => 15,
        Face::Rank(rank) => of_rank(rank),
    };
    let start = |top: Rank, ranks: u8| natural_value(top) - ranks;
    match *combo {
        Combo::Single(face) => (Kind::Single, of_face(face)),
        Combo::Pair(face) => (Kind::Pair, of_face(face)),
        Combo::Triple(rank) => (Kind::Triple, of_rank(rank)),
        Combo::FullHouse { triple } => (Kind::FullHouse, of_rank(triple)),
        Combo::Straight { top } => (Kind::Straight, start(top, 5)),
        Combo::Tube { top } => (Kind::Tube, start(top, 3)),
        Combo::Plate { top } => (Kind::Plate, start(top, 2)),
        Combo::Bomb(Bomb::OfAKind { rank, .. }) => (Kind::Bomb, of_rank(rank)),
        Combo::Bomb(Bomb::StraightFlush { top }) => (Kind::StraightFlush, start(top, 5)),
        Combo::Bomb(Bomb::Jokers) => (Kind::JokerBomb, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::arena;
    use crate::rules::test_util::cards;
    use crate::rules::{Level, Progress, legal_plays};
    use guandan_rl::cards::{Rng as RlRng, suit_of};
    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;

    /// The vendored network scores 95 fixed positions like the original.
    #[test]
    fn the_network_matches_the_original() {
        let expected = include_str!("../../vendor/guandan_rl/expected.txt");
        let mut expected = expected.lines().map(|line| {
            let (best, score) = line.split_once(' ').unwrap();
            (best.parse().unwrap(), score.parse().unwrap())
        });
        // Positions reached by seeded random moves, every ninth one scored.
        for deal in 0..12u64 {
            let mut game = Game::new(7000 + deal, Rules::default());
            let mut step = 0u64;
            while game.phase == Phase::Play {
                let moves = game.legal_moves();
                if matches!(step % 9, 0) && moves.len() > 1 {
                    let (_, scores) = net().evaluate(&game);
                    let best = (0..scores.len())
                        .max_by(|&a, &b| scores[a].total_cmp(&scores[b]))
                        .unwrap();
                    let (want_best, want_score): (usize, f32) = expected.next().unwrap();
                    assert_eq!(best, want_best, "deal {deal}, step {step}");
                    assert!((scores[best] - want_score).abs() < 1e-4);
                }
                step += 1;
                let pick = RlRng::new(deal * 10_000 + step).below(moves.len() as u64);
                game.apply(&moves[pick as usize]).unwrap();
            }
        }
        assert!(expected.next().is_none());
    }

    #[test]
    fn every_card_converts_both_ways() {
        for card in full_deck() {
            assert_eq!(card_from(card_index(card)), card);
        }
    }

    /// guandan-rl reads the same cards as the same kind and key.
    #[test]
    fn combos_convert_to_the_same_reading() {
        let level = Level(Rank::Six);
        for text in [
            "3S",
            "6S",
            "SJ",
            "BJ BJ",
            "6H 6S",
            "QS QH QD",
            "QS QH QD 2C 2D",
            "8S 8H 8D 6H 6H",
            "AS 2D 3C 4H 5S",
            "TS JD QC KH AS",
            "4S 5D 6H 7C 8S",
            "AS AD 2C 2H 3S 3D",
            "QS QD KC KH AS AD",
            "AS AD AC 2S 2D 2C",
            "KS KD KC AS AD AC",
            "4S 4H 4D 6H",
            "6S 6D 6C 6S",
            "9S 9S 9H 9H 9D 9D 9C 9C 6H 6H",
            "AS 2S 3S 4S 5S",
            "9S TS 6H QS KS",
            "SJ SJ BJ BJ",
        ] {
            let cards = cards(text);
            let theirs: Vec<(Kind, u8)> = guandan_rl::moves::classify(
                &cards.iter().map(|&c| card_index(c)).collect::<Vec<_>>(),
                rank_index(level.0),
            )
            .iter()
            .map(|m| (m.kind, m.key))
            .collect();
            let ours = readings(&cards, level);
            assert!(!ours.is_empty(), "{text}");
            assert_eq!(ours.len(), theirs.len(), "{text}: {ours:?} vs {theirs:?}");
            for play in ours {
                let converted = kind_and_key(&play.combo, rank_index(level.0));
                assert!(theirs.contains(&converted), "{text}: {converted:?}");
            }
        }
    }

    /// Checks one decision, then plays it: both engines list the same moves
    /// (but for the one rule difference), and the scores don't depend on the
    /// made-up hands.
    fn checked_policy(view: &BotView, rng: &mut StdRng) -> Option<Action> {
        let BotPhase::Playing { turn, to_beat, .. } = &view.phase else {
            return decide(view);
        };
        if *turn != view.seat {
            return None;
        }
        let game = rebuild(view, |_| {}).unwrap();
        let only_theirs = |m: &Move| {
            m.kind == Kind::Straight && m.cards.iter().all(|&c| suit_of(c) == suit_of(m.cards[0]))
        };
        let mut theirs: Vec<_> = game
            .legal_moves()
            .iter()
            .filter(|m| !m.is_pass() && !only_theirs(m))
            .map(|m| (m.kind, m.key, m.cards.len()))
            .collect();
        let current = to_beat.map(|(_, combo)| combo);
        let mut ours: Vec<_> = legal_plays(&view.hand, current.as_ref(), view.level)
            .iter()
            .map(|p| {
                let (kind, key) = kind_and_key(&p.combo, game.level);
                (kind, key, p.cards.len())
            })
            .collect();
        for list in [&mut theirs, &mut ours] {
            list.sort();
            list.dedup();
        }
        assert_eq!(theirs, ours, "{view:?}");

        let other = rebuild(view, |unseen| unseen.shuffle(rng)).unwrap();
        assert_eq!(net().evaluate(&game).1, net().evaluate(&other).1);

        Some(choose(view).unwrap())
    }

    /// Through whole deals, with tribute and every kind of start.
    #[test]
    fn whole_deals_translate_without_a_mistake() {
        arena::play(
            [
                checked_policy,
                arena::easy_policy,
                checked_policy,
                arena::easy_policy,
            ],
            12,
            21,
        );
        arena::play([checked_policy; 4], 6, 22);
    }

    #[test]
    fn a_game_that_doesnt_add_up_is_refused() {
        let seat = |i| SeatId::new(i).unwrap();
        let mut view = BotView {
            seat: seat(0),
            level: Level(Rank::Two),
            progress: Progress::default(),
            hand: cards("3H 4S"),
            phase: BotPhase::Playing {
                turn: seat(0),
                to_beat: None,
                trick: vec![],
                history: vec![],
                finish_order: vec![],
                card_counts: [2, 36, 35, 35],
                deal_start: DealStart::AntiTribute { leader: seat(0) },
            },
        };
        assert!(decide(&view).is_some());
        let BotPhase::Playing { card_counts, .. } = &mut view.phase else {
            unreachable!()
        };
        *card_counts = [2, 36, 35, 30];
        assert_eq!(decide(&view), None);
        view.hand = cards("3H 3H 3H");
        assert_eq!(decide(&view), None);
    }
}
