//! Cheaper firing for the four SSSOM rules that carry a broad/narrow mapping
//! across `skos:exactMatch` (`sssom-rce1-broad`, `sssom-rce1-narrow`,
//! `sssom-rce2-broad`, `sssom-rce2-narrow`).
//!
//! At fixpoint a set of concepts that match each other is a full group: every
//! member is an `exactMatch` of every member. The generated rules join each
//! `?b broadMatch ?c` with every `?a exactMatch ?b`. Once all `k` members of a
//! group have a link to `?c`, that join finds each of the `k` conclusions `k`
//! times. This module takes one link per (group, `?c`) and writes the `k`
//! conclusions once.
//!
//! # Same conclusions as the generated rules
//!
//! In every round this returns the same triples as the generated rule. Members
//! of a full group have the same `exactMatch` neighbours, so any member's link
//! to `?c` gives the same conclusions. A group that is not full yet (its
//! missing pairs arrive in a later round) is not treated as a group: each of
//! its concepts keeps its own neighbours. `tests/mapping_chain_differential.rs`
//! compares each rule's conclusions with the generated rule's, round by round,
//! and compares full closures and round counts with
//! `MappingChainStrategy::Naive`.
//!
//! The group is a way to join faster and nothing else: no group or
//! representative is stored, and `exactMatch` does not become `owl:sameAs`
//! (ADR-0017). Each conclusion cites the two body triples of its rule. Both are
//! in the store before the round is applied (HDB-RULE-12). When several links
//! give the same conclusion, the cited one can differ from the one the
//! generated rule cites.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::delta::Delta;
use crate::eq_rep_p_opt::UnionFind;
use crate::provenance::Provenance;
use crate::store::TripleStore;
use crate::types::{RuleId, TermId, Triple};
use crate::vocab::Vocabulary;

/// One of the four rules this module evaluates.
#[derive(Copy, Clone)]
pub struct ChainRule {
    id: RuleId,
    /// Predicate of the mapping link that is carried over.
    link: fn(&Vocabulary) -> TermId,
    /// Which end of the link meets the `exactMatch` edge.
    end: End,
}

#[derive(Copy, Clone)]
enum End {
    /// RCE1: `?a exactMatch ?b, ?b link ?c => ?a link ?c`.
    Subject,
    /// RCE2: `?a link ?b, ?b exactMatch ?c => ?a link ?c`.
    Object,
}

/// The rule with this id, if this module evaluates it.
pub fn chain_rule(id: &str) -> Option<ChainRule> {
    let rule = |id, link, end| Some(ChainRule { id, link, end });
    match id {
        "sssom-rce1-broad" => rule("sssom-rce1-broad", |v| v.skos_broad_match, End::Subject),
        "sssom-rce1-narrow" => rule("sssom-rce1-narrow", |v| v.skos_narrow_match, End::Subject),
        "sssom-rce2-broad" => rule("sssom-rce2-broad", |v| v.skos_broad_match, End::Object),
        "sssom-rce2-narrow" => rule("sssom-rce2-narrow", |v| v.skos_narrow_match, End::Object),
        _ => None,
    }
}

/// Concepts that share the same `exactMatch` neighbours.
#[derive(Default)]
struct Group {
    /// Every `?a` with `?a exactMatch m`, for each member `m`.
    sources: Vec<TermId>,
    /// Every `?c` with `m exactMatch ?c`, for each member `m`.
    targets: Vec<TermId>,
    /// An `exactMatch` edge of this group is new in this round.
    touched: bool,
}

/// The `exactMatch` edges of one round, grouped. Built once per round and
/// shared by the four rules.
pub struct ExactGroups {
    group_of: FxHashMap<TermId, usize>,
    groups: Vec<Group>,
}

impl ExactGroups {
    /// Group the `exactMatch` edges in `store`. `delta` holds the triples the
    /// previous round applied, or `None` when every triple counts as new.
    pub fn build(store: &dyn TripleStore, delta: Option<&dyn TripleStore>) -> Self {
        let exact = store.vocab().skos_exact_match;
        let mut uf = UnionFind::default();
        for t in store.scan_predicate(exact) {
            uf.make(t.s);
            uf.make(t.o);
            uf.union(t.s, t.o);
        }
        // A connected set of `k` concepts is a full group iff it has all
        // `k * k` edges, self-matches included.
        let mut edges: FxHashMap<TermId, usize> = FxHashMap::default();
        for t in store.scan_predicate(exact) {
            *edges.entry(uf.find(t.s)).or_default() += 1;
        }

        let mut this = Self {
            group_of: FxHashMap::default(),
            groups: Vec::new(),
        };
        let mut full: FxHashMap<TermId, usize> = FxHashMap::default();
        for m in uf.members() {
            let root = uf.find(m);
            let size = uf.class_size(root);
            let group = if edges[&root] == size * size {
                let group = *full.entry(root).or_insert_with(|| this.add_group());
                this.groups[group].sources.push(m);
                this.groups[group].targets.push(m);
                group
            } else {
                this.add_group()
            };
            this.group_of.insert(m, group);
        }
        if full.len() < edges.len() {
            for t in store.scan_predicate(exact) {
                if !full.contains_key(&uf.find(t.s)) {
                    let (s, o) = (this.group_of[&t.s], this.group_of[&t.o]);
                    this.groups[s].targets.push(t.o);
                    this.groups[o].sources.push(t.s);
                }
            }
        }
        match delta {
            None => this.groups.iter_mut().for_each(|g| g.touched = true),
            Some(delta) => {
                for t in delta.scan_predicate(exact) {
                    for m in [t.s, t.o] {
                        let group = this.group_of[&m];
                        this.groups[group].touched = true;
                    }
                }
            }
        }
        this
    }

    fn add_group(&mut self) -> usize {
        self.groups.push(Group::default());
        self.groups.len() - 1
    }

    /// Fire `rule`: the conclusions that are not in `store` yet.
    pub fn fire(
        &self,
        rule: ChainRule,
        store: &dyn TripleStore,
        delta: Option<&dyn TripleStore>,
    ) -> Delta {
        let link = (rule.link)(store.vocab());
        let exact = store.vocab().skos_exact_match;
        let mut out = Delta::new();
        // (group, far end of the link) pairs that are already written out.
        let mut done: FxHashSet<(usize, TermId)> = FxHashSet::default();
        let mut carry = |t: Triple, only_touched: bool| {
            let (near, far) = match rule.end {
                End::Subject => (t.s, t.o),
                End::Object => (t.o, t.s),
            };
            let Some(&index) = self.group_of.get(&near) else {
                return;
            };
            let group = &self.groups[index];
            if (only_touched && !group.touched) || !done.insert((index, far)) {
                return;
            }
            let ends = match rule.end {
                End::Subject => &group.sources,
                End::Object => &group.targets,
            };
            for &m in ends {
                let (head, premises) = match rule.end {
                    End::Subject => (Triple::new(m, link, far), [Triple::new(m, exact, near), t]),
                    End::Object => (Triple::new(far, link, m), [t, Triple::new(near, exact, m)]),
                };
                if !store.contains(&head) {
                    debug_assert!(
                        premises.iter().all(|p| store.contains(p)),
                        "{}: premise not in the store before the round (HDB-RULE-12)",
                        rule.id
                    );
                    out.insert(head, Provenance::new(rule.id, premises));
                }
            }
        };
        // A new `exactMatch` edge meets every link of its group.
        if self.groups.iter().any(|g| g.touched) {
            for t in store.scan_predicate(link) {
                carry(t, true);
            }
        }
        // A new link meets every `exactMatch` edge.
        if let Some(delta) = delta {
            for t in delta.scan_predicate(link) {
                carry(t, false);
            }
        }
        out
    }
}
