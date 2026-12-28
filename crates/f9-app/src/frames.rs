//! When the next frame is due. Changes from outside the GUI thread raise
//! `f9_contracts::wake`; only what waits on time is asked for here.

use std::time::{Duration, Instant};

use f9_tui::ActiveOverlay;

use crate::F9Runtime;
use crate::background::STATUS_DELAY;

/// One tick of the shell's animations.
const TICK: Duration = Duration::from_millis(50);

/// Counts the animation ticks that passed, however far apart the frames are.
#[derive(Debug)]
pub(crate) struct FrameClock {
    last_tick: Instant,
}

impl Default for FrameClock {
    fn default() -> Self {
        Self {
            last_tick: Instant::now(),
        }
    }
}

impl FrameClock {
    /// The ticks since this was last asked.
    pub(crate) fn elapsed_ticks(&mut self) -> u64 {
        let ticks = self.last_tick.elapsed().as_nanos() / TICK.as_nanos();
        let ticks = u32::try_from(ticks).unwrap_or(u32::MAX);
        self.last_tick += TICK * ticks;
        u64::from(ticks)
    }

    /// How long until `ticks` more have passed.
    fn until(&self, ticks: u64) -> Duration {
        let ticks = u32::try_from(ticks).unwrap_or(u32::MAX);
        TICK.saturating_mul(ticks)
            .saturating_sub(self.last_tick.elapsed())
    }
}

impl F9Runtime {
    /// How long until a frame is due even if nothing wakes the host; `None` while only a wake
    /// can change the screen.
    #[must_use]
    pub fn next_frame_in(&mut self) -> Option<Duration> {
        let animating = matches!(
            self.cx.shell.overlay(),
            ActiveOverlay::Status(_) | ActiveOverlay::Transfer(_)
        ) || self.jobs.needs_frames()
            || self.find.is_running()
            || self.panels.is_working()
            || self.term.needs_poll();
        let blink = self
            .cx
            .shell
            .ticks_to_blink()
            .map(|ticks| self.clock.until(ticks));
        let elevation = self.elevation_check_in();
        // An open dialog keeps the status dialog away until it closes.
        let status_dialog = if self.cx.shell.dialogs().top().is_none() {
            self.next_overdue_task(STATUS_DELAY)
        } else {
            None
        };
        [animating.then_some(TICK), blink, elevation, status_dialog]
            .into_iter()
            .flatten()
            .min()
    }
}
