//! Waiting for room on the disk.

use std::error::Error;
use std::time::{Duration, Instant};

use ala::node::log;
use ala::store::is_disk_full;

const RETRY: Duration = Duration::from_secs(10);

/// Work that is repeated until there is room for it. Every other failure is an error.
#[derive(Debug, Default)]
pub struct Room {
    /// Set while the last attempt has found no room.
    next_attempt: Option<Instant>,
}

impl Room {
    /// Nothing while there is no room. Whatever a failed attempt has written must not
    /// disturb the next one.
    pub fn attempt<T>(
        &mut self,
        work: impl FnOnce() -> Result<T, Box<dyn Error>>,
    ) -> Result<Option<T>, Box<dyn Error>> {
        if self.next_attempt.is_some_and(|next| Instant::now() < next) {
            return Ok(None);
        }
        match work() {
            Ok(done) => {
                if self.next_attempt.take().is_some() {
                    log("valley", "there is room on the disk again");
                }
                Ok(Some(done))
            }
            Err(error) if is_disk_full(error.as_ref()) => {
                if self.next_attempt.is_none() {
                    log(
                        "valley",
                        format_args!("waiting for room on the disk: {error}"),
                    );
                }
                self.next_attempt = Some(Instant::now() + RETRY);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_disk_is_waited_for() {
        let mut room = Room::default();
        assert_eq!(room.attempt(|| Ok(1)).unwrap(), Some(1));
        assert!(room.attempt::<u8>(|| Err("damaged".into())).is_err());

        let full = || Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
        assert_eq!(room.attempt::<u8>(full).unwrap(), None);
        // Not on every tick.
        assert_eq!(room.attempt(|| Ok(2)).unwrap(), None);
        room.next_attempt = Some(Instant::now());
        assert!(room.attempt::<u8>(|| Err("damaged".into())).is_err());
        assert_eq!(room.attempt(|| Ok(3)).unwrap(), Some(3));
        assert_eq!(room.attempt(|| Ok(4)).unwrap(), Some(4));
    }
}
