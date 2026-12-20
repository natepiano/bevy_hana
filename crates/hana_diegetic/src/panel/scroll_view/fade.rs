//! Timing for a scroll thumb that holds full, then fades to quiet.

use std::time::Duration;

use bevy::prelude::Timer;
use bevy::prelude::TimerMode;

use super::ThumbLook;
use crate::panel::constants::INDICATOR_FADE_SECONDS;
use crate::panel::constants::INDICATOR_HOLD_SECONDS;

#[derive(Clone, Debug, PartialEq)]
enum IndicatorPhase {
    Resting,
    Moving,
    Holding(Timer),
    Fading(Timer),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct IndicatorFade {
    phase: IndicatorPhase,
}

impl Default for IndicatorFade {
    fn default() -> Self {
        Self {
            phase: IndicatorPhase::Resting,
        }
    }
}

impl IndicatorFade {
    pub(super) const fn show_full(&mut self) { self.phase = IndicatorPhase::Moving; }

    pub(super) const fn rest(&mut self) { self.phase = IndicatorPhase::Resting; }

    pub(super) fn look(&self) -> ThumbLook {
        match &self.phase {
            IndicatorPhase::Resting => ThumbLook::Quiet,
            IndicatorPhase::Moving | IndicatorPhase::Holding(_) => ThumbLook::Full,
            IndicatorPhase::Fading(timer) => ThumbLook::from(1.0 - timer.fraction()),
        }
    }

    pub(super) fn step(&mut self, dt: Duration, moving: bool) {
        if moving {
            self.show_full();
            return;
        }
        if matches!(self.phase, IndicatorPhase::Moving) {
            self.phase = IndicatorPhase::Holding(Timer::from_seconds(
                INDICATOR_HOLD_SECONDS,
                TimerMode::Once,
            ));
        }
        match &mut self.phase {
            IndicatorPhase::Holding(timer) => {
                let remaining = timer.remaining();
                timer.tick(dt);
                if timer.is_finished() {
                    let mut fade = Timer::from_seconds(INDICATOR_FADE_SECONDS, TimerMode::Once);
                    fade.tick(dt.saturating_sub(remaining));
                    self.phase = if fade.is_finished() {
                        IndicatorPhase::Resting
                    } else {
                        IndicatorPhase::Fading(fade)
                    };
                }
            },
            IndicatorPhase::Fading(timer) => {
                timer.tick(dt);
                if timer.is_finished() {
                    self.rest();
                }
            },
            IndicatorPhase::Resting | IndicatorPhase::Moving => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_indicator_holds_then_fades_on_elapsed_time() {
        let mut fade = IndicatorFade::default();
        assert_eq!(fade.look(), ThumbLook::Quiet);
        fade.show_full();
        fade.step(Duration::from_secs_f32(0.79), false);
        assert_eq!(fade.look(), ThumbLook::Full);
        fade.step(Duration::from_secs_f32(0.135), false);
        assert!((fade.look().full_share() - 0.5).abs() < 0.001);
        fade.step(Duration::from_secs_f32(0.125), false);
        assert_eq!(fade.look(), ThumbLook::Quiet);
    }

    #[test]
    fn scroll_indicator_motion_restarts_the_hold_and_a_long_frame_finishes_it() {
        let mut fade = IndicatorFade::default();
        fade.show_full();
        fade.step(Duration::from_secs(1), false);
        assert!(fade.look().full_share() < 1.0);
        fade.step(Duration::from_secs(1), true);
        assert_eq!(fade.look(), ThumbLook::Full);
        fade.step(Duration::from_secs(2), false);
        assert_eq!(fade.look(), ThumbLook::Quiet);
    }
}
