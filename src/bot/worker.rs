//! The bot thread (BOTS_SPEC.md §6): where Medium and Hard think,
//! away from the threads that serve the game.
//!
//! - **One thread for the whole server**, fed by a queue: bots think one at
//!   a time, so together they never use more than one core, and the game's
//!   own threads stay free for the humans.
//! - **Thinking hides inside the pause.** A job comes with a deadline, the
//!   time its move is due; Medium's search stops before it, and Hard takes
//!   a few milliseconds. A job still queued at its deadline is skipped, and
//!   the Room plays the rules move.
//! - **A CPU budget.** Over time bots may think for at most
//!   `BOT_CPU_SHARE` of one core (env var, default 10 %), averaged over a
//!   minute. With the budget spent, jobs are answered with no move, the
//!   Room plays the rules move, and the log says so.

use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rand::SeedableRng;
use rand::rngs::StdRng;
use tokio::sync::oneshot;

use crate::rules::{Action, BotView};

use super::medium::{self, Budget};
use super::{BotLevel, Style, hard};

/// The longest a Medium search may take (BOTS_SPEC.md §5.4).
const MEDIUM_THINK: Duration = Duration::from_millis(100);
/// Stop this long before the move's deadline, to leave time to answer.
const MARGIN: Duration = Duration::from_millis(20);
/// Below this, thinking isn't worth starting.
const MIN_THINK: Duration = Duration::from_millis(5);
/// The budget is averaged over this long: it holds at most `share × WINDOW`
/// of thinking, and refills at `share`.
const WINDOW: Duration = Duration::from_secs(60);
const DEFAULT_SHARE: f64 = 0.10;

/// The answer to a job: the bot's move, or `None` to play the rules move
/// (no time, no budget, or nothing found).
pub type Answer = oneshot::Receiver<Option<Action>>;

struct Job {
    view: BotView,
    level: BotLevel,
    deadline: Instant,
    reply: oneshot::Sender<Option<Action>>,
}

static QUEUE: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

/// Asks the bot thread (started on first use) for `level`'s move in
/// `view`, to be ready by `deadline`.
pub fn think(view: BotView, level: BotLevel, deadline: Instant) -> Answer {
    let (reply, answer) = oneshot::channel();
    let queue = QUEUE.get_or_init(start);
    // If the thread is gone (it never exits), the Room just gets no answer
    // and plays the rules move.
    let _ = queue.send(Job {
        view,
        level,
        deadline,
        reply,
    });
    answer
}

fn start() -> mpsc::Sender<Job> {
    let share = std::env::var("BOT_CPU_SHARE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| (0.0..=1.0).contains(s))
        .unwrap_or(DEFAULT_SHARE);
    let (queue, jobs) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("bots".into())
        .spawn(move || {
            let mut worker = Worker {
                budget: CpuBudget::new(share, Instant::now()),
                rng: StdRng::from_os_rng(),
            };
            for job in jobs {
                let answer = worker.run(&job, Instant::now());
                let _ = job.reply.send(answer);
            }
        })
        .expect("the bot thread starts");
    tracing::info!(share, "bot thread started");
    queue
}

struct Worker {
    budget: CpuBudget,
    rng: StdRng,
}

impl Worker {
    fn run(&mut self, job: &Job, now: Instant) -> Option<Action> {
        if job.reply.is_closed() {
            return None; // the Room moved on (a take back, a new version)
        }
        let time_left = job.deadline.saturating_duration_since(now + MARGIN);
        let allowed = time_left.min(self.budget.available(now));
        if allowed < MIN_THINK {
            return None;
        }
        let action = match job.level {
            BotLevel::Easy => return None,
            BotLevel::Medium => {
                let budget = Budget {
                    playouts: usize::MAX,
                    deadline: Some(now + allowed.min(MEDIUM_THINK)),
                };
                medium::decide(&job.view, &Style::default(), &budget, &mut self.rng)
            }
            BotLevel::Hard => hard::decide(&job.view),
        };
        self.budget.spend(Instant::now() - now);
        action
    }
}

/// How much thinking the bots may still do (BOTS_SPEC.md §6.3): a bucket
/// that holds up to `share × WINDOW` and refills at `share` per second.
#[derive(Debug)]
struct CpuBudget {
    share: f64,
    /// Seconds of thinking left; may dip below zero after a long search.
    left: f64,
    refilled_at: Instant,
    /// Whether the budget ran out and hasn't refilled yet (for the log).
    spent: bool,
}

impl CpuBudget {
    fn new(share: f64, now: Instant) -> CpuBudget {
        CpuBudget {
            share,
            left: share * WINDOW.as_secs_f64(),
            refilled_at: now,
            spent: false,
        }
    }

    fn capacity(&self) -> f64 {
        self.share * WINDOW.as_secs_f64()
    }

    /// Thinking time available now.
    fn available(&mut self, now: Instant) -> Duration {
        let elapsed = now
            .saturating_duration_since(self.refilled_at)
            .as_secs_f64();
        self.left = (self.left + elapsed * self.share).min(self.capacity());
        self.refilled_at = now;
        let left = Duration::from_secs_f64(self.left.max(0.0));
        if left < MIN_THINK && !self.spent {
            self.spent = true;
            tracing::warn!(
                share = self.share,
                "bot CPU budget spent: bots play rules moves until it refills"
            );
        } else if self.spent && self.left >= self.capacity() / 2.0 {
            self.spent = false;
            tracing::info!("bot CPU budget refilled");
        }
        left
    }

    fn spend(&mut self, used: Duration) {
        self.left -= used.as_secs_f64();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::test_util::cards;
    use crate::rules::{BotPhase, Combo, DealStart, Face, Level, Progress, Rank, SeatId};

    fn seat(i: u8) -> SeatId {
        SeatId::new(i).unwrap()
    }

    /// Seat 0 to beat seat 1's Four with a hand that has choices; counts
    /// that add up (98 unseen).
    fn view() -> BotView {
        let hand = cards("3H 3S 5H 6S 7D 8C 9H KH KS BJ");
        BotView {
            seat: seat(0),
            level: Level(Rank::Two),
            progress: Progress::default(),
            phase: BotPhase::Playing {
                turn: seat(0),
                to_beat: Some((seat(1), Combo::Single(Face::Rank(Rank::Four)))),
                trick: vec![],
                history: vec![],
                finish_order: vec![],
                card_counts: [10, 33, 32, 33],
                deal_start: DealStart::AntiTribute { leader: seat(0) },
            },
            hand,
        }
    }

    fn job(level: BotLevel, deadline: Instant) -> (Job, Answer) {
        let (reply, answer) = oneshot::channel();
        (
            Job {
                view: view(),
                level,
                deadline,
                reply,
            },
            answer,
        )
    }

    fn worker(share: f64, now: Instant) -> Worker {
        Worker {
            budget: CpuBudget::new(share, now),
            rng: StdRng::seed_from_u64(1),
        }
    }

    #[test]
    fn a_medium_job_gets_a_move_before_its_deadline() {
        let now = Instant::now();
        let mut w = worker(0.1, now);
        let (job, _answer) = job(BotLevel::Medium, now + Duration::from_secs(1));
        let action = w.run(&job, now);
        assert!(action.is_some());
        // It stops by then, give or take one playout (slow in debug builds).
        assert!(
            now.elapsed() < Duration::from_millis(1500),
            "{:?}",
            now.elapsed()
        );
    }

    #[test]
    fn a_hard_job_gets_the_networks_move() {
        let now = Instant::now();
        let mut w = worker(0.1, now);
        let (job, _answer) = job(BotLevel::Hard, now + Duration::from_secs(1));
        let action = w.run(&job, now);
        assert!(action.is_some());
        assert_eq!(action, hard::decide(&view()));
        // Its time counts against the budget, like a search.
        assert!(w.budget.left < w.budget.capacity());
    }

    #[test]
    fn late_or_abandoned_jobs_are_skipped() {
        let now = Instant::now();
        let mut w = worker(0.1, now);
        let (late, _answer) = job(BotLevel::Medium, now + Duration::from_millis(10));
        assert_eq!(w.run(&late, now), None);

        let (gone, answer) = job(BotLevel::Medium, now + Duration::from_secs(1));
        drop(answer);
        assert_eq!(w.run(&gone, now), None);
    }

    #[test]
    fn the_budget_runs_out_and_refills() {
        let secs = |d: Duration| d.as_secs_f64();
        let near = |d: Duration, want: f64| (secs(d) - want).abs() < 1e-6;
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut budget = CpuBudget::new(0.1, start);
        assert!(near(budget.available(start), 6.0)); // full: 10 % of a minute
        budget.spend(Duration::from_secs(7));
        assert!(near(budget.available(start), 0.0));
        assert!(budget.spent);
        // It refills at 0.1 s per second: 10 s later it's back to zero …
        assert!(near(budget.available(at(10)), 0.0));
        // … 30 s after that, half full again …
        assert!(near(budget.available(at(40)), 3.0));
        assert!(!budget.spent);
        // … and never more than full.
        assert!(near(budget.available(at(3600)), 6.0));
    }

    /// With no budget, no thinking: the Room plays the rules move.
    #[test]
    fn no_budget_no_move() {
        let now = Instant::now();
        let mut w = worker(0.0, now);
        let (job, _answer) = job(BotLevel::Medium, now + Duration::from_secs(1));
        assert_eq!(w.run(&job, now), None);
    }

    /// The real thread answers through the queue.
    #[test]
    fn the_thread_answers() {
        let answer = think(
            view(),
            BotLevel::Medium,
            Instant::now() + Duration::from_secs(1),
        );
        let action = answer.blocking_recv().expect("the thread replies");
        assert!(action.is_some());
    }
}
