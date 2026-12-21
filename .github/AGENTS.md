# `.github/` — agent notes

## GitHub Actions hygiene

Pin every GitHub Action to a **full 40-char commit SHA**, never a tag:
`uses: owner/action@<sha> # vX.Y.Z`. The trailing `# vX.Y.Z` comment is required —
it is what a human reads and what Dependabot rewrites on a bump. Floating tags
(`@v4`, `@main`) are a supply-chain risk (the tag can be repointed at malicious
code) and must not appear in `workflows/`. Resolve the SHA first:

```bash
gh api repos/<owner>/<repo>/commits/<tag> --jq .sha   # SHA to pin
```

`dependabot.yml` keeps these pinned SHAs (and their version comments) and the Cargo
workspace dependencies up to date weekly — GitHub Actions updates grouped under a
`ci:` prefix, Cargo minor/patch updates under `chore:`. Review and merge those PRs
like any other; do not hand-bump pins outside that flow unless patching an urgent CVE.

## CI overview

`workflows/ci.yml` mirrors the local fmt + clippy + workspace build plus a
conformance run with the real engine, split into three parallel build jobs so no
compile pipeline waits behind another: `lint` (fmt + `cargo machete` + workspace clippy + ml
server-feature clippy), `tests` (nextest, doctests), and `conformance` (harness
built once with `--features real-engine` under the `conformance` cargo profile —
release-like but cheaply optimized, see root `Cargo.toml` — then the real-engine
conformance run + junit report). The tests job compiles with
`RUSTFLAGS=-D warnings`, so plain rustc warnings still fail it even without
clippy. All three run every build script, so all three carry the
vendored-GraphBLAS cache (same key — first run after a GraphBLAS re-vendor builds it
in each job, then all hit). A final `checks` job aggregates `gate`, `lint`,
`tests`, `conformance`, and `python-rdflib-compat` — it is the only job branch
protection and the merge queue should require by name; a job skipped by the
gate counts as satisfied, so `checks` still passes on a docs-only or
unauthorised-fork PR. Requiring the conditional jobs directly would instead
block those PRs forever, since GitHub only treats a skip as satisfied when the
skipped job is itself the one required. `ci.yml` also triggers on
`merge_group` (`checks_requested`) so the merge queue's synthetic builds run
the same checks; the `gate` job already treats any non-`pull_request` event as
trusted, so merge-group builds skip straight to building. `workflows/nightly.yml`
runs LDBC SPB-256 on a self-hosted runner.

### `workflows/bench.yml` — running a bench on hornbench without ssh

`ssh hornbench` needs an ssh config and network path not everyone has (an agent
session never has one), but hornbench is always reachable as the self-hosted
runner labelled `[self-hosted, bench, zen4]`. `workflows/bench.yml` is that
route: it runs any repo-relative script you name on that runner, uploads
`bench-out/` as the `bench-<run_id>` artifact, and appends `bench-out/SUMMARY.md`
to the job summary. It shares a `concurrency: hornbench` group with the nightly
so the two never measure at the same time, and never cancels a run in flight.
It reuses nightly.yml's persistent-disk conventions (`CARGO_HOME`, `SCCACHE_DIR`,
`SPB_ASSETS`) — the Actions checkout is wiped between runs, so anything
expensive to rebuild must live outside it.

```bash
gh workflow run bench.yml --ref <branch> -f script=scripts/bench/audit-pass.sh
gh run watch <id> --exit-status && gh run download <id>
```

**A workflow is only dispatchable once it is on the default branch.** GitHub
registers `workflow_dispatch` workflows from `main`, so `gh workflow run` against
a branch-only workflow returns 404. Until `bench.yml` is on `main` — and for
anyone without dispatch permission — push a branch named `bench-run/<anything>`
instead: that push runs the branch's own copy of the workflow, falling back to
`scripts/bench/audit-pass.sh` because a push carries no inputs.

Two cost controls, added after cache analysis (2026-07): a workflow-level
`concurrency` group cancels a PR's superseded runs (pushes to `main` are never
cancelled — a merge burst folds into GitHub's single queued run), and the cargo
cache (`cache-save-if` on the toolchain action) is **saved only from `main`**.
PR runs restore `main`'s cache but do not write their own: per-ref saves
(~1.3 GB per job) were evicting everything out of the repo's 10 GB Actions
cache quota within the hour, so every run compiled from cold. Consequence: a
cold cache on a PR means `main` has not run CI since the cache key last moved
(lockfile / toolchain / runner-image change) — fix it by letting the next
`main` push repopulate, not by re-enabling PR saves.

### CI gate (who may run the build)

`ci.yml` opens with a cheap `gate` job; the build jobs `needs: gate` and run only
when `gate.outputs.build == 'true'`. A push to `main` always builds. A pull request
builds only when its author is a code owner (read from `.github/CODEOWNERS` at the
**base** commit — never the PR's own copy) or a maintainer has applied the
`can-be-tested` label. Applying labels needs Triage+ on the repo, so a fork author
cannot self-authorise. `ci.yml` therefore also listens for the `labeled` PR event so
adding the label re-triggers the run. Only simple `@user` code owners are resolved
(the repo uses `* @stigsb`); `@org/team` owners would need a membership lookup.

The gate also skips the build for **docs-only PRs**: when every changed file is
markdown (`*.md`) or under `docs/`, nothing the build jobs verify can have
changed, so `build=false` and the ~35 runner-minutes are saved. The
`can-be-tested` label overrides this — apply it to force a full build on a
docs-only PR. Pushes to `main` always build regardless of content, both to
validate `main` itself and because only `main` runs save the cargo cache.

### Version bump + tag

The workspace carries one version under `[workspace.package]` in the root
`Cargo.toml`; every member crate inherits it via `version.workspace = true`
(`crates/python` is outside the workspace and keeps its own). The release
script (`.claude/commands/release.md` → `.claude/scripts/release.py`) is the
only path that bumps the version and tags `vX.Y.Z`; run it locally and push
the tag by hand. A version bump hand-edited into `Cargo.toml` and merged is
not tagged by anything.

The tag must be pushed by a human, not by CI. GitHub does not start workflow
runs for pushes made with `GITHUB_TOKEN`, so a tag pushed from a workflow
never triggers `release-artifacts.yml` — no bottles get built and the Homebrew
tap is left pointing at the previous release. A label-driven auto-bump
workflow used to exist here and failed exactly that way (`v0.2.0` was
bot-tagged and has no Release Artifacts run); it was removed rather than
patched, to leave one release path that works.

Release tags must be annotated and SSH-signed by a key in
`.github/allowed_signers`. `release.py` signs with the releaser's
`sunstone.releaseSigningKey` (global git config), not `user.signingkey`. The `verify-tag` job in `release-artifacts.yml`
reads that file from `main` and blocks every publishing job otherwise. The
`protect version tags` ruleset lets only repository admins create, move or
delete `v*` tags. Signing and tap secrets live in the `release` environment,
which only `v*` tags can deploy to.
