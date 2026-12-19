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
        rule: Rule::LatestWins,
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
    let ranked = Case {
        rule: Rule::Ranked,
        ..c
    };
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
        rule: Rule::Ranked,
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
        rule: Rule::LatestWins,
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

// ---------------------------------------------------------------------------
// Rule changes and bound statements (ADR-0055).

fn state_end(episode: usize, day: Day, at: Day) -> Tx {
    Tx::StateBound {
        node: 0,
        episode,
        day,
        side: Side::To,
        at,
    }
}

/// ADR-0055: for each property at each day the rule of the latest recorded
/// Contribution in effect there chooses. A rule change reaches a day only once
/// something new is stated there.
#[test]
fn a_rule_change_reaches_a_day_only_once_something_new_is_stated_there() {
    // Episode 0 has the higher Authority and Episode 1 the later Reference
    // time. Both state the name over days 0 to 10 under latest-wins, so
    // Episode 1's value holds.
    let c = case(
        vec![episode(0, 1, 5), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(
                0,
                0,
                Some(0),
                Some(10),
                &[(Name, Some("high"))],
            )]),
            Tx::Writes(vec![write(
                0,
                1,
                Some(0),
                Some(10),
                &[(Name, Some("late"))],
            )]),
            Tx::SetRule(Rule::Ranked),
            // Under ranked merge, Episode 1 again over days 5 to 10.
            Tx::Writes(vec![write(
                0,
                1,
                Some(5),
                Some(10),
                &[(Name, Some("late"))],
            )]),
            // And Aliases over days 0 to 5, another property.
            Tx::Writes(vec![write(0, 1, Some(0), Some(5), &[(Aliases, Some("x"))])]),
        ],
    );
    assert_eq!(read(&c, 3, 2), [(Name, "late")]);
    // Where something new was stated about the name, ranked merge chooses.
    assert_eq!(read(&c, 5, 7), [(Name, "high")]);
    // Elsewhere the name keeps the value latest-wins chose.
    assert_eq!(read(&c, 5, 2), [(Name, "late"), (Aliases, "x")]);
}

/// Three statements of one Version's end. The first two record latest-wins,
/// so the later, of lower Authority, is taken. The third records ranked merge
/// and is held, since its Episode's Authority is below the Contribution's. A
/// held statement does not choose the rule that orders the others: the
/// second statement's latest-wins still does, and its end stays.
#[test]
fn a_held_statement_does_not_choose_the_rule_that_orders_the_others() {
    let c = case(
        vec![
            episode(0, 1, 5),
            episode(0, 2, 3),
            episode(0, 3, 1),
            episode(0, 4, 0),
        ],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(20), &[(Name, Some("a"))])]),
            state_end(1, 5, 10),
            state_end(2, 5, 12),
            Tx::SetRule(Rule::Ranked),
            state_end(3, 5, 15),
        ],
    );
    assert_eq!(elaborate(&c).0, [true; 5]);
    let s = stored(&c);
    assert_eq!(s.bounds.len(), 3);
    assert_eq!(s.bounds[2].rule, Rule::Ranked);
    assert_eq!(read(&c, 5, 11), [(Name, "a")]);
    assert_eq!(read(&c, 5, 12), []);
    // Had the held statement chosen ranked merge, Episode 1's end at 10, of
    // the higher Authority, would be taken and day 11 would read nothing.
}

/// Accepted on purpose (ADR-0055): a statement under ranked merge can make an
/// older statement of higher Authority win over a later one that latest-wins
/// took.
#[test]
fn a_ranked_statement_brings_back_an_older_statement_of_higher_authority() {
    let c = case(
        vec![
            episode(0, 1, 2),
            episode(0, 2, 6),
            episode(0, 3, 2),
            episode(0, 4, 3),
        ],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(20), &[(Name, Some("a"))])]),
            state_end(1, 5, 10),
            state_end(2, 5, 12),
            Tx::SetRule(Rule::Ranked),
        ],
    );
    assert_eq!(read(&c, 4, 11), [(Name, "a")]);
    let mut later = c.clone();
    later.sequence.push(state_end(3, 5, 14));
    assert_eq!(elaborate(&later).0, [true; 5]);
    // Episode 3's statement is not held (3 against 2), and ranks Episode 1's
    // end at 10 first.
    assert_eq!(read(&later, 5, 9), [(Name, "a")]);
    assert_eq!(read(&later, 5, 10), []);
}

/// The statements one call stores form a group, which records one rule and
/// moves the Contributions it names together or not at all (ADR-0008,
/// #182). Two Contributions meet at day 10. A group recorded under ranked
/// merge is held whole by the first Contribution's higher Authority, though
/// the second's alone would not hold it. It stays held once the Kind turns
/// latest-wins again, and a later group recorded under latest-wins moves
/// both.
#[test]
fn a_statement_group_moves_together_under_the_rule_it_recorded() {
    let c = case(
        vec![episode(0, 1, 2), episode(0, 2, 0), episode(0, 3, 1)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(10), &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 1, Some(10), Some(20), &[(Name, Some("b"))])]),
            Tx::SetRule(Rule::Ranked),
            state_end(2, 5, 8),
            Tx::SetRule(Rule::LatestWins),
            state_end(2, 5, 8),
        ],
    );
    assert_eq!(elaborate(&c).0, [true; 6]);
    let s = stored(&c);
    let sides: Vec<(usize, Side, usize)> = s
        .bounds
        .iter()
        .map(|b| (b.contribution, b.side, b.tx))
        .collect();
    assert_eq!(
        sides,
        [
            (0, Side::To, 3),
            (1, Side::From, 3),
            (0, Side::To, 5),
            (1, Side::From, 5)
        ]
    );
    // The ranked group is held: neither bound moves.
    assert_eq!(read(&c, 4, 9), [(Name, "a")]);
    assert_eq!(read(&c, 5, 9), [(Name, "a")]);
    // The latest-wins group moves both.
    assert_eq!(read(&c, 6, 7), [(Name, "a")]);
    assert_eq!(read(&c, 6, 8), [(Name, "b")]);
    assert_eq!(read(&c, 6, 9), [(Name, "b")]);
}

/// What a statement of a bound stores, and what the Store refuses.
#[test]
fn a_statement_of_a_bound_is_refused_where_it_would_leave_a_valid_time_empty() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(10), &[(Name, Some("a"))])]),
            // The start the Version has: unchanged, nothing stored.
            Tx::StateBound {
                node: 0,
                episode: 1,
                day: 5,
                side: Side::From,
                at: 1,
            },
            // An end before the start.
            state_end(1, 5, 1),
            // No Version holds at day 15.
            state_end(1, 15, 18),
            Tx::RetractEpisode(1),
            // A retracted Episode.
            state_end(1, 5, 8),
        ],
    );
    assert_eq!(elaborate(&c).0, [true, true, false, false, true, false]);
    assert!(stored(&c).bounds.is_empty());
}

/// A statement of a Version's end moves its neighbour's start too, so it is
/// refused where that would leave the neighbour empty, though the Version
/// itself would not be.
#[test]
fn a_statement_of_a_bound_is_refused_where_it_would_leave_the_neighbour_empty() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0), episode(0, 3, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(5), &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 1, Some(5), Some(7), &[(Name, Some("b"))])]),
            // The end of [1, 5) at 8 would move b's start past its end.
            state_end(2, 3, 8),
        ],
    );
    assert_eq!(elaborate(&c).0, [true, true, false]);
    assert!(stored(&c).bounds.is_empty());
    assert_eq!(read(&c, 3, 6), [(Name, "b")]);
}

/// The unknown start and the open end are different bounds: stating the
/// start of a Version that has both moves its start and leaves its end open.
#[test]
fn a_statement_of_an_unknown_start_leaves_an_open_end_open() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, None, None, &[(Name, Some("a"))])]),
            Tx::StateBound {
                node: 0,
                episode: 1,
                day: 5,
                side: Side::From,
                at: 3,
            },
        ],
    );
    assert_eq!(elaborate(&c).0, [true, true]);
    assert_eq!(stored(&c).bounds.len(), 1);
    assert!(read(&c, 2, 2).is_empty());
    assert_eq!(read(&c, 2, 3), [(Name, "a")]);
    assert_eq!(read(&c, 2, 100), [(Name, "a")]);
}

/// The Versions of Node 0 over `window` after `k` transactions, nothing
/// erased.
fn versions(c: &Case, k: usize, window: std::ops::Range<Day>) -> Vec<Run> {
    runs(c, &stored(c), &Erased::default(), k, 0, window)
}

/// A Version over `[start, stop)` with `values`, citing each property's
/// Episodes.
fn run_of(
    start: Day,
    stop: Day,
    values: &[(Property, &'static str)],
    cites: &[(Property, usize)],
) -> Run {
    Run {
        start,
        stop,
        values: values.to_vec(),
        citations: cites.iter().copied().collect(),
    }
}

#[test]
fn days_in_a_row_with_equal_values_share_a_version_whichever_episodes_give_them() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(2), Some(5), &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 1, Some(5), Some(8), &[(Name, Some("a"))])]),
        ],
    );
    assert_eq!(
        versions(&c, 2, 0..10),
        [run_of(2, 8, &[(Name, "a")], &[(Name, 0), (Name, 1)])]
    );
}

#[test]
fn a_version_ends_where_a_value_changes_and_a_day_with_none_is_in_no_version() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(3), &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 0, Some(3), Some(4), &[(Name, Some("b"))])]),
            Tx::Writes(vec![write(0, 0, Some(6), Some(8), &[(Name, Some("b"))])]),
        ],
    );
    let by_name = [(Name, 0)];
    assert_eq!(
        versions(&c, 3, 0..10),
        [
            run_of(1, 3, &[(Name, "a")], &by_name),
            run_of(3, 4, &[(Name, "b")], &by_name),
            run_of(6, 8, &[(Name, "b")], &by_name),
        ]
    );
}

/// A property that only one side states still ends the Version there.
#[test]
fn a_version_ends_where_a_property_starts_to_hold() {
    let c = case(
        vec![episode(0, 1, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, Some(1), Some(6), &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 0, Some(3), Some(6), &[(Aliases, Some("x"))])]),
        ],
    );
    assert_eq!(
        versions(&c, 2, 0..10),
        [
            run_of(1, 3, &[(Name, "a")], &[(Name, 0)]),
            run_of(
                3,
                6,
                &[(Name, "a"), (Aliases, "x")],
                &[(Name, 0), (Aliases, 0)]
            ),
        ]
    );
}

#[test]
fn the_versions_cover_the_days_of_the_window_given_and_no_others() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, None, None, &[(Name, Some("a"))])]),
            // Outside the window below, so it is not cited there.
            Tx::Writes(vec![write(0, 1, Some(7), Some(9), &[(Name, Some("a"))])]),
        ],
    );
    assert_eq!(
        versions(&c, 2, 2..7),
        [run_of(2, 7, &[(Name, "a")], &[(Name, 0)])]
    );
}

/// A Version cites every Episode that states its value on one of its days,
/// the winner or not, and none that states another value.
#[test]
fn a_version_cites_each_episode_that_states_its_value_and_no_other() {
    let c = case(
        vec![episode(0, 1, 0), episode(0, 2, 0), episode(0, 3, 0)],
        vec![
            Tx::Writes(vec![write(0, 0, None, None, &[(Name, Some("a"))])]),
            Tx::Writes(vec![write(0, 1, None, None, &[(Name, Some("b"))])]),
            Tx::Writes(vec![write(0, 2, Some(3), Some(5), &[(Name, Some("a"))])]),
        ],
    );
    assert_eq!(
        versions(&c, 3, 0..7),
        [
            run_of(0, 3, &[(Name, "b")], &[(Name, 1)]),
            run_of(3, 5, &[(Name, "a")], &[(Name, 0), (Name, 2)]),
            run_of(5, 7, &[(Name, "b")], &[(Name, 1)]),
        ]
    );
}
