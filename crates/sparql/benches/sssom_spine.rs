//! HDB-364 — how long the reasoning spine takes to close over SSSOM mappings.
//!
//! Each concept scope is its own named graph with [`CONCEPTS`] concepts and
//! [`EXACT`] + [`BROAD`] + [`NARROW`] mappings (22) to concepts of other
//! scopes. Every scope graph is part of the spine, so one
//! `ViewManager::run_until_clean` closes all of them together. There are no
//! data graphs, so that call is the spine build and nothing else.
//!
//! Two shapes:
//!
//! - `little-overlap`: a mapping points to a random concept of a random other
//!   scope, so few mappings meet and chains stay short.
//! - `shared`: one mapping in [`SHARED_ONE_IN`] points to one of a small set
//!   of popular concepts instead (one per [`SCOPES_PER_HUB`] scopes), so many
//!   scopes map to the same concept and `exactMatch` groups grow.
//!
//! Data comes from a fixed seed, so every run and every commit closes the same
//! triples. Each line prints the closure size and an order-independent hash of
//! the closure, so a before/after pair can be checked for equal output.
//!
//! This prints one-shot timings instead of using criterion: one build takes
//! seconds, and criterion's warm-up and sample count would multiply that.
//!
//! Run: `cargo bench -p horndb-sparql --features graphblas --bench sssom_spine`
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `SSSOM_SPINE_SCOPES` | `45,400,1000` | scope counts, comma separated |
//! | `SSSOM_SPINE_BACKEND` | `rule-firing` | `[reasoning].backend` value |
//! | `SSSOM_SPINE_RUNS` | `3` | builds per cell; the median is reported |

use std::hash::{Hash, Hasher};
use std::time::Instant;

use horndb_config::{Reasoning, ReasoningBackend, Views};
use horndb_sparql::algebra::Term;
use horndb_sparql::exec::horn::HornBackend;
use horndb_sparql::exec::{AlgebraQuad, Store};
use horndb_sparql::reasoning::{ViewManager, SPINE_CLOSURE_GRAPH};

const SCOPE_NS: &str = "https://ex.org/scope/";
const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const SKOS: &str = "http://www.w3.org/2004/02/skos/core#";

/// Concepts per scope.
const CONCEPTS: u64 = 100;
/// Mappings per scope, by predicate. They add up to 22.
const EXACT: usize = 10;
const BROAD: usize = 6;
const NARROW: usize = 6;
/// `shared` shape: one mapping in this many points to a popular concept.
const SHARED_ONE_IN: u64 = 10;
/// `shared` shape: one popular concept for this many scopes.
const SCOPES_PER_HUB: u64 = 10;

#[derive(Copy, Clone)]
enum Shape {
    LittleOverlap,
    Shared,
}

/// SplitMix64: a small generator with a fixed, version-independent sequence.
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

fn concept(scope: u64, i: u64) -> String {
    format!("{SCOPE_NS}{scope}/c{i}")
}

fn scope_quads(scope: u64, scopes: u64, shape: Shape, rng: &mut Rng) -> Vec<AlgebraQuad> {
    let graph = format!("{SCOPE_NS}{scope}");
    let quad = |s: String, p: String, o: String| {
        (
            Some(graph.clone()),
            Term::Iri(s),
            Term::Iri(p),
            Term::Iri(o),
        )
    };
    let mut out: Vec<AlgebraQuad> = (0..CONCEPTS)
        .map(|i| quad(concept(scope, i), TYPE.into(), format!("{SKOS}Concept")))
        .collect();
    for (pred, count) in [
        ("exactMatch", EXACT),
        ("broadMatch", BROAD),
        ("narrowMatch", NARROW),
    ] {
        for _ in 0..count {
            let subject = concept(scope, rng.below(CONCEPTS));
            let object = match shape {
                Shape::Shared if rng.below(SHARED_ONE_IN) == 0 => {
                    // Concept 0 of the first scopes is the popular one.
                    concept(rng.below(scopes.div_ceil(SCOPES_PER_HUB)), 0)
                }
                _ => {
                    let other = (scope + 1 + rng.below(scopes - 1)) % scopes;
                    concept(other, rng.below(CONCEPTS))
                }
            };
            out.push(quad(subject, format!("{SKOS}{pred}"), object));
        }
    }
    out
}

fn seeded(scopes: u64, shape: Shape) -> HornBackend {
    let mut rng = Rng(364);
    let mut store = HornBackend::new();
    for scope in 0..scopes {
        store
            .apply_quads(Vec::new(), scope_quads(scope, scopes, shape, &mut rng))
            .unwrap();
    }
    store
}

/// Size and order-independent hash of the derived spine-closure graph.
fn closure_fingerprint(store: &HornBackend) -> (usize, u64) {
    let triples = store
        .scan_graph_lexical(Some(SPINE_CLOSURE_GRAPH.to_string()))
        .unwrap();
    let sum = triples.iter().fold(0u64, |acc, t| {
        #[allow(deprecated)] // A fixed algorithm, unlike `DefaultHasher`.
        let mut h = std::hash::SipHasher::new();
        t.hash(&mut h);
        acc.wrapping_add(h.finish())
    });
    (triples.len(), sum)
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn main() {
    let backend_name = env("SSSOM_SPINE_BACKEND", "rule-firing");
    let backend = match backend_name.as_str() {
        "rule-firing" => ReasoningBackend::RuleFiring,
        "graphblas" => ReasoningBackend::GraphBlas,
        other => panic!("unknown SSSOM_SPINE_BACKEND {other:?}"),
    };
    let runs: usize = env("SSSOM_SPINE_RUNS", "3").parse().expect("runs");
    let cfg = Reasoning {
        enabled: true,
        backend,
        spine: vec![SCOPE_NS.to_string()],
        views: Views::default(),
        ..Reasoning::default()
    };

    for (shape, name) in [
        (Shape::LittleOverlap, "little-overlap"),
        (Shape::Shared, "shared"),
    ] {
        for scopes in env("SSSOM_SPINE_SCOPES", "45,400,1000").split(',') {
            let scopes: u64 = scopes.trim().parse().expect("scope count");
            let mut times = Vec::with_capacity(runs);
            let mut fingerprint = (0, 0);
            for _ in 0..runs {
                let mut store = seeded(scopes, shape);
                let mut mgr = ViewManager::new(&cfg);
                let t = Instant::now();
                let views = mgr.run_until_clean(&mut store).unwrap();
                times.push(t.elapsed().as_secs_f64());
                assert_eq!(views, 0, "every graph is a spine graph");
                fingerprint = closure_fingerprint(&store);
            }
            times.sort_by(f64::total_cmp);
            println!(
                "[sssom_spine] backend={backend_name} shape={name} scopes={scopes} \
                 median={:.3}s min={:.3}s max={:.3}s derived={} hash={:016x}",
                times[times.len() / 2],
                times[0],
                times[times.len() - 1],
                fingerprint.0,
                fingerprint.1,
            );
        }
    }
}
