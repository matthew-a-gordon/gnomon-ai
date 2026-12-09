/// Parameters for computing the quality delta of moving a node between
/// communities.
#[derive(Debug, Clone)]
pub struct MoveComponents {
    /// Twice the total edge weight of the graph (`2m`).
    pub two_m: f64,
    /// Weighted degree of the node being moved.
    pub k_v: f64,
    /// Edge weight from the node to the target community.
    pub k_v_to_target: f64,
    /// Edge weight from the node to its current community.
    pub k_v_to_current: f64,
    /// Total weighted degree of the target community.
    pub sigma_tot_target: f64,
    /// Total weighted degree of the current community.
    pub sigma_tot_current: f64,
}
