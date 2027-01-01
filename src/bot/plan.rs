//! Splitting a hand into combos (BOTS_SPEC.md §5.2): the bot's plan for
//! going out.
//!
//! The aim is the fewest plays, keeping bombs whole. It searches every way
//! to split the cards: take the lowest rank still in hand, try each combo
//! that could include it (alone, as a pair or triple, a bomb, or the bottom
//! of a straight, tube or plate, with wildcards filling gaps), and recurse.
//! Results are remembered per remaining hand, so the search stays small.
//! Natural straight flushes are tried separately. Last, pairs are attached
//! to triples as full houses, since each one saves a play.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::rules::{
    Bomb, Card, Combo, Face, JokerColor, Level, Rank, Suit, face_value, is_wildcard, readings,
};

/// One combo of the plan, with the exact cards it would use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    pub combo: Combo,
    pub cards: Vec<Card>,
}

impl Planned {
    pub fn is_bomb(&self) -> bool {
        matches!(self.combo, Combo::Bomb(_))
    }
}

/// A hand split into combos. Every card of the hand is in exactly one.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub pieces: Vec<Planned>,
}

impl Plan {
    pub fn non_bombs(&self) -> usize {
        self.pieces.iter().filter(|p| !p.is_bomb()).count()
    }

    pub fn bombs(&self) -> usize {
        self.pieces.len() - self.non_bombs()
    }

    /// Lower is better: plays left to make, with bombs worth keeping.
    pub fn score(&self) -> i32 {
        self.non_bombs() as i32 * 10 - self.bombs() as i32 * 8
    }
}

/// The best plan the search finds for `hand`.
pub fn plan_hand(hand: &[Card], level: Level) -> Plan {
    let base = Cards::new(hand, level);
    let mut best = base.plan_without_flushes(&[]);

    // Natural straight flushes: try keeping each one, then a second on top
    // of the best first choice.
    let flushes = base.natural_flushes();
    let mut kept: Vec<(Suit, Rank)> = Vec::new();
    for _ in 0..2 {
        let mut improved = None;
        for &flush in &flushes {
            if kept.contains(&flush) || !base.can_keep(&kept, flush) {
                continue;
            }
            let mut trial = kept.clone();
            trial.push(flush);
            let plan = base.plan_without_flushes(&trial);
            if plan.score() < best.score() {
                best = plan;
                improved = Some(trial);
            }
        }
        match improved {
            Some(trial) => kept = trial,
            None => break,
        }
    }
    best
}

fn rank_at(index: usize) -> Rank {
    Rank::ALL[index]
}

fn standard(rank: Rank, suit: Suit) -> Card {
    Card::Standard { rank, suit }
}

/// Five-card runs as rank indexes (Two = 0 … Ace = 12), the Ace-low one
/// first, with their top.
fn flush_runs() -> Vec<(Rank, [usize; 5])> {
    let mut runs = vec![(Rank::Five, [12, 0, 1, 2, 3])];
    for start in 0..=8 {
        let ranks = [start, start + 1, start + 2, start + 3, start + 4];
        runs.push((rank_at(start + 4), ranks));
    }
    runs
}

/// The hand, sorted for planning.
struct Cards {
    level: Level,
    /// Real (non-wildcard) standard cards of each rank.
    by_rank: [Vec<Card>; 13],
    wildcards: usize,
    small_jokers: usize,
    big_jokers: usize,
}

impl Cards {
    fn new(hand: &[Card], level: Level) -> Cards {
        let mut cards = Cards {
            level,
            by_rank: Default::default(),
            wildcards: 0,
            small_jokers: 0,
            big_jokers: 0,
        };
        for &card in hand {
            match card {
                _ if is_wildcard(card, level) => cards.wildcards += 1,
                Card::Standard { rank, .. } => cards.by_rank[rank as usize].push(card),
                Card::Joker(JokerColor::Small) => cards.small_jokers += 1,
                Card::Joker(JokerColor::Big) => cards.big_jokers += 1,
            }
        }
        for list in &mut cards.by_rank {
            list.sort();
        }
        cards
    }

    fn has(&self, rank_index: usize, suit: Suit) -> bool {
        self.by_rank[rank_index]
            .iter()
            .any(|c| matches!(c, Card::Standard { suit: s, .. } if *s == suit))
    }

    /// Every straight flush the hand holds without wildcards, as
    /// (suit, top).
    fn natural_flushes(&self) -> Vec<(Suit, Rank)> {
        let mut found = Vec::new();
        for suit in Suit::ALL {
            for (top, ranks) in flush_runs() {
                if ranks.iter().all(|&r| self.has(r, suit)) {
                    found.push((suit, top));
                }
            }
        }
        found
    }

    fn flush_ranks(top: Rank) -> [usize; 5] {
        flush_runs()
            .into_iter()
            .find(|(t, _)| *t == top)
            .expect("a straight flush top is Five..=Ace")
            .1
    }

    /// Whether `flush` can be kept alongside `kept` (enough copies).
    fn can_keep(&self, kept: &[(Suit, Rank)], flush: (Suit, Rank)) -> bool {
        let mut all = kept.to_vec();
        all.push(flush);
        let mut need = [[0usize; 4]; 13];
        for (suit, top) in all {
            for r in Self::flush_ranks(top) {
                need[r][suit as usize] += 1;
            }
        }
        (0..13).all(|r| {
            Suit::ALL.into_iter().all(|suit| {
                let have = self.by_rank[r]
                    .iter()
                    .filter(|c| matches!(c, Card::Standard { suit: s, .. } if *s == suit))
                    .count();
                have >= need[r][suit as usize]
            })
        })
    }

    /// The best plan with `flushes` set aside as straight-flush bombs.
    fn plan_without_flushes(&self, flushes: &[(Suit, Rank)]) -> Plan {
        let mut pools = self.by_rank.clone();
        let mut pieces = Vec::new();
        for &(suit, top) in flushes {
            let mut cards = Vec::new();
            for r in Self::flush_ranks(top) {
                let card = standard(rank_at(r), suit);
                let at = pools[r]
                    .iter()
                    .position(|c| *c == card)
                    .expect("can_keep checked the copies");
                cards.push(pools[r].remove(at));
            }
            cards.sort();
            pieces.push(Planned {
                combo: Combo::Bomb(Bomb::StraightFlush { top }),
                cards,
            });
        }

        // Jokers: the joker bomb, or singles and pairs.
        if self.small_jokers == 2 && self.big_jokers == 2 {
            let mut cards = vec![Card::Joker(JokerColor::Small); 2];
            cards.extend([Card::Joker(JokerColor::Big); 2]);
            pieces.push(Planned {
                combo: Combo::Bomb(Bomb::Jokers),
                cards,
            });
        } else {
            for (count, color, face) in [
                (self.small_jokers, JokerColor::Small, Face::SmallJoker),
                (self.big_jokers, JokerColor::Big, Face::BigJoker),
            ] {
                match count {
                    2 => pieces.push(Planned {
                        combo: Combo::Pair(face),
                        cards: vec![Card::Joker(color); 2],
                    }),
                    1 => pieces.push(Planned {
                        combo: Combo::Single(face),
                        cards: vec![Card::Joker(color)],
                    }),
                    _ => {}
                }
            }
        }

        let mut counts = [0u8; 13];
        for (r, pool) in pools.iter().enumerate() {
            counts[r] = pool.len() as u8;
        }
        let shapes = MEMO.with_borrow_mut(|memo| {
            if memo.len() > MEMO_LIMIT {
                memo.clear();
            }
            Search { memo }.best(counts, self.wildcards as u8, self.level)
        });
        pieces.extend(self.concretize(&shapes, &mut pools));
        merge_full_houses(&mut pieces, self.level);
        Plan { pieces }
    }

    /// Picks real cards for each shape, checking each against the rules.
    fn concretize(&self, shapes: &[Shape], pools: &mut [Vec<Card>; 13]) -> Vec<Planned> {
        let wildcard = standard(self.level.0, Suit::Heart);
        let mut out = Vec::new();
        // Straights last: they need mixed suits, which is easiest once the
        // other combos have taken their cards.
        let mut order: Vec<&Shape> = shapes.iter().collect();
        order.sort_by_key(|s| matches!(s.combo, Combo::Straight { .. }));
        for shape in order {
            let mut cards = Vec::new();
            for (r, n) in shape.naturals.iter() {
                if matches!(shape.combo, Combo::Straight { .. }) {
                    // One per rank, avoiding five of one suit.
                    let pick = pick_for_straight(&pools[r], &cards);
                    cards.push(pools[r].remove(pick));
                } else {
                    for _ in 0..n {
                        cards.push(pools[r].pop().expect("the search counted these"));
                    }
                }
            }
            cards.extend(std::iter::repeat_n(wildcard, shape.wild as usize));
            cards.sort();
            out.extend(checked(shape.combo, cards, self.level));
        }
        out
    }
}

/// Index of the card in `pool` to use in a straight: one whose suit
/// differs from the cards already picked, if possible.
fn pick_for_straight(pool: &[Card], picked: &[Card]) -> usize {
    let suits: Vec<Suit> = picked
        .iter()
        .filter_map(|c| match c {
            Card::Standard { suit, .. } => Some(*suit),
            Card::Joker(_) => None,
        })
        .collect();
    let first = suits.first().copied();
    let all_same = suits.iter().all(|s| Some(*s) == first);
    if all_same
        && let Some(first) = first
        && let Some(i) = pool
            .iter()
            .position(|c| matches!(c, Card::Standard { suit, .. } if *suit != first))
    {
        return i;
    }
    0
}

/// `cards` as `combo` if the rules read them so. If not (a straight that
/// came out all one suit is a straight flush), use a bomb reading, and as a
/// last resort split the cards into singles, so a plan is always playable.
fn checked(combo: Combo, cards: Vec<Card>, level: Level) -> Vec<Planned> {
    if !needs_full_check(&combo, &cards, level) && !cfg!(debug_assertions) {
        return vec![Planned { combo, cards }];
    }
    let found = readings(&cards, level);
    if found.iter().any(|p| p.combo == combo) {
        return vec![Planned { combo, cards }];
    }
    if let Some(bomb) = found.iter().find(|p| matches!(p.combo, Combo::Bomb(_))) {
        return vec![Planned {
            combo: bomb.combo,
            cards,
        }];
    }
    cards
        .into_iter()
        .map(|card| Planned {
            combo: readings(&[card], level)[0].combo,
            cards: vec![card],
        })
        .collect()
}

/// Whether the rules might not read `cards` as `combo`. The search only
/// builds valid shapes, and the rules read them as built, except a straight
/// whose real cards are all one suit (with or without wildcards): the rules
/// read that as a straight flush only. Only that case needs the (slow) full
/// check; debug builds check everything.
fn needs_full_check(combo: &Combo, cards: &[Card], level: Level) -> bool {
    if !matches!(combo, Combo::Straight { .. }) {
        return false;
    }
    let mut suits = cards.iter().filter_map(|&c| match c {
        Card::Standard { suit, .. } if !is_wildcard(c, level) => Some(suit),
        _ => None,
    });
    let first = suits.next();
    suits.all(|s| Some(s) == first)
}

/// Pairs become full houses with triples: lowest with lowest. High pairs
/// (level cards, jokers) are worth more on their own, so they're kept.
fn merge_full_houses(pieces: &mut Vec<Planned>, level: Level) {
    let value = |p: &Planned| match p.combo {
        Combo::Pair(face) => face_value(face, level),
        Combo::Triple(rank) => face_value(Face::Rank(rank), level),
        _ => 0,
    };
    let mut triples: Vec<usize> = (0..pieces.len())
        .filter(|&i| matches!(pieces[i].combo, Combo::Triple(_)))
        .collect();
    let mut pairs: Vec<usize> = (0..pieces.len())
        .filter(|&i| matches!(pieces[i].combo, Combo::Pair(_)) && value(&pieces[i]) < 12)
        .collect();
    triples.sort_by_key(|&i| value(&pieces[i]));
    pairs.sort_by_key(|&i| value(&pieces[i]));

    let mut merged = Vec::new();
    for (&t, &p) in triples.iter().zip(&pairs) {
        let Combo::Triple(triple) = pieces[t].combo else {
            unreachable!()
        };
        let mut cards = pieces[t].cards.clone();
        cards.extend(pieces[p].cards.iter().copied());
        cards.sort();
        let combo = Combo::FullHouse { triple };
        // Always a full house: the pair is below level cards and jokers.
        if !cfg!(debug_assertions) || readings(&cards, level).iter().any(|r| r.combo == combo) {
            pieces[t] = Planned { combo, cards };
            merged.push(p);
        }
    }
    merged.sort_unstable_by(|a, b| b.cmp(a));
    for p in merged {
        pieces.remove(p);
    }
}

/// A combo in the abstract: which ranks (and how many of each) it uses,
/// and how many wildcards.
#[derive(Clone, Copy, Debug)]
struct Shape {
    combo: Combo,
    naturals: Naturals,
    wild: u8,
}

/// Up to five (rank index, count) pairs, kept inline: the search makes
/// many of these, and a heap list each time was most of its cost.
#[derive(Clone, Copy, Debug, Default)]
struct Naturals {
    items: [(u8, u8); 5],
    len: u8,
}

impl Naturals {
    fn push(&mut self, rank_index: usize, count: u8) {
        self.items[self.len as usize] = (rank_index as u8, count);
        self.len += 1;
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn iter(&self) -> impl Iterator<Item = (usize, u8)> + '_ {
        self.items[..self.len as usize]
            .iter()
            .map(|&(r, n)| (r as usize, n))
    }
}

/// Best cost and first shape, per (counts, wildcards, Ace-low stage).
/// Neither depends on the level or on which cards they are, so one memo
/// serves every hand: it is kept per thread and reused across calls, which
/// makes planning a hand the bot has already half-seen nearly free.
type Memo = HashMap<u64, (i32, Option<Shape>), BuildHasherDefault<KeyHasher>>;

/// Entries kept before the memo starts over (about 40 bytes each). A
/// bigger memo measured no faster.
const MEMO_LIMIT: usize = 50_000;

thread_local! {
    static MEMO: RefCell<Memo> = RefCell::new(Memo::default());
}

/// A fast hasher for the memo's keys (already well-mixed `u64`s).
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

/// The memoized search over rank counts.
struct Search<'m> {
    memo: &'m mut Memo,
}

/// What each shape costs the plan. Bombs cost nothing: they're plays, but
/// ones that win the lead back. A triple costs less than other plays since
/// it will often carry a pair as a full house, saving a play.
fn cost(combo: &Combo) -> i32 {
    match combo {
        Combo::Bomb(_) => 0,
        Combo::Triple(_) => 60,
        _ => 100,
    }
}

fn key(counts: &[u8; 13], wild: u8, ace_stage: bool) -> u64 {
    let mut k = 0u64;
    for &c in counts {
        k = (k << 4) | u64::from(c);
    }
    (k << 3) | (u64::from(wild) << 1) | u64::from(ace_stage)
}

impl Search<'_> {
    /// The best list of shapes for these counts.
    fn best(&mut self, counts: [u8; 13], wild: u8, level: Level) -> Vec<Shape> {
        self.solve(counts, wild, true);
        let mut out = Vec::new();
        let (mut counts, mut wild, mut stage) = (counts, wild, true);
        loop {
            let (_, choice) = self.memo[&key(&counts, wild, stage)];
            match choice {
                None if stage => stage = false,
                None => {
                    // Wildcards left over are level cards on their own.
                    let face = Face::Rank(level.0);
                    match wild {
                        0 => {}
                        1 => out.push(Shape {
                            combo: Combo::Single(face),
                            naturals: Naturals::default(),
                            wild: 1,
                        }),
                        _ => out.push(Shape {
                            combo: Combo::Pair(face),
                            naturals: Naturals::default(),
                            wild: 2,
                        }),
                    }
                    break;
                }
                Some(shape) => {
                    for (r, n) in shape.naturals.iter() {
                        counts[r] -= n;
                    }
                    wild -= shape.wild;
                    out.push(shape);
                }
            }
        }
        out
    }

    /// Fills `shape` from these counts: real cards first, then wildcards.
    /// `None` if there aren't enough, or it would be wildcards alone.
    fn fit(
        &self,
        combo: Combo,
        needs: &[(usize, u8)],
        counts: &[u8; 13],
        wild: u8,
    ) -> Option<Shape> {
        let mut naturals = Naturals::default();
        let mut used_wild = 0u8;
        for &(r, need) in needs {
            let take = counts[r].min(need);
            if take > 0 {
                naturals.push(r, take);
            }
            used_wild += need - take;
        }
        if used_wild > wild || naturals.is_empty() {
            return None;
        }
        Some(Shape {
            combo,
            naturals,
            wild: used_wild,
        })
    }

    fn solve(&mut self, counts: [u8; 13], wild: u8, ace_stage: bool) -> i32 {
        let k = key(&counts, wild, ace_stage);
        if let Some(&(cost, _)) = self.memo.get(&k) {
            return cost;
        }

        let mut options: Vec<Shape> = Vec::new();
        let mut best: (i32, Option<Shape>);

        if ace_stage {
            // Runs with the Ace at the bottom (A-2-3-4-5 and friends) don't
            // start at the lowest rank, so they're tried first, here.
            best = (self.solve(counts, wild, false), None);
            if counts[12] > 0 || wild > 0 {
                let straight = [12, 0, 1, 2, 3].map(|r| (r, 1));
                let tube = [12, 0, 1].map(|r| (r, 2));
                let plate = [12, 0].map(|r| (r, 3));
                for (combo, needs) in [
                    (Combo::Straight { top: Rank::Five }, &straight[..]),
                    (Combo::Tube { top: Rank::Three }, &tube[..]),
                    (Combo::Plate { top: Rank::Two }, &plate[..]),
                ] {
                    if counts[12] == 0 {
                        continue; // an Ace-low run needs a real Ace here
                    }
                    options.extend(self.fit(combo, needs, &counts, wild));
                }
            }
        } else {
            let Some(anchor) = counts.iter().position(|&c| c > 0) else {
                // Only wildcards left: they're level cards (a single or pair).
                let cost = if wild == 0 { 0 } else { 100 };
                self.memo.insert(k, (cost, None));
                return cost;
            };
            best = (i32::MAX, None);
            let rank = rank_at(anchor);
            let c = counts[anchor];
            let face = Face::Rank(rank);
            options.extend(self.fit(Combo::Single(face), &[(anchor, 1)], &counts, wild));
            options.extend(self.fit(Combo::Pair(face), &[(anchor, 2)], &counts, wild));
            options.extend(self.fit(Combo::Triple(rank), &[(anchor, 3)], &counts, wild));
            for extra in 0..=wild {
                let size = c + extra;
                if (4..=10).contains(&size) {
                    let bomb = Combo::Bomb(Bomb::OfAKind { size, rank });
                    options.extend(self.fit(bomb, &[(anchor, size)], &counts, wild));
                }
            }
            if anchor + 4 <= 12 {
                let needs: [(usize, u8); 5] = std::array::from_fn(|i| (anchor + i, 1));
                let combo = Combo::Straight {
                    top: rank_at(anchor + 4),
                };
                options.extend(self.fit(combo, &needs, &counts, wild));
            }
            if anchor + 2 <= 12 {
                let needs: [(usize, u8); 3] = std::array::from_fn(|i| (anchor + i, 2));
                let combo = Combo::Tube {
                    top: rank_at(anchor + 2),
                };
                options.extend(self.fit(combo, &needs, &counts, wild));
            }
            if anchor < 12 {
                let needs: [(usize, u8); 2] = std::array::from_fn(|i| (anchor + i, 3));
                let combo = Combo::Plate {
                    top: rank_at(anchor + 1),
                };
                options.extend(self.fit(combo, &needs, &counts, wild));
            }
        }

        for shape in options {
            let mut rest = counts;
            for (r, n) in shape.naturals.iter() {
                rest[r] -= n;
            }
            let total = cost(&shape.combo) + self.solve(rest, wild - shape.wild, ace_stage);
            if total < best.0 {
                best = (total, Some(shape));
            }
        }
        self.memo.insert(k, best);
        best.0
    }
}

#[cfg(test)]
mod tests {
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;

    use super::*;
    use crate::rules::full_deck;
    use crate::rules::test_util::cards;

    fn level(rank: Rank) -> Level {
        Level(rank)
    }

    fn combos(plan: &Plan) -> Vec<Combo> {
        let mut c: Vec<Combo> = plan.pieces.iter().map(|p| p.combo).collect();
        c.sort();
        c
    }

    /// Every card is used exactly once, and every piece is a real reading.
    fn assert_sound(hand: &[Card], plan: &Plan, level: Level) {
        let mut used: Vec<Card> = plan.pieces.iter().flat_map(|p| p.cards.clone()).collect();
        let mut all = hand.to_vec();
        used.sort();
        all.sort();
        assert_eq!(used, all, "{plan:?}");
        for piece in &plan.pieces {
            assert!(
                readings(&piece.cards, level)
                    .iter()
                    .any(|r| r.combo == piece.combo),
                "{piece:?}"
            );
        }
    }

    #[test]
    fn a_straight_beats_five_singles() {
        let hand = cards("3S 4D 5C 6S 7H");
        let plan = plan_hand(&hand, level(Rank::Two));
        assert_sound(&hand, &plan, level(Rank::Two));
        assert_eq!(combos(&plan), vec![Combo::Straight { top: Rank::Seven }]);
    }

    #[test]
    fn four_of_a_kind_stays_a_bomb() {
        let hand = cards("9S 9D 9C 9H 3S");
        let plan = plan_hand(&hand, level(Rank::Two));
        assert_sound(&hand, &plan, level(Rank::Two));
        assert_eq!(plan.bombs(), 1);
        assert_eq!(plan.non_bombs(), 1);
    }

    #[test]
    fn a_triple_takes_a_pair_as_a_full_house() {
        let hand = cards("8S 8H 8D 4S 4C");
        let plan = plan_hand(&hand, level(Rank::Two));
        assert_sound(&hand, &plan, level(Rank::Two));
        assert_eq!(
            combos(&plan),
            vec![Combo::FullHouse {
                triple: Rank::Eight
            }]
        );
    }

    #[test]
    fn a_wildcard_completes_a_tube() {
        // Level Nine: 9♥ is the wildcard; 5 5 6 7 7 + wildcard = 556677.
        let hand = cards("5S 5D 6C 7S 7D 9H");
        let plan = plan_hand(&hand, level(Rank::Nine));
        assert_sound(&hand, &plan, level(Rank::Nine));
        assert_eq!(combos(&plan), vec![Combo::Tube { top: Rank::Seven }]);
    }

    #[test]
    fn a_natural_straight_flush_is_kept_as_a_bomb() {
        let hand = cards("3S 4S 5S 6S 7S KD");
        let plan = plan_hand(&hand, level(Rank::Two));
        assert_sound(&hand, &plan, level(Rank::Two));
        assert!(combos(&plan).contains(&Combo::Bomb(Bomb::StraightFlush { top: Rank::Seven })));
    }

    #[test]
    fn ace_low_runs() {
        let hand = cards("AS 2D 3C 4S 5H");
        let plan = plan_hand(&hand, level(Rank::Nine));
        assert_sound(&hand, &plan, level(Rank::Nine));
        assert_eq!(combos(&plan), vec![Combo::Straight { top: Rank::Five }]);
    }

    #[test]
    fn jokers() {
        let hand = cards("SJ SJ BJ BJ");
        let plan = plan_hand(&hand, level(Rank::Two));
        assert_eq!(combos(&plan), vec![Combo::Bomb(Bomb::Jokers)]);
        let hand = cards("SJ BJ BJ");
        let plan = plan_hand(&hand, level(Rank::Two));
        assert_eq!(plan.pieces.len(), 2);
    }

    #[test]
    fn one_suit_straights_get_the_full_check() {
        let level = level(Rank::Queen);
        let straight = |top| Combo::Straight { top };
        // Four hearts and a wildcard: only a straight flush.
        assert!(needs_full_check(
            &straight(Rank::Nine),
            &cards("5H 6H 8H 9H QH"),
            level
        ));
        assert!(needs_full_check(
            &straight(Rank::Nine),
            &cards("5H 6H 7H 8H 9H"),
            level
        ));
        assert!(!needs_full_check(
            &straight(Rank::Nine),
            &cards("5H 6S 8H 9H QH"),
            level
        ));
        assert!(!needs_full_check(
            &Combo::Pair(Face::Rank(Rank::Five)),
            &cards("5H 5H"),
            level
        ));
        // And the plan for such a hand is a bomb, not a straight.
        let plan = plan_hand(&cards("5H 6H 8H 9H QH"), level);
        assert!(plan.pieces.iter().all(|p| p.combo != straight(Rank::Nine)));
    }

    #[test]
    fn random_full_hands_are_planned_soundly() {
        let mut rng = StdRng::seed_from_u64(5);
        let mut deck = full_deck();
        let mut total_plays = 0;
        for i in 0..200 {
            deck.shuffle(&mut rng);
            let lvl = level(Rank::ALL[i % 13]);
            let hand = &deck[..27];
            let plan = plan_hand(hand, lvl);
            assert_sound(hand, &plan, lvl);
            total_plays += plan.pieces.len();
        }
        // A 27-card hand typically splits into roughly 8–14 plays.
        let average = total_plays as f64 / 200.0;
        assert!((6.0..=16.0).contains(&average), "average {average}");
    }
}
