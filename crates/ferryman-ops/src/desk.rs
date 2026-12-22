//! One worker, several projects at once.
//!
//! The all-projects worker used to finish one project's orders before it looked at the next,
//! so one long job held up the whole machine (16 Dec: four projects waited 80 minutes behind
//! one). Now each project's pass runs on its own, and they share a desk: choosing and claiming
//! happen one project at a time, so every width, overlap and memory check still sees the
//! claims before it, and running does not hold the desk.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{Mutex, OwnedMutexGuard};

tokio::task_local! {
    /// The desk of the pass running in this task. None: a worker of one project, or a test.
    pub static DESK: Arc<Desk>;
}

/// How many orders the machine runs at once, and how many it is running.
#[derive(Debug)]
pub struct Desk {
    turn: Arc<Mutex<()>>,
    running: AtomicUsize,
    width: usize,
}

impl Desk {
    #[must_use]
    pub fn new(width: usize) -> Arc<Self> {
        Arc::new(Self {
            turn: Arc::default(),
            running: AtomicUsize::new(0),
            width: width.max(1),
        })
    }

    #[must_use]
    pub fn current() -> Option<Arc<Self>> {
        DESK.try_with(Arc::clone).ok()
    }

    /// Wait for this project's turn to choose and claim.
    pub async fn turn(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.turn).lock_owned().await
    }

    /// How many more orders one project may start now. No project takes the last place while
    /// there is more than one, so a project with long jobs never holds up all the others.
    #[must_use]
    pub fn free(&self) -> usize {
        let left = self
            .width
            .saturating_sub(self.running.load(Ordering::SeqCst));
        left.min(self.width.saturating_sub(1).max(1))
    }

    /// Count `orders` as running until the returned value is dropped.
    #[must_use]
    pub fn seat(self: &Arc<Self>, orders: usize) -> Seats {
        self.running.fetch_add(orders, Ordering::SeqCst);
        Seats(Arc::clone(self), orders)
    }
}

/// Orders counted as running.
#[derive(Debug)]
pub struct Seats(Arc<Desk>, usize);

impl Drop for Seats {
    fn drop(&mut self) {
        self.0.running.fetch_sub(self.1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_project_takes_every_place_and_places_come_back() {
        let desk = Desk::new(4);
        assert_eq!(desk.free(), 3, "one is left for another project");
        let long = desk.seat(3);
        assert_eq!(desk.free(), 1);
        let other = desk.seat(1);
        assert_eq!(desk.free(), 0);
        drop(long);
        assert_eq!(desk.free(), 3);
        drop(other);
        assert_eq!(Desk::new(1).free(), 1, "a worker of one still works");
    }
}
