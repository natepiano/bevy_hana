//! Deterministic run clock for metrics tests.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use bevy_ecs::prelude::Resource;

use crate::recording;

/// Tests advance this run clock explicitly.
/// Insert before adding [`crate::MetricsPlugin`].
#[derive(Clone, Resource)]
pub struct ManualRunClock {
    pub(crate) origin:  Instant,
    pub(crate) current: Arc<Mutex<Instant>>,
}

impl Default for ManualRunClock {
    fn default() -> Self {
        let origin = Instant::now();
        Self {
            origin,
            current: Arc::new(Mutex::new(origin)),
        }
    }
}

impl ManualRunClock {
    /// Creates a run clock at zero.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Moves the clock forward by the supplied duration.
    ///
    /// # Panics
    /// Panics if the platform cannot represent the next instant.
    pub fn advance(&self, elapsed: Duration) {
        let mut current = recording::lock(&self.current);
        *current += elapsed;
    }
}
