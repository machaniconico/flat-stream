#![expect(
    clippy::cloned_ref_to_slice_refs,
    clippy::field_reassign_with_default,
    reason = "The locked captions suite compares owned paths and configures a default project in steps"
)]

include!("../captions_theme4_acceptance.rs");
