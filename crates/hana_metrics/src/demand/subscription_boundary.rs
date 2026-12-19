//! Evidence boundary acknowledged for one consumer, independent of other demand.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use bevy_diagnostic::DiagnosticPath;

use crate::ObservationEpoch;
use crate::RunOffset;

pub(crate) type SubscriptionBoundaries = Arc<Mutex<HashMap<DiagnosticPath, SubscriptionBoundary>>>;

pub(crate) struct SubscriptionBoundary {
    pub(crate) epoch:        ObservationEpoch,
    pub(super) effective_at: RunOffset,
    pub(crate) baseline:     Option<CounterBaseline>,
}

#[derive(Clone, Copy)]
pub(crate) struct CounterBaseline {
    pub(crate) total:    u64,
    pub(crate) at:       RunOffset,
    pub(crate) sequence: u64,
}
