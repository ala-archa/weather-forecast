//! What to do after a request that has brought nothing.

use std::time::Duration;

pub const ATTEMPTS: u32 = 4;
/// Pauses before the second, third and fourth attempt.
pub const PAUSES: [Duration; 3] = [
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(180),
];
pub const POLL_AFTER_MISS: Duration = Duration::from_secs(900);
/// Largest deviation of a pause, as a share of it.
const SPREAD: f64 = 0.1;

/// Kind of a failure as far as repeating is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// The object is not there yet.
    Missing,
    /// Too many requests, for the whole provider.
    Limited(Option<Duration>),
    /// The server or the connection to it does not work.
    Broken(Option<Duration>),
    /// Nothing was sent, it is too early.
    Later(Option<Duration>),
    /// Repeating changes nothing.
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Within this poll.
    Again(Duration),
    /// In another poll, not earlier than after this time.
    Poll(Duration),
    Stop,
}

pub fn spread(pause: Duration, random: f64) -> Duration {
    pause.mul_f64(1.0 - SPREAD + 2.0 * SPREAD * random)
}

/// Attempts count from one, `random` lies between 0 and 1.
pub fn next(trouble: Trouble, attempt: u32, pauses: [Duration; 3], random: f64) -> Next {
    let spread = |pause| spread(pause, random);
    let asked = match trouble {
        Trouble::Final => return Next::Stop,
        Trouble::Missing => return Next::Poll(spread(POLL_AFTER_MISS)),
        Trouble::Later(left) => {
            return Next::Poll(left.unwrap_or_else(|| spread(POLL_AFTER_MISS)));
        }
        Trouble::Limited(asked) | Trouble::Broken(asked) => asked.unwrap_or_default(),
    };
    let last = pauses[pauses.len() - 1];
    let pause = usize::try_from(attempt.saturating_sub(1))
        .ok()
        .and_then(|index| pauses.get(index));
    match pause {
        // A server is never asked earlier than it wants. A long wait is left to the plan.
        Some(pause) if asked <= last => Next::Again(spread(*pause).max(asked)),
        _ => Next::Poll(spread(POLL_AFTER_MISS).max(asked)),
    }
}
