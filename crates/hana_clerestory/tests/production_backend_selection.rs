//! Compile guard for production display backend selection.
#![cfg(feature = "test-support")]

const _: usize = std::mem::size_of::<hana_clerestory::LiveWinitProductionBackendSelection>();
