//! Connects the working-set trim policy to the workbench: window activation and visibility,
//! terminal output, and the one timer that asks the policy. `platform::working_set` explains
//! what a trim is: it lowers the resident size of a CapTerm nobody is using, and nothing else.
//! It does nothing on other platforms.
//!
//! Setting the environment variable `CAPTERM_NO_WORKING_SET_TRIM` turns it off, which is how to
//! measure what the application holds without it (a window that is not in front is trimmed
//! within seconds, so memory measurements of an idle process otherwise show the trimmed size).

use std::time::Instant;

use gpui_kit::*;

use super::Workbench;
use crate::platform::working_set::{self, Wakeup, WorkingSetTrim};

const DISABLE_ENV: &str = "CAPTERM_NO_WORKING_SET_TRIM";

pub(super) struct Trimmer {
    enabled: bool,
    policy: WorkingSetTrim,
    wakeup: Wakeup,
    /// The single pending timer. Replacing it cancels it, which is how it is re-armed for an
    /// earlier wake-up.
    timer: Option<Task<()>>,
}

impl Trimmer {
    pub(super) fn new(window: &Window) -> Self {
        Self {
            enabled: std::env::var_os(DISABLE_ENV).is_none(),
            policy: WorkingSetTrim::new(Instant::now(), in_front(window)),
            wakeup: Wakeup::default(),
            timer: None,
        }
    }
}

/// Whether the user can see and use the window: it is the active window and not minimized.
fn in_front(window: &Window) -> bool {
    window.is_window_active() && window.is_visible()
}

impl Workbench {
    /// The window was activated, deactivated, minimized or restored.
    pub(super) fn trim_window_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        if cfg!(windows) {
            self.trim
                .policy
                .set_foreground(Instant::now(), in_front(window));
            self.trim_schedule(cx);
        }
    }

    /// A terminal of any tab received output. Runs for every batch, so it only stores a
    /// timestamp and compares two instants.
    pub(super) fn trim_terminal_output(&mut self, cx: &mut Context<Self>) {
        if cfg!(windows) {
            self.trim.policy.output(Instant::now());
            self.trim_schedule(cx);
        }
    }

    /// Makes sure a timer is pending for the next moment a trim could be due. Costs nothing
    /// when the pending timer already fires early enough.
    pub(super) fn trim_schedule(&mut self, cx: &mut Context<Self>) {
        if !cfg!(windows) || !self.trim.enabled {
            return;
        }
        let Some(at) = self.trim.wakeup.request(self.trim.policy.due()) else {
            return;
        };
        let timer = cx
            .background_executor()
            .timer(at.saturating_duration_since(Instant::now()));
        self.trim.timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| this.trim_timer_fired(cx));
        }));
    }

    fn trim_timer_fired(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.trim.wakeup.fired(now);
        // Wheel and click events are consumed by the terminal before any window-level
        // listener sees them. The system's record of the last input has them all.
        if let Some(idle) = working_set::input_idle()
            && let Some(at) = now.checked_sub(idle)
        {
            self.trim.policy.input(at);
        }
        if self.trim.policy.should_trim(now) {
            self.trim.policy.trimmed(now);
            // The system holds the process's working-set lock while it trims; keep the UI
            // thread out of it.
            cx.background_executor()
                .spawn(async {
                    let _ = working_set::trim_working_set();
                })
                .detach();
        }
        self.trim_schedule(cx);
    }
}
