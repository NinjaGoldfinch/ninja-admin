//! One limiter for the whole hub, on the injected clock. It is never keyed on
//! an address or a header: behind a proxy every request comes from one peer.

use std::collections::VecDeque;

/// POSTs to `/auth` allowed in one window.
pub const MAX_POSTS: usize = 30;
pub const POST_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Failures that start a lockout.
pub const MAX_FAILURES: usize = 5;
pub const FAILURE_WINDOW_MS: u64 = 15 * 60 * 1000;
pub const LOCKOUT_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, Default)]
pub struct Limiter {
    posts: VecDeque<u64>,
    failures: VecDeque<u64>,
    locked_until: u64,
}

fn secs_up(ms: u64) -> u64 {
    ms.div_ceil(1000).max(1)
}

impl Limiter {
    /// Counts one POST. `Err` holds the seconds to wait.
    pub fn allow_post(&mut self, now: u64) -> Result<(), u64> {
        while self
            .posts
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= POST_WINDOW_MS)
        {
            self.posts.pop_front();
        }
        if self.posts.len() >= MAX_POSTS {
            let oldest = self.posts.front().copied().unwrap_or(now);
            return Err(secs_up(
                oldest.saturating_add(POST_WINDOW_MS).saturating_sub(now),
            ));
        }
        self.posts.push_back(now);
        Ok(())
    }

    /// The seconds left of a lockout, if one is on.
    pub fn locked(&mut self, now: u64) -> Option<u64> {
        // A clock that went back must not make a lockout longer than it is.
        if self.locked_until > now.saturating_add(LOCKOUT_MS) {
            self.locked_until = 0;
        }
        (now < self.locked_until).then(|| secs_up(self.locked_until - now))
    }

    /// Records a failed finish or setup code. The fifth in a window starts a
    /// lockout.
    pub fn fail(&mut self, now: u64) {
        while self
            .failures
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= FAILURE_WINDOW_MS)
        {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
        if self.failures.len() >= MAX_FAILURES {
            self.failures.clear();
            self.locked_until = now.saturating_add(LOCKOUT_MS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posts_are_limited_and_recover() {
        let mut l = Limiter::default();
        for _ in 0..MAX_POSTS {
            assert!(l.allow_post(1000).is_ok());
        }
        assert_eq!(l.allow_post(1000), Err(600));
        assert!(l.allow_post(1000 + POST_WINDOW_MS).is_ok());
    }

    #[test]
    fn a_clock_near_the_top_of_the_range_does_not_overflow() {
        let mut l = Limiter::default();
        let now = u64::MAX - 5;
        for _ in 0..MAX_POSTS {
            assert!(l.allow_post(now).is_ok());
        }
        assert!(l.allow_post(now).is_err());
    }

    #[test]
    fn five_failures_lock_for_fifteen_minutes() {
        let mut l = Limiter::default();
        for _ in 0..4 {
            l.fail(0);
        }
        assert_eq!(l.locked(0), None);
        l.fail(0);
        assert_eq!(l.locked(1000), Some(899));
        assert_eq!(l.locked(LOCKOUT_MS - 1), Some(1));
        assert_eq!(l.locked(LOCKOUT_MS), None);
    }

    #[test]
    fn failures_that_age_out_do_not_add_up() {
        let mut l = Limiter::default();
        for i in 0..4 {
            l.fail(i);
        }
        l.fail(FAILURE_WINDOW_MS + 10);
        assert_eq!(l.locked(FAILURE_WINDOW_MS + 11), None);
    }
}
