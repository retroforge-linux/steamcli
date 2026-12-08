//! Generated Steam protobuf types. The upstream files declare no package, so
//! everything lands in one flat module.

#![allow(clippy::all, non_camel_case_types, non_snake_case)]

include!(concat!(env!("OUT_DIR"), "/_.rs"));

pub use prost::Message;

/// Steam's "no job" sentinel used in `jobid_source` / `jobid_target`.
pub const NO_JOB: u64 = u64::MAX;
