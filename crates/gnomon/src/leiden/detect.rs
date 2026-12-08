//! The Leiden loop: local moving, refinement and aggregation, sequentially.

use std::borrow::Cow;

use rand::SeedableRng;
use rand::rngs::StdRng;
use rustc_hash::FxHashMap;

use crate::leiden::algorithm;
use crate::leiden::partition::Partition;
use crate::leiden::quality::{GraphData, Modularity, QualityFunction};

/// Configuration for the Leiden algorithm, with modularity as the only
/// quality function.
#[derive(Debug, Clone, PartialEq)]
pub struct LeidenConfig {
    /// Maximum number of Leiden iterations (local move, refine, aggregate).
    pub max_iterations: usize,
    /// Resolution parameter controlling community granularity.
    pub resolution: f64,
    /// RNG seed. The same graph, start and seed give the same partition.
    pub seed: u64,
    /// Convergence threshold: stop when quality improvement is below this value.
    pub epsilon: f64,
    /// Maximum number of nodes per community (0 = unlimited).
    pub max_comm_size: usize,
    /// Minimum iterations before the convergence check.
    pub min_iterations: usize,
}

impl Default for LeidenConfig {
    fn default() -> Self {
        Self {
            max_iterations: 100,
            resolution: 1.0,
            seed: 0,
            epsilon: 1e-10,
            max_comm_size: 0,
            min_iterations: 1,
        }
    }
}

/// The Leiden community detection algorithm.
#[derive(Debug, Clone)]
pub struct Leiden {
    config: LeidenConfig,
}

impl Leiden {
    /// Creates a Leiden instance with the given configuration.
    pub fn new(config: LeidenConfig) -> Self {
        Self { config }
    }

    /// Runs the loop from `initial_partition`, or from every node on its own.
    fn run_core(
        &self,
        input_data: &GraphData,
        quality: &Modularity,
        initial_partition: Option<Partition>,
    ) -> Partition {
        let original_n = input_data.node_count();
        let mut data: Cow<'_, GraphData> = Cow::Borrowed(input_data);
        let mut partition = initial_partition.unwrap_or_else(|| Partition::new(data.node_count()));
        partition.renumber();
        let mut flat_mapping: Vec<usize> = (0..data.node_count()).collect();

        let mut rng = StdRng::seed_from_u64(self.config.seed);

        let mut local_moving_buffers = algorithm::LocalMovingBuffers::new(data.node_count(), 1);
        let mut refinement_buffers = algorithm::RefinementBuffers::new(data.node_count(), 1);

        for iteration in 0..self.config.max_iterations {
            let q_before = quality.total_quality(&data, &partition);
            let changed = algorithm::local_moving_generic(
                std::slice::from_ref(&*data),
                &[1.0],
                &mut partition,
                quality,
                &mut rng,
                &algorithm::MovingConfig {
                    max_comm_size: self.config.max_comm_size,
                    epsilon: self.config.epsilon,
                },
                &mut local_moving_buffers,
            );
            if !changed {
                break;
            }
            partition.renumber();

            let q_after = quality.total_quality(&data, &partition);

            if iteration >= self.config.min_iterations
                && (q_after - q_before).abs() < self.config.epsilon
            {
                break;
            }

            let refined = refinement(
                &data,
                &partition,
                quality,
                &mut rng,
                self.config.epsilon,
                &mut refinement_buffers,
            );

            let (agg_data, orig_to_agg, agg_initial_partition) =
                aggregate(&data, &refined, &partition);

            for orig_node in 0..original_n {
                flat_mapping[orig_node] = orig_to_agg[flat_mapping[orig_node]];
            }

            data = Cow::Owned(agg_data);
            partition = agg_initial_partition;

            if data.node_count() <= 1 {
                break;
            }
        }

        // Resolve aggregate nodes back to original node IDs.
        let mut result = Partition::from_membership(vec![0; original_n]);
        for (orig_node, &agg_node) in flat_mapping.iter().enumerate() {
            let comm = partition.community_of(agg_node);
            result.move_node(orig_node, comm);
        }
        result.renumber();
        result
    }

    /// Runs the algorithm with every node starting in its own community. The
    /// graph has at least one node.
    pub fn run(&self, data: &GraphData) -> Partition {
        let quality = Modularity::with_resolution(self.config.resolution);
        self.run_core(data, &quality, None)
    }

    /// Runs the algorithm from an initial partition of the graph's nodes
    /// (warm start).
    pub fn run_with_initial_partition(
        &self,
        data: &GraphData,
        initial_partition: Partition,
    ) -> Partition {
        let quality = Modularity::with_resolution(self.config.resolution);
        self.run_core(data, &quality, Some(initial_partition))
    }
}

fn refinement(
    data: &GraphData,
    partition: &Partition,
    quality: &(dyn QualityFunction + Sync),
    rng: &mut StdRng,
    epsilon: f64,
    buffers: &mut algorithm::RefinementBuffers,
) -> Partition {
    let layers = std::slice::from_ref(data);
    algorithm::refinement_generic(
        data.node_count(),
        1, // single layer
        partition,
        rng,
        buffers,
        |community, nodes, buf| {
            algorithm::refine_community_generic(
                layers,
                &[1.0],
                partition,
                quality,
                &algorithm::CommunitySubset { community, nodes },
                &algorithm::MovingConfig {
                    max_comm_size: 0,
                    epsilon,
                },
                buf,
            )
        },
    )
}

fn aggregate_edges_sequential(
    data: &GraphData,
    orig_to_agg: &[usize],
) -> FxHashMap<(usize, usize), f64> {
    let n = data.node_count();
    let mut agg_edges: FxHashMap<(usize, usize), f64> = FxHashMap::default();
    for u in 0..n {
        algorithm::aggregate_node_edges_into(data, u, orig_to_agg, &mut agg_edges);
    }
    agg_edges
}

fn aggregate(
    data: &GraphData,
    refined_partition: &Partition,
    coarse_partition: &Partition,
) -> (GraphData, Vec<usize>, Partition) {
    let n = data.node_count();
    let (orig_to_agg, agg_n) = algorithm::build_orig_to_agg_mapping(n, refined_partition);

    let agg_edges_map = aggregate_edges_sequential(data, &orig_to_agg);

    algorithm::build_aggregated_graph(
        orig_to_agg,
        agg_n,
        agg_edges_map,
        coarse_partition,
        |orig| data.node_weight(orig),
    )
}
