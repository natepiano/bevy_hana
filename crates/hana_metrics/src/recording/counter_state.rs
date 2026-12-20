//! Exact increments within an activation.

use super::MeasurementError;

pub(crate) enum CounterState {
    Increments(u64),
    Overflowed,
}

impl CounterState {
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
        }
    }
}
