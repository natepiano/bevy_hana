use bevy::prelude::Reflect;
use bevy::prelude::ReflectResource;
use bevy::prelude::Resource;

use crate::CascadeRootResource;

/// The brightness factor for a cascade.
#[derive(Resource, Clone, Copy, PartialEq, Debug, Reflect)]
#[reflect(Resource)]
pub struct Brightness(f32);

impl Brightness {
    /// Preserve the full brightness.
    pub const FULL: Self = Self(1.0);

    /// Set a brightness factor from zero to one.
    ///
    /// # Panics
    /// Panics if the factor is outside this range or is not finite.
    #[must_use]
    pub const fn new(factor: f32) -> Self {
        assert!(factor >= 0.0 && factor <= 1.0);
        Self(factor)
    }

    /// Return the brightness factor.
    #[must_use]
    pub const fn factor(self) -> f32 { self.0 }
}

impl CascadeRootResource<Self> for Brightness {
    fn root(&self) -> Self { *self }

    fn from_root(root: Self) -> Self { root }
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;

    use super::Brightness;

    #[test]
    fn brightness_accepts_only_finite_factors_between_zero_and_one() {
        for factor in [0.0_f32, 0.15, 1.0] {
            assert_eq!(Brightness::new(factor).factor().to_bits(), factor.to_bits());
        }

        for factor in [
            -f32::EPSILON,
            1.0 + f32::EPSILON,
            f32::NAN,
            f32::NEG_INFINITY,
            f32::INFINITY,
        ] {
            assert!(
                catch_unwind(|| Brightness::new(factor)).is_err(),
                "Brightness accepts the invalid factor {factor}"
            );
        }
    }
}
