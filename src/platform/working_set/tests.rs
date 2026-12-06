use std::time::{Duration, Instant};

use super::*;

/// Seconds since a fixed origin, so every test reads as a timeline.
fn clock() -> impl Fn(u64) -> Instant + Copy {
    let origin = Instant::now();
    move |secs| origin + Duration::from_secs(secs)
}

#[test]
fn a_window_in_front_is_trimmed_after_a_quiet_minute() {
    let t = clock();
    let policy = WorkingSetTrim::new(t(0), true);
    assert_eq!(policy.due(), t(60));
    assert!(!policy.should_trim(t(59)));
    assert!(policy.should_trim(t(60)));
}

#[test]
fn input_and_output_restart_the_quiet_minute() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.input(t(30));
    assert_eq!(policy.due(), t(90));
    policy.output(t(50));
    assert_eq!(policy.due(), t(110));
}

#[test]
fn a_window_in_the_background_is_trimmed_after_five_seconds() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    assert_eq!(policy.due(), t(15));
    assert!(!policy.should_trim(t(14)));
    assert!(policy.should_trim(t(15)));
}

#[test]
fn a_window_that_starts_in_the_background_counts_from_the_start() {
    let t = clock();
    let policy = WorkingSetTrim::new(t(0), false);
    assert_eq!(policy.due(), t(5));
}

#[test]
fn returning_to_the_window_cancels_the_pending_background_trim() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    policy.set_foreground(t(12), true);
    assert!(!policy.should_trim(t(15)));
    // Coming back is the user's doing, so the quiet minute starts over.
    assert_eq!(policy.due(), t(72));
    policy.set_foreground(t(13), false);
    assert_eq!(policy.due(), t(18));
}

#[test]
fn repeating_the_current_window_state_changes_nothing() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(20), true);
    assert_eq!(policy.due(), t(60));
    policy.set_foreground(t(30), false);
    let due = policy.due();
    policy.set_foreground(t(33), false);
    assert_eq!(policy.due(), due);
}

#[test]
fn output_blocks_a_trim_until_it_has_been_quiet() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    policy.output(t(14));
    assert_eq!(policy.due(), t(17));
    policy.output(t(16));
    assert_eq!(policy.due(), t(19));
    assert!(!policy.should_trim(t(18)));
    assert!(policy.should_trim(t(19)));
}

#[test]
fn a_trim_is_not_repeated_without_new_activity_for_a_minute() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    policy.trimmed(t(15));
    assert_eq!(policy.due(), t(75));
    assert!(!policy.should_trim(t(74)));
    assert!(policy.should_trim(t(75)));
}

#[test]
fn new_output_allows_the_next_trim_after_the_minimum_interval() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    policy.trimmed(t(15));
    policy.output(t(16));
    // Quiet again at 19, but two trims are never closer than 15 s.
    assert_eq!(policy.due(), t(30));
    assert!(!policy.should_trim(t(29)));
    assert!(policy.should_trim(t(30)));
}

#[test]
fn trims_are_never_closer_than_the_minimum_interval() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), false);
    policy.trimmed(t(100));
    policy.output(t(101));
    assert_eq!(policy.due(), t(115));
    // Going back and forth restarts the five seconds, not the interval.
    policy.set_foreground(t(102), true);
    policy.set_foreground(t(103), false);
    assert_eq!(policy.due(), t(115));
}

#[test]
fn window_changes_count_as_activity_after_a_trim() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    policy.trimmed(t(15));
    policy.set_foreground(t(20), true);
    policy.set_foreground(t(30), false);
    // The user came and went, so the next trim does not wait for the extra minute.
    assert_eq!(policy.due(), t(35));
}

#[test]
fn returning_after_a_long_absence_does_not_look_idle() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), false);
    policy.trimmed(t(5));
    policy.set_foreground(t(3600), true);
    assert!(!policy.should_trim(t(3601)));
    assert_eq!(policy.due(), t(3660));
}

#[test]
fn input_for_other_applications_is_ignored() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.set_foreground(t(10), false);
    policy.input(t(12));
    assert_eq!(policy.due(), t(15));
    // Nor does it count as new activity after a trim.
    policy.trimmed(t(15));
    policy.input(t(20));
    assert_eq!(policy.due(), t(75));
}

#[test]
fn timestamps_never_move_backwards() {
    let t = clock();
    let mut policy = WorkingSetTrim::new(t(0), true);
    policy.input(t(30));
    policy.output(t(40));
    assert_eq!(policy.due(), t(100));
    policy.input(t(5));
    policy.output(t(6));
    assert_eq!(policy.due(), t(100));
}

#[test]
fn a_pending_timer_that_fires_early_enough_is_kept() {
    let t = clock();
    let mut wakeup = Wakeup::default();
    assert_eq!(wakeup.request(t(60)), Some(t(60)));
    assert_eq!(wakeup.request(t(60)), None);
    assert_eq!(wakeup.request(t(90)), None);
    assert_eq!(wakeup.deadline(), Some(t(60)));
    // Only a wake-up that is needed sooner replaces it.
    assert_eq!(wakeup.request(t(15)), Some(t(15)));
    assert_eq!(wakeup.deadline(), Some(t(15)));
}

#[test]
fn wake_ups_keep_their_distance() {
    let t = clock();
    let mut wakeup = Wakeup::default();
    let _ = wakeup.request(t(10));
    wakeup.fired(t(10));
    assert_eq!(wakeup.deadline(), None);
    assert_eq!(wakeup.request(t(11)), Some(t(15)));
    assert_eq!(wakeup.request(t(30)), None);
    assert_eq!(wakeup.request(t(12)), None);
}

/// Plays the policy and the timer bookkeeping through virtual time the way the workbench
/// drives them: after every event the timer is (re)requested, and a firing timer asks the
/// policy, trims if told to, and requests the next wake-up.
struct Replay {
    policy: WorkingSetTrim,
    wakeup: Wakeup,
    now: Instant,
    wakes: Vec<Instant>,
    trims: Vec<Instant>,
}

impl Replay {
    fn new(start: Instant, foreground: bool) -> Self {
        let mut replay = Self {
            policy: WorkingSetTrim::new(start, foreground),
            wakeup: Wakeup::default(),
            now: start,
            wakes: Vec::new(),
            trims: Vec::new(),
        };
        replay.request();
        replay
    }

    fn request(&mut self) {
        let _ = self.wakeup.request(self.policy.due());
    }

    /// Lets time pass up to `until`, running every timer that comes due on the way.
    fn advance(&mut self, until: Instant) {
        while let Some(deadline) = self.wakeup.deadline().filter(|deadline| *deadline <= until) {
            self.now = self.now.max(deadline);
            self.wakeup.fired(self.now);
            self.wakes.push(self.now);
            if self.policy.should_trim(self.now) {
                self.policy.trimmed(self.now);
                self.trims.push(self.now);
            }
            self.request();
        }
        self.now = self.now.max(until);
    }

    fn happen(&mut self, at: Instant, event: impl FnOnce(&mut WorkingSetTrim, Instant)) {
        self.advance(at);
        event(&mut self.policy, at);
        self.request();
    }

    /// The one guarantee that makes the timer cheap: it never polls.
    fn assert_wakes_are_spaced(&self) {
        for pair in self.wakes.windows(2) {
            assert!(
                pair[1] - pair[0] >= MIN_WAKE_SPACING,
                "woke twice within {:?}",
                pair[1] - pair[0]
            );
        }
    }
}

#[test]
fn an_idle_window_in_front_is_trimmed_after_a_minute_and_then_checked_once_a_minute() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    replay.advance(t(600));
    let expected: Vec<_> = (1..=10).map(|minute| t(60 * minute)).collect();
    assert_eq!(replay.trims, expected);
    // Every wake-up trims: nothing wakes the process in between.
    assert_eq!(replay.wakes, expected);
}

#[test]
fn an_idle_window_in_the_background_is_trimmed_after_five_seconds_and_then_once_a_minute() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    replay.happen(t(10), |policy, at| policy.set_foreground(at, false));
    replay.advance(t(200));
    assert_eq!(replay.trims, [t(15), t(75), t(135), t(195)]);
    assert_eq!(replay.wakes, replay.trims);
}

#[test]
fn going_to_the_background_moves_up_a_timer_armed_for_the_quiet_minute() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    assert_eq!(replay.wakeup.deadline(), Some(t(60)));
    replay.happen(t(20), |policy, at| policy.set_foreground(at, false));
    assert_eq!(replay.wakeup.deadline(), Some(t(25)));
}

#[test]
fn output_every_second_in_the_background_blocks_the_trim_without_polling() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    replay.happen(t(10), |policy, at| policy.set_foreground(at, false));
    for second in 11..=299 {
        replay.happen(t(second), |policy, at| policy.output(at));
    }
    assert!(replay.trims.is_empty());
    replay.assert_wakes_are_spaced();
    assert!(replay.wakes.len() <= 60, "{} wake-ups", replay.wakes.len());
    // The output stops at 299; the trim follows once it has been quiet, at most one wake-up
    // spacing late.
    replay.advance(t(310));
    assert_eq!(replay.trims.len(), 1);
    assert!(replay.trims[0] >= t(302) && replay.trims[0] <= t(302) + MIN_WAKE_SPACING);
}

#[test]
fn output_every_second_in_front_never_looks_idle() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    for second in 1..=300 {
        replay.happen(t(second), |policy, at| policy.output(at));
    }
    assert!(replay.trims.is_empty());
    replay.assert_wakes_are_spaced();
    // The timer chases the idle minute: about one wake-up a minute while output flows.
    assert!(replay.wakes.len() <= 8, "{} wake-ups", replay.wakes.len());
    replay.advance(t(400));
    assert_eq!(replay.trims, [t(360)]);
}

#[test]
fn a_busy_session_that_goes_to_the_background_repeatedly_is_trimmed_only_when_it_stays_away() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    for round in 0..10 {
        let start = 10 * round;
        replay.happen(t(start + 1), |policy, at| policy.set_foreground(at, false));
        replay.happen(t(start + 4), |policy, at| policy.set_foreground(at, true));
        replay.happen(t(start + 5), |policy, at| policy.output(at));
    }
    assert!(replay.trims.is_empty());
    replay.happen(t(101), |policy, at| policy.set_foreground(at, false));
    replay.advance(t(120));
    assert_eq!(replay.trims, [t(106)]);
    replay.assert_wakes_are_spaced();
}

#[test]
fn a_trim_after_returning_and_leaving_again_does_not_wait_the_extra_minute() {
    let t = clock();
    let mut replay = Replay::new(t(0), true);
    replay.happen(t(10), |policy, at| policy.set_foreground(at, false));
    replay.advance(t(16));
    assert_eq!(replay.trims, [t(15)]);
    replay.happen(t(20), |policy, at| policy.set_foreground(at, true));
    replay.happen(t(30), |policy, at| policy.set_foreground(at, false));
    replay.advance(t(40));
    assert_eq!(replay.trims, [t(15), t(35)]);
    replay.assert_wakes_are_spaced();
}

/// The rules, restated the obvious way from the event log, to judge every trim of a random
/// history. All times are milliseconds since `origin`.
struct Oracle {
    origin: Instant,
    foreground: bool,
    background_since: Option<u64>,
    last_input: u64,
    last_output: u64,
    last_trim: Option<u64>,
    activity_since_trim: bool,
    checked: usize,
}

impl Oracle {
    fn new(origin: Instant, foreground: bool) -> Self {
        Self {
            origin,
            foreground,
            background_since: (!foreground).then_some(0),
            last_input: 0,
            last_output: 0,
            last_trim: None,
            activity_since_trim: false,
            checked: 0,
        }
    }

    fn output(&mut self, now: u64) {
        self.last_output = now;
        self.activity_since_trim = true;
    }

    fn input(&mut self, now: u64) {
        if self.foreground {
            self.last_input = now;
            self.activity_since_trim = true;
        }
    }

    fn set_foreground(&mut self, now: u64, foreground: bool) {
        self.foreground = foreground;
        self.background_since = (!foreground).then_some(now);
        self.last_input = now;
        self.activity_since_trim = true;
    }

    /// Checks the trims the replay has made since the last call: nothing has happened since
    /// the previous event, so the state kept here is the state they were made in.
    fn verify(&mut self, replay: &Replay) {
        let mut activity = self.activity_since_trim;
        for trim in &replay.trims[self.checked..] {
            let ms = trim.duration_since(self.origin).as_millis() as u64;
            let quiet_for = ms - self.last_input.max(self.last_output);
            let away = self.background_since.map(|since| ms - since);
            assert!(
                quiet_for >= 60_000 || away.is_some_and(|away| away >= 5_000),
                "trim at {ms} ms: quiet {quiet_for} ms, away {away:?}"
            );
            assert!(
                ms - self.last_output >= 3_000,
                "trim at {ms} ms while output was streaming"
            );
            if let Some(previous) = self.last_trim {
                assert!(ms - previous >= 15_000, "trims {previous} and {ms} ms");
                assert!(
                    activity || ms - previous >= 60_000,
                    "trims {previous} and {ms} ms without activity in between"
                );
            }
            self.last_trim = Some(ms);
            activity = false;
        }
        self.activity_since_trim = activity;
        self.checked = replay.trims.len();
    }
}

/// Random histories of output, input and window changes: whatever happens, every trim has to
/// satisfy every rule, and the timer never polls.
#[test]
fn random_histories_never_break_a_rule() {
    // A small fixed-seed generator keeps the test reproducible without a dependency.
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut random = move |bound: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % bound
    };
    let mut total_trims = 0;
    for _ in 0..300 {
        let origin = Instant::now();
        let at = |ms: u64| origin + Duration::from_millis(ms);
        let foreground = random(2) == 0;
        let mut replay = Replay::new(at(0), foreground);
        let mut oracle = Oracle::new(origin, foreground);
        let mut now = 0;
        for _ in 0..150 {
            now += if random(10) == 0 {
                random(90_000)
            } else {
                random(4_000)
            };
            replay.advance(at(now));
            oracle.verify(&replay);
            match random(4) {
                0 | 1 => {
                    oracle.output(now);
                    replay.happen(at(now), |policy, at| policy.output(at));
                }
                2 => {
                    oracle.input(now);
                    replay.happen(at(now), |policy, at| policy.input(at));
                }
                _ => {
                    let foreground = !oracle.foreground;
                    oracle.set_foreground(now, foreground);
                    replay.happen(at(now), |policy, at| policy.set_foreground(at, foreground));
                }
            }
        }
        replay.advance(at(now + 200_000));
        oracle.verify(&replay);
        replay.assert_wakes_are_spaced();
        total_trims += replay.trims.len();
    }
    assert!(
        total_trims > 300,
        "the histories barely trimmed: {total_trims}"
    );
}

#[cfg(windows)]
#[test]
fn trimming_releases_resident_pages_and_skips_a_small_working_set() {
    // One test, because a trim empties the whole process: two tests trimming at the same
    // time would take each other's pages away.
    //
    // A working set below the minimum is left alone, and no trim happens.
    assert!(trim_working_set_above(usize::MAX).is_none());

    // Touch enough memory that the trim has plenty to release and is not skipped as small.
    // The system may trim some of it by itself first, so the bounds leave a wide margin.
    let ballast = vec![1u8; 48 << 20];
    std::hint::black_box(&ballast);
    let trimmed = trim_working_set().expect("the working set is trimmed");
    std::hint::black_box(&ballast);
    let released = trimmed.before.saturating_sub(trimmed.after);
    assert!(
        released >= 16 << 20,
        "only {released} bytes released: {trimmed:?}"
    );
    assert!(trimmed.after < trimmed.before / 2, "{trimmed:?}");
    assert!(trimmed.took < Duration::from_secs(5), "{trimmed:?}");
    // Not a benchmark, but worth seeing when it regresses: `cargo test -- --nocapture`.
    println!("EmptyWorkingSet: {trimmed:?}");
}

#[test]
fn the_idle_time_is_plausible_where_the_system_reports_it() {
    if let Some(idle) = input_idle() {
        assert!(cfg!(windows) && idle < Duration::from_secs(49 * 24 * 3600));
    }
}
