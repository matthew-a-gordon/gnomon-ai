//! Leiden community detection, vendored from `leiden-rs` 0.8.1 (ADR-0022).
//!
//! This is the sequential Leiden code of the `leiden-rs` crate at upstream
//! commit `fad950eea78feab2c9a839c93986edc3ac8d716f`
//! (<https://gitcode.com/lileeei/leiden-rs>), which is licensed MIT OR
//! Apache-2.0. The licences are in `LICENSE-MIT` and `LICENSE-APACHE` in this
//! directory. gnomon maintains the code as its own.
//!
//! Taken: the undirected graph in compressed rows, the partition, modularity,
//! and the loop of local moving, refinement and aggregation, with the warm
//! start. Left out: the parallel path of the crate's `rayon` feature, whose
//! source says its results may differ from the sequential path's, and only
//! the sequential path was measured (#91); the other quality functions and
//! algorithms; the hierarchy; the converters; the command line, generators,
//! metrics and serialisation. The unit tests were not taken. The tests of
//! the detector are in `tests/leiden.rs`, which pins the partitions upstream
//! gives, and in `tests/communities.rs`.
//!
//! Changes from upstream: the configuration holds only the settings gnomon
//! uses, and the `rayon` and `serde` switches were removed. Code that no call
//! of `LeidenDetector` could reach was removed (#208), with no change to what
//! is detected:
//!
//! - directed graphs, and with them the in-edge rows and the in-degrees;
//! - the checks on the configuration, edge weights, node IDs, row lengths and
//!   initial partition, which the adapter's input always passes, and with them
//!   the error type;
//! - the returned quality score;
//! - the convergence check, with the total quality it compared and its
//!   `min_iterations` setting. A level that moved a node gained more than
//!   `epsilon`, so the check could not stop the loop, short of the rounding
//!   of two totals when the one gain was barely above `epsilon`;
//! - the community sizes that refinement kept and never read;
//! - the move components that modularity does not read;
//! - the partition methods that nothing called, and `Modularity::new` with its
//!   `Default`;
//! - the growing of the buffers, which are made for the input graph;
//! - the guards for an empty graph, a graph of no weight and an index out of
//!   range, where no caller can pass one.

pub(crate) mod algorithm;
pub(crate) mod detect;
pub(crate) mod graph;
pub(crate) mod partition;
pub(crate) mod quality;

pub(crate) use detect::{Leiden, LeidenConfig};
pub(crate) use graph::GraphDataBuilder;
pub(crate) use partition::Partition;
