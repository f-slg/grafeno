//! Entity resolution by declared rules: strong keys decide, fields score
//! with their measures and weights, neighbors add evidence, every decision
//! comes with its fields, and indexes keep the comparisons few.

use grafeno::textsim::Measure;
use grafeno::{
    Decision, FieldRule, Grafeno, IndexDef, Level, MatchRule, MatchTraining, Model, NewEdge,
    NewNode, NodeId, Probe, Props,
};
use serde_json::json;

const NS: &str = "people";

fn field(key: &str, measure: Measure, weight: f64) -> FieldRule {
    FieldRule {
        weight,
        ..FieldRule::new(key, measure)
    }
}

fn rule() -> MatchRule {
    MatchRule {
        strong_keys: vec!["email".into()],
        ..MatchRule::new(
            "Person",
            vec![
                field("name", Measure::JaroWinkler, 2.0),
                field("born_on", Measure::Date { days: 365.0 }, 1.0),
                field("city", Measure::Exact, 0.5),
            ],
        )
    }
}

fn props(value: serde_json::Value) -> Props {
    value.as_object().unwrap().clone().into_iter().collect()
}

fn people(db: &Grafeno) -> Vec<NodeId> {
    db.write(|tx| {
        let mut ids = Vec::new();
        for (name, born, city, email) in [
            ("John Smith", "1980-03-12", "Lima", Some("john@a.com")),
            ("Jane Smith", "1982-07-01", "Lima", None),
            ("María José García", "1975-11-30", "Quito", None),
            ("Pedro López", "1990-01-05", "Cusco", None),
            ("Johan Smit", "1961-09-09", "Oslo", None),
        ] {
            let mut node = NewNode::new("Person")
                .prop("name", name)
                .prop("born_on", born)
                .prop("city", city);
            if let Some(email) = email {
                node = node.prop("email", email);
            }
            ids.push(tx.create_node(NS, node)?);
        }
        Ok(ids)
    })
    .unwrap()
}

#[test]
fn records_match_by_rule_with_reasons() {
    let db = Grafeno::in_memory().unwrap();
    let ids = people(&db);
    db.write(|tx| {
        tx.create_index(NS, IndexDef::fuzzy("Person", "name"))?;
        tx.set_match_rule(NS, &rule())
    })
    .unwrap();
    let read = db.begin_read().unwrap();
    assert_eq!(read.match_rules(NS).unwrap(), vec![rule()]);

    // A typo in the name, the same birth date and city: the same person.
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "name": "Jon Smyth", "born_on": "1980-03-12", "city": "lima" })),
        neighbors: Vec::new(),
    };
    let found = read.find_matches(NS, &probe, None, 3, None).unwrap();
    assert_eq!(found[0].node, ids[0]);
    assert_eq!(found[0].decision, Decision::Same, "{:#?}", found[0]);
    let keys: Vec<&str> = found[0].fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["name", "born_on", "city"], "every field explained");
    assert!(found[0].fields[0].similarity > 0.85 && found[0].fields[0].similarity < 1.0);
    assert_eq!(found[0].fields[1].similarity, 1.0);
    // A namesake born elsewhere and decades before is not.
    let johan = found.iter().find(|m| m.node == ids[4]);
    assert!(
        johan.is_none_or(|m| m.decision == Decision::Different),
        "{johan:#?}"
    );

    // Day and month swapped, the name alone: to review, not the same.
    let probe = Probe {
        props: props(json!({ "name": "John Smith", "born_on": "1980-12-03", "city": "Arequipa" })),
        ..probe
    };
    let found = read.find_matches(NS, &probe, None, 1, None).unwrap();
    assert_eq!(
        (found[0].node, found[0].decision),
        (ids[0], Decision::Review),
        "{:#?}",
        found[0]
    );

    // A strong key decides either way.
    let by_email = Probe {
        props: props(json!({ "name": "J. S.", "email": " JOHN@a.com " })),
        ..probe.clone()
    };
    let found = read.find_matches(NS, &by_email, None, 5, None).unwrap();
    let john = found.iter().find(|m| m.node == ids[0]).unwrap();
    assert_eq!(
        (john.decision, john.decided_by.as_deref()),
        (Decision::Same, Some("email"))
    );
    let other_email = Probe {
        props: props(json!({ "name": "John Smith", "born_on": "1980-03-12", "email": "js@b.org" })),
        ..probe
    };
    let found = read.find_matches(NS, &other_email, None, 5, None).unwrap();
    let john = found.iter().find(|m| m.node == ids[0]).unwrap();
    assert_eq!(
        john.decision,
        Decision::Different,
        "a namesake with another email"
    );
}

#[test]
fn without_indexes_the_label_is_scanned_and_neighbors_add_evidence() {
    let db = Grafeno::in_memory().unwrap();
    let (a, b, acme) = db
        .write(|tx| {
            let acme = tx.create_node(NS, NewNode::new("Company").prop("name", "Acme"))?;
            let a = tx.create_node(NS, NewNode::new("Person").prop("name", "J. Pérez"))?;
            let b = tx.create_node(NS, NewNode::new("Person").prop("name", "J. Pérez"))?;
            let globex = tx.create_node(NS, NewNode::new("Company").prop("name", "Globex"))?;
            tx.create_edge(NS, NewEdge::new(a, "works_at", acme))?;
            tx.create_edge(NS, NewEdge::new(b, "works_at", globex))?;
            // Nothing known about this one's links: the name alone.
            tx.create_node(NS, NewNode::new("Person").prop("name", "J. Perez"))?;
            Ok((a, b, acme))
        })
        .unwrap();
    let rule = MatchRule {
        neighbors: 1.0,
        review: 0.5,
        ..MatchRule::new("Person", vec![field("name", Measure::Exact, 1.0)])
    };
    let read = db.begin_read().unwrap();
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "name": "j perez" })),
        neighbors: vec![acme],
    };
    let found = read.find_matches(NS, &probe, Some(&rule), 5, None).unwrap();
    assert_eq!(found.len(), 3, "no index: the label is compared whole");
    let of = |id| found.iter().find(|m| m.node == id).unwrap();
    assert_eq!(
        (of(a).score, of(a).neighbors),
        (1.0, Some(1.0)),
        "the same company"
    );
    assert_eq!(of(a).decision, Decision::Same);
    // Another company: the name agrees, the graph does not.
    assert_eq!((of(b).score, of(b).neighbors), (0.5, Some(0.0)));
    assert_eq!(of(b).decision, Decision::Review);
    // No links known: the graph says nothing.
    let unknown = found.iter().find(|m| m.node != a && m.node != b).unwrap();
    assert_eq!((unknown.score, unknown.neighbors), (1.0, None));
}

#[test]
fn pairs_for_deduplication_and_rules_are_checked() {
    let db = Grafeno::in_memory().unwrap();
    let ids = people(&db);
    db.write(|tx| {
        tx.create_node(
            NS,
            NewNode::new("Person")
                .prop("name", "Jhon Smith")
                .prop("born_on", "1980-03-12")
                .prop("city", "Lima"),
        )?;
        tx.create_index(NS, IndexDef::fuzzy("Person", "name"))?;
        tx.set_match_rule(NS, &rule())
    })
    .unwrap();
    let read = db.begin_read().unwrap();
    let pairs = read.match_pairs(NS, "Person", 10).unwrap();
    assert_eq!(pairs.len(), 1, "{pairs:#?}");
    let (other, found) = &pairs[0];
    assert!(*other == ids[0] || found.node == ids[0]);
    assert_eq!(found.decision, Decision::Same);
    drop(read);

    // Marked distinct: no longer proposed.
    let jhon = db
        .begin_read()
        .unwrap()
        .find_by_name(NS, "Jhon Smith")
        .unwrap()[0];
    db.write(|tx| {
        tx.create_edge(NS, NewEdge::new(ids[0], "distinct_from", jhon))
            .map(|_| ())
    })
    .unwrap();
    assert!(
        db.begin_read()
            .unwrap()
            .match_pairs(NS, "Person", 10)
            .unwrap()
            .is_empty()
    );

    // Bad rules are refused; rules go with their namespace.
    let bad = MatchRule {
        review: 0.95,
        ..rule()
    };
    assert!(db.write(|tx| tx.set_match_rule(NS, &bad)).is_err());
    let empty = MatchRule {
        fields: Vec::new(),
        strong_keys: Vec::new(),
        ..rule()
    };
    assert!(db.write(|tx| tx.set_match_rule(NS, &empty)).is_err());
    assert!(db.write(|tx| tx.delete_match_rule(NS, "Person")).unwrap());
    db.write(|tx| tx.set_match_rule(NS, &rule())).unwrap();
    db.write(|tx| tx.drop_namespace(NS).map(|_| ())).unwrap();
    assert!(db.begin_read().unwrap().match_rules(NS).unwrap().is_empty());
}

fn fs_rule() -> MatchRule {
    MatchRule {
        model: Model::FellegiSunter,
        same: 0.95,
        review: 0.5,
        ..MatchRule::new(
            "Person",
            vec![
                field("name", Measure::JaroWinkler, 1.0),
                field("born_on", Measure::Date { days: 365.0 }, 1.0),
                field("city", Measure::Exact, 1.0),
            ],
        )
    }
}

/// Fellegi-Sunter: each field agrees, partly agrees or disagrees, adds
/// its bits, and the bits with the prior make the probability.
#[test]
fn fellegi_sunter_sums_the_evidence_of_each_field() {
    let db = Grafeno::in_memory().unwrap();
    let ids = people(&db);
    db.write(|tx| {
        tx.create_index(NS, IndexDef::fuzzy("Person", "name"))?;
        tx.set_match_rule(NS, &fs_rule())
    })
    .unwrap();
    let read = db.begin_read().unwrap();
    assert_eq!(read.match_rules(NS).unwrap(), vec![fs_rule()]);
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "name": "Jon Smyth", "born_on": "1980-03-12", "city": "Lima" })),
        neighbors: Vec::new(),
    };
    let found = read.find_matches(NS, &probe, None, 5, None).unwrap();
    let best = &found[0];
    assert_eq!(
        (best.node, best.decision),
        (ids[0], Decision::Same),
        "{best:#?}"
    );
    // Five nodes: the prior is 1 in 5, two bits against; the date and
    // the city agree (log2(0.9 / 0.01) each), the name partly agrees.
    let bits = best.bits.unwrap();
    let agree = (0.9f64 / 0.01).log2();
    let partial = (0.07f64 / 0.04).log2();
    assert!(
        (bits - ((0.25f64).log2() + 2.0 * agree + partial)).abs() < 1e-9,
        "{bits}"
    );
    assert!((best.score - 1.0 / (1.0 + (-bits).exp2())).abs() < 1e-12);
    let levels: Vec<_> = best.fields.iter().map(|f| f.level.unwrap()).collect();
    assert_eq!(levels, [Level::Partial, Level::Agree, Level::Agree]);
    // Jane: the city agrees and the name partly, the date not: far less
    // evidence, to review at most.
    let jane = found.iter().find(|m| m.node == ids[1]).unwrap();
    assert!(jane.bits.unwrap() < bits - 10.0, "{jane:#?}");
    assert_ne!(jane.decision, Decision::Same, "{jane:#?}");
    // A rule bias moves every match weight by its bits.
    let biased = MatchRule {
        bias: 3.0,
        ..fs_rule()
    };
    let moved = read
        .find_matches(NS, &probe, Some(&biased), 5, None)
        .unwrap();
    let jane_moved = moved.iter().find(|m| m.node == ids[1]).unwrap();
    assert!((jane_moved.bits.unwrap() - jane.bits.unwrap() - 3.0).abs() < 1e-9);
    // The weighted model gives no bits.
    let weighted = read
        .find_matches(NS, &probe, Some(&rule()), 1, None)
        .unwrap();
    assert!(weighted[0].bits.is_none() && weighted[0].fields[0].level.is_none());
}

/// A common value agreeing says less than a rare one.
#[test]
fn a_common_value_weighs_less_than_a_rare_one() {
    let db = Grafeno::in_memory().unwrap();
    db.write(|tx| {
        for i in 0..40 {
            let surname = if i < 30 { "Garcia" } else { "Zubizarreta" };
            tx.create_node(
                NS,
                NewNode::new("Person").prop("surname", surname).prop("n", i),
            )?;
        }
        tx.create_index(NS, IndexDef::new("Person", "surname"))
            .map(|_| ())
    })
    .unwrap();
    let rule = MatchRule {
        model: Model::FellegiSunter,
        ..MatchRule::new(
            "Person",
            vec![FieldRule {
                frequency: true,
                ..FieldRule::new("surname", Measure::Exact)
            }],
        )
    };
    let read = db.begin_read().unwrap();
    let bits_of = |surname: &str| {
        let probe = Probe {
            label: "Person".into(),
            props: props(json!({ "surname": surname })),
            neighbors: Vec::new(),
        };
        let found = read.find_matches(NS, &probe, Some(&rule), 1, None).unwrap();
        found[0].fields[0].bits.unwrap()
    };
    // 30 of 40 hold Garcia, 10 Zubizarreta: log2(0.9 / 0.75) and log2(0.9 / 0.25).
    assert!((bits_of("Garcia") - (0.9f64 / 0.75).log2()).abs() < 1e-9);
    assert!((bits_of("Zubizarreta") - (0.9f64 / 0.25).log2()).abs() < 1e-9);
}

/// Weights and biases per field: a field can weigh more than another, a
/// bias moves its similarity (weighted) or its bits (Fellegi-Sunter), and
/// one property can be compared by several measures.
#[test]
fn field_weights_and_biases() {
    let db = Grafeno::in_memory().unwrap();
    let id = db
        .write(|tx| {
            tx.create_node(
                NS,
                NewNode::new("Person")
                    .prop("name", "Maria")
                    .prop("surname", "Vasquez"),
            )
        })
        .unwrap();
    let read = db.begin_read().unwrap();
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "name": "Maria", "surname": "Bazquez" })),
        neighbors: Vec::new(),
    };
    let score_with = |rule: &MatchRule| {
        let found = read.find_matches(NS, &probe, Some(rule), 1, None).unwrap();
        assert_eq!(found[0].node, id);
        found[0].clone()
    };
    let even = score_with(&MatchRule::new(
        "Person",
        vec![
            field("name", Measure::Exact, 1.0),
            field("surname", Measure::Exact, 1.0),
        ],
    ));
    assert!((even.score - 0.5).abs() < 1e-12);
    // The name weighs three times the surname.
    let name_first = score_with(&MatchRule::new(
        "Person",
        vec![
            field("name", Measure::Exact, 3.0),
            field("surname", Measure::Exact, 1.0),
        ],
    ));
    assert!((name_first.score - 0.75).abs() < 1e-12);
    // The surname also by its Spanish sound (b and v sound alike), with
    // a bias that lowers what the sound alone can say.
    let by_sound = score_with(&MatchRule::new(
        "Person",
        vec![
            field("name", Measure::Exact, 1.0),
            field("surname", Measure::Exact, 1.0),
            FieldRule {
                bias: -0.25,
                ..FieldRule::new("surname", Measure::PhoneticEs)
            },
        ],
    ));
    assert!(
        (by_sound.score - (1.0 + 0.0 + 0.75) / 3.0).abs() < 1e-12,
        "{by_sound:#?}"
    );
    assert_eq!(by_sound.fields.len(), 3);
    // Fellegi-Sunter: a field's weight multiplies its bits, its bias adds.
    let fs = |weight: f64, bias: f64| MatchRule {
        model: Model::FellegiSunter,
        prior: Some(0.5),
        ..MatchRule::new(
            "Person",
            vec![FieldRule {
                weight,
                bias,
                ..FieldRule::new("name", Measure::Exact)
            }],
        )
    };
    let agree = (0.9f64 / 0.01).log2();
    assert!((score_with(&fs(1.0, 0.0)).bits.unwrap() - agree).abs() < 1e-9);
    assert!((score_with(&fs(2.0, 0.0)).bits.unwrap() - 2.0 * agree).abs() < 1e-9);
    assert!((score_with(&fs(1.0, -1.5)).bits.unwrap() - (agree - 1.5)).abs() < 1e-9);
    // Bad values are refused.
    let bad_m = MatchRule {
        fields: vec![FieldRule {
            m: Some([0.9, 0.1, 0.0]),
            ..FieldRule::new("name", Measure::Exact)
        }],
        ..fs(1.0, 0.0)
    };
    assert!(db.write(|tx| tx.set_match_rule(NS, &bad_m)).is_err());
    let bad_levels = MatchRule {
        fields: vec![FieldRule {
            agree: Some(0.5),
            partial: Some(0.8),
            ..FieldRule::new("name", Measure::Exact)
        }],
        ..fs(1.0, 0.0)
    };
    assert!(db.write(|tx| tx.set_match_rule(NS, &bad_levels)).is_err());
    let bad_prior = MatchRule {
        prior: Some(1.0),
        ..fs(1.0, 0.0)
    };
    assert!(db.write(|tx| tx.set_match_rule(NS, &bad_prior)).is_err());
}

/// Training finds u from random pairs and m from the pairs a search finds;
/// the trained rule tells duplicates from namesakes.
#[test]
fn training_learns_m_and_u_from_the_data() {
    let db = Grafeno::in_memory().unwrap();
    let names = [
        "Ana", "Luis", "Rosa", "Jorge", "Elena", "Pablo", "Carmen", "Diego", "Lucia", "Mateo",
    ];
    let surnames = [
        "Garcia", "Lopez", "Torres", "Ramirez", "Flores", "Vargas", "Castro", "Rojas", "Mendoza",
        "Quispe", "Huaman", "Salazar",
    ];
    let mut duplicates = Vec::new();
    db.write(|tx| {
        for i in 0..400usize {
            let name = format!("{} {}", names[i % 10], surnames[(i / 10) % 12]);
            // Birth dates spread at random.
            let h = (i as u64).wrapping_mul(2_654_435_761) % 1_000_003;
            let born = format!(
                "{}-{:02}-{:02}",
                1930 + h % 80,
                1 + (h / 80) % 12,
                1 + (h / 960) % 28
            );
            let city = ["Lima", "Quito", "Cusco", "Piura"][i % 4];
            let id = tx.create_node(
                NS,
                NewNode::new("Person")
                    .prop("name", name.as_str())
                    .prop("born_on", born.as_str())
                    .prop("city", city),
            )?;
            // One in ten has a second record with a typo.
            if i % 10 == 3 {
                let typo = name.replacen('a', "e", 1);
                let copy = tx.create_node(
                    NS,
                    NewNode::new("Person")
                        .prop("name", typo.as_str())
                        .prop("born_on", born.as_str())
                        .prop("city", city),
                )?;
                duplicates.push((id, copy));
            }
        }
        tx.create_index(NS, IndexDef::fuzzy("Person", "name"))?;
        tx.create_index(NS, IndexDef::new("Person", "born_on"))?;
        tx.set_match_rule(NS, &fs_rule())
    })
    .unwrap();
    let report = db
        .begin_read()
        .unwrap()
        .train_match_rule(
            NS,
            "Person",
            &MatchTraining {
                sample: 200,
                random_pairs: 5_000,
                ..MatchTraining::default()
            },
        )
        .unwrap();
    assert_eq!(report.rule.model, Model::FellegiSunter);
    assert_eq!(report.random_pairs, 5_000);
    assert!(
        report.candidate_pairs > 0 && report.matches > 0.0,
        "{report:#?}"
    );
    for field in &report.rule.fields {
        let (m, u) = (field.m.unwrap(), field.u.unwrap());
        assert!(
            m[0] > u[0],
            "{}: agreeing is likelier between duplicates",
            field.key
        );
    }
    // Birth dates of random pairs rarely agree; cities do one time in four.
    let u_of = |key: &str| {
        report
            .rule
            .fields
            .iter()
            .find(|f| f.key == key)
            .unwrap()
            .u
            .unwrap()[0]
    };
    assert!(
        u_of("born_on") < 0.05 && (u_of("city") - 0.25).abs() < 0.05,
        "{report:#?}"
    );
    // The same seed trains the same rule.
    let again = db
        .begin_read()
        .unwrap()
        .train_match_rule(
            NS,
            "Person",
            &MatchTraining {
                sample: 200,
                random_pairs: 5_000,
                ..MatchTraining::default()
            },
        )
        .unwrap();
    assert_eq!(again.rule, report.rule);
    // Stored, it finds every duplicate first.
    db.write(|tx| tx.set_match_rule(NS, &report.rule)).unwrap();
    let read = db.begin_read().unwrap();
    for (original, copy) in duplicates {
        let node = read.node(NS, copy).unwrap().unwrap();
        let probe = Probe {
            label: "Person".into(),
            props: node.props.clone(),
            neighbors: Vec::new(),
        };
        let found = read.find_matches(NS, &probe, None, 3, Some(copy)).unwrap();
        assert_eq!(found[0].node, original, "{:#?}", found[0]);
        assert_ne!(found[0].decision, Decision::Different, "{:#?}", found[0]);
    }
}

/// Blocking passes: candidates are the nodes sharing every key of a pass;
/// each candidate says which passes found it; a block too common gives
/// none; the rule keeps its blocking indexes in step.
#[test]
fn blocking_passes_find_the_candidates() {
    let db = Grafeno::in_memory().unwrap();
    let ids = people(&db);
    db.write(|tx| {
        for _ in 0..5 {
            tx.create_node(
                NS,
                NewNode::new("Person")
                    .prop("name", "Someone Else")
                    .prop("born_on", "2001-01-01")
                    .prop("city", "Lima"),
            )?;
        }
        Ok(())
    })
    .unwrap();
    let pass = |keys: &[&str], limit: usize| grafeno::BlockingPass {
        keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        limit,
    };
    let blocked = MatchRule {
        blocking: vec![
            pass(&["phonetic_es(last_word(name))", "year(born_on)"], 1_000),
            pass(&["born_on"], 1_000),
            pass(&["city"], 3),
        ],
        ..rule()
    };
    db.write(|tx| tx.set_match_rule(NS, &blocked)).unwrap();
    let read = db.begin_read().unwrap();
    let names: Vec<String> = read
        .index_defs(NS)
        .unwrap()
        .into_iter()
        .filter(|def| !def.derive.is_empty())
        .map(|def| def.name)
        .collect();
    assert_eq!(
        names,
        [
            "Person_block_born_on",
            "Person_block_city",
            "Person_block_phonetic_es_last_word_name_year_born_on",
        ]
    );
    // "Smyth" sounds like "Smith", born the same year: the first pass; the
    // same date: the second. Lima holds more than three: no candidates.
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "name": "Jon Smyth", "born_on": "1980-12-03", "city": "Lima" })),
        neighbors: Vec::new(),
    };
    let found = read.find_matches(NS, &probe, None, 10, None).unwrap();
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!((found[0].node, found[0].passes.clone()), (ids[0], vec![0]));
    let probe = Probe {
        props: props(json!({ "name": "Ana Torres", "born_on": "1980-03-12", "city": "Cusco" })),
        ..probe
    };
    let found = read.find_matches(NS, &probe, None, 10, None).unwrap();
    assert_eq!((found[0].node, found[0].passes.clone()), (ids[0], vec![1]));
    // Cusco holds one: the third pass finds Pedro.
    assert!(
        found
            .iter()
            .any(|m| m.node == ids[3] && m.passes == vec![2])
    );
    // Nothing shared: nothing compared, not the whole label.
    let probe = Probe {
        props: props(json!({ "name": "Zoe Quux", "born_on": "1999-09-09", "city": "Oslo" })),
        ..probe
    };
    let found = read.find_matches(NS, &probe, None, 10, None).unwrap();
    assert!(
        found.iter().all(|m| m.node == ids[4]),
        "only Oslo: {found:#?}"
    );
    drop(read);

    // Writes keep the blocking indexes up to date.
    let late = db
        .write(|tx| {
            tx.create_node(
                NS,
                NewNode::new("Person")
                    .prop("name", "Lucia Smyth")
                    .prop("born_on", "1980-06-06"),
            )
        })
        .unwrap();
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "name": "Lucia Smith", "born_on": "1980-01-01" })),
        neighbors: Vec::new(),
    };
    let read = db.begin_read().unwrap();
    let found = read.find_matches(NS, &probe, None, 10, None).unwrap();
    assert!(found.iter().any(|m| m.node == late), "{found:#?}");
    let report = read.check(NS).unwrap();
    assert!(
        report.is_ok(),
        "the entries agree with the nodes: {report:#?}"
    );
    drop(read);

    // A rule without a pass drops its index; without the rule, all go.
    let fewer = MatchRule {
        blocking: vec![pass(&["born_on"], 1_000)],
        ..rule()
    };
    db.write(|tx| tx.set_match_rule(NS, &fewer)).unwrap();
    let blocking = |db: &Grafeno| -> Vec<String> {
        db.begin_read()
            .unwrap()
            .index_defs(NS)
            .unwrap()
            .into_iter()
            .filter(|def| !def.derive.is_empty())
            .map(|def| def.name)
            .collect()
    };
    assert_eq!(blocking(&db), ["Person_block_born_on"]);
    db.write(|tx| tx.delete_match_rule(NS, "Person")).unwrap();
    assert!(blocking(&db).is_empty());
    // Bad keys are refused.
    let bad = MatchRule {
        blocking: vec![pass(&["sounds_like(name)"], 1_000)],
        ..rule()
    };
    assert!(db.write(|tx| tx.set_match_rule(NS, &bad)).is_err());
}

/// Without passes, a value held by more nodes than [`grafeno::BLOCK_LIMIT`]
/// gives no candidates: a sex or a country says nothing.
#[test]
fn a_common_value_gives_no_candidates() {
    let db = Grafeno::in_memory().unwrap();
    db.write(|tx| {
        for i in 0..=grafeno::BLOCK_LIMIT {
            tx.create_node(
                NS,
                NewNode::new("Person")
                    .prop("sex", "F")
                    .prop("code", format!("c{i}")),
            )?;
        }
        tx.create_index(NS, IndexDef::new("Person", "sex"))?;
        tx.create_index(NS, IndexDef::new("Person", "code"))
            .map(|_| ())
    })
    .unwrap();
    let rule = MatchRule::new(
        "Person",
        vec![
            field("sex", Measure::Exact, 1.0),
            field("code", Measure::Exact, 1.0),
        ],
    );
    let probe = Probe {
        label: "Person".into(),
        props: props(json!({ "sex": "F", "code": "c7" })),
        neighbors: Vec::new(),
    };
    let found = db
        .begin_read()
        .unwrap()
        .find_matches(NS, &probe, Some(&rule), 10, None)
        .unwrap();
    assert_eq!(found.len(), 1, "only c7, not a thousand women");
}
