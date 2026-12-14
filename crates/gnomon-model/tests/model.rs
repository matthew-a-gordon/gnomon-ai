//! The model through its public interface, on cases small enough to work out
//! by hand from ADR-0007.

use gnomon_model::Property::{Aliases, Name};
use gnomon_model::*;

type Values = &'static [(Property, Value)];

fn episode(scope: usize, reference: i64, authority: i64) -> Episode {
    Episode {
        scope,
        reference,
        authority,
    }
}

fn write(node: usize, episode: usize, from: Option<Day>, to: Option<Day>, values: Values) -> Write {
    Write {
        node,
        episode,
        valid: ValidTime {
            start: from,
            stop: to,
        },
        values: values.to_vec(),
    }
}

/// A case of one Scope and two Nodes, without ranked merge.
fn case(episodes: Vec<Episode>, sequence: Vec<Tx>) -> Case {
    Case {
        ranked: false,
        episodes,
        node_scopes: vec![0, 0],
        edges: vec![],
        sequence,
    }
}

/// The read of Node 0 after `k` transactions at day `d`, nothing erased.
fn read(c: &Case, k: usize, d: Day) -> Read {
    read_at(c, &stored(c), &Erased::default(), k, 0, d)
}

#[test]
fn a_write_is_read_over_its_half_open_valid_time_from_its_recorded_time_on() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![Tx::Writes(vec![write(
            0,
            0,
            Some(2),
            Some(5),
            &[(Name, Some("a"))],
        )])],
    );
    assert_eq!(elaborate(&c).0, [true]);
    assert_eq!(read(&c, 1, 1), []);
    assert_eq!(read(&c, 1, 2), [(Name, "a")]);
    assert_eq!(read(&c, 1, 4), [(Name, "a")]);
    assert_eq!(read(&c, 1, 5), []);
    assert_eq!(read(&c, 0, 2), []);
}

#[test]
fn an_unknown_start_reads_as_open_and_no_end_is_the_open_end() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![Tx::Writes(vec![write(
            0,
            0,
            None,
            None,
            &[(Name, Some("a"))],
        )])],
    );
    assert_eq!(read(&c, 1, -1_000), [(Name, "a")]);
    assert_eq!(read(&c, 1, 1_000), [(Name, "a")]);
}

/// Writes of one property over every day, one per transaction, by Episode.
fn states(statements: &[(usize, &'static str)]) -> Vec<Tx> {
    statements
        .iter()
        .map(|&(e, v)| {
            Tx::Writes(vec![Write {
                values: vec![(Name, Some(v))],
                ..write(0, e, None, None, &[])
            }])
        })
        .collect()
}

#[test]
fn the_later_reference_time_wins_whichever_was_recorded_first() {
    let episodes = vec![episode(0, 1, 0), episode(0, 2, 0)];
    let c = case(episodes.clone(), states(&[(1, "later"), (0, "earlier")]));
    assert_eq!(read(&c, 2, 0), [(Name, "later")]);
    let c = case(episodes, states(&[(0, "earlier"), (1, "later")]));
    assert_eq!(read(&c, 2, 0), [(Name, "later")]);
}

#[test]
fn at_one_reference_time_the_later_recorded_time_wins() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 1, 0)],
        states(&[(0, "first"), (1, "second")]),
    );
    assert_eq!(read(&c, 2, 0), [(Name, "second")]);
}

#[test]
fn within_one_transaction_the_later_write_wins() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![Tx::Writes(vec![
            write(0, 0, None, None, &[(Name, Some("first"))]),
            write(0, 0, None, None, &[(Name, Some("second"))]),
        ])],
    );
    assert_eq!(read(&c, 1, 0), [(Name, "second")]);
}

/// Only one write can state a property twice, and its two Contributions have
/// one merge key. The model takes the first, as its callers rely on a read
/// being a function of the case.
#[test]
fn of_two_statements_with_one_merge_key_the_first_wins() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![Tx::Writes(vec![write(
            0,
            0,
            None,
            None,
            &[(Name, Some("first")), (Name, Some("second"))],
        )])],
    );
    assert_eq!(read(&c, 1, 0), [(Name, "first")]);
}

#[test]
fn authority_ranks_first_under_ranked_merge_and_not_at_all_without_it() {
    let c = case(
        vec![episode(0, 1, 2), episode(0, 2, 1)],
        states(&[(0, "authoritative"), (1, "recent")]),
    );
    assert_eq!(read(&c, 2, 0), [(Name, "recent")]);
    let ranked = Case { ranked: true, ..c };
    assert_eq!(read(&ranked, 2, 0), [(Name, "authoritative")]);
}

#[test]
fn a_null_ends_the_property_it_states_and_no_other() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(
                0,
                0,
                None,
                None,
                &[(Name, Some("a")), (Aliases, Some("x"))],
            )]),
            Tx::Writes(vec![write(0, 1, Some(5), None, &[(Name, None)])]),
        ],
    );
    assert_eq!(read(&c, 2, 4), [(Name, "a"), (Aliases, "x")]);
    assert_eq!(read(&c, 2, 5), [(Aliases, "x")]);
}

#[test]
fn an_episode_retraction_drops_the_episodes_contributions_from_its_recorded_time_on() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, None, None, &[(Name, Some("kept"))])]),
            Tx::Writes(vec![write(0, 1, None, None, &[(Name, Some("retracted"))])]),
            Tx::RetractEpisode(1),
        ],
    );
    assert_eq!(elaborate(&c).0, [true, true, true]);
    assert_eq!(read(&c, 2, 0), [(Name, "retracted")]);
    assert_eq!(read(&c, 3, 0), [(Name, "kept")]);
}

/// ADR-0028: a retracted Episode takes no new Contribution, and the Store
/// refuses the whole batch.
#[test]
fn a_batch_that_cites_a_retracted_episode_is_refused_whole() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::RetractEpisode(1),
            Tx::Writes(vec![
                write(0, 0, None, None, &[(Name, Some("a"))]),
                write(1, 1, None, None, &[(Name, Some("b"))]),
            ]),
            // A second Episode Retraction is accepted and changes nothing.
            Tx::RetractEpisode(1),
        ],
    );
    assert_eq!(elaborate(&c).0, [true, false, true]);
    // Neither write of the batch is read, Episode 0's included.
    for k in [2, 3] {
        for node in [0, 1] {
            assert_eq!(read_at(&c, &stored(&c), &Erased::default(), k, node, 0), []);
        }
    }
}

/// Episode 0 states "a" on days [1, 10) and Episode 1 states "a" on [10, 20),
/// so one Version holds "a" on [1, 20). Then Episode 2 ends it at day `at`.
fn ended_at(at: Day) -> Case {
    case(
        vec![episode(0, 1, 0); 3],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(10), &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 1, Some(10), Some(20), &[(Name, Some("a"))])]),
            Tx::EndValidity {
                node: 0,
                episode: 2,
                at,
            },
        ],
    )
}

#[test]
fn an_end_of_validity_ends_the_version_that_holds_across_its_day() {
    let c = ended_at(5);
    assert_eq!(elaborate(&c).0, [true, true, true]);
    assert_eq!(read(&c, 3, 4), [(Name, "a")]);
    // The Version runs past day 10, where one Contribution takes over from
    // another, to day 20, where the value changes.
    assert_eq!(read(&c, 3, 5), []);
    assert_eq!(read(&c, 3, 10), []);
    assert_eq!(read(&c, 3, 19), []);
}

/// The End of validity's nulls run from its day to day 20, where the Version
/// it ends stops. A later write of a lower Reference time loses to them on
/// their days and holds from day 20, and a later Version, from day 30, is
/// left alone.
#[test]
fn an_end_of_validity_stores_nulls_to_the_end_of_the_version_and_no_further() {
    let mut c = ended_at(5);
    c.episodes.push(episode(0, 0, 0));
    c.sequence.insert(
        2,
        Tx::Writes(vec![write(0, 0, Some(30), None, &[(Name, Some("b"))])]),
    );
    c.sequence.push(Tx::Writes(vec![write(
        0,
        3,
        Some(15),
        Some(25),
        &[(Name, Some("c"))],
    )]));
    assert_eq!(elaborate(&c).0, [true, true, true, true, true]);
    assert_eq!(read(&c, 5, 4), [(Name, "a")]);
    assert_eq!(read(&c, 5, 5), []);
    assert_eq!(read(&c, 5, 19), []);
    assert_eq!(read(&c, 5, 20), [(Name, "c")]);
    assert_eq!(read(&c, 5, 30), [(Name, "b")]);
}

#[test]
fn an_end_of_validity_of_a_version_with_no_end_has_none() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), None, &[(Name, Some("a"))])]),
            Tx::EndValidity {
                node: 0,
                episode: 0,
                at: 5,
            },
        ],
    );
    assert_eq!(read(&c, 2, 4), [(Name, "a")]);
    assert_eq!(read(&c, 2, 1_000), []);
}

/// Refused: no Version at the day, one that starts there, and an Episode
/// already retracted.
#[test]
fn an_end_of_validity_needs_a_version_that_holds_across_its_day_and_a_live_episode() {
    for at in [0, 1, 20, 25] {
        assert_eq!(elaborate(&ended_at(at)).0, [true, true, false], "day {at}");
    }
    for at in [2, 10, 19] {
        assert_eq!(elaborate(&ended_at(at)).0, [true, true, true], "day {at}");
    }
    let mut c = ended_at(5);
    c.sequence.insert(2, Tx::RetractEpisode(2));
    assert_eq!(elaborate(&c).0, [true, true, true, false]);
}

/// ADR-0007: with ranked merge on, Authority ranks an End of validity as it
/// ranks values.
#[test]
fn a_lower_authority_end_of_validity_is_held_and_does_not_end_the_value() {
    let c = Case {
        ranked: true,
        ..case(
            vec![episode(0, 1, 2), episode(0, 2, 1)],
            vec![
                Tx::Writes(vec![write(0, 0, Some(1), None, &[(Name, Some("a"))])]),
                Tx::EndValidity {
                    node: 0,
                    episode: 1,
                    at: 5,
                },
            ],
        )
    };
    assert_eq!(elaborate(&c).0, [true, true]);
    assert_eq!(read(&c, 2, 5), [(Name, "a")]);
}

/// Scope 0 holds Nodes 0 and 1 and Episodes 0 and 1, and Scope 1 holds Node 2
/// and Episode 2. Node 0 is stated by Episodes 0 and 1. The first Episode of a
/// Scope wrote its Edges.
fn two_scopes() -> Case {
    let edge = |scope, source, target| EdgeAt {
        scope,
        source,
        target,
    };
    Case {
        ranked: false,
        episodes: vec![episode(0, 1, 0), episode(0, 2, 0), episode(1, 1, 0)],
        node_scopes: vec![0, 0, 1],
        edges: vec![edge(0, 0, 2), edge(1, 2, 1), edge(0, 0, 1)],
        sequence: vec![Tx::Writes(vec![
            write(0, 0, None, None, &[(Name, Some("older"))]),
            write(0, 1, None, None, &[(Name, Some("newer"))]),
            write(1, 0, None, None, &[(Name, Some("one"))]),
            write(2, 2, None, None, &[(Name, Some("two"))]),
        ])],
    }
}

/// The names of the three Nodes of [`two_scopes`] under `erasures`, and which
/// of its Edges remain.
fn after(erasures: &[Erasure]) -> ([Option<&'static str>; 3], Vec<bool>) {
    let c = two_scopes();
    let er = erasures
        .iter()
        .fold(Erased::default(), |er, &e| er.erase(e));
    let names = [0, 1, 2].map(|n| {
        let read = read_at(&c, &stored(&c), &er, 1, n, 0);
        read.first().map(|&(_, v)| v)
    });
    (names, (0..4).map(|i| edge_remains(&c, &er, i)).collect())
}

#[test]
fn before_any_erasure_every_edge_remains_and_there_is_no_other() {
    let (names, edges) = after(&[]);
    assert_eq!(names, [Some("newer"), Some("one"), Some("two")]);
    assert_eq!(edges, [true, true, true, false]);
}

#[test]
fn erasing_an_episode_merges_again_from_what_remains() {
    let (names, edges) = after(&[Erasure::Episode(1)]);
    assert_eq!(names, [Some("older"), Some("one"), Some("two")]);
    assert_eq!(edges, [true, true, true, false]);
    // Episode 0 wrote the Edges of Scope 0.
    let (names, edges) = after(&[Erasure::Episode(0)]);
    assert_eq!(names, [Some("newer"), None, Some("two")]);
    assert_eq!(edges, [false, true, false, false]);
}

#[test]
fn erasing_a_node_erases_its_reads_and_the_edges_at_it() {
    let (names, edges) = after(&[Erasure::Node(2)]);
    assert_eq!(names, [Some("newer"), Some("one"), None]);
    assert_eq!(edges, [false, false, true, false]);
}

#[test]
fn erasing_an_edge_leaves_its_nodes() {
    let (names, edges) = after(&[Erasure::Edge(1)]);
    assert_eq!(names, [Some("newer"), Some("one"), Some("two")]);
    assert_eq!(edges, [true, false, true, false]);
}

#[test]
fn erasing_a_scope_erases_its_nodes_episodes_and_edges() {
    let (names, edges) = after(&[Erasure::Scope(1)]);
    assert_eq!(names, [Some("newer"), Some("one"), None]);
    assert_eq!(edges, [false, false, true, false]);
    let (names, edges) = after(&[Erasure::Scope(0)]);
    assert_eq!(names, [None, None, Some("two")]);
    assert_eq!(edges, [false, false, false, false]);
}

#[test]
fn a_run_gives_every_read_before_the_first_erasure_and_after_each() {
    let c = Case {
        node_scopes: vec![0],
        edges: vec![EdgeAt {
            scope: 0,
            source: 0,
            target: 0,
        }],
        ..case(
            vec![episode(0, 1, 0)],
            vec![
                Tx::Writes(vec![write(0, 0, Some(1), None, &[(Name, Some("a"))])]),
                Tx::EndValidity {
                    node: 0,
                    episode: 0,
                    at: 2,
                },
            ],
        )
    };
    // `reads[k - 1][node][day]`, days 0 to 2.
    let step = |edge: bool, after_one: [&[(Property, &'static str)]; 3], after_two: [_; 3]| Step {
        edges: vec![edge],
        reads: [after_one, after_two]
            .map(|days| vec![days.map(<[_]>::to_vec).to_vec()])
            .to_vec(),
    };
    let a: &[(Property, &'static str)] = &[(Name, "a")];
    assert_eq!(
        run(&c, &[Erasure::Episode(0), Erasure::Node(0)], 2),
        Outcome {
            accepted: vec![true, true],
            steps: vec![
                step(true, [&[], a, a], [&[], a, &[]]),
                step(false, [&[], &[], &[]], [&[], &[], &[]]),
                step(false, [&[], &[], &[]], [&[], &[], &[]]),
            ],
        }
    );
}

/// As if it never existed, an Episode's writes keep their place with nothing
/// stated and its other transactions become empty batches, so write order and
/// Recorded times stay aligned.
#[test]
fn a_case_without_an_episode_keeps_each_transaction_and_write_in_its_place() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![
                write(0, 1, None, None, &[(Name, Some("gone"))]),
                write(0, 0, None, None, &[(Name, Some("a"))]),
            ]),
            Tx::EndValidity {
                node: 0,
                episode: 1,
                at: 2,
            },
            Tx::EndValidity {
                node: 0,
                episode: 0,
                at: 8,
            },
            Tx::RetractEpisode(1),
            Tx::RetractEpisode(0),
        ],
    );
    let without = c.without_episode(1);
    assert_eq!(
        without.sequence,
        [
            Tx::Writes(vec![
                write(0, 1, None, None, &[]),
                write(0, 0, None, None, &[(Name, Some("a"))]),
            ]),
            Tx::Writes(vec![]),
            Tx::EndValidity {
                node: 0,
                episode: 0,
                at: 8,
            },
            Tx::Writes(vec![]),
            Tx::RetractEpisode(0),
        ]
    );
}

// The counter-examples to the naive forms of "Episode Retraction reads as if
// the Episode never existed". Each shows why T1b (`tests/properties.rs`) has
// one of its hypotheses. In each, the Retraction reads as an Erasure of the
// Episode does (T1), and not as the sequence without the Episode.

/// Why T1b asks that no other Episode ended a Version of a Node the Episode
/// contributed to. Episodes 0 and 1 hold one Version together, Episode 2 ends
/// it at day 5, and then Episode 0 is retracted. Without Episode 0 no Version
/// holds across day 5, so the Store would refuse that End of validity.
#[test]
fn without_the_episode_another_episodes_end_of_validity_is_refused() {
    let mut c = ended_at(5);
    c.sequence.push(Tx::RetractEpisode(0));
    assert_eq!(read(&c, 4, 12), []);
    let erased = Erased::default().erase_episode(0);
    assert_eq!(read_at(&c, &stored(&c), &erased, 4, 0, 12), []);

    let without = c.without_episode(0);
    assert_eq!(elaborate(&without).0, [true, true, false, true]);
    assert_eq!(read(&without, 4, 12), [(Name, "a")]);
}

/// Why T1b asks that no later batch cite the Episode. The Store refuses that
/// batch whole (ADR-0028), the other writes in it too, and without the
/// Episode it accepts it.
#[test]
fn without_the_episode_a_batch_that_cites_it_after_its_retraction_is_accepted() {
    let c = case(
        vec![episode(0, 3, 0), episode(0, 3, 0)],
        vec![
            Tx::RetractEpisode(0),
            Tx::Writes(vec![
                write(0, 0, None, None, &[(Aliases, None)]),
                write(1, 1, None, Some(4), &[(Name, Some("a"))]),
            ]),
        ],
    );
    let node_1 = |c: &Case, er: &Erased| read_at(c, &stored(c), er, 2, 1, 0);
    assert_eq!(elaborate(&c).0, [true, false]);
    assert_eq!(node_1(&c, &Erased::default()), []);
    assert_eq!(node_1(&c, &Erased::default().erase_episode(0)), []);

    let without = c.without_episode(0);
    assert_eq!(elaborate(&without).0, [true, true]);
    assert_eq!(node_1(&without, &Erased::default()), [(Name, "a")]);
}

/// Why T1b's hypothesis on Ends of validity also covers one that the Store
/// accepts either way. Episode 0 ends the Version at day 4, so Episode 1's
/// End of validity at day 3 is stored with the end 4. It keeps that end once
/// Episode 0 is retracted. Without Episode 0 its end would be 5.
#[test]
fn another_episodes_end_of_validity_keeps_the_end_it_was_stored_with() {
    let c = case(
        vec![episode(0, 3, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(
                0,
                1,
                Some(2),
                Some(5),
                &[(Name, Some("b")), (Aliases, Some("y"))],
            )]),
            Tx::EndValidity {
                node: 0,
                episode: 0,
                at: 4,
            },
            Tx::EndValidity {
                node: 0,
                episode: 1,
                at: 3,
            },
            Tx::RetractEpisode(0),
        ],
    );
    assert_eq!(read(&c, 4, 3), []);
    assert_eq!(read(&c, 4, 4), [(Name, "b"), (Aliases, "y")]);
    let erased = Erased::default().erase_episode(0);
    assert_eq!(
        read_at(&c, &stored(&c), &erased, 4, 0, 4),
        [(Name, "b"), (Aliases, "y")]
    );

    let without = c.without_episode(0);
    assert_eq!(elaborate(&without).0, [true, true, true, true]);
    assert_eq!(read(&without, 4, 4), []);
}
