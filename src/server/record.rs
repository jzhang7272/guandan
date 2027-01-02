//! What is saved about a finished deal (GAME_RECORDING_SPEC.md §2): one line
//! of JSON that can replay the whole deal. It holds no names, room codes,
//! tokens, connections or exact times.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::bot::BotLevel;
use crate::rules::{
    Card, Combo, DealEnd, DealLog, DealMode, DealStart, Exchange, JokerColor, Level, Progress,
    Rank, SeatId, Suit, Team, TrickEntry,
};

/// Bump on any change to the format.
const VERSION: u32 = 1;

/// What the Room keeps while a deal is played; the rest is known at its end.
#[derive(Clone, Debug)]
pub struct DealRecording {
    pub match_id: u64,
    /// 1 for a match's first deal. A reset deal doesn't use up a number.
    pub deal_no: u32,
    pub deal_mode: DealMode,
    /// `None` = a person.
    pub bots: [Option<BotLevel>; 4],
    /// As dealt, before tribute.
    pub hands: [Vec<Card>; 4],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DealRecord {
    pub v: u32,
    /// The code that ran the deal.
    pub commit: String,
    /// The UTC day, like `2027-01-01`. Not the time.
    pub day: String,
    pub match_id: String,
    pub deal_no: u32,
    pub deal_mode: DealMode,
    pub seats: [Player; 4],
    pub level: Level,
    pub before: Progress,
    /// As dealt, before tribute.
    pub hands: [Cards; 4],
    pub start: Start,
    /// Every play and pass that stood, in order.
    pub moves: Vec<Move>,
    /// Two seats after a 1-2 finish, otherwise four.
    pub order: Vec<SeatId>,
    pub after: Progress,
    pub match_winner: Option<Team>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Player {
    Human,
    Easy,
    Medium,
    Hard,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Start {
    FirstDeal {
        leader: SeatId,
        revealed: Cards,
    },
    AntiTribute {
        leader: SeatId,
    },
    Tribute {
        leader: SeatId,
        exchanges: Vec<ExchangeRecord>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExchangeRecord {
    pub payer: SeatId,
    pub receiver: SeatId,
    pub tribute: Cards,
    pub returned: Cards,
}

/// A play, or a pass (no cards).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Move {
    #[serde(rename = "s")]
    pub seat: SeatId,
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    pub cards: Option<Cards>,
    /// How the cards were read, which matters with wildcards.
    #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
    pub combo: Option<Combo>,
}

/// Cards as two-character codes, like the tests': `"TS SJ"` = 10♠ and the
/// Small Joker.
#[derive(Clone, Debug, PartialEq)]
pub struct Cards(pub Vec<Card>);

impl DealRecord {
    pub fn new(recording: DealRecording, end: &DealEnd, log: DealLog) -> DealRecord {
        let summary = &end.summary;
        let one = |card| Cards(vec![card]);
        DealRecord {
            v: VERSION,
            commit: env!("GIT_COMMIT").to_string(),
            day: today(),
            match_id: format!("{:016x}", recording.match_id),
            deal_no: recording.deal_no,
            deal_mode: recording.deal_mode,
            seats: recording.bots.map(|bot| match bot {
                None => Player::Human,
                Some(BotLevel::Easy) => Player::Easy,
                Some(BotLevel::Medium) => Player::Medium,
                Some(BotLevel::Hard) => Player::Hard,
            }),
            level: summary.before.deal_level(),
            before: summary.before.clone(),
            hands: recording.hands.map(Cards),
            start: match log.start {
                DealStart::FirstDeal { revealed, leader } => Start::FirstDeal {
                    leader,
                    revealed: one(revealed),
                },
                DealStart::AntiTribute { leader } => Start::AntiTribute { leader },
                DealStart::Tribute { exchanges, leader } => Start::Tribute {
                    leader,
                    exchanges: exchanges
                        .into_iter()
                        .map(|exchange: Exchange| ExchangeRecord {
                            payer: exchange.payer,
                            receiver: exchange.receiver,
                            tribute: one(exchange.tribute),
                            returned: one(exchange.returned),
                        })
                        .collect(),
                },
            },
            moves: log
                .history
                .into_iter()
                .map(|entry| match entry {
                    TrickEntry::Played { seat, play } => Move {
                        seat,
                        cards: Some(Cards(play.cards)),
                        combo: Some(play.combo),
                    },
                    TrickEntry::Passed { seat } => Move {
                        seat,
                        cards: None,
                        combo: None,
                    },
                })
                .collect(),
            order: summary.result.order.clone(),
            after: summary.after.clone(),
            match_winner: summary.match_winner,
        }
    }
}

/// The codes' rank letters, in `Rank::ALL` order (Two … Ace).
const RANKS: &str = "23456789TJQKA";
const SUITS: [(char, Suit); 4] = [
    ('S', Suit::Spade),
    ('H', Suit::Heart),
    ('D', Suit::Diamond),
    ('C', Suit::Club),
];

fn code(card: Card) -> String {
    match card {
        Card::Joker(JokerColor::Small) => "SJ".to_string(),
        Card::Joker(JokerColor::Big) => "BJ".to_string(),
        Card::Standard { rank, suit } => {
            let rank = Rank::ALL
                .into_iter()
                .zip(RANKS.chars())
                .find_map(|(r, letter)| (r == rank).then_some(letter));
            let suit = SUITS
                .into_iter()
                .find_map(|(letter, s)| (s == suit).then_some(letter));
            rank.into_iter().chain(suit).collect()
        }
    }
}

fn parse(code: &str) -> Option<Card> {
    match code {
        "SJ" => return Some(Card::Joker(JokerColor::Small)),
        "BJ" => return Some(Card::Joker(JokerColor::Big)),
        _ => {}
    }
    let mut letters = code.chars();
    let (rank, suit) = (letters.next()?, letters.next()?);
    if letters.next().is_some() {
        return None;
    }
    Some(Card::Standard {
        rank: Rank::ALL[RANKS.find(rank)?],
        suit: SUITS.into_iter().find(|&(letter, _)| letter == suit)?.1,
    })
}

impl Serialize for Cards {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let codes: Vec<String> = self.0.iter().map(|&card| code(card)).collect();
        serializer.serialize_str(&codes.join(" "))
    }
}

impl<'de> Deserialize<'de> for Cards {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .split_whitespace()
            .map(|code| parse(code).ok_or_else(|| de::Error::custom(format!("bad card {code:?}"))))
            .collect::<Result<_, _>>()
            .map(Cards)
    }
}

fn today() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    date(now.as_secs() / 86_400)
}

/// The date `days` after 1970-01-01.
fn date(days: u64) -> String {
    let leap = |year: u64| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    let (mut year, mut left) = (1970, days);
    while left >= 365 + u64::from(leap(year)) {
        left -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if left < length {
            break;
        }
        left -= length;
        month += 1;
    }
    format!("{year}-{month:02}-{:02}", left + 1)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bot::arena;
    use crate::rules::{Action, ActionOutcome, Match, PlayerHand, full_deck, is_wildcard};

    /// Plays the recorded deal again through the real rules, and checks that
    /// it ends the same way.
    pub(crate) fn check_replay(record: &DealRecord) {
        let one = |cards: &Cards| cards.0[0];
        let start = match &record.start {
            Start::FirstDeal { leader, revealed } => DealStart::FirstDeal {
                leader: *leader,
                revealed: one(revealed),
            },
            Start::AntiTribute { leader } => DealStart::AntiTribute { leader: *leader },
            Start::Tribute { leader, exchanges } => DealStart::Tribute {
                leader: *leader,
                exchanges: exchanges
                    .iter()
                    .map(|e| Exchange {
                        payer: e.payer,
                        receiver: e.receiver,
                        tribute: one(&e.tribute),
                        returned: one(&e.returned),
                    })
                    .collect(),
            },
        };
        let hands = record.hands.clone().map(|cards| PlayerHand::new(cards.0));
        let mut m = Match::after_tribute_for_replay(record.before.clone(), hands, start);
        let (last, before_last) = record.moves.split_last().expect("a deal has moves");
        let act = |m: &mut Match, mv: &Move| {
            let action = match &mv.cards {
                Some(cards) => Action::Play {
                    cards: cards.0.clone(),
                    declared: mv.combo,
                },
                None => Action::Pass,
            };
            m.apply(mv.seat, action).expect("a recorded move is legal")
        };
        for mv in before_last {
            assert_eq!(act(&mut m, mv), ActionOutcome::Applied);
        }
        let ActionOutcome::DealOver(end, log) = act(&mut m, last) else {
            panic!("the recorded deal didn't end");
        };
        assert_eq!(end.summary.result.order, record.order);
        assert_eq!(end.summary.after, record.after);
        assert_eq!(end.summary.match_winner, record.match_winner);
        assert_eq!(log.history.len(), record.moves.len());
    }

    /// Records of seeded deals between Easy bots, over whole matches.
    pub(crate) fn sample(deals: usize, seed: u64) -> Vec<DealRecord> {
        let mut records = Vec::new();
        arena::play_with([arena::easy_policy; 4], deals, seed, |hands, end, log| {
            let recording = DealRecording {
                match_id: seed,
                deal_no: 1,
                deal_mode: DealMode::Random,
                bots: [Some(BotLevel::Easy); 4],
                hands,
            };
            records.push(DealRecord::new(recording, end, log));
        });
        records
    }

    #[test]
    fn records_survive_json_and_replay_to_the_same_result() {
        let records = sample(16, 31);
        let mut bytes = 0;
        for record in &records {
            let line = serde_json::to_string(record).unwrap();
            assert!(!line.contains('\n'));
            bytes += line.len() + 1;
            let back: DealRecord = serde_json::from_str(&line).unwrap();
            assert_eq!(&back, record);
            check_replay(&back);
        }
        println!("{} bytes per deal", bytes / records.len());
        // The sample covers every way a deal can start, and wildcards.
        let has = |f: fn(&Start) -> bool| records.iter().any(|r| f(&r.start));
        assert!(has(|s| matches!(s, Start::FirstDeal { .. })));
        assert!(has(|s| matches!(s, Start::AntiTribute { .. })));
        assert!(has(|s| matches!(s, Start::Tribute { .. })));
        let uses_a_wildcard = |record: &DealRecord| {
            record.moves.iter().any(|mv| {
                let cards = mv.cards.iter().flat_map(|cards| &cards.0);
                let wildcards = cards.filter(|&&card| is_wildcard(card, record.level));
                wildcards.count() > 0 && !matches!(mv.combo, Some(Combo::Single(_)))
            })
        };
        assert!(records.iter().any(uses_a_wildcard));
    }

    #[test]
    fn every_card_has_its_own_code() {
        for card in full_deck() {
            assert_eq!(parse(&code(card)), Some(card));
        }
        assert_eq!(
            Cards(crate::rules::test_util::cards("TS 2H SJ BJ")),
            serde_json::from_str(r#""TS 2H SJ BJ""#).unwrap()
        );
        for bad in ["", "1S", "TX", "10S", "S"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(11_016), "2000-02-29");
        assert_eq!(date(11_017), "2000-03-01");
        assert_eq!(date(20_453), "2025-12-31");
        assert_eq!(date(20_819), "2027-01-01");
    }
}
