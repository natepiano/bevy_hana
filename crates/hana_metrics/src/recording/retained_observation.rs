//! Accepted observations and the completeness of their temporal evidence.

use thiserror::Error;

use crate::MetricNumber;
use crate::MetricSampleError;
use crate::ObservationContext;
use crate::ObservationEpoch;
use crate::ObservationInterval;
use crate::ObservationIntervalError;
use crate::RunOffset;

/// Temporal evidence accompanying one retained observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservationExtent {
    /// Instantaneous gauge or exact counter snapshot.
    Instant(RunOffset),
    /// Actual endpoints of an interval summary or measured span.
    Interval(ObservationInterval),
    /// Completed duration whose start endpoint was not observed.
    CompletionOnly(RunOffset),
}

impl ObservationExtent {
    /// Returns the original measurement or completion endpoint.
    #[must_use]
    pub const fn end(self) -> RunOffset {
        match self {
            Self::Instant(end) | Self::CompletionOnly(end) => end,
            Self::Interval(interval) => interval.end(),
        }
    }
}

/// One accepted sample retained for exact bounded reading windows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetainedObservation {
    /// Append-stream identity; gaps expose rejected observations.
    pub sequence: u64,
    /// Actual temporal attribution.
    pub extent:   ObservationExtent,
    /// Scalar value or exact running counter total.
    pub number:   MetricNumber,
    /// Observation epoch containing this sample.
    pub epoch:    ObservationEpoch,
    /// Producer-supplied frame and causal attribution.
    pub context:  ObservationContext,
}

/// Why observations cannot establish complete measurement evidence.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum MeasurementError {
    /// Producer supplied a sample incompatible with its declaration.
    #[error("invalid measurement sample")]
    InvalidSample(#[source] MetricSampleError),
    /// A scalar was not finite.
    #[error("metric value must be finite")]
    NonFiniteValue,
    /// Exact integer accumulation overflowed.
    #[error("counter accumulation overflowed")]
    CounterOverflow,
    /// A source total fell without changing its reset identity.
    #[error("source total fell within the same epoch")]
    FallingTotalInEpoch,
    /// An endpoint, sequence or source epoch is out of order.
    #[error("observation time or epoch is out of order")]
    ClockDomain(#[source] ClockOrderError),
    /// Work unwound before completing its timing record.
    #[error("work ended before the timing record was complete")]
    Aborted,
    /// Retention discarded evidence inside a requested window.
    #[error("retention discarded evidence inside the requested window")]
    CapacityLoss,
    /// A numeric reduction had no samples or exceeded the representable finite range.
    #[error("window has no samples or its result is outside the finite numeric range")]
    NumericRange,
}

/// The cause of an observation time or epoch error.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error(transparent)]
pub struct ClockOrderError(pub(crate) ClockOrderCause);

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub(crate) enum ClockOrderCause {
    #[error("timing span ends before it starts")]
    ReversedSpan(#[source] ObservationIntervalError),
    #[error("counter sample is from an older source generation")]
    StaleCounterGeneration,
    #[error("measurement time is before the clock origin")]
    BeforeClockOrigin,
    #[error("sample is from an older recording epoch")]
    StaleRecordingEpoch,
    #[error("endpoint is later than now")]
    EndpointAfterNow,
    #[error("endpoint is earlier than the previous endpoint")]
    EndpointBeforePrevious,
    #[error("observation offset is outside the clock range")]
    OffsetOutOfRange,
}

/// Completeness of accepted evidence within the current observation epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricQuality {
    /// No invalid records have been encountered in this epoch.
    Complete,
    /// Invalid records leave a counted gap and preserve its first cause.
    Incomplete {
        /// Number of records rejected in this epoch.
        invalid_samples: u64,
        /// First failure, retained even if subsequent records succeed.
        first_failure:   MeasurementError,
    },
}

impl MetricQuality {
    pub(super) const fn reject(&mut self, failure: MeasurementError) {
        *self = match *self {
            Self::Complete => Self::Incomplete {
                invalid_samples: 1,
                first_failure:   failure,
            },
            Self::Incomplete {
                invalid_samples,
                first_failure,
            } => Self::Incomplete {
                invalid_samples: invalid_samples.saturating_add(1),
                first_failure,
            },
        };
    }
}
