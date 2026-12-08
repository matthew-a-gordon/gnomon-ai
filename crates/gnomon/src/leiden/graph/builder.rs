//! Builder for constructing [`GraphData`] from edges and node weights.
//!
//! [`GraphDataBuilder`] is the single entry-point for creating a [`GraphData`]
//! instance. It accumulates edges and optional node weights, then builds the
//! internal CSR structure on [`build`](GraphDataBuilder::build).

use crate::leiden::graph::data::GraphData;

/// Builder that accumulates edges and node weights, then produces a [`GraphData`].
///
/// This is the **only** way to construct a [`GraphData`] from raw edges. Its
/// callers give node IDs below the node count and weights that are finite and
/// not negative.
pub struct GraphDataBuilder {
    node_count: usize,
    edges: Vec<(usize, usize, f64)>,
    node_weights: Vec<f64>,
}

impl GraphDataBuilder {
    /// Create a new builder for a graph with `node_count` nodes.
    ///
    /// All node weights default to `1.0` and the edge list starts empty.
    #[must_use = "constructor returns a new instance"]
    pub fn new(node_count: usize) -> Self {
        Self {
            node_count,
            edges: Vec::new(),
            node_weights: vec![1.0; node_count],
        }
    }

    /// Add a weighted edge `(src, dst, weight)`.
    pub fn add_edge(&mut self, src: usize, dst: usize, weight: f64) {
        self.edges.push((src, dst, weight));
    }

    /// Override the weight for a single node.
    pub fn set_node_weight(&mut self, node: usize, weight: f64) {
        self.node_weights[node] = weight;
    }

    /// Consume the builder and produce a [`GraphData`].
    pub fn build(self) -> GraphData {
        build_csr(self.node_count, self.edges, self.node_weights)
    }
}

/// Build a [`GraphData`] from an edge list.
///
/// * Each edge `(u, v, w)` with `u != v` is stored twice — once in the
///   adjacency of `u` and once in `v`. Self-loops `(u, u, w)` are stored
///   once but contribute `2·w` to the degree.
/// * `total_weight = degree.sum() / 2`
fn build_csr(n: usize, mut edges: Vec<(usize, usize, f64)>, node_weights: Vec<f64>) -> GraphData {
    edges.sort_by_key(|a| (a.0, a.1));
    // Merge consecutive duplicate edges by summing weights
    edges = {
        let mut merged: Vec<(usize, usize, f64)> = Vec::with_capacity(edges.len());
        for edge in edges {
            if let Some(last) = merged.last_mut()
                && last.0 == edge.0
                && last.1 == edge.1
            {
                last.2 += edge.2;
                continue;
            }
            merged.push(edge);
        }
        merged
    };
    let mut neighbor_count: Vec<usize> = vec![0; n];
    for &(u, v, _) in &edges {
        neighbor_count[u] += 1;
        if u != v {
            neighbor_count[v] += 1;
        }
    }

    let mut offsets: Vec<usize> = Vec::with_capacity(n + 1);
    offsets.push(0);
    let mut total = 0;
    for &count in &neighbor_count {
        total += count;
        offsets.push(total);
    }

    let mut targets: Vec<usize> = vec![0; total];
    let mut weights: Vec<f64> = vec![0.0; total];
    let mut cursor: Vec<usize> = offsets[..n].to_vec();

    for &(u, v, w) in &edges {
        targets[cursor[u]] = v;
        weights[cursor[u]] = w;
        cursor[u] += 1;
        if u != v {
            targets[cursor[v]] = u;
            weights[cursor[v]] = w;
            cursor[v] += 1;
        }
    }

    // Derive degree from CSR weights (single source of truth).
    // Self-loops are stored once in the CSR but contribute 2×w to degree.
    let degree: Vec<f64> = (0..n)
        .map(|node| {
            let start = offsets[node];
            let end = offsets[node + 1];
            let row_sum: f64 = weights[start..end].iter().sum();
            let self_loop_sum: f64 = targets[start..end]
                .iter()
                .zip(weights[start..end].iter())
                .filter(|&(&t, _)| t == node)
                .map(|(_, &w)| w)
                .sum();
            row_sum + self_loop_sum
        })
        .collect();

    let total_weight = degree.iter().sum::<f64>() / 2.0;

    GraphData {
        n,
        offsets,
        targets,
        weights,
        total_weight,
        degree,
        node_weight: node_weights,
    }
}
