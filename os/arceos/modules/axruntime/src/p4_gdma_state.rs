//! The IRQ and deadline callback arbitrate exactly once under the request lock.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    RxEof,
    DeviceError,
    Timeout,
}

pub(super) struct RequestState {
    generation: u32,
    outcome: Option<Outcome>,
    active: bool,
}

impl RequestState {
    pub(super) const fn new() -> Self {
        Self {
            generation: 0,
            outcome: None,
            active: false,
        }
    }

    pub(super) fn begin(&mut self) -> u32 {
        assert!(!self.active);
        self.generation = self
            .generation
            .checked_add(1)
            .expect("GDMA generation exhausted");
        self.outcome = None;
        self.active = true;
        self.generation
    }

    pub(super) fn pending(&self, generation: u32) -> bool {
        self.active && self.generation == generation && self.outcome.is_none()
    }

    pub(super) fn finish(&mut self, generation: u32, outcome: Outcome) -> bool {
        if !self.pending(generation) {
            return false;
        }
        self.outcome = Some(outcome);
        true
    }

    pub(super) fn retire(&mut self, generation: u32) -> Option<Outcome> {
        assert!(self.active && self.generation == generation);
        self.active = false;
        self.outcome.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_before_wait_is_retained_and_claimed_only_once() {
        let mut state = RequestState::new();
        let g = state.begin();
        assert!(state.finish(g, Outcome::RxEof));
        assert!(!state.finish(g, Outcome::RxEof));
        assert!(!state.finish(g, Outcome::Timeout));
        assert_eq!(state.retire(g), Some(Outcome::RxEof));
    }

    #[test]
    fn expiry_rejects_late_completion_and_old_callbacks_cannot_win_next() {
        let mut state = RequestState::new();
        let g = state.begin();
        assert!(state.finish(g, Outcome::Timeout));
        assert!(!state.finish(g, Outcome::RxEof));
        assert_eq!(state.retire(g), Some(Outcome::Timeout));
        assert!(!state.finish(g, Outcome::DeviceError));
        let retry = state.begin();
        assert_ne!(retry, g);
        assert!(!state.finish(g, Outcome::Timeout));
        assert!(state.finish(retry, Outcome::RxEof));
        assert_eq!(state.retire(retry), Some(Outcome::RxEof));
    }

    #[test]
    fn aborted_start_has_no_result_and_no_later_owner() {
        let mut state = RequestState::new();
        let g = state.begin();
        assert_eq!(state.retire(g), None);
        assert!(!state.finish(g, Outcome::Timeout));
    }
}
