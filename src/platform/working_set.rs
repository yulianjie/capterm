//! Trimming the working set of an unused CapTerm process (Windows).
//!
//! The working set is the part of a process's memory that is currently resident in physical
//! RAM. Its private part is what Task Manager shows in the "Memory" column. Trimming
//! (`EmptyWorkingSet`) takes every page out of the working set and parks it on the system's
//! standby list (clean pages) or modified list (dirty pages, written to the pagefile in the
//! background). What this changes and what it does not:
//!
//! * It lowers the **resident** size only. Heap usage, commit charge and the amount of memory
//!   the process owns stay exactly as they were, and the application does not need less.
//! * A page that is touched again is mapped back into the working set. While the system has
//!   not reused the page that is a cheap soft fault; after memory pressure it is a read from
//!   the pagefile or the file. Windows trims idle processes the same way under memory
//!   pressure; this does it ahead of time for a window nobody is looking at.
//! * It pays off because most of what an idle session keeps resident is cold: pages touched
//!   once while the GPU driver, DirectWrite and the fonts initialized, or by output that
//!   scrolled away long ago. A trim followed by one typed command re-faults only the small
//!   part that is really used.
//!
//! [`WorkingSetTrim`] decides *when* to trim and is pure, so every rule is unit tested.
//! [`Wakeup`] is the bookkeeping for the single re-armable timer that asks it. The workbench
//! owns both (`workbench/trim.rs`). [`trim_working_set`] and [`input_idle`] are the only
//! operating system calls; they do nothing on other platforms.

use std::time::{Duration, Instant};

/// A window that has been in the background (another application is in front, or it is
/// minimized) for this long is trimmed. Long enough to ride out a quick Alt-Tab and the
/// redraw that follows a deactivation, short enough that the result shows up in Task Manager
/// at once.
pub const BACKGROUND_DELAY: Duration = Duration::from_secs(5);

/// A window in front is trimmed after this long without user input and terminal output.
/// Covers a CapTerm that is left open on another monitor, or while its user is away.
pub const IDLE_DELAY: Duration = Duration::from_secs(60);

/// Terminal output newer than this counts as still streaming and blocks every trim. While
/// output flows the application keeps touching its pages, so a trim would only make the next
/// frames fault them back in.
pub const OUTPUT_QUIET: Duration = Duration::from_secs(3);

/// After a trim, the next one without new activity has to wait this long. Work nobody
/// triggers (host monitoring, keep-alives) can slowly grow the working set again.
pub const RETRIM_AFTER: Duration = Duration::from_secs(60);

/// No two trims are ever closer than this, whatever happens in between.
pub const MIN_INTERVAL: Duration = Duration::from_secs(15);

/// A process whose working set is already below this size (total, as reported by
/// `GetProcessMemoryInfo`) is left alone: there is nothing worth releasing and the trim would
/// only evict the few pages it is about to use again.
pub const MIN_WORKING_SET: usize = 8 << 20;

/// Decides when the working set is trimmed. Feed it what happens and ask [`Self::due`].
///
/// A trim is due once all of these hold:
///
/// 1. the window has been in the background for [`BACKGROUND_DELAY`], **or** there has been
///    neither user input nor terminal output for [`IDLE_DELAY`] (even if the window is in
///    front);
/// 2. there has been no terminal output for [`OUTPUT_QUIET`];
/// 3. at least [`MIN_INTERVAL`] has passed since the last trim;
/// 4. after a trim, there has been new activity (input, output, a window state change) or
///    [`RETRIM_AFTER`] has passed.
///
/// Every condition only ever becomes true as time passes, so [`Self::due`] is simply the
/// latest of the instants at which each one starts to hold.
#[derive(Clone, Copy, Debug)]
pub struct WorkingSetTrim {
    /// Since when the window has been behind another application or minimized. `None` while
    /// it is in front.
    background_since: Option<Instant>,
    last_input: Instant,
    last_output: Instant,
    last_trim: Option<Instant>,
}

impl WorkingSetTrim {
    /// Starts the clocks at `now`, with the window in front or not.
    pub fn new(now: Instant, foreground: bool) -> Self {
        Self {
            background_since: (!foreground).then_some(now),
            last_input: now,
            last_output: now,
            last_trim: None,
        }
    }

    /// Records user input (keyboard, mouse, touch, pen) at `at`. Input only shows that the
    /// window is in use while it is in front; with another application in front it is meant
    /// for that application, so it is ignored.
    pub fn input(&mut self, at: Instant) {
        if self.foreground() {
            self.last_input = self.last_input.max(at);
        }
    }

    /// Records that a terminal received output at `at`.
    pub fn output(&mut self, at: Instant) {
        self.last_output = self.last_output.max(at);
    }

    /// Records that the window moved to the front (`true`) or behind another application or
    /// into the taskbar (`false`). Repeating the current state changes nothing. Every real
    /// change is something the user did, so it counts as input: coming back to a window that
    /// sat in the background for an hour must not look like an hour of idleness.
    pub fn set_foreground(&mut self, at: Instant, foreground: bool) {
        if foreground == self.foreground() {
            return;
        }
        self.background_since = (!foreground).then_some(at);
        self.last_input = self.last_input.max(at);
    }

    /// Records that the working set was trimmed at `at`.
    pub fn trimmed(&mut self, at: Instant) {
        self.last_trim = Some(at);
    }

    /// Whether the window is in front.
    pub fn foreground(&self) -> bool {
        self.background_since.is_none()
    }

    /// The earliest instant at which a trim is allowed, if nothing else happens until then.
    /// Always finite: the idle rule applies whatever state the window is in.
    pub fn due(&self) -> Instant {
        let active = self.last_input.max(self.last_output);
        let idle = active + IDLE_DELAY;
        let mut due = match self.background_since {
            Some(since) => idle.min(since + BACKGROUND_DELAY),
            None => idle,
        };
        due = due.max(self.last_output + OUTPUT_QUIET);
        if let Some(trim) = self.last_trim {
            due = due.max(trim + MIN_INTERVAL);
            if active <= trim {
                due = due.max(trim + RETRIM_AFTER);
            }
        }
        due
    }

    /// Whether the working set should be trimmed at `now`.
    pub fn should_trim(&self, now: Instant) -> bool {
        now >= self.due()
    }
}

/// The timer never wakes the process twice within this time. Without the floor, output that
/// keeps arriving every second or two would re-arm the timer for "3 s after the last output"
/// over and over; with it, an interval of five seconds is the most any activity can cost.
/// A trim that becomes due right after a wake-up waits for the next one, at most this long.
pub const MIN_WAKE_SPACING: Duration = Duration::from_secs(5);

/// Bookkeeping for the single re-armable timer that wakes the workbench to ask
/// [`WorkingSetTrim`].
///
/// The timer is armed for [`WorkingSetTrim::due`]. Events call [`Self::request`] after every
/// change, which only replaces the pending timer when the new `due` is *earlier* than it (a
/// window that just went to the background while the timer waits for the idle minute).
/// Activity that pushes `due` later leaves the timer alone, so the output path costs a
/// timestamp store and a comparison. The timer then fires early, finds nothing to do, and arms
/// for the new `due`: it chases `due` instead of polling. An idle process is woken once per
/// `due`, typically a minute apart, and never twice within [`MIN_WAKE_SPACING`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Wakeup {
    armed: Option<Instant>,
    last_fired: Option<Instant>,
}

impl Wakeup {
    /// A wake-up is wanted at `due`. Returns the instant to arm the timer for (replacing any
    /// pending timer), or `None` if the pending one already fires early enough.
    #[must_use]
    pub fn request(&mut self, due: Instant) -> Option<Instant> {
        let at = self
            .last_fired
            .map_or(due, |fired| due.max(fired + MIN_WAKE_SPACING));
        if self.armed.is_some_and(|armed| armed <= at) {
            return None;
        }
        self.armed = Some(at);
        Some(at)
    }

    /// The pending timer fired at `now`.
    pub fn fired(&mut self, now: Instant) {
        self.armed = None;
        self.last_fired = Some(now);
    }

    #[cfg(test)]
    fn deadline(&self) -> Option<Instant> {
        self.armed
    }
}

/// What a trim did. Sizes are the process's total working set in bytes. The workbench does
/// not need it; tests and anyone diagnosing a trim do.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct Trimmed {
    pub before: usize,
    pub after: usize,
    /// How long the operating system call took.
    pub took: Duration,
}

/// Empties the working set of this process. Safe to call from any thread, and meant to be
/// called from a background one: the system holds the process's working-set lock while it
/// works, so a page fault on another thread can wait for it.
///
/// Returns `None` when nothing was trimmed: another platform than Windows, a working set
/// already below [`MIN_WORKING_SET`], or a failed call (errors are deliberately ignored).
pub fn trim_working_set() -> Option<Trimmed> {
    trim_working_set_above(MIN_WORKING_SET)
}

fn trim_working_set_above(minimum: usize) -> Option<Trimmed> {
    #[cfg(windows)]
    {
        use windows::Win32::System::{
            ProcessStatus::K32EmptyWorkingSet, Threading::GetCurrentProcess,
        };

        // The pseudo handle is always valid, needs no cleanup and carries every access right.
        let process = unsafe { GetCurrentProcess() };
        let before = working_set_bytes(process)?;
        if before < minimum {
            return None;
        }
        let started = Instant::now();
        let trimmed = unsafe { K32EmptyWorkingSet(process) }.as_bool();
        let took = started.elapsed();
        trimmed.then(|| Trimmed {
            before,
            after: working_set_bytes(process).unwrap_or(0),
            took,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = minimum;
        None
    }
}

#[cfg(windows)]
fn working_set_bytes(process: windows::Win32::Foundation::HANDLE) -> Option<usize> {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};

    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(process, &mut counters, counters.cb) }
        .as_bool()
        .then_some(counters.WorkingSetSize)
}

/// How long ago the user last touched the keyboard, mouse, touch screen or pen anywhere in
/// the session (`GetLastInputInfo`), or `None` if that is unknown or not Windows.
///
/// The terminal consumes wheel and click events, so no single window-level listener sees all
/// the input aimed at the application; the operating system has the complete record.
pub fn input_idle() -> Option<Duration> {
    #[cfg(windows)]
    {
        use windows::Win32::{
            System::SystemInformation::GetTickCount,
            UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        };

        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        unsafe { GetLastInputInfo(&mut info) }.as_bool().then(|| {
            // Both are 32-bit millisecond tick counts that wrap together every 49.7 days.
            let now = unsafe { GetTickCount() };
            Duration::from_millis(u64::from(now.wrapping_sub(info.dwTime)))
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests;
