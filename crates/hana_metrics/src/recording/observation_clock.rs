//! Monotonic or explicitly advanced time within one metrics run.

use std::time::Instant;

use bevy_ecs::prelude::Resource;

#[cfg(feature = "test-support")]
use super::lock;
#[cfg(feature = "test-support")]
use crate::ManualRunClock;
use crate::RunOffset;

/// The recorder and reader share one run clock.
#[derive(Clone, Resource)]
pub(crate) struct ObservationClock {
    pub(super) origin: Instant,
    pub(super) source: ClockSource,
}

#[derive(Clone)]
pub(super) enum ClockSource {
    Monotonic,
    #[cfg(feature = "test-support")]
    Manual(ManualRunClock),
}

impl ObservationClock {
    pub(super) fn monotonic() -> Self {
        Self {
            origin: Instant::now(),
            source: ClockSource::Monotonic,
        }
    }

    pub(crate) fn now(&self) -> RunOffset { self.read().offset }

    pub(super) fn read(&self) -> ClockReading {
        let instant = match &self.source {
            ClockSource::Monotonic => Instant::now(),
            #[cfg(feature = "test-support")]
            ClockSource::Manual(clock) => *lock(&clock.current),
        };
        ClockReading {
            instant,
            offset: RunOffset::new(instant.duration_since(self.origin)),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ClockReading {
    pub(super) instant: Instant,
    pub(super) offset:  RunOffset,
}
