//! Paired screenshots requested before the same render extraction.

use bevy::prelude::*;

use crate::drawn_support::CaseApp;

/// Reads both views of the first frame after the caller's world edit.
pub(crate) fn capture_pair(
    app: &mut CaseApp,
    targets: [Handle<Image>; 2],
) -> Result<[Vec<u8>; 2], String> {
    app.capture_targets(targets)
}
