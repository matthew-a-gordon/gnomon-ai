//! Quality functions for community detection.

pub use crate::leiden::graph::{GraphData, MoveComponents};

/// Trait for quality functions used by the Leiden algorithm.
pub trait QualityFunction {
    /// Compute the quality delta of moving a node, given precomputed components.
    fn delta_move_from_components(&self, c: &MoveComponents) -> f64;

    /// Compute the total quality of a partition.
    fn total_quality(
        &self,
        data: &GraphData,
        partition: &crate::leiden::partition::Partition,
    ) -> f64;
}

/// Modularity: Q = Σ_c [e_c/m - γ*(Σ_c/(2m))²]
pub struct Modularity {
    /// Resolution parameter γ.
    pub resolution: f64,
}

impl Modularity {
    /// Create a new Modularity with a resolution parameter.
    #[must_use = "constructor returns a new instance"]
    pub fn with_resolution(resolution: f64) -> Self {
        Self { resolution }
    }
}

#[inline]
fn modularity_delta(resolution: f64, c: &MoveComponents) -> f64 {
    (c.k_v_to_target - c.k_v_to_current) * 2.0 / c.two_m
        - resolution * c.k_v * (c.sigma_tot_target - c.sigma_tot_current + c.k_v) * 2.0
            / (c.two_m * c.two_m)
}

fn modularity_total_quality(
    resolution: f64,
    data: &GraphData,
    partition: &crate::leiden::partition::Partition,
) -> f64 {
    let n = data.node_count();
    let m = data.total_weight();
    if m == 0.0 {
        return 0.0;
    }

    let num_comms = partition.num_communities();
    let mut sigma_tot: Vec<f64> = vec![0.0; num_comms];
    let mut e_c: Vec<f64> = vec![0.0; num_comms];

    for node in 0..n {
        let comm = partition.community_of(node);
        sigma_tot[comm] += data.degree_of(node);
        for (neighbor, weight) in data.neighbors(node) {
            if neighbor >= node && partition.community_of(neighbor) == comm {
                e_c[comm] += weight;
            }
        }
    }

    let two_m = 2.0 * m;
    let mut q = 0.0;
    for c in 0..num_comms {
        q += e_c[c] / m - resolution * (sigma_tot[c] / two_m).powi(2);
    }
    q
}

impl QualityFunction for Modularity {
    #[inline]
    fn delta_move_from_components(&self, c: &MoveComponents) -> f64 {
        modularity_delta(self.resolution, c)
    }

    fn total_quality(
        &self,
        data: &GraphData,
        partition: &crate::leiden::partition::Partition,
    ) -> f64 {
        modularity_total_quality(self.resolution, data, partition)
    }
}
