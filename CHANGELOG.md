# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- Added: named graphs work end to end: `GRAPH`, `FROM`/`FROM NAMED`, named-graph updates, and N-Quads/TriG files with `--data`.
- Added: reasoning over named graphs. Shared vocabulary graphs are closed once, and each data graph gets its own inferred graph that follows writes.
- Added: Graph Store Protocol at `/graphs` (GET, PUT, POST, DELETE).
- Added: a durable store with `[server].data_dir`: write-ahead log, checkpoints and crash recovery.
- Added: `[reasoning].backend = "graphblas"` picks a faster closure for `serve --materialize` and named-graph reasoning.
- Added: `[reasoning].builtin_schemas = ["skos-core"]` loads the SKOS hierarchy rules without a file.
- Added: `MINUS`, `EXISTS`/`NOT EXISTS` inside any expression, and the missing SPARQL 1.1 built-in functions.
- Added: limits on query time, memory, rows, concurrency and body size. Time, memory and rows can also be set per request.
- Added: config files are reloaded while the server runs.
- Added: `/healthz` and `/readyz`, graceful shutdown, and request ids in the log.
- Added: `serve --materialize` reports an inconsistent ontology instead of serving it silently.
- Added: Linux binaries (x86-64 and ARM) on the GitHub release.
- Changed: SKOS mappings now work in both directions, and OWL class axioms no longer create mappings on their own.
- Changed: the OWL 2 RL entailment regime is advertised with its registered W3C IRI plus the RL profile.
- Improved: joins are planned by cost, and grouping, sorting with a limit, bulk loads and small updates are faster.
- Improved: chaining SSSOM mappings across many graphs is much faster. Closing 1,000 graphs of 22 mappings each went from 43 s to 25 s, or 0.8 s with GraphBLAS.
- Improved: a slow client no longer blocks updates or other queries.
- Fixed: an update request that fails partway now leaves the store unchanged.
- Fixed: numeric types, language tags and datatypes follow SPARQL 1.1 in functions and aggregates.
- Fixed: blank nodes with the same label in different files are no longer merged.

## [0.6.0] - 2026-07-25

- Added: layered operator config — defaults < config.toml < config.d/*.toml < HORNDB_ env < CLI flags, with unit-aware values like "2GiB" and "30s".
- Added: `serve` takes --config, plus --bind, --simd-max-isa and --simd-autotune overrides. An unknown key or out-of-range value is startup-fatal and names the file it came from.
- Changed: SIMD settings flow through config only — HORNDB_SIMD_MAX_ISA/HORNDB_SIMD_AUTOTUNE are now HORNDB_SIMD__MAX_ISA/HORNDB_SIMD__AUTOTUNE (double underscore).

## [0.5.0] - 2026-07-21

- Added: hermetic owl:imports resolution — closes the RL-reachable OWL 2 RL conformance gap.
- Added: datatype value-space intersection narrows rdfs:range for tighter type inference.
- Added: streaming SPARQL SELECT results over HTTP, sent chunk-by-chunk; ASK answers from the first chunk.
- Added: query optimizer — logical IR, heuristic rewrites (filter/projection pushdown), and a Characteristic-Sets cardinality estimator.
- Added: incremental retraction — rule and closure deletions are now maintained incrementally, not recomputed from scratch.
- Added: per-tuple MVCC visibility and a delete path in storage.
- Added: Prometheus metrics across the owlrl, incremental, ml, wcoj, and sparql subsystems, plus the selected SIMD ISA per kernel.
- Improved: SPARQL runtime is now fully streaming, replacing the materializing evaluator — lower memory on large results.
- Improved: COUNT-over-BGP and grouped-count pushdown answer aggregate queries without materializing bindings.
- Improved: faster SPARQL joins via FxHash hot tables and canonicalizing join keys.
- Improved: SIMD-vectorized set intersection with per-host kernel calibration (incl. NEON on Apple Silicon).
- Improved: faster WCOJ per-tuple hot path via galloping descent and bulk leaf materialization.
