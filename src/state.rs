use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// Confirmed working.
    Good,
    /// Limbo / debounce zone. No script side-effects on entry.
    Sketchy,
    /// Confirmed broken.
    Bad,
}

impl fmt::Display for Health {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Health::Good => "GOOD",
            Health::Sketchy => "SKETCHY",
            Health::Bad => "BAD",
        };
        f.write_str(s)
    }
}

/// Result of feeding one period observation into the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// State unchanged.
    None,
    /// Entered SKETCHY (from GOOD or BAD). No failover side-effect.
    EnterSketchy,
    /// Committed to GOOD from SKETCHY. Run failover check.
    EnterGood,
    /// Committed to BAD from SKETCHY. Run failover check.
    EnterBad,
}

impl Transition {
    pub fn triggers_failover_check(&self) -> bool {
        matches!(self, Transition::EnterGood | Transition::EnterBad)
    }
}

/// Thresholds used by the state machine. Held alongside the state to keep
/// the transition logic self-contained and easy to test.
#[derive(Debug, Clone, Copy)]
pub struct Thresholds {
    pub fail_count: u32,
    pub recover_count: u32,
    pub failover_count: u32,
}

#[derive(Debug)]
pub struct IfaceState {
    health: Health,
    /// Consecutive same-direction observations since the last state transition
    /// or the last opposite-direction observation. Exactly one of these is
    /// non-zero at any time (or both zero, before the first observation).
    consec_succs: u32,
    consec_fails: u32,
}

impl Default for IfaceState {
    fn default() -> Self {
        // Per spec: treat all interfaces as up at startup.
        Self {
            health: Health::Good,
            consec_succs: 0,
            consec_fails: 0,
        }
    }
}

impl IfaceState {
    pub fn health(&self) -> Health {
        self.health
    }

    pub fn observe(&mut self, success: bool, t: Thresholds) -> Transition {
        if success {
            self.consec_succs = self.consec_succs.saturating_add(1);
            self.consec_fails = 0;
        } else {
            self.consec_fails = self.consec_fails.saturating_add(1);
            self.consec_succs = 0;
        }
        let trans = match self.health {
            Health::Good if self.consec_fails >= t.fail_count => {
                self.health = Health::Sketchy;
                Transition::EnterSketchy
            }
            Health::Bad if self.consec_succs >= t.recover_count => {
                self.health = Health::Sketchy;
                Transition::EnterSketchy
            }
            Health::Sketchy if self.consec_fails >= t.failover_count => {
                self.health = Health::Bad;
                Transition::EnterBad
            }
            Health::Sketchy if self.consec_succs >= t.failover_count => {
                self.health = Health::Good;
                Transition::EnterGood
            }
            _ => Transition::None,
        };
        // Reset both counters on every transition so thresholds inside the
        // new state are measured from the moment of entry. Concretely this
        // gives "fail_count THEN failover_count more" for GOOD->BAD instead
        // of overlapping windows.
        if !matches!(trans, Transition::None) {
            self.consec_succs = 0;
            self.consec_fails = 0;
        }
        trans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Thresholds = Thresholds {
        fail_count: 3,
        recover_count: 3,
        failover_count: 3,
    };

    #[test]
    fn good_to_sketchy_on_fail_count() {
        let mut s = IfaceState::default();
        assert_eq!(s.observe(false, T), Transition::None);
        assert_eq!(s.observe(false, T), Transition::None);
        assert_eq!(s.observe(false, T), Transition::EnterSketchy);
        assert_eq!(s.health(), Health::Sketchy);
    }

    #[test]
    fn sketchy_commits_bad_after_failover_count_more_fails() {
        let mut s = IfaceState::default();
        for _ in 0..3 {
            s.observe(false, T);
        }
        assert_eq!(s.health(), Health::Sketchy);
        assert_eq!(s.observe(false, T), Transition::None);
        assert_eq!(s.observe(false, T), Transition::None);
        assert_eq!(s.observe(false, T), Transition::EnterBad);
        assert_eq!(s.health(), Health::Bad);
    }

    #[test]
    fn intermittent_success_resets_fail_counter_in_good() {
        let mut s = IfaceState::default();
        s.observe(false, T);
        s.observe(false, T);
        s.observe(true, T);
        for _ in 0..2 {
            assert_eq!(s.observe(false, T), Transition::None);
        }
        assert_eq!(s.observe(false, T), Transition::EnterSketchy);
    }

    #[test]
    fn bad_recovers_through_sketchy_to_good() {
        let mut s = IfaceState::default();
        for _ in 0..6 {
            s.observe(false, T);
        }
        assert_eq!(s.health(), Health::Bad);
        assert_eq!(s.observe(true, T), Transition::None);
        assert_eq!(s.observe(true, T), Transition::None);
        assert_eq!(s.observe(true, T), Transition::EnterSketchy);
        assert_eq!(s.observe(true, T), Transition::None);
        assert_eq!(s.observe(true, T), Transition::None);
        assert_eq!(s.observe(true, T), Transition::EnterGood);
    }

    #[test]
    fn sketchy_flap_does_not_commit() {
        let mut s = IfaceState::default();
        for _ in 0..3 {
            s.observe(false, T);
        }
        assert_eq!(s.health(), Health::Sketchy);
        for _ in 0..10 {
            s.observe(true, T);
            s.observe(false, T);
        }
        // Never reaches failover_count consecutive in either direction.
        assert_eq!(s.health(), Health::Sketchy);
    }
}
