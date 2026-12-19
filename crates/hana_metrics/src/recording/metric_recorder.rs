//! Dormant typed recorders and their shared append buffer.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::ObservationClock;
use super::observation_clock::ClockReading;
use crate::Counter;
use crate::FrameContext;
use crate::Gauge;
use crate::MetricKind;
use crate::ObservationContext;
use crate::ObservationInterval;
use crate::OperationContext;
use crate::RunOffset;
use crate::TimingSpan;

/// Cloneable, thread-safe producer whose dormant path performs one gate load.
pub struct MetricRecorder<K: MetricKind> {
    shared:  Arc<RecorderState>,
    context: ObservationContext,
    marker:  PhantomData<K>,
}

impl<K: MetricKind> Clone for MetricRecorder<K> {
    fn clone(&self) -> Self {
        Self {
            shared:  Arc::clone(&self.shared),
            context: self.context,
            marker:  PhantomData,
        }
    }
}

impl<K: MetricKind> MetricRecorder<K> {
    pub(super) const fn new(shared: Arc<RecorderState>) -> Self {
        Self {
            shared,
            context: ObservationContext {
                frame:     FrameContext::OutsideFrame,
                operation: OperationContext::NoOperation,
            },
            marker: PhantomData,
        }
    }

    /// Returns a recorder carrying the supplied frame and operation attribution.
    #[must_use]
    pub fn in_context(&self, context: ObservationContext) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            context,
            marker: PhantomData,
        }
    }

    fn buffer(&self) -> Option<Arc<Mutex<PendingRecords>>> {
        if !self.shared.enabled.load(Ordering::Acquire) {
            return None;
        }
        lock(&self.shared.active).clone()
    }

    fn append(
        &self,
        buffer: &Mutex<PendingRecords>,
        stamp: impl FnOnce(RunOffset) -> PendingValue,
    ) {
        let mut pending = lock_for_append(buffer);
        if pending.closed {
            return;
        }
        // The drain takes this lock too. Equal timestamps keep append order.
        let endpoint = self.shared.clock.read();
        pending.samples.push(PendingObservation {
            endpoint,
            value: stamp(endpoint.offset),
            context: self.context,
        });
    }
}

impl MetricRecorder<Gauge> {
    /// Records a level only while collection is active.
    pub fn record_with(&self, value: impl FnOnce() -> f64) {
        if let Some(buffer) = self.buffer() {
            let level = value();
            self.append(&buffer, |_| PendingValue::Gauge(level));
        }
    }
}

impl MetricRecorder<Counter> {
    /// Records an exact increment only while collection is active.
    pub fn increment_with(&self, delta: impl FnOnce() -> u64) {
        if let Some(buffer) = self.buffer() {
            let increment = delta();
            self.append(&buffer, |_| PendingValue::Increment(increment));
        }
    }
}

impl MetricRecorder<TimingSpan> {
    /// Runs the work once. The measured duration includes the wait for the append lock.
    pub fn measure<R>(&self, work: impl FnOnce() -> R) -> R {
        let Some(buffer) = self.buffer() else {
            return work();
        };
        let mut guard = SpanCompletion {
            recorder: self,
            buffer,
            started: self.shared.clock.now(),
            completed: false,
        };
        let result = work();
        guard.completed = true;
        self.append(&guard.buffer, |end| {
            PendingValue::Span(ObservationInterval::measured(guard.started, end))
        });
        result
    }

    /// Records a duration with only a completion time.
    pub fn record_duration_with(&self, elapsed: impl FnOnce() -> Duration) {
        if let Some(buffer) = self.buffer() {
            let duration = elapsed();
            self.append(&buffer, |_| PendingValue::Duration(duration));
        }
    }
}

struct SpanCompletion<'a> {
    recorder:  &'a MetricRecorder<TimingSpan>,
    buffer:    Arc<Mutex<PendingRecords>>,
    started:   RunOffset,
    completed: bool,
}

impl Drop for SpanCompletion<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.recorder
                .append(&self.buffer, |_| PendingValue::Aborted);
        }
    }
}

pub(crate) struct RecorderState {
    pub(super) enabled: AtomicBool,
    pub(super) active:  Mutex<Option<Arc<Mutex<PendingRecords>>>>,
    pub(super) clock:   ObservationClock,
}

#[derive(Default)]
pub(crate) struct PendingRecords {
    pub(super) closed:  bool,
    pub(super) samples: Vec<PendingObservation>,
}

#[derive(Clone, Copy)]
pub(crate) struct PendingObservation {
    pub(super) endpoint: ClockReading,
    pub(super) value:    PendingValue,
    pub(super) context:  ObservationContext,
}

#[derive(Clone, Copy)]
pub(crate) enum PendingValue {
    Gauge(f64),
    Increment(u64),
    Span(ObservationInterval),
    Duration(Duration),
    Aborted,
}

#[cfg(test)]
type AppendHook = Box<dyn FnOnce()>;

#[cfg(test)]
std::thread_local! {
    pub(super) static BEFORE_APPEND: std::cell::Cell<Option<AppendHook>> = const { std::cell::Cell::new(None) };
}

fn lock_for_append(buffer: &Mutex<PendingRecords>) -> MutexGuard<'_, PendingRecords> {
    #[cfg(test)]
    if let Some(pause) = BEFORE_APPEND.take() {
        pause();
    }
    lock(buffer)
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
