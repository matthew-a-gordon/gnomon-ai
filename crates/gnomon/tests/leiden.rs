//! The default Community detector, Leiden on modularity (ADR-0022), through
//! its public interface. No database.
//!
//! An expected result comes from the graph, as its planted groups or the
//! modularity this file computes itself, or, for the digests at the end, from
//! upstream.

use std::collections::{BTreeMap, BTreeSet};

use gnomon::NodeId;
use gnomon::pipeline::{CommunityDetector, CommunityGraph, GraphEdge, LeidenDetector};

type Edges = Vec<(usize, usize, u32)>;

fn node(i: usize) -> NodeId {
    NodeId(uuid::Uuid::from_u128(i as u128 + 1))
}

fn graph(n: usize, edges: &[(usize, usize, u32)]) -> CommunityGraph {
    CommunityGraph {
        nodes: (0..n).map(node).collect(),
        edges: edges
            .iter()
            .map(|&(a, b, weight)| GraphEdge {
                a: node(a.min(b)),
                b: node(a.max(b)),
                weight,
            })
            .collect(),
    }
}

/// The detected groups as sorted node numbers, in order of their first.
fn groups(detected: Vec<Vec<NodeId>>) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = detected
        .into_iter()
        .map(|g| {
            let mut g: Vec<usize> = g.iter().map(|n| n.0.as_u128() as usize - 1).collect();
            g.sort();
            g
        })
        .collect();
    groups.sort();
    groups
}

fn detect(cap: usize, g: &CommunityGraph, seed: u64) -> Vec<Vec<usize>> {
    groups(LeidenDetector::new(cap).detect(g, None, seed))
}

fn detect_from(cap: usize, g: &CommunityGraph, from: &[Vec<usize>], seed: u64) -> Vec<Vec<usize>> {
    let from: Vec<Vec<NodeId>> = from
        .iter()
        .map(|g| g.iter().map(|&i| node(i)).collect())
        .collect();
    groups(LeidenDetector::new(cap).detect(g, Some(&from), seed))
}

/// Modularity at resolution 1: for each group, the share of the edge weight
/// inside it less the square of its share of the degree.
fn modularity(edges: &[(usize, usize, u32)], partition: &[Vec<usize>]) -> f64 {
    let m: f64 = edges.iter().map(|&(_, _, w)| f64::from(w)).sum();
    partition
        .iter()
        .map(|group| {
            let group: BTreeSet<usize> = group.iter().copied().collect();
            let mut inside = 0.0;
            let mut degree = 0.0;
            for &(a, b, w) in edges {
                let ends = [a, b].iter().filter(|n| group.contains(n)).count();
                degree += ends as f64 * f64::from(w);
                if ends == 2 {
                    inside += f64::from(w);
                }
            }
            inside / m - (degree / (2.0 * m)).powi(2)
        })
        .sum()
}

/// A repeatable stream of numbers for making graphs.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((self.0 >> 33) % n as u64) as usize
    }
}

/// `n` nodes in planted groups, with more and heavier edges inside a group
/// than between groups.
fn planted(seed: u64, n: usize) -> Edges {
    let mut r = Numbers(seed);
    let size = 3 + r.below(5);
    let mut edges = BTreeMap::new();
    for a in 0..n {
        for b in a + 1..n {
            let (odds, most) = if a / size == b / size {
                (70, 4)
            } else {
                (8, 2)
            };
            if r.below(100) < odds {
                edges.insert((a, b), 1 + r.below(most) as u32);
            }
        }
    }
    edges.into_iter().map(|((a, b), w)| (a, b, w)).collect()
}

/// Whether a node can move to a neighbour's group, within the cap, and raise
/// modularity.
fn better_move(
    cap: usize,
    edges: &[(usize, usize, u32)],
    partition: &[Vec<usize>],
) -> Option<(usize, usize, f64)> {
    let group_of: BTreeMap<usize, usize> = partition
        .iter()
        .enumerate()
        .flat_map(|(g, nodes)| nodes.iter().map(move |&n| (n, g)))
        .collect();
    let now = modularity(edges, partition);
    for (&n, &from) in &group_of {
        for &(a, b, _) in edges {
            let other = match (a == n, b == n) {
                (true, _) => b,
                (_, true) => a,
                _ => continue,
            };
            let to = group_of[&other];
            if to == from || (cap > 0 && partition[to].len() >= cap) {
                continue;
            }
            let mut moved = partition.to_vec();
            moved[from].retain(|&x| x != n);
            moved[to].push(n);
            let gain = modularity(edges, &moved) - now;
            if gain > 1e-9 {
                return Some((n, to, gain));
            }
        }
    }
    None
}

/// Detects, then warm-starts from each result until it stays.
fn settle(cap: usize, g: &CommunityGraph, seed: u64) -> Vec<Vec<usize>> {
    let mut found = detect(cap, g, seed);
    for _ in 0..20 {
        let next = detect_from(cap, g, &found, seed);
        if next == found {
            return found;
        }
        found = next;
    }
    panic!("the detector did not settle: {found:?}");
}

#[test]
fn a_settled_partition_has_no_node_that_a_move_would_improve() {
    for seed in 0..40 {
        let n = 6 + (seed as usize % 30);
        let edges = planted(seed, n);
        for cap in [0, 3, 6] {
            let g = graph(n, &edges);
            let found = settle(cap, &g, seed);

            let mut all: Vec<usize> = found.concat();
            all.sort();
            assert_eq!(all, (0..n).collect::<Vec<_>>(), "seed {seed} cap {cap}");
            assert!(
                cap == 0 || found.iter().all(|g| g.len() <= cap),
                "seed {seed} cap {cap}: {found:?}"
            );
            assert_eq!(
                better_move(cap, &edges, &found),
                None,
                "seed {seed} cap {cap}: {found:?}"
            );
        }
    }
}

/// `count` cliques of `size` nodes, each joined to the next by one edge, in a
/// ring.
fn ring_of_cliques(count: usize, size: usize) -> Edges {
    let mut edges = Vec::new();
    for c in 0..count {
        let base = c * size;
        for i in 0..size {
            for j in i + 1..size {
                edges.push((base + i, base + j, 1));
            }
        }
        edges.push((base, ((c + 1) % count) * size + 1, 1));
    }
    edges
}

fn cliques(count: usize, size: usize) -> Vec<Vec<usize>> {
    (0..count)
        .map(|c| (c * size..(c + 1) * size).collect())
        .collect()
}

#[test]
fn cliques_in_a_ring_are_each_a_group() {
    let edges = ring_of_cliques(6, 5);
    for seed in 0..20 {
        assert_eq!(
            detect(0, &graph(30, &edges), seed),
            cliques(6, 5),
            "seed {seed}"
        );
    }
}

/// With many small cliques, modularity is higher with neighbouring cliques
/// merged. No single node gains by moving, so only moving whole cliques, after
/// the graph is aggregated, gets there.
#[test]
fn many_small_cliques_are_merged_into_larger_groups() {
    let edges = ring_of_cliques(40, 3);
    let apart = modularity(&edges, &cliques(40, 3));
    for seed in 0..20 {
        let found = detect(0, &graph(120, &edges), seed);
        assert!(
            found.len() < 40 && modularity(&edges, &found) > apart,
            "seed {seed}: {found:?}"
        );
        for clique in cliques(40, 3) {
            assert!(
                found.iter().any(|g| clique.iter().all(|n| g.contains(n))),
                "seed {seed}: {clique:?} was split in {found:?}"
            );
        }
        // Merged groups of whole cliques keep the cap.
        let capped = detect(6, &graph(120, &edges), seed);
        assert!(
            capped.iter().all(|g| g.len() <= 6),
            "seed {seed}: {capped:?}"
        );
    }
}

#[test]
fn the_cap_allows_a_group_of_exactly_its_size() {
    let edges = ring_of_cliques(4, 5);
    assert_eq!(detect(5, &graph(20, &edges), 1), cliques(4, 5));
    assert!(
        detect(4, &graph(20, &edges), 1)
            .iter()
            .all(|g| g.len() <= 4)
    );
}

#[test]
fn heavier_edges_pull_a_node_to_their_group() {
    // Node 6 has two edges into the first triangle and one into the second.
    let mut edges = vec![
        (0, 1, 5),
        (0, 2, 5),
        (1, 2, 5),
        (3, 4, 5),
        (3, 5, 5),
        (4, 5, 5),
        (6, 0, 1),
        (6, 1, 1),
        (6, 3, 9),
    ];
    let found = detect(0, &graph(7, &edges), 1);
    assert_eq!(found, vec![vec![0, 1, 2], vec![3, 4, 5, 6]]);
    edges[8].2 = 1;
    let found = detect(0, &graph(7, &edges), 1);
    assert_eq!(found, vec![vec![0, 1, 2, 6], vec![3, 4, 5]]);
}

#[test]
fn a_node_that_no_previous_community_holds_starts_on_its_own() {
    for seed in 0..40 {
        let n = 6 + (seed as usize % 20);
        let g = graph(n, &planted(seed, n));
        // With no previous Community at all, that is a cold detection.
        assert_eq!(
            detect_from(0, &g, &[], seed),
            detect(0, &g, seed),
            "seed {seed}"
        );
    }
}

/// A caller may give a pair more than once, although the Pipeline does not.
#[test]
fn a_pair_given_twice_weighs_the_sum_of_both() {
    for seed in 0..40 {
        let n = 6 + (seed as usize % 20);
        let whole = planted(seed, n);
        let parts: Edges = whole
            .iter()
            .flat_map(|&(a, b, w)| [(a, b, w + 2), (a, b, 1)])
            .collect();
        let summed: Edges = whole.iter().map(|&(a, b, w)| (a, b, w + 3)).collect();
        assert_eq!(
            detect(0, &graph(n, &parts), seed),
            detect(0, &graph(n, &summed), seed),
            "seed {seed}"
        );
    }
}

#[test]
fn nodes_that_no_edge_of_weight_joins_stay_alone() {
    let alone = vec![vec![0], vec![1], vec![2]];
    assert_eq!(detect(0, &graph(3, &[]), 1), alone);
    assert_eq!(detect(0, &graph(3, &[(0, 1, 0), (1, 2, 0)]), 1), alone);
    assert_eq!(
        detect_from(0, &graph(3, &[]), &[vec![0, 1], vec![2]], 1),
        vec![vec![0, 1], vec![2]],
        "with no edge the start is kept"
    );
    assert!(detect(0, &graph(0, &[]), 1).is_empty());
    // A node with no edge beside ones that have them.
    assert_eq!(
        detect(0, &graph(4, &[(0, 1, 1), (1, 2, 1), (0, 2, 1)]), 1),
        vec![vec![0, 1, 2], vec![3]]
    );
}

// ── The partitions of upstream ────────────────────────────────────────────
//
// The detector is the sequential Leiden of `leiden-rs` 0.8.1 (ADR-0022), and a
// refresh regenerates the Summary of each Community whose members change. So
// the exact partition is pinned, ties between equal moves included. Each
// expected number is a digest of the partitions that the published
// `leiden-rs` 0.8.1 crate gave for the same graphs and seeds, run through a
// copy of `LeidenDetector`'s adapter. A change that is meant to detect
// differently changes these numbers.

/// A digest of partitions (FNV-1a), small enough to write down.
struct Digest(u64);

impl Digest {
    fn new() -> Digest {
        Digest(0xcbf29ce484222325)
    }

    fn add(&mut self, partition: &[Vec<usize>]) {
        for group in partition {
            for &n in group.iter().chain([&usize::MAX]) {
                self.0 = (self.0 ^ n as u64).wrapping_mul(0x100000001b3);
            }
        }
        self.0 = (self.0 ^ 1).wrapping_mul(0x100000001b3);
    }

    /// Adds what a cold detection finds, what a warm start from that finds,
    /// and what a warm start from previous Communities that cut across it
    /// finds.
    fn add_detections(&mut self, cap: usize, n: usize, edges: &Edges, seed: u64) {
        let g = graph(n, edges);
        let cold = detect(cap, &g, seed);
        self.add(&cold);
        self.add(&detect_from(cap, &g, &cold, seed + 1));
        let width = 2 + seed as usize % 5;
        let across: Vec<Vec<usize>> = (0..width)
            .map(|r| (r..n).step_by(width).collect())
            .collect();
        self.add(&detect_from(cap, &g, &across, seed));
    }
}

/// `n` nodes and about `degree` edges of weight 1 at each, so that many moves
/// tie.
fn sparse(seed: u64, n: usize, degree: usize) -> Edges {
    let mut r = Numbers(seed);
    let mut edges = BTreeSet::new();
    for _ in 0..n * degree / 2 {
        let (a, b) = (r.below(n), r.below(n));
        if a != b {
            edges.insert((a.min(b), a.max(b)));
        }
    }
    edges.into_iter().map(|(a, b)| (a, b, 1)).collect()
}

#[test]
fn planted_graphs_are_partitioned_as_upstream_partitions_them() {
    let mut digest = Digest::new();
    for seed in 0..120 {
        let n = 5 + (seed as usize * 7) % 60;
        for cap in [0, 3, 8] {
            digest.add_detections(cap, n, &planted(seed, n), seed);
        }
    }
    assert_eq!(digest.0, 0x7761_50e7_cbf3_7a14);
}

#[test]
fn graphs_full_of_ties_are_partitioned_as_upstream_partitions_them() {
    let mut digest = Digest::new();
    for seed in 0..300 {
        let n = 4 + (seed as usize * 11) % 50;
        let degree = 2 + seed as usize % 4;
        for cap in [0, 4] {
            digest.add_detections(cap, n, &sparse(seed, n, degree), seed);
        }
    }
    // Weights of 0 among the others.
    for seed in 0..60 {
        let n = 4 + (seed as usize * 5) % 20;
        let mut r = Numbers(seed);
        let mut edges = sparse(seed, n, 3);
        for e in &mut edges {
            e.2 = r.below(3) as u32;
        }
        digest.add_detections(0, n, &edges, seed);
    }
    assert_eq!(digest.0, 0xb5fb_3803_c965_8ce6);
}

#[test]
fn regular_shapes_are_partitioned_as_upstream_partitions_them() {
    let ring = |n: usize| -> Edges { (0..n).map(|i| (i, (i + 1) % n, 1)).collect() };
    let star = |n: usize| -> Edges { (1..n).map(|i| (0, i, 1)).collect() };
    let grid = |side: usize| -> Edges {
        let mut edges = Vec::new();
        for i in 0..side * side {
            if i % side + 1 < side {
                edges.push((i, i + 1, 1));
            }
            if i + side < side * side {
                edges.push((i, i + side, 1));
            }
        }
        edges
    };
    let complete = |n: usize| -> Edges {
        (0..n)
            .flat_map(|a| (a + 1..n).map(move |b| (a, b, 1)))
            .collect()
    };
    let mut digest = Digest::new();
    for seed in 0..12 {
        for cap in [0, 2, 5] {
            for n in [3, 8, 21] {
                digest.add_detections(cap, n, &ring(n), seed);
                digest.add_detections(cap, n, &star(n), seed);
                digest.add_detections(cap, n, &complete(n), seed);
            }
            digest.add_detections(cap, 36, &grid(6), seed);
            digest.add_detections(cap, 30, &ring_of_cliques(10, 3), seed);
        }
    }
    assert_eq!(digest.0, 0xeaf3_c9ca_daf0_74e2);
}

/// Graphs deep enough that Leiden aggregates more than once.
#[test]
fn large_graphs_are_partitioned_as_upstream_partitions_them() {
    let mut digest = Digest::new();
    for seed in 0..3 {
        for cap in [0, 40] {
            digest.add_detections(cap, 1200, &ring_of_cliques(400, 3), seed);
            digest.add_detections(cap, 700, &sparse(seed, 700, 3), seed);
            digest.add_detections(cap, 300, &planted(seed, 300), seed);
        }
        let path: Edges = (1..600).map(|i| (i - 1, i, 1)).collect();
        digest.add_detections(0, 600, &path, seed);
    }
    assert_eq!(digest.0, 0xc158_cf3f_70d4_5682);
}
