//! Bodies that do not take more of the link than allowed.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, SizeHint};
use tokio::time::{Instant, Sleep, sleep_until};

/// Small enough for a steady flow, large enough not to waste packets.
const PART_BYTES: usize = 16 * 1024;

/// Speed limit shared by all requests.
#[derive(Debug, Clone)]
pub struct Pace {
    rate_bps: u32,
    /// When the link is free again.
    free_at: Arc<Mutex<Instant>>,
}

impl Pace {
    pub fn new(rate_bps: u32) -> Self {
        let free_at = Arc::new(Mutex::new(Instant::now()));
        Self { rate_bps, free_at }
    }

    pub fn time_for(&self, bytes: usize) -> Duration {
        Duration::from_secs_f64(bytes as f64 * 8.0 / f64::from(self.rate_bps))
    }

    pub fn body(&self, bytes: Bytes) -> PacedBody {
        PacedBody {
            left: bytes,
            pace: self.clone(),
            wait: None,
        }
    }

    /// Waits until a received part fits into the speed.
    pub async fn pass(&self, bytes: usize) {
        sleep_until(self.take(bytes)).await;
    }

    /// Takes the link for a part and tells when it may go. Unused time is not saved up.
    fn take(&self, bytes: usize) -> Instant {
        let mut free_at = self.free_at.lock().unwrap_or_else(PoisonError::into_inner);
        let start = Instant::now().max(*free_at);
        *free_at = start + self.time_for(bytes);
        start
    }
}

pub struct PacedBody {
    left: Bytes,
    pace: Pace,
    /// Set while a part waits for its turn.
    wait: Option<Pin<Box<Sleep>>>,
}

impl Body for PacedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.left.is_empty() {
            return Poll::Ready(None);
        }
        let size = self.left.len().min(PART_BYTES);
        let mut wait = match self.wait.take() {
            Some(wait) => wait,
            None => Box::pin(sleep_until(self.pace.take(size))),
        };
        if wait.as_mut().poll(context).is_pending() {
            self.wait = Some(wait);
            return Poll::Pending;
        }
        Poll::Ready(Some(Ok(Frame::data(self.left.split_to(size)))))
    }

    fn is_end_stream(&self) -> bool {
        self.left.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left.len() as u64)
    }
}
