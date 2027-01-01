//! What Medium remembers about the deal (BOTS_SPEC.md §5.4, user decision
//! 2027-01-01: "both, lighter"). Easy remembers nothing.
//!
//! Built fresh for each decision from the deal's history, so a take back
//! (which removes the move from the history) is forgotten too.
//!
//! - **Which cards are left.** Every card not in this seat's hand and not
//!   yet played. From that: whether a single or pair is now the highest of
//!   its kind left (a "boss"), e.g. a Small Joker once both Big Jokers are
//!   gone.
//! - **Who passed on what.** A seat that passed on an opponent's single (or
//!   pair) probably holds no higher one outside a bomb, unless it later
//!   shows one. The guesses of the hidden hands prefer hands that fit; a
//!   pass can be strategy, so it's a preference, not a rule.

use rand::Rng;

use crate::rules::{
    BotPhase, BotView, Card, Combo, Level, SeatId, TrickEntry, face_value, full_deck, is_wildcard,
};

use super::easy::without;

/// How likely a guessed hand that breaks one "passed on" note is kept,
/// compared with one that fits (twice as unlikely for two notes, …).
const MISFIT_KEEP: f64 = 0.3;
/// How many guesses to try for one that fits, before using the best seen.
const GUESS_TRIES: usize = 8;

#[derive(Clone, Debug)]
pub struct Memory {
    level: Level,
    /// Unseen cards per face value (0–11 plain ranks, 12 level cards
    /// including wildcards, 13 Small Joker, 14 Big Joker).
    unseen: [u8; 15],
    /// Unseen wildcards (also counted in `unseen[12]`).
    unseen_wild: u8,
    /// Per seat: the lowest value of an opponent's single it passed on, and
    /// so the highest single it probably lacks above.
    passed_single: [Option<u8>; 4],
    passed_pair: [Option<u8>; 4],
}

impl Memory {
    /// The memory of the seat in `view`, or `None` outside the play phase.
    pub fn from_view(view: &BotView) -> Option<Memory> {
        let BotPhase::Playing { history, .. } = &view.phase else {
            return None;
        };
        let level = view.level;
        let mut played = Vec::new();
        let mut passed_single = [None; 4];
        let mut passed_pair = [None; 4];
        // A pass always answers the latest play: after a trick ends, the
        // next entry is the new lead.
        let mut last: Option<(SeatId, Combo)> = None;
        for entry in history {
            match entry {
                TrickEntry::Played { seat, play } => {
                    played.extend(play.cards.iter().copied());
                    last = Some((*seat, play.combo));
                    // Showing a higher one cancels the note.
                    let i = seat.index();
                    match play.combo {
                        Combo::Single(face) if passed_single[i] < Some(face_value(face, level)) => {
                            passed_single[i] = None;
                        }
                        Combo::Pair(face) if passed_pair[i] < Some(face_value(face, level)) => {
                            passed_pair[i] = None;
                        }
                        _ => {}
                    }
                }
                TrickEntry::Passed { seat } => {
                    let Some((owner, combo)) = last else { continue };
                    if owner.team() == seat.team() {
                        continue; // leaving a partner's trick says nothing
                    }
                    let (note, face) = match combo {
                        Combo::Single(face) => (&mut passed_single[seat.index()], face),
                        Combo::Pair(face) => (&mut passed_pair[seat.index()], face),
                        _ => continue,
                    };
                    let value = face_value(face, level);
                    *note = Some(note.map_or(value, |v: u8| v.min(value)));
                }
            }
        }
        let mut seen = view.hand.clone();
        seen.extend(played);
        let mut unseen = [0u8; 15];
        let mut unseen_wild = 0;
        for card in without(&full_deck(), &seen) {
            unseen[usize::from(face_value(card.face(), level))] += 1;
            if is_wildcard(card, level) {
                unseen_wild += 1;
            }
        }
        Some(Memory {
            level,
            unseen,
            unseen_wild,
            passed_single,
            passed_pair,
        })
    }

    /// The highest single value among unseen cards.
    fn top_single(&self) -> Option<u8> {
        (0..15u8).rev().find(|&v| self.unseen[usize::from(v)] > 0)
    }

    /// The highest pair value the unseen cards could make (a wildcard pairs
    /// with any card but a joker).
    fn top_pair(&self) -> Option<u8> {
        (0..15u8).rev().find(|&v| {
            let n = self.unseen[usize::from(v)];
            n >= 2 || (v < 13 && n >= 1 && self.unseen_wild >= 1 && v != 12)
        })
    }

    /// Whether `combo` is a single or pair that no unseen cards can beat
    /// without a bomb.
    pub fn is_boss(&self, combo: &Combo) -> bool {
        match *combo {
            Combo::Single(face) => self
                .top_single()
                .is_none_or(|top| face_value(face, self.level) >= top),
            Combo::Pair(face) => self
                .top_pair()
                .is_none_or(|top| face_value(face, self.level) >= top),
            _ => false,
        }
    }

    /// How many of `seat`'s "passed on" notes `hand` breaks: it holds a
    /// higher lone card (or a pair that isn't part of a triple or bomb)
    /// than one it passed on. Players keep their combos whole and save
    /// jokers and level cards, so those don't count against a pass.
    fn misfits(&self, seat: SeatId, hand: &[Card]) -> u32 {
        let mut counts = [0u8; 15];
        for &card in hand {
            counts[usize::from(face_value(card.face(), self.level))] += 1;
        }
        let mut misfits = 0;
        // Values below 12: plain ranks only.
        let above = |limit: u8| usize::from(limit) + 1..12;
        if let Some(limit) = self.passed_single[seat.index()]
            && above(limit).any(|v| counts[v] == 1)
        {
            misfits += 1;
        }
        if let Some(limit) = self.passed_pair[seat.index()]
            && above(limit).any(|v| counts[v] == 2)
        {
            misfits += 1;
        }
        misfits
    }

    /// Deals `unseen` to the seats other than `me` by `counts`, preferring
    /// deals that fit the "passed on" notes: each guess is kept with chance
    /// `MISFIT_KEEP` per note it breaks; after `GUESS_TRIES` the best seen
    /// is used.
    pub fn guess(
        &self,
        me: SeatId,
        my_hand: &[Card],
        unseen: &[Card],
        counts: &[u8; 4],
        rng: &mut impl Rng,
        world: &mut [Vec<Card>; 4],
    ) {
        let noted = SeatId::ALL.into_iter().any(|s| {
            s != me
                && (self.passed_single[s.index()].is_some()
                    || self.passed_pair[s.index()].is_some())
        });
        let mut best: Option<(u32, [Vec<Card>; 4])> = None;
        for _ in 0..if noted { GUESS_TRIES } else { 1 } {
            deal_rest(me, my_hand, unseen, counts, rng, world);
            if !noted {
                return;
            }
            let misfits: u32 = SeatId::ALL
                .into_iter()
                .filter(|&s| s != me)
                .map(|s| self.misfits(s, &world[s.index()]))
                .sum();
            if rng.random_bool(MISFIT_KEEP.powi(misfits as i32)) {
                return;
            }
            if best.as_ref().is_none_or(|(m, _)| misfits < *m) {
                best = Some((misfits, world.clone()));
            }
        }
        if let Some((_, kept)) = best {
            *world = kept;
        }
    }
}

/// One guess: `me` keeps `my_hand`; the unseen cards are shuffled and dealt
/// to the others by their counts.
pub fn deal_rest(
    me: SeatId,
    my_hand: &[Card],
    unseen: &[Card],
    counts: &[u8; 4],
    rng: &mut impl Rng,
    world: &mut [Vec<Card>; 4],
) {
    use rand::seq::SliceRandom;
    let mut pool = unseen.to_vec();
    pool.shuffle(rng);
    let mut rest = &pool[..];
    for seat in SeatId::ALL {
        let hand = &mut world[seat.index()];
        hand.clear();
        if seat == me {
            hand.extend_from_slice(my_hand);
        } else {
            let (theirs, others) = rest.split_at(usize::from(counts[seat.index()]));
            hand.extend_from_slice(theirs);
            rest = others;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::test_util::cards;
    use crate::rules::{DealStart, Face, Play, Progress, Rank};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn seat(i: u8) -> SeatId {
        SeatId::new(i).unwrap()
    }

    fn played(who: u8, text: &str, combo: Combo) -> TrickEntry {
        TrickEntry::Played {
            seat: seat(who),
            play: Play {
                cards: cards(text),
                combo,
                wildcard_as: vec![],
            },
        }
    }

    fn passed(who: u8) -> TrickEntry {
        TrickEntry::Passed { seat: seat(who) }
    }

    /// Seat 0 at level Two holding `hand`, after `history`.
    fn view(hand: &str, history: Vec<TrickEntry>) -> BotView {
        let hand = cards(hand);
        BotView {
            seat: seat(0),
            level: Level(Rank::Two),
            progress: Progress::default(),
            phase: BotPhase::Playing {
                turn: seat(0),
                to_beat: None,
                trick: vec![],
                history,
                finish_order: vec![],
                card_counts: [hand.len() as u8, 27, 27, 27],
                deal_start: DealStart::AntiTribute { leader: seat(0) },
            },
            hand,
        }
    }

    fn single(face: Face) -> Combo {
        Combo::Single(face)
    }

    #[test]
    fn a_small_joker_is_boss_once_both_big_jokers_are_gone() {
        let sj = single(Face::SmallJoker);
        let fresh = Memory::from_view(&view("SJ 3S", vec![])).unwrap();
        assert!(!fresh.is_boss(&sj));

        let one_gone = vec![played(1, "BJ", single(Face::BigJoker))];
        assert!(
            !Memory::from_view(&view("SJ 3S", one_gone))
                .unwrap()
                .is_boss(&sj)
        );

        let both_gone = vec![
            played(1, "BJ", single(Face::BigJoker)),
            passed(2),
            passed(3),
            passed(0),
            played(1, "BJ", single(Face::BigJoker)),
        ];
        let memory = Memory::from_view(&view("SJ 3S", both_gone)).unwrap();
        assert!(memory.is_boss(&sj));
        assert!(!memory.is_boss(&single(Face::Rank(Rank::Three))));
        // Holding one Big Joker, the other being played, makes it boss too.
        let mine = vec![played(1, "BJ", single(Face::BigJoker))];
        assert!(
            Memory::from_view(&view("BJ", mine))
                .unwrap()
                .is_boss(&single(Face::BigJoker))
        );
    }

    #[test]
    fn pairs_are_boss_when_nothing_left_can_pair_higher() {
        // Level Two: every joker and every 2 played except the bot's pair
        // of 2s … and the wildcards (2♥) are the bot's.
        let mut history = Vec::new();
        for text in ["SJ", "SJ", "BJ", "BJ", "2S", "2S", "2D", "2D", "2C", "2C"] {
            history.push(played(1, text, single(Face::Rank(Rank::Three))));
        }
        let memory = Memory::from_view(&view("2H 2H", history)).unwrap();
        assert!(memory.is_boss(&Combo::Pair(Face::Rank(Rank::Two))));
        // Aces are the top plain pair now (an equal pair can't beat them);
        // Kings aren't, with Aces still out.
        assert!(memory.is_boss(&Combo::Pair(Face::Rank(Rank::Ace))));
        assert!(!memory.is_boss(&Combo::Pair(Face::Rank(Rank::King))));
    }

    #[test]
    fn passing_on_an_opponents_single_is_noted_until_shown_otherwise() {
        let ten = single(Face::Rank(Rank::Ten));
        let history = vec![played(1, "TS", ten), passed(2)];
        let memory = Memory::from_view(&view("3S", history.clone())).unwrap();
        assert_eq!(
            memory.passed_single[2],
            Some(face_value(Face::Rank(Rank::Ten), Level(Rank::Two)))
        );
        // A lone Queen breaks the note; a pair of Queens, a joker or a
        // level card (kept for later) don't.
        assert_eq!(memory.misfits(seat(2), &cards("QS 4D")), 1);
        assert_eq!(memory.misfits(seat(2), &cards("QS QD 4D")), 0);
        assert_eq!(memory.misfits(seat(2), &cards("BJ 2S 4D")), 0);
        assert_eq!(memory.misfits(seat(2), &cards("9S 4D")), 0);

        // Passing on a partner's play says nothing.
        let partner = vec![played(1, "TS", ten), passed(3)];
        assert_eq!(
            Memory::from_view(&view("3S", partner))
                .unwrap()
                .passed_single[3],
            None
        );

        // Later playing a King single shows the pass was a choice.
        let mut shown = history;
        shown.extend([
            passed(3),
            passed(0),
            played(2, "KS", single(Face::Rank(Rank::King))),
        ]);
        assert_eq!(
            Memory::from_view(&view("3S", shown)).unwrap().passed_single[2],
            None
        );
    }

    #[test]
    fn guesses_lean_towards_hands_that_fit_the_passes() {
        // Seat 1 passed on its opponent seat 2's Ten: it probably holds
        // nothing above a Ten outside a bomb.
        let history = vec![played(2, "TS", single(Face::Rank(Rank::Ten))), passed(1)];
        let v = view("3S", history);
        let memory = Memory::from_view(&v).unwrap();
        let BotPhase::Playing { history, .. } = &v.phase else {
            unreachable!()
        };
        let mut seen = v.hand.clone();
        for e in history {
            if let TrickEntry::Played { play, .. } = e {
                seen.extend(play.cards.iter().copied());
            }
        }
        let unseen = without(&full_deck(), &seen);
        // 106 unseen cards.
        let counts = [1u8, 10, 48, 48];
        let mut rng = StdRng::seed_from_u64(5);
        let mut world = [const { Vec::new() }; 4];
        let (mut fitting, mut random) = (0, 0);
        for _ in 0..200 {
            memory.guess(seat(0), &v.hand, &unseen, &counts, &mut rng, &mut world);
            fitting += u32::from(memory.misfits(seat(1), &world[1]) == 0);
            deal_rest(seat(0), &v.hand, &unseen, &counts, &mut rng, &mut world);
            random += u32::from(memory.misfits(seat(1), &world[1]) == 0);
        }
        assert!(
            2 * fitting > 3 * random,
            "fitting {fitting} vs random {random}"
        );
    }
}
