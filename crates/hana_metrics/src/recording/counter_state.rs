//! Exact increments within an activation.

use super::MeasurementError;
use crate::MetricKindName;
use crate::MetricSampleError;

pub(crate) enum CounterState {
    NotCounter,
    Increments(u64),
    Overflowed,
}

impl CounterState {
    pub(super) const fn new(kind: MetricKindName) -> Self {
        match kind {
            MetricKindName::Counter => Self::Increments(0),
            MetricKindName::Gauge | MetricKindName::TimingSpan => Self::NotCounter,
        }
    }

    pub(super) const fn restart_observation(&mut self) {
        if matches!(self, Self::Increments(_) | Self::Overflowed) {
            *self = Self::Increments(0);
        }
    }

    pub(super) const fn increment(&mut self, delta: u64) -> Result<u64, MeasurementError> {
        match *self {
            Self::Increments(total) => {
                if let Some(total) = total.checked_add(delta) {
                    *self = Self::Increments(total);
                    Ok(total)
                } else {
                    *self = Self::Overflowed;
                    Err(MeasurementError::CounterOverflow)
                }
            },
            Self::Overflowed => Err(MeasurementError::CounterOverflow),
            Self::NotCounter => Err(MeasurementError::InvalidSample(
                MetricSampleError::WrongRecordingMethod,
            )),
        }
    }
}
