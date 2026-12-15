//! Compile-time branding constants generated from `branding.yaml`.
//!
//! All values are `&'static str` constants baked in at build time so the
//! bare-metal kernel never needs a runtime YAML parser.

// Pull in the constants emitted by build.rs.
include!(concat!(env!("OUT_DIR"), "/branding_generated.rs"));
