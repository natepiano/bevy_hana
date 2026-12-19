//! A registered metric and its current activation.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use bevy_diagnostic::DiagnosticsStore;

use super::CounterState;
use super::DrainMode;
use super::FilterState;
use super::MeasurementError;
use super::MetricQuality;
use super::ObservationClock;
use super::ObservationExtent;
use super::PendingObservation;
use super::PendingRecords;
use super::PendingValue;
use super::RecorderState;
use super::RetainedObservation;
use super::drain_metric;
use super::lock;
use crate::MetricDescriptor;
use crate::MetricNumber;
use crate::ObservationEpoch;
use crate::RunOffset;
use crate::demand::RetentionCapacity;
use crate::demand::SubscriptionId;

pub(crate) struct RegisteredMetric {
    pub(crate) descriptor:   MetricDescriptor,
    pub(crate) source:       OwnedMetric,
    pub(crate) epoch:        ObservationEpoch,
    pub(crate) effective_at: RunOffset,
    pub(crate) demands:      HashMap<SubscriptionId, RetentionCapacity>,
    pub(crate) activity:     SourceActivity,
}

/// Whether a source is dormant, collecting, or permanently ended.
pub(crate) enum SourceActivity {
    /// No consumer currently requests collection.
    Dormant,
    /// An acknowledged consumer keeps this source collecting.
    Active,
    /// Simulates a source that has permanently stopped producing observations.
    #[cfg(test)]
    Ended,
}

impl SourceActivity {
    pub(crate) const fn is_ended(&self) -> bool {
        match self {
            #[cfg(test)]
            Self::Ended => true,
            Self::Dormant | Self::Active => false,
        }
    }
}

pub(crate) struct OwnedMetric {
    #[cfg(test)]
    pub(crate) before_drain:       Option<Box<dyn FnOnce() + Send + Sync>>,
    pub(super) recorder:           Arc<RecorderState>,
    pub(crate) retained:           VecDeque<RetainedObservation>,
    pub(crate) quality:            MetricQuality,
    pub(crate) counter:            CounterState,
    pub(crate) smoothing:          FilterState,
    pub(crate) evicted:            EvictionHistory,
    pub(crate) sequence:           u64,
    pub(super) retention_capacity: RetentionCapacity,
    pub(super) spare:              Vec<PendingObservation>,
}

/// Whether retained evidence has been discarded in the current epoch.
#[derive(Clone, Copy, Debug)]
pub(crate) enum EvictionHistory {
    None,
    Through { at: RunOffset, sequence: u64 },
}

impl RegisteredMetric {
    pub(super) fn owned(
        descriptor: MetricDescriptor,
        clock: ObservationClock,
    ) -> (Self, Arc<RecorderState>) {
        let recorder = Arc::new(RecorderState {
            enabled: AtomicBool::new(false),
            clock,
            active: Mutex::new(None),
        });
        let source = OwnedMetric {
            #[cfg(test)]
            before_drain:              None,
            recorder:                  Arc::clone(&recorder),
            retained:                  VecDeque::new(),
            quality:                   MetricQuality::Complete,
            counter:                   CounterState::new(descriptor.kind()),
            smoothing:                 FilterState::Unseeded,
            evicted:                   EvictionHistory::None,
            sequence:                  0,
            retention_capacity:        RetentionCapacity::latest(),
            spare:                     Vec::new(),
        };
        (
            Self {
                descriptor,
                source,
                epoch: ObservationEpoch::initial(),
                effective_at: RunOffset::default(),
                demands: HashMap::new(),
                activity: SourceActivity::Dormant,
            },
            recorder,
        )
    }

    pub(crate) const fn is_active(&self) -> bool { matches!(self.activity, SourceActivity::Active) }

    pub(crate) fn activate(&mut self, at: RunOffset, capacity: RetentionCapacity) {
        self.epoch = self.epoch.next();
        self.effective_at = at;
        self.activity = SourceActivity::Active;
        let owned = &mut self.source;
        owned.evicted = EvictionHistory::None;
        owned.quality = MetricQuality::Complete;
        owned.smoothing = FilterState::Unseeded;
        owned.counter.restart_observation();
        owned.retention_capacity = capacity;
        owned.retained = VecDeque::with_capacity(capacity.get());
        *lock(&owned.recorder.active) = Some(Arc::new(Mutex::new(PendingRecords::default())));
        owned.recorder.enabled.store(true, Ordering::Release);
    }

    pub(crate) fn release(&mut self, store: &mut DiagnosticsStore) {
        self.source.recorder.enabled.store(false, Ordering::Release);
        drain_metric(self, store, DrainMode::Release);
        self.source.retained = VecDeque::new();
        self.activity = SourceActivity::Dormant;
    }

    pub(crate) fn resize_retention(&mut self, capacity: RetentionCapacity) {
        let owned = &mut self.source;
        owned.retention_capacity = capacity;
        while owned.retained.len() > capacity.get() {
            if let Some(sample) = owned.retained.pop_front() {
                owned.evicted = EvictionHistory::Through {
                    at:       sample.extent.end(),
                    sequence: sample.sequence,
                };
            }
        }
        if owned.retained.capacity() < capacity.get() {
            owned
                .retained
                .reserve(capacity.get() - owned.retained.len());
        }
    }

    pub(super) fn accept(
        &mut self,
        sample: PendingObservation,
    ) -> Result<RetainedObservation, MeasurementError> {
        let owned = &mut self.source;
        owned.sequence = owned.sequence.saturating_add(1);
        let end = sample.endpoint.offset;
        let (extent, number) = match sample.value {
            PendingValue::Aborted => return Err(MeasurementError::Aborted),
            PendingValue::Gauge(value) => {
                if !value.is_finite() {
                    return Err(MeasurementError::NonFiniteValue);
                }
                (ObservationExtent::Instant(end), MetricNumber::Scalar(value))
            },
            PendingValue::Increment(delta) => (
                ObservationExtent::Instant(end),
                MetricNumber::Count(owned.counter.increment(delta)?),
            ),
            PendingValue::Duration(elapsed) => (
                ObservationExtent::CompletionOnly(end),
                MetricNumber::Scalar(elapsed.as_secs_f64()),
            ),
            PendingValue::Span(interval) => (
                ObservationExtent::Interval(interval),
                MetricNumber::Scalar(interval.duration().as_secs_f64()),
            ),
        };
        Ok(RetainedObservation {
            sequence: owned.sequence,
            extent,
            number,
            epoch: self.epoch,
            context: sample.context,
        })
    }
}
