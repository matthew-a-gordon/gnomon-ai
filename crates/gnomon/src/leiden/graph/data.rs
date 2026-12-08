//! Core graph data representation for the Leiden algorithm.
//!
//! [`GraphData`] stores an undirected graph in CSR (Compressed Sparse Row)
//! format.

/// Internal CSR graph representation for the Leiden algorithm.
///
/// Each edge is stored twice (once per direction) so that iterating over all
/// neighbors of a node is O(degree).
///
/// Construction is handled by [`crate::leiden::graph::GraphDataBuilder`].
#[derive(Debug, Clone)]
pub struct GraphData {
    pub(crate) n: usize,
    pub(crate) offsets: Vec<usize>,
    pub(crate) targets: Vec<usize>,
    pub(crate) weights: Vec<f64>,
    pub(crate) total_weight: f64,
    pub(crate) degree: Vec<f64>,
    pub(crate) node_weight: Vec<f64>,
}

impl GraphData {
    /// Number of nodes in the graph.
    #[inline]
    pub fn node_count(&self) -> usize {
        self.n
    }

    /// Sum of all edge weights (each edge counted once).
    #[inline]
    pub fn total_weight(&self) -> f64 {
        self.total_weight
    }

    /// Iterate over all `(neighbor, weight)` pairs for a node.
    #[inline]
    pub fn neighbors(&self, node: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
        let (targets, weights) = self.neighbor_slices(node);
        targets.iter().zip(weights.iter()).map(|(&t, &w)| (t, w))
    }

    /// Get raw slices of neighbor targets and weights for a node.
    #[inline]
    pub fn neighbor_slices(&self, node: usize) -> (&[usize], &[f64]) {
        let start = self.offsets[node];
        let end = self.offsets[node + 1];
        (&self.targets[start..end], &self.weights[start..end])
    }

    /// Get the weighted degree of a node.
    #[inline]
    pub fn degree_of(&self, node: usize) -> f64 {
        self.degree[node]
    }

    /// Get the weight of a node (1.0 for original nodes, aggregated for super-nodes).
    #[inline]
    pub fn node_weight(&self, node: usize) -> f64 {
        self.node_weight[node]
    }
}
