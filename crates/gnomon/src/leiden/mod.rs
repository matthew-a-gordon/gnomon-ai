//! Leiden community detection, vendored from `leiden-rs` 0.8.1 (ADR-0022).
//!
//! This is the sequential Leiden code of the `leiden-rs` crate at upstream
//! commit `fad950eea78feab2c9a839c93986edc3ac8d716f`
//! (<https://gitcode.com/lileeei/leiden-rs>), which is licensed MIT OR
//! Apache-2.0. The licences are in `LICENSE-MIT` and `LICENSE-APACHE` in this
//! directory. gnomon maintains the code as its own.
//!
//! Taken: the graph in compressed rows, the partition, modularity, and the
//! loop of local moving, refinement and aggregation, with the warm start.
//! Left out: the parallel path of the crate's `rayon` feature, whose source
//! says its results may differ from the sequential path's, and only the
//! sequential path was measured (#91); the other quality functions and
//! algorithms; the hierarchy; the converters; the command line, generators,
//! metrics and serialisation. The unit tests were not taken. The tests of
//! the detector are in `tests/communities.rs`.
//!
//! Changes from upstream: the configuration holds only the settings gnomon
//! uses, and the `rayon` and `serde` switches were removed.

pub(crate) mod algorithm;
pub(crate) mod detect;
pub(crate) mod error;
pub(crate) mod graph;
pub(crate) mod partition;
pub(crate) mod quality;

pub(crate) use detect::{Leiden, LeidenConfig};
pub(crate) use graph::GraphDataBuilder;
pub(crate) use partition::Partition;
