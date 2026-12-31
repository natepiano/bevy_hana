#[cfg(feature = "reflect")]
use bevy_reflect::Reflect;

/// Maps a track position to a value in the unit interval.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "reflect", derive(Reflect), reflect(opaque))]
pub struct ResponseCurve {
    exponent: f64,
}

impl ResponseCurve {
    /// The value is the cube of the position, so the low end of the range gets most of the track.
    pub const EXPONENTIAL: Self = Self { exponent: 3.0 };

    /// Returns the value at a position. Limits the position to 0 through 1 and treats NaN as 0.
    #[must_use]
    pub fn value_at(self, position: f64) -> f64 {
        limit_to_unit_interval(position).powf(self.exponent)
    }

    /// Returns the position of a value. Limits the value to 0 through 1 and treats NaN as 0.
    #[must_use]
    pub fn position_of(self, value: f64) -> f64 {
        limit_to_unit_interval(value).powf(self.exponent.recip())
    }
}

const fn limit_to_unit_interval(input: f64) -> f64 {
    if input.is_nan() || input <= 0.0 {
        0.0
    } else {
        input.min(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::ResponseCurve;

    #[test]
    fn exponential_preserves_track_positions() {
        let curve = ResponseCurve::EXPONENTIAL;
        for step in 0..=1024 {
            let position = f64::from(step) / 1024.0;
            let restored = curve.position_of(curve.value_at(position));
            assert!((restored - position).abs() <= 4.0 * f64::EPSILON);
        }
    }

    #[test]
    fn both_directions_limit_inputs_and_preserve_exact_ends() {
        let curve = ResponseCurve::EXPONENTIAL;
        for (input, expected) in [
            (f64::NAN, 0.0_f64),
            (f64::NEG_INFINITY, 0.0),
            (-1.0, 0.0),
            (-0.0, 0.0),
            (0.0, 0.0),
            (1.0, 1.0),
            (2.0, 1.0),
            (f64::INFINITY, 1.0),
        ] {
            assert_eq!(curve.value_at(input).to_bits(), expected.to_bits());
            assert_eq!(curve.position_of(input).to_bits(), expected.to_bits());
        }
    }

    #[test]
    fn exponential_maps_one_quarter_to_one_sixty_fourth() {
        let value = ResponseCurve::EXPONENTIAL.value_at(0.25);
        assert_eq!(value.to_bits(), 0.015_625_f64.to_bits());
    }
}
