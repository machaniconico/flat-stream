#![expect(
    clippy::cloned_ref_to_slice_refs,
    reason = "The locked recording suite compares owned paths with single-element arrays"
)]

include!("../recording_theme2_acceptance.rs");
