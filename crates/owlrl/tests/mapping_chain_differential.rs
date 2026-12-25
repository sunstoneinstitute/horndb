//! HDB-364: the grouped firing of the SSSOM broad/narrow chain rules
//! (`mapping_chain_opt`) must give the same triples in the same number of
//! rounds as the generated rules it replaces. `MappingChainStrategy::Naive` is
//! the oracle.
//!
//! The same mapping data also checks proof records (HDB-RULE-12) and that
//! `ParallelStrategy` does not change the result (HDB-RULE-21).

use horndb_owlrl::backend::RuleFiringBackend;
use horndb_owlrl::generated::RULES;
use horndb_owlrl::mapping_chain_opt::{chain_rule, ExactGroups};
use horndb_owlrl::provenance::Provenance;
use horndb_owlrl::store::{MemStore, TripleStore};
use horndb_owlrl::types::{TermId, Triple};
use horndb_owlrl::vocab::Vocabulary;
use horndb_owlrl::{
    materialize_with, FiringStrategy, MappingChainStrategy, MaterializeOpts, ParallelStrategy,
};
use proptest::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

const CHAIN_RULES: [&str; 4] = [
    "sssom-rce1-broad",
    "sssom-rce1-narrow",
    "sssom-rce2-broad",
    "sssom-rce2-narrow",
];

fn vocab() -> Vocabulary {
    Vocabulary::synthetic(10_000)
}

fn t(s: u64, p: TermId, o: u64) -> Triple {
    Triple::new(TermId(s), p, TermId(o))
}

fn closed(base: &[Triple], opts: MaterializeOpts) -> (MemStore, usize) {
    let mut store = MemStore::new(vocab());
    store.assert_all(base.iter().copied());
    let stats = materialize_with(&mut store, &mut RuleFiringBackend::new(), opts);
    (store, stats.rounds)
}

fn assert_strategies_agree(base: &[Triple]) {
    for firing in [FiringStrategy::SemiNaive, FiringStrategy::Naive] {
        let run = |mapping_chain| {
            let (store, rounds) = closed(
                base,
                MaterializeOpts {
                    mapping_chain,
                    firing,
                    ..Default::default()
                },
            );
            (store.all_triples(), rounds)
        };
        let (naive, naive_rounds) = run(MappingChainStrategy::Naive);
        let (grouped, grouped_rounds) = run(MappingChainStrategy::Optimized);
        let missing: Vec<_> = naive.difference(&grouped).collect();
        let extra: Vec<_> = grouped.difference(&naive).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{firing:?}: missing {missing:?}, extra {extra:?}"
        );
        assert_eq!(naive_rounds, grouped_rounds, "{firing:?}: round count");
    }
}

/// One firing over a store that is not closed, where groups are incomplete.
fn assert_single_firing_agrees(base: &[Triple]) {
    let mut store = MemStore::new(vocab());
    store.assert_all(base.iter().copied());
    let groups = ExactGroups::build(&store, None);
    for id in CHAIN_RULES {
        let generated = RULES.iter().find(|r| r.id == id).expect(id);
        let want: FxHashSet<Triple> = (generated.fire)(&store, None).triples().copied().collect();
        let got: FxHashSet<Triple> = groups
            .fire(chain_rule(id).expect(id), &store, None)
            .triples()
            .copied()
            .collect();
        assert_eq!(want, got, "{id}");
    }
}

/// Every proof record cites body triples that are in the store, the mapping
/// chain rules cite a correct instance of their body, and no triple's proof
/// depends on the triple itself. The last point is what HDB-RULE-12 gives
/// `ProofTree`; `MemStore` has no row ids to compare yet.
fn assert_proofs_well_founded(store: &MemStore) {
    let v = vocab();
    let inferred: Vec<Triple> = store
        .all_triples()
        .into_iter()
        .filter(|t| store.is_inferred(t))
        .collect();
    for head in &inferred {
        let proof = store.proof(head).expect("inferred triple has a proof");
        for p in &proof.premises {
            assert!(store.contains(p), "{head:?} cites unknown {p:?}");
        }
        if CHAIN_RULES.contains(&proof.rule_id) {
            assert_chain_step(&v, head, proof);
        }
    }
    // Depth-first walk; `false` marks a triple whose premises are still open.
    let mut finished: FxHashMap<Triple, bool> = FxHashMap::default();
    for head in inferred {
        let mut stack = vec![(head, false)];
        while let Some((t, leaving)) = stack.pop() {
            if leaving {
                finished.insert(t, true);
                continue;
            }
            match finished.get(&t) {
                Some(true) => continue,
                Some(false) => panic!("proof of {t:?} depends on itself"),
                None => {}
            }
            finished.insert(t, false);
            stack.push((t, true));
            for &p in store.proof(&t).iter().flat_map(|proof| &proof.premises) {
                match finished.get(&p) {
                    Some(true) => {}
                    Some(false) => panic!("proof of {t:?} depends on itself through {p:?}"),
                    None => stack.push((p, false)),
                }
            }
        }
    }
}

fn assert_chain_step(v: &Vocabulary, head: &Triple, proof: &Provenance) {
    let [first, second] = proof.premises[..] else {
        panic!("{head:?}: expected two premises, got {proof:?}");
    };
    let link = if proof.rule_id.ends_with("broad") {
        v.skos_broad_match
    } else {
        v.skos_narrow_match
    };
    let preds = if proof.rule_id.starts_with("sssom-rce1") {
        (v.skos_exact_match, link)
    } else {
        (link, v.skos_exact_match)
    };
    assert_eq!((first.p, second.p), preds, "{head:?}: {proof:?}");
    assert_eq!(first.o, second.s, "{head:?}: {proof:?}");
    assert_eq!(*head, Triple::new(first.s, link, second.o), "{proof:?}");
}

/// Asserted triples of `groups` exactMatch groups with `size` members each.
/// Members are linked in a chain, so a group fills up over several rounds, and
/// consecutive groups are joined by broad and narrow links.
fn linked_groups(groups: u64, size: u64) -> Vec<Triple> {
    let v = vocab();
    let member = |g: u64, m: u64| 100 + g * size + m;
    let mut base = Vec::new();
    for g in 0..groups {
        for m in 1..size {
            base.push(t(member(g, m - 1), v.skos_exact_match, member(g, m)));
        }
        if g > 0 {
            base.push(t(member(g - 1, g % size), v.skos_broad_match, member(g, 0)));
            base.push(t(
                member(g, size - 1),
                v.skos_narrow_match,
                member(g / 2, 0),
            ));
        }
    }
    base
}

#[test]
fn linked_groups_agree() {
    for (groups, size) in [(1, 6), (4, 1), (5, 5), (3, 12)] {
        let base = linked_groups(groups, size);
        assert_strategies_agree(&base);
        assert_single_firing_agrees(&base);
        assert_proofs_well_founded(&closed(&base, MaterializeOpts::default()).0);
    }
}

/// A link that arrives after its group is already full. `?p subPropertyOf
/// broadMatch` turns `2 ?p 3` into a mapping in round 1, so round 2 has a new
/// link and no new `exactMatch` edge.
#[test]
fn late_link_reaches_a_full_group() {
    let v = vocab();
    let p = TermId(50);
    let mut base: Vec<Triple> = [(1, 1), (1, 2), (2, 1), (2, 2)]
        .into_iter()
        .map(|(s, o)| t(s, v.skos_exact_match, o))
        .collect();
    base.push(Triple::new(p, v.rdfs_sub_property_of, v.skos_broad_match));
    base.push(t(2, p, 3));
    let (store, _) = closed(&base, MaterializeOpts::default());
    assert!(store.contains(&t(1, v.skos_broad_match, 3)));
    assert_strategies_agree(&base);
}

/// SplitMix64, so the round-by-round test always runs the same rounds.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

/// New triples for one round: links only, single `exactMatch` edges, a whole
/// group, or a group with one edge missing.
fn arrivals(rng: &mut Rng) -> Vec<Triple> {
    const CONCEPTS: u64 = 12;
    let v = vocab();
    let mut out = Vec::new();
    let kind = rng.below(4);
    if kind == 1 {
        for _ in 0..=rng.below(2) {
            out.push(t(
                1 + rng.below(CONCEPTS),
                v.skos_exact_match,
                1 + rng.below(CONCEPTS),
            ));
        }
    } else if kind > 1 {
        let (first, size) = (1 + rng.below(CONCEPTS - 4), 2 + rng.below(3));
        for a in first..first + size {
            for b in first..first + size {
                out.push(t(a, v.skos_exact_match, b));
            }
        }
        if kind == 3 {
            out.remove(rng.below(size * size) as usize);
        }
    }
    for _ in 0..rng.below(3) {
        let link = [v.skos_broad_match, v.skos_narrow_match][rng.below(2) as usize];
        out.push(t(1 + rng.below(CONCEPTS), link, 1 + rng.below(CONCEPTS)));
    }
    out
}

/// Every round, for each of the four rules: the grouped firing returns what
/// the generated rule returns for the same store and delta. As in the engine,
/// each round's conclusions join the next round's delta.
#[test]
fn every_round_agrees_with_the_generated_rules() {
    let rules = CHAIN_RULES.map(|id| {
        let generated = RULES.iter().find(|r| r.id == id).expect(id);
        (id, generated.fire, chain_rule(id).expect(id))
    });
    for seed in 0..400 {
        let mut rng = Rng(seed);
        let mut store = MemStore::new(vocab());
        store.assert_all(arrivals(&mut rng));
        let mut delta: Option<MemStore> = None;
        for round in 0..8 {
            let delta_ref = delta.as_ref().map(|d| d as &dyn TripleStore);
            let groups = ExactGroups::build(&store, delta_ref);
            let mut next = arrivals(&mut rng);
            for (id, generated, grouped) in rules {
                let want: FxHashSet<Triple> =
                    generated(&store, delta_ref).triples().copied().collect();
                let fired = groups.fire(grouped, &store, delta_ref);
                let got: FxHashSet<Triple> = fired.triples().copied().collect();
                assert_eq!(want, got, "seed {seed}, round {round}, {id}");
                for (head, proof) in fired.iter() {
                    assert_chain_step(&vocab(), head, proof);
                    for p in &proof.premises {
                        assert!(store.contains(p), "{id}: {head:?} cites unknown {p:?}");
                    }
                }
                next.extend(got);
            }
            let mut applied = MemStore::new(vocab());
            applied.assert_all(next.into_iter().filter(|t| store.assert(*t)));
            delta = Some(applied);
        }
    }
}

/// HDB-RULE-21 on mapping data: same triples in the same order, and the same
/// proof records, for `Serial` and for `Auto` on 1, 2 and 8 threads.
/// `ParallelStrategy` only changes the list rules, so the data also holds an
/// `owl:intersectionOf` axiom whose class has more members than the list
/// rules' parallel threshold (256).
#[test]
fn parallel_strategy_does_not_change_mapping_closures() {
    const MEMBERS: u64 = 1_000;
    let mut base = linked_groups(6, 8);
    let v = vocab();
    let (class, left, right) = (900, 901, 902);
    let (list, tail) = (910, 911);
    base.extend([
        t(class, v.owl_intersection_of, list),
        t(list, v.rdf_first, left),
        t(list, v.rdf_rest, tail),
        t(tail, v.rdf_first, right),
        t(tail, v.rdf_rest, v.rdf_nil.0),
    ]);
    // Scattered ids: consecutive ones never collide in the store's hash sets,
    // and then the row order would not show the order of insertion.
    let mut rng = Rng(364);
    for i in 0..MEMBERS {
        let x = 20_000 + i + MEMBERS * rng.below(1 << 30);
        base.push(t(x, v.rdf_type, left));
        if i % 10 != 0 {
            base.push(t(x, v.rdf_type, right));
        }
    }
    let snapshot = |parallel| {
        let (store, rounds) = closed(
            &base,
            MaterializeOpts {
                parallel,
                ..Default::default()
            },
        );
        let rows: Vec<(Triple, Option<Provenance>)> = [
            v.rdf_type,
            v.skos_exact_match,
            v.skos_close_match,
            v.skos_broad_match,
            v.skos_narrow_match,
        ]
        .into_iter()
        .flat_map(|p| store.scan_predicate(p).collect::<Vec<_>>())
        .map(|t| (t, store.proof(&t).cloned()))
        .collect();
        (rows, rounds)
    };
    let serial = snapshot(ParallelStrategy::Serial);
    let in_class = |(t, _): &&(Triple, _)| t.p == v.rdf_type && t.o == TermId(class);
    assert_eq!(
        serial.0.iter().filter(in_class).count() as u64,
        MEMBERS * 9 / 10,
        "the list rule must fire"
    );
    for threads in [1, 2, 8] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let auto = pool.install(|| snapshot(ParallelStrategy::Auto));
        assert!(auto == serial, "{threads} threads");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Random mapping graphs, with `owl:equivalentClass` edges that extend
    /// groups in later rounds.
    #[test]
    fn random_mappings_agree(
        edges in prop::collection::vec((1u64..14, 0usize..5, 1u64..14), 1..30)
    ) {
        let v = vocab();
        let preds = [
            v.skos_exact_match,
            v.skos_exact_match,
            v.skos_broad_match,
            v.skos_narrow_match,
            v.owl_equivalent_class,
        ];
        let base: Vec<Triple> = edges.into_iter().map(|(s, p, o)| t(s, preds[p], o)).collect();
        assert_strategies_agree(&base);
        assert_single_firing_agrees(&base);
        assert_proofs_well_founded(&closed(&base, MaterializeOpts::default()).0);
    }
}
