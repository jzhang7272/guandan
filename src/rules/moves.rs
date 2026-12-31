//! Every play a hand can make (BOTS_SPEC.md §5.1): the move list bots
//! choose from.
//!
//! Instead of trying every subset of the hand (2²⁷ of them), this goes
//! through every combo the rules allow (the same table `readings` uses) and
//! checks whether the hand can make it, counting cards per rank and filling
//! gaps with wildcards.
//!
//! **One play per distinct choice.** A combo is reported once, built with
//! as few wildcards as possible, except a full house, which is reported once
//! per pair it can carry (`FullHouse` doesn't record the pair, but which
//! pair goes with it matters to a player). When there are more copies of a
//! card than needed, the copies chosen are ones that aren't part of a
//! natural straight flush, so a play doesn't break one when it needn't.
//!
//! Every play returned is one `readings` accepts for exactly those cards,
//! with the same `wildcard_as` (checked by the tests below).

// Nothing outside the tests calls this until the bots do (BOTS_SPEC.md §8
// step 3); remove this then.
#![allow(dead_code)]

use super::card::{Card, Face, JokerColor, Rank, Suit};
use super::combo::{Bomb, Combo, Play, beats};
use super::ranking::{Level, is_wildcard};

/// Every play `hand` can make now: anything when leading (`to_beat` is
/// `None`), otherwise only plays that beat `to_beat`. Deterministic order.
pub fn legal_plays(hand: &[Card], to_beat: Option<&Combo>, level: Level) -> Vec<Play> {
    let index = HandIndex::new(hand, level);
    let mut out = Vec::new();
    let want = |kind: Kind| match to_beat {
        None => true,
        // Bombs beat everything but bigger bombs; other types only beat
        // their own type.
        Some(current) => kind == Kind::Bomb || kind == Kind::of(current),
    };

    if want(Kind::Single) {
        index.singles(&mut out);
    }
    if want(Kind::Pair) {
        index.same_face(2, &mut out);
    }
    if want(Kind::Triple) {
        index.same_face(3, &mut out);
    }
    if want(Kind::FullHouse) {
        index.full_houses(&mut out);
    }
    if want(Kind::Straight) {
        index.straights(&mut out);
    }
    if want(Kind::Tube) {
        index.runs_of(3, 2, &mut out);
    }
    if want(Kind::Plate) {
        index.runs_of(2, 3, &mut out);
    }
    if want(Kind::Bomb) {
        index.bombs(&mut out);
    }

    if let Some(current) = to_beat {
        out.retain(|play| beats(&play.combo, current, level));
    }
    out
}

/// Combo types, ignoring rank: what may follow what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Single,
    Pair,
    Triple,
    FullHouse,
    Straight,
    Tube,
    Plate,
    Bomb,
}

impl Kind {
    fn of(combo: &Combo) -> Kind {
        match combo {
            Combo::Single(_) => Kind::Single,
            Combo::Pair(_) => Kind::Pair,
            Combo::Triple(_) => Kind::Triple,
            Combo::FullHouse { .. } => Kind::FullHouse,
            Combo::Straight { .. } => Kind::Straight,
            Combo::Tube { .. } => Kind::Tube,
            Combo::Plate { .. } => Kind::Plate,
            Combo::Bomb(_) => Kind::Bomb,
        }
    }
}

/// The hand, counted the way combos need it.
struct HandIndex {
    level: Level,
    /// Wildcards (the heart level cards): 0, 1 or 2.
    wildcards: usize,
    /// Every non-wildcard standard card of each rank, in the order they
    /// should be used: cards outside natural straight flushes first.
    by_rank: [Vec<Card>; 13],
    /// Non-wildcard count of each (rank, suit), for straight flushes.
    by_rank_suit: [[u8; 4]; 13],
    small_jokers: usize,
    big_jokers: usize,
}

fn rank_index(rank: Rank) -> usize {
    rank as usize
}

fn suit_index(suit: Suit) -> usize {
    suit as usize
}

fn standard(rank: Rank, suit: Suit) -> Card {
    Card::Standard { rank, suit }
}

/// Every run of `length` consecutive ranks, as `(top, ranks)`, the Ace at
/// either end (the same runs `readings` uses).
fn runs(length: usize) -> impl Iterator<Item = (Rank, Vec<Rank>)> {
    let line: Vec<Rank> = std::iter::once(Rank::Ace).chain(Rank::ALL).collect();
    (0..=line.len() - length).map(move |start| {
        let window = line[start..start + length].to_vec();
        (window[length - 1], window)
    })
}

/// What one combo needs, slot by slot, before it becomes a `Play`.
struct Build {
    /// The real (non-wildcard) cards used.
    cards: Vec<Card>,
    /// Ranks of the slots the wildcards fill, in order.
    wild_slots: Vec<Rank>,
}

impl Build {
    fn new() -> Build {
        Build {
            cards: Vec::new(),
            wild_slots: Vec::new(),
        }
    }
}

impl HandIndex {
    fn new(hand: &[Card], level: Level) -> HandIndex {
        let mut index = HandIndex {
            level,
            wildcards: 0,
            by_rank: Default::default(),
            by_rank_suit: [[0; 4]; 13],
            small_jokers: 0,
            big_jokers: 0,
        };
        for &card in hand {
            match card {
                _ if is_wildcard(card, level) => index.wildcards += 1,
                Card::Standard { rank, suit } => {
                    index.by_rank[rank_index(rank)].push(card);
                    index.by_rank_suit[rank_index(rank)][suit_index(suit)] += 1;
                }
                Card::Joker(JokerColor::Small) => index.small_jokers += 1,
                Card::Joker(JokerColor::Big) => index.big_jokers += 1,
            }
        }

        // Cards that are part of a natural straight flush go last, so other
        // combos use them only when they must.
        let mut in_flush = [[false; 4]; 13];
        for suit in Suit::ALL {
            for (_, ranks) in runs(5) {
                let natural = ranks
                    .iter()
                    .all(|&rank| index.by_rank_suit[rank_index(rank)][suit_index(suit)] > 0);
                if natural {
                    for rank in ranks {
                        in_flush[rank_index(rank)][suit_index(suit)] = true;
                    }
                }
            }
        }
        for cards in &mut index.by_rank {
            cards.sort_by_key(|&card| match card {
                Card::Standard { rank, suit } => {
                    (in_flush[rank_index(rank)][suit_index(suit)], card)
                }
                Card::Joker(_) => (false, card),
            });
        }
        index
    }

    fn count(&self, rank: Rank) -> usize {
        self.by_rank[rank_index(rank)].len()
    }

    /// Adds `n` cards of `rank` to `build`: real cards first, then
    /// wildcards. False if the hand can't, counting the wildcards `build`
    /// has already used.
    fn take(&self, rank: Rank, n: usize, build: &mut Build) -> bool {
        let real = &self.by_rank[rank_index(rank)];
        let from_real = n.min(real.len());
        let from_wild = n - from_real;
        if build.wild_slots.len() + from_wild > self.wildcards {
            return false;
        }
        build.cards.extend_from_slice(&real[..from_real]);
        build
            .wild_slots
            .extend(std::iter::repeat_n(rank, from_wild));
        true
    }

    /// Turns a finished build into a play, or `None` if the wildcards would
    /// be standing in with no real card in the play (they may then only be
    /// themselves: level-rank cards).
    fn finish(&self, build: Build, combo: Combo, out: &mut Vec<Play>) {
        let only_wildcards = build.cards.is_empty();
        if only_wildcards && build.wild_slots.iter().any(|&rank| rank != self.level.0) {
            return;
        }
        let wildcard = standard(self.level.0, Suit::Heart);
        let mut cards = build.cards;
        cards.extend(std::iter::repeat_n(wildcard, build.wild_slots.len()));
        cards.sort();
        // A wildcard filling a level-rank slot is still a level card on the
        // table, so it isn't listed (as in `readings`).
        let mut wildcard_as: Vec<Rank> = build
            .wild_slots
            .into_iter()
            .filter(|&rank| rank != self.level.0)
            .collect();
        wildcard_as.sort();
        out.push(Play {
            cards,
            combo,
            wildcard_as,
        });
    }

    fn singles(&self, out: &mut Vec<Play>) {
        for rank in Rank::ALL {
            let mut build = Build::new();
            if self.count(rank) > 0 || (rank == self.level.0 && self.wildcards > 0) {
                self.take(rank, 1, &mut build);
                self.finish(build, Combo::Single(Face::Rank(rank)), out);
            }
        }
        for (face, have, color) in [
            (Face::SmallJoker, self.small_jokers, JokerColor::Small),
            (Face::BigJoker, self.big_jokers, JokerColor::Big),
        ] {
            if have > 0 {
                out.push(Play {
                    cards: vec![Card::Joker(color)],
                    combo: Combo::Single(face),
                    wildcard_as: vec![],
                });
            }
        }
    }

    /// Pairs (`n` = 2) or triples (`n` = 3).
    fn same_face(&self, n: usize, out: &mut Vec<Play>) {
        for rank in Rank::ALL {
            let mut build = Build::new();
            if self.take(rank, n, &mut build) {
                let combo = if n == 2 {
                    Combo::Pair(Face::Rank(rank))
                } else {
                    Combo::Triple(rank)
                };
                self.finish(build, combo, out);
            }
        }
        if n == 2 {
            for (face, have, color) in [
                (Face::SmallJoker, self.small_jokers, JokerColor::Small),
                (Face::BigJoker, self.big_jokers, JokerColor::Big),
            ] {
                if have >= 2 {
                    out.push(Play {
                        cards: vec![Card::Joker(color); 2],
                        combo: Combo::Pair(face),
                        wildcard_as: vec![],
                    });
                }
            }
        }
    }

    /// One per (triple, pair) the hand can make.
    fn full_houses(&self, out: &mut Vec<Play>) {
        for triple in Rank::ALL {
            let mut with_triple = Build::new();
            if !self.take(triple, 3, &mut with_triple) {
                continue;
            }
            for pair in Rank::ALL {
                // Two wildcards on their own are a pair of level cards, not
                // of any other rank: the same cards, read only one way.
                let only_wildcards = self.count(pair) == 0;
                if pair == triple || (only_wildcards && pair != self.level.0) {
                    continue;
                }
                let mut build = Build {
                    cards: with_triple.cards.clone(),
                    wild_slots: with_triple.wild_slots.clone(),
                };
                if self.take(pair, 2, &mut build) {
                    self.finish(build, Combo::FullHouse { triple }, out);
                }
            }
            for (have, color) in [
                (self.small_jokers, JokerColor::Small),
                (self.big_jokers, JokerColor::Big),
            ] {
                if have >= 2 {
                    let mut build = Build {
                        cards: with_triple.cards.clone(),
                        wild_slots: with_triple.wild_slots.clone(),
                    };
                    build.cards.extend([Card::Joker(color); 2]);
                    self.finish(build, Combo::FullHouse { triple }, out);
                }
            }
        }
    }

    /// Plain straights. Five cards of one suit are always a straight flush,
    /// so a straight needs at least two suits among its cards (counting a
    /// wildcard as a heart).
    fn straights(&self, out: &mut Vec<Play>) {
        for (top, ranks) in runs(5) {
            let mut build = Build::new();
            if !ranks.iter().all(|&rank| self.take(rank, 1, &mut build)) {
                continue;
            }
            if self.all_one_suit(&build) && !self.mix_suits(&ranks, &mut build) {
                continue;
            }
            self.finish(build, Combo::Straight { top }, out);
        }
    }

    fn all_one_suit(&self, build: &Build) -> bool {
        let mut suits = build
            .cards
            .iter()
            .map(|card| match card {
                Card::Standard { suit, .. } => *suit,
                Card::Joker(_) => unreachable!("straights hold no jokers"),
            })
            .chain(std::iter::repeat_n(Suit::Heart, build.wild_slots.len()));
        let first = suits.next().expect("a straight has five cards");
        suits.all(|suit| suit == first)
    }

    /// Swaps one real card for another copy of its rank in a different suit,
    /// or for a spare wildcard (a heart), so the straight isn't a straight
    /// flush. False if neither is possible.
    fn mix_suits(&self, ranks: &[Rank], build: &mut Build) -> bool {
        for slot in 0..build.cards.len() {
            let Card::Standard { rank, suit } = build.cards[slot] else {
                continue;
            };
            debug_assert!(ranks.contains(&rank));
            let other = self.by_rank[rank_index(rank)]
                .iter()
                .find(|card| matches!(card, Card::Standard { suit: s, .. } if *s != suit));
            if let Some(&other) = other {
                build.cards[slot] = other;
                return true;
            }
        }
        let flush_suit = match build.cards.first() {
            Some(Card::Standard { suit, .. }) => *suit,
            _ => return false,
        };
        if flush_suit != Suit::Heart && build.wild_slots.len() < self.wildcards {
            let Some(Card::Standard { rank, .. }) = build.cards.pop() else {
                unreachable!("checked above: a standard card");
            };
            build.wild_slots.push(rank);
            return true;
        }
        false
    }

    /// Tubes (`length` 3 of `width` 2) and plates (`length` 2 of `width` 3).
    fn runs_of(&self, length: usize, width: usize, out: &mut Vec<Play>) {
        for (top, ranks) in runs(length) {
            let mut build = Build::new();
            if ranks.iter().all(|&rank| self.take(rank, width, &mut build)) {
                let combo = if width == 2 {
                    Combo::Tube { top }
                } else {
                    Combo::Plate { top }
                };
                self.finish(build, combo, out);
            }
        }
    }

    fn bombs(&self, out: &mut Vec<Play>) {
        // Of a kind: every size from 4 up to all the copies plus wildcards.
        for rank in Rank::ALL {
            let most = self.count(rank) + self.wildcards;
            for size in 4..=most.min(10) {
                let mut build = Build::new();
                if self.take(rank, size, &mut build) {
                    let bomb = Bomb::OfAKind {
                        size: size as u8,
                        rank,
                    };
                    self.finish(build, Combo::Bomb(bomb), out);
                }
            }
        }

        // Straight flushes: per top, the suit needing the fewest wildcards
        // (ties: the first suit).
        for (top, ranks) in runs(5) {
            let best = Suit::ALL
                .into_iter()
                .filter_map(|suit| {
                    let build = self.flush(suit, &ranks)?;
                    Some((build.wild_slots.len(), build))
                })
                .min_by_key(|(wild, _)| *wild);
            if let Some((_, build)) = best {
                self.finish(build, Combo::Bomb(Bomb::StraightFlush { top }), out);
            }
        }

        if self.small_jokers >= 2 && self.big_jokers >= 2 {
            out.push(Play {
                cards: vec![
                    Card::Joker(JokerColor::Small),
                    Card::Joker(JokerColor::Small),
                    Card::Joker(JokerColor::Big),
                    Card::Joker(JokerColor::Big),
                ],
                combo: Combo::Bomb(Bomb::Jokers),
                wildcard_as: vec![],
            });
        }
    }

    /// A straight flush in `suit` over `ranks`, if the hand can make one.
    /// The heart level card is a wildcard, so in hearts its slot is filled
    /// by one (standing for itself).
    fn flush(&self, suit: Suit, ranks: &[Rank]) -> Option<Build> {
        let mut build = Build::new();
        for &rank in ranks {
            if self.by_rank_suit[rank_index(rank)][suit_index(suit)] > 0 {
                build.cards.push(standard(rank, suit));
            } else if build.wild_slots.len() < self.wildcards {
                build.wild_slots.push(rank);
            } else {
                return None;
            }
        }
        Some(build)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;
    use rand::{Rng, SeedableRng};

    use super::*;
    use crate::rules::card::full_deck;
    use crate::rules::readings::readings;
    use crate::rules::test_util::cards;

    fn level(rank: Rank) -> Level {
        Level(rank)
    }

    fn combos(plays: &[Play]) -> BTreeSet<Combo> {
        plays.iter().map(|play| play.combo).collect()
    }

    /// Every play uses only cards from the hand, and `readings` reads those
    /// cards as that combo with the same `wildcard_as`.
    fn assert_all_valid(hand: &[Card], plays: &[Play], level: Level) {
        let distinct: BTreeSet<(Combo, &[Card])> =
            plays.iter().map(|p| (p.combo, &p.cards[..])).collect();
        assert_eq!(distinct.len(), plays.len(), "a play is listed twice");
        for play in plays {
            let mut left = hand.to_vec();
            for card in &play.cards {
                let at = left
                    .iter()
                    .position(|c| c == card)
                    .unwrap_or_else(|| panic!("{play:?} uses a card not in {hand:?}"));
                left.swap_remove(at);
            }
            let found = readings(&play.cards, level);
            let reading = found
                .iter()
                .find(|r| r.combo == play.combo)
                .unwrap_or_else(|| panic!("{play:?} isn't a reading of its cards: {found:?}"));
            assert_eq!(reading.wildcard_as, play.wildcard_as, "{play:?}");
            assert_eq!(reading.cards, play.cards, "cards are sorted");
        }
    }

    /// Every combo some subset of `hand` can be played as (brute force).
    fn brute_force(hand: &[Card], to_beat: Option<&Combo>, level: Level) -> BTreeSet<Combo> {
        let mut found = BTreeSet::new();
        for mask in 1u32..(1 << hand.len()) {
            if mask.count_ones() > 10 {
                continue;
            }
            let subset: Vec<Card> = (0..hand.len())
                .filter(|i| mask & (1 << i) != 0)
                .map(|i| hand[i])
                .collect();
            for play in readings(&subset, level) {
                if to_beat.is_none_or(|current| beats(&play.combo, current, level)) {
                    found.insert(play.combo);
                }
            }
        }
        found
    }

    #[test]
    fn a_small_hand_when_leading() {
        let hand = cards("3S 3D 4S 5S 5C BJ");
        let plays = legal_plays(&hand, None, level(Rank::Two));
        assert_all_valid(&hand, &plays, level(Rank::Two));
        let single = |r| Combo::Single(Face::Rank(r));
        assert_eq!(
            combos(&plays),
            BTreeSet::from([
                single(Rank::Three),
                single(Rank::Four),
                single(Rank::Five),
                Combo::Single(Face::BigJoker),
                Combo::Pair(Face::Rank(Rank::Three)),
                Combo::Pair(Face::Rank(Rank::Five)),
            ])
        );
    }

    #[test]
    fn following_keeps_only_what_beats_and_bombs() {
        let hand = cards("3S 9D 9C KS KH 7S 7D 7C 7H");
        let current = Combo::Pair(Face::Rank(Rank::Nine));
        let plays = legal_plays(&hand, Some(&current), level(Rank::Two));
        assert_all_valid(&hand, &plays, level(Rank::Two));
        assert_eq!(
            combos(&plays),
            BTreeSet::from([
                Combo::Pair(Face::Rank(Rank::King)),
                Combo::Bomb(Bomb::OfAKind {
                    size: 4,
                    rank: Rank::Seven
                }),
            ])
        );
    }

    #[test]
    fn a_wildcard_fills_gaps_but_never_stands_in_alone() {
        // Level Seven: 7♥ is the wildcard.
        let hand = cards("7H 9S TS JS KS");
        let plays = legal_plays(&hand, None, level(Rank::Seven));
        assert_all_valid(&hand, &plays, level(Rank::Seven));
        let found = combos(&plays);
        // 9-10-J-Q-K with the wildcard as the Queen; all spades but the
        // heart wildcard, so a plain straight.
        assert!(found.contains(&Combo::Straight { top: Rank::King }));
        // Alone it's only a 7: a single or nothing.
        assert!(found.contains(&Combo::Single(Face::Rank(Rank::Seven))));
        // With a real 9 it can pair it.
        assert!(found.contains(&Combo::Pair(Face::Rank(Rank::Nine))));
        let straight = plays
            .iter()
            .find(|p| p.combo == Combo::Straight { top: Rank::King })
            .unwrap();
        assert_eq!(straight.wildcard_as, vec![Rank::Queen]);
    }

    #[test]
    fn wildcards_alone_are_only_level_cards() {
        let hand = cards("7H 7H");
        let plays = legal_plays(&hand, None, level(Rank::Seven));
        assert_all_valid(&hand, &plays, level(Rank::Seven));
        assert_eq!(
            combos(&plays),
            BTreeSet::from([
                Combo::Single(Face::Rank(Rank::Seven)),
                Combo::Pair(Face::Rank(Rank::Seven)),
            ])
        );
    }

    #[test]
    fn a_full_house_is_listed_once_per_pair() {
        let hand = cards("8S 8H 8D 3S 3C 4S 4C SJ SJ");
        let plays = legal_plays(&hand, None, level(Rank::Two));
        assert_all_valid(&hand, &plays, level(Rank::Two));
        let houses: Vec<&Play> = plays
            .iter()
            .filter(|p| matches!(p.combo, Combo::FullHouse { .. }))
            .collect();
        // 888 with 33, 44, or the Small Jokers.
        assert_eq!(houses.len(), 3, "{houses:?}");
    }

    #[test]
    fn plays_avoid_breaking_a_natural_straight_flush() {
        // 3♠-7♠ is a straight flush; a pair of 5s should use 5♦ 5♣, not 5♠.
        let hand = cards("3S 4S 5S 6S 7S 5D 5C");
        let plays = legal_plays(&hand, None, level(Rank::Two));
        let pair = plays
            .iter()
            .find(|p| p.combo == Combo::Pair(Face::Rank(Rank::Five)))
            .unwrap();
        assert_eq!(pair.cards, cards("5D 5C"));
        let found = combos(&plays);
        assert!(found.contains(&Combo::Bomb(Bomb::StraightFlush { top: Rank::Seven })));
        // A plain straight too, by swapping in a 5 of another suit.
        assert!(found.contains(&Combo::Straight { top: Rank::Seven }));
    }

    #[test]
    fn five_of_one_suit_is_only_a_straight_flush() {
        let hand = cards("3S 4S 5S 6S 7S");
        let found = combos(&legal_plays(&hand, None, level(Rank::Two)));
        assert!(found.contains(&Combo::Bomb(Bomb::StraightFlush { top: Rank::Seven })));
        assert!(!found.contains(&Combo::Straight { top: Rank::Seven }));
    }

    #[test]
    fn the_joker_bomb_and_big_bombs_with_wildcards() {
        // Level Nine: two wildcards and five natural 9s make bombs of 4–7
        // nines; four jokers make the joker bomb.
        let hand = cards("9H 9H 9S 9S 9D 9C 9C SJ SJ BJ BJ");
        let plays = legal_plays(&hand, None, level(Rank::Nine));
        assert_all_valid(&hand, &plays, level(Rank::Nine));
        let found = combos(&plays);
        for size in 4..=7 {
            assert!(found.contains(&Combo::Bomb(Bomb::OfAKind {
                size,
                rank: Rank::Nine
            })));
        }
        assert!(found.contains(&Combo::Bomb(Bomb::Jokers)));
    }

    /// The main check: over many random hands (small enough to try every
    /// subset), the move list finds exactly the combos brute force finds,
    /// leading and following, at random levels.
    #[test]
    fn matches_brute_force_on_random_hands() {
        let mut rng = StdRng::seed_from_u64(7);
        let deck = full_deck();
        for round in 0..300 {
            let mut shuffled = deck.clone();
            shuffled.shuffle(&mut rng);
            let size = rng.random_range(1..=9);
            let mut hand: Vec<Card> = shuffled[..size].to_vec();
            let lvl = level(Rank::ALL[rng.random_range(0..13)]);
            // Often give it both wildcards, which random hands rarely hold
            // (the deck has exactly two).
            let wildcard = standard(lvl.0, Suit::Heart);
            if round % 2 == 0 {
                hand.retain(|&card| card != wildcard);
                hand.extend([wildcard, wildcard]);
            }

            let plays = legal_plays(&hand, None, lvl);
            assert_all_valid(&hand, &plays, lvl);
            assert_eq!(
                combos(&plays),
                brute_force(&hand, None, lvl),
                "leading with {hand:?} at {lvl:?}"
            );

            // Follow a random play made from another random hand.
            let other: Vec<Card> = shuffled[size..size + 8].to_vec();
            let options = legal_plays(&other, None, lvl);
            if options.is_empty() {
                continue;
            }
            let current = options[rng.random_range(0..options.len())].combo;
            let plays = legal_plays(&hand, Some(&current), lvl);
            assert_all_valid(&hand, &plays, lvl);
            assert_eq!(
                combos(&plays),
                brute_force(&hand, Some(&current), lvl),
                "following {current:?} with {hand:?} at {lvl:?}"
            );
        }
    }

    /// Speed check for BOTS_SPEC.md §5.1 (target: well under 50 µs for a
    /// full hand). Run with `cargo test --release moves_speed -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn moves_speed() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut deck = full_deck();
        let hands: Vec<Vec<Card>> = (0..1000)
            .map(|_| {
                deck.shuffle(&mut rng);
                deck[..27].to_vec()
            })
            .collect();
        let lvl = level(Rank::Two);
        let start = std::time::Instant::now();
        let mut total = 0;
        for hand in &hands {
            total += legal_plays(hand, None, lvl).len();
        }
        let leading = start.elapsed() / hands.len() as u32;
        let current = Combo::Pair(Face::Rank(Rank::Eight));
        let start = std::time::Instant::now();
        for hand in &hands {
            total += legal_plays(hand, Some(&current), lvl).len();
        }
        let following = start.elapsed() / hands.len() as u32;
        println!("leading {leading:?}, following {following:?} per 27-card hand ({total} plays)");
    }

    #[test]
    fn full_hands_are_valid() {
        let mut rng = StdRng::seed_from_u64(11);
        let mut deck = full_deck();
        for _ in 0..200 {
            deck.shuffle(&mut rng);
            let lvl = level(Rank::ALL[rng.random_range(0..13)]);
            let hand = &deck[..27];
            let plays = legal_plays(hand, None, lvl);
            assert_all_valid(hand, &plays, lvl);
        }
    }
}
