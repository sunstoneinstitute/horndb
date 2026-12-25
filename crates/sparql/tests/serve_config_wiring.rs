#![cfg(feature = "server")]
//! End-to-end coverage for PLAN-26-02 Task 2: the `serve` binary resolves one
//! `ServerConfig` through `horndb-config` and binds the socket from it, with
//! precedence file < `HORNDB_SERVER__BIND` < `--bind`. Each test spawns the
//! real compiled `serve` binary (not just library code) so the coverage is a
//! genuine socket bind, not a unit-level stand-in.
//!
//! Ports are fixed (not `:0`) so the printed/connected address is
//! deterministic proof of *which* layer won; each test in this file uses a
//! disjoint port so they can run concurrently under nextest.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use assert_cmd::Command;
use tempfile::tempdir;

/// Kills and reaps the child on drop so a failed assertion never leaks a
/// server process that keeps a test port open for the rest of the run.
struct ServeGuard(Child);

impl Drop for ServeGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_data_file(dir: &Path) -> std::path::PathBuf {
    let p = dir.join("d.nt");
    std::fs::write(&p, "<http://ex/a> <http://ex/p> <http://ex/b> .\n").unwrap();
    p
}

/// Poll-connect until `addr` accepts *and* `/readyz` returns 200, or panic
/// after `timeout`. Since HDB-124 the socket binds before the startup data
/// load runs (so a readiness probe can observe "up but not ready"), so a bare
/// connect no longer implies the data is queryable — every test that queries
/// loaded data must wait for `/readyz`.
fn wait_for_connect(addr: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if TcpStream::connect(addr).is_ok() && http_get(addr, "/readyz").0 == 200 {
            return;
        }
        if Instant::now() >= deadline {
            panic!("no ready listener on {addr} within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A short grace period is enough to prove `addr` is NOT the bound address:
/// `serve` binds synchronously before printing anything, so if the winning
/// layer bound elsewhere, an immediate connect attempt here reliably refuses.
fn assert_not_listening(addr: &str) {
    assert!(
        TcpStream::connect(addr).is_err(),
        "expected nothing listening on {addr}, but connect succeeded"
    );
}

/// `serve` never exits on success (it serves forever), so `assert_cmd`'s
/// wait-for-completion helpers don't apply here — spawn the compiled binary
/// directly via `std::process::Command` and prove the bind by connecting.
fn spawn_serve(args: &[&str], env: &[(&str, &str)]) -> ServeGuard {
    let mut cmd = StdCommand::new(env!("CARGO_BIN_EXE_serve"));
    cmd.args(args)
        .env_remove("HORNDB_CONFIG")
        .env_remove("HORNDB_SERVER__BIND")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    ServeGuard(cmd.spawn().unwrap())
}

/// GET `path`, returning `(status, raw response head+body)`. Same
/// hand-rolled style as `http_post_sparql_query` below — used by the
/// HDB-124 coverage to poll `/readyz` and check for the `x-request-id`
/// response header without a `reqwest` dev-dependency.
fn http_get(addr: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).unwrap();
    let resp = String::from_utf8_lossy(&resp).into_owned();
    let status = resp
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, resp)
}

/// Minimal hand-rolled HTTP/1.1 client (no `reqwest` dev-dependency, matching
/// this crate's existing "avoid the extra dep in tests" style, e.g. the
/// percent-decoder in `server/query.rs`): POST a raw
/// `application/sparql-query` body and return `(status, body)`.
/// `Connection: close` makes end-of-response detectable by EOF.
fn http_post_sparql_query(addr: &str, path: &str, query: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let body = query.as_bytes();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/sparql-query\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).unwrap();
    let resp = String::from_utf8_lossy(&resp).into_owned();
    let status = resp
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = resp
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

/// HDB-112: `serve --data` did not collect `.nq`/`.trig` files at all (only
/// `.nt`/`.ttl`), so a dataset-format catalog — one named graph per
/// dataset — could not be loaded at server start. Proves the startup path
/// now routes an `.nq` file's quads to their own named graphs: a two-graph
/// `.nq` file loads, and a `GRAPH <g> { ... }` query against each graph
/// returns only that graph's triples.
#[test]
fn nquads_data_file_loads_named_graphs() {
    let dir = tempdir().unwrap();
    let data = dir.path().join("d.nq");
    std::fs::write(
        &data,
        "<http://ex/a> <http://ex/p> <http://ex/b> <http://ex/g1> .\n\
         <http://ex/c> <http://ex/p> <http://ex/d> <http://ex/g2> .\n",
    )
    .unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server]\nbind = \"127.0.0.1:18479\"\n").unwrap();

    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ],
        &[],
    );
    wait_for_connect("127.0.0.1:18479", Duration::from_secs(10));

    let (status1, body1) = http_post_sparql_query(
        "127.0.0.1:18479",
        "/query",
        "SELECT ?s ?o WHERE { GRAPH <http://ex/g1> { ?s <http://ex/p> ?o } }",
    );
    assert_eq!(status1, 200, "body: {body1}");
    assert!(body1.contains("http://ex/a"), "body: {body1}");
    assert!(body1.contains("http://ex/b"), "body: {body1}");
    assert!(
        !body1.contains("http://ex/c") && !body1.contains("http://ex/d"),
        "GRAPH <g1> must not see g2's triple: {body1}"
    );

    let (status2, body2) = http_post_sparql_query(
        "127.0.0.1:18479",
        "/query",
        "SELECT ?s ?o WHERE { GRAPH <http://ex/g2> { ?s <http://ex/p> ?o } }",
    );
    assert_eq!(status2, 200, "body: {body2}");
    assert!(body2.contains("http://ex/c"), "body: {body2}");
    assert!(body2.contains("http://ex/d"), "body: {body2}");
    assert!(
        !body2.contains("http://ex/a") && !body2.contains("http://ex/b"),
        "GRAPH <g2> must not see g1's triple: {body2}"
    );
}

#[test]
fn binds_config_file_value_when_no_env_or_flag() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server]\nbind = \"127.0.0.1:18471\"\n").unwrap();

    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ],
        &[],
    );

    wait_for_connect("127.0.0.1:18471", Duration::from_secs(10));
}

#[test]
fn env_var_overrides_config_file_bind() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server]\nbind = \"127.0.0.1:18472\"\n").unwrap();

    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ],
        &[("HORNDB_SERVER__BIND", "127.0.0.1:18473")],
    );

    wait_for_connect("127.0.0.1:18473", Duration::from_secs(10));
    assert_not_listening("127.0.0.1:18472");
}

#[test]
fn cli_flag_overrides_env_and_config_file() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server]\nbind = \"127.0.0.1:18474\"\n").unwrap();

    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
            "--bind",
            "127.0.0.1:18476",
        ],
        &[("HORNDB_SERVER__BIND", "127.0.0.1:18475")],
    );

    wait_for_connect("127.0.0.1:18476", Duration::from_secs(10));
    assert_not_listening("127.0.0.1:18474");
    assert_not_listening("127.0.0.1:18475");
}

#[test]
fn unknown_config_key_exits_nonzero_naming_the_source() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server]\nbnid = \"oops\"\n").unwrap();

    let assert = Command::cargo_bin("serve")
        .unwrap()
        .args([
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ])
        .env_remove("HORNDB_CONFIG")
        .env_remove("HORNDB_SERVER__BIND")
        .assert()
        .failure();

    let output = assert.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("bnid"),
        "stderr should name the bad key: {stderr}"
    );
    assert!(
        stderr.contains("config.toml"),
        "stderr should name the source file: {stderr}"
    );
}

#[test]
fn out_of_range_value_exits_nonzero_naming_the_source() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    // `query_timeout` only accepts a HumanDuration string ("30s"); this value
    // fails the units parser (SPEC-26 S2 out-of-range/invalid-value case).
    std::fs::write(
        &cfg,
        "[server.limits]\nquery_timeout = \"not-a-duration\"\n",
    )
    .unwrap();

    let assert = Command::cargo_bin("serve")
        .unwrap()
        .args([
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ])
        .env_remove("HORNDB_CONFIG")
        .env_remove("HORNDB_SERVER__BIND")
        .assert()
        .failure();

    let output = assert.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config.toml"),
        "stderr should name the source file: {stderr}"
    );
}

#[test]
fn explicit_config_flag_pointing_at_missing_file_exits_nonzero() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let missing = dir.path().join("does-not-exist.toml");

    let assert = Command::cargo_bin("serve")
        .unwrap()
        .args([
            "--data",
            data.to_str().unwrap(),
            "--config",
            missing.to_str().unwrap(),
        ])
        .env_remove("HORNDB_CONFIG")
        .env_remove("HORNDB_SERVER__BIND")
        .assert()
        .failure();

    let output = assert.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does-not-exist.toml"),
        "stderr should name the missing file: {stderr}"
    );
}

/// PLAN-28-03 Task 2: `AppState.config` must reflect the loaded
/// `[server.limits]`. `rdf12` is the observable half of `SparqlConfig` at
/// this point in SPEC-28 phase 3 (`default_graph` is threaded but not yet
/// consumed by the executor — PLAN-28-03 Task 3): with `rdf12 = true` in the
/// config file, an RDF 1.2 triple-term pattern over `/query` must be
/// accepted rather than rejected.
#[test]
fn rdf12_config_flows_to_appstate_cfg() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        "[server]\nbind = \"127.0.0.1:18477\"\n[server.limits]\nrdf12 = true\n",
    )
    .unwrap();

    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ],
        &[],
    );
    wait_for_connect("127.0.0.1:18477", Duration::from_secs(10));

    let query =
        "SELECT ?s WHERE { ?s <http://ex/claims> <<( <http://ex/Bob> <http://ex/age> 30 )>> }";
    let (status, body) = http_post_sparql_query("127.0.0.1:18477", "/query", query);
    assert_eq!(
        status, 200,
        "rdf12 = true in config must let a triple-term pattern through: {body}"
    );
}

/// The flip side of `rdf12_config_flows_to_appstate_cfg`: with no
/// `[server.limits].rdf12` set (default `false`), the same triple-term
/// query must still 400 — proving the earlier test's 200 came from the
/// config value actually reaching `AppState.config`, not from the handler
/// ignoring `rdf12` altogether.
#[test]
fn rdf12_defaults_to_off_rejecting_triple_term_patterns() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server]\nbind = \"127.0.0.1:18478\"\n").unwrap();

    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ],
        &[],
    );
    wait_for_connect("127.0.0.1:18478", Duration::from_secs(10));

    let query =
        "SELECT ?s WHERE { ?s <http://ex/claims> <<( <http://ex/Bob> <http://ex/age> 30 )>> }";
    let (status, body) = http_post_sparql_query("127.0.0.1:18478", "/query", query);
    assert_eq!(
        status, 400,
        "default AppState.config must reject triple-term patterns: {body}"
    );
    assert!(body.contains("triple-term"), "body: {body}");
}

/// SPEC-28 S3/D2: an unrecognized `[server.limits].default_graph` value is
/// startup-fatal. `default_graph` is a serde-level enum
/// (`horndb_config::DefaultGraph`), so the rejection comes from
/// `horndb_config::load()` itself and carries the same source (file + key)
/// attribution as its siblings below (`unknown_config_key_...`,
/// `out_of_range_value_...`) — SPEC-26 S1's requirement, gotten for free
/// instead of by hand (contrast `[simd].max_isa`, a free string checked in
/// `serve.rs`, which names the value but not the file).
#[test]
fn invalid_default_graph_exits_nonzero_naming_the_source() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[server.limits]\ndefault_graph = \"bogus\"\n").unwrap();

    let assert = Command::cargo_bin("serve")
        .unwrap()
        .args([
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ])
        .env_remove("HORNDB_CONFIG")
        .env_remove("HORNDB_SERVER__BIND")
        .assert()
        .failure();

    let output = assert.get_output();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config.toml"),
        "stderr should name the source file: {stderr}"
    );
    assert!(
        stderr.contains("default_graph"),
        "stderr should name the bad key: {stderr}"
    );
    assert!(
        stderr.contains("bogus"),
        "stderr should name the bad value: {stderr}"
    );
}

/// HDB-124, end to end against the real binary: `/healthz` answers while the
/// socket is up, `/readyz` flips to 200 once the startup load finishes (it
/// starts false — see `server::health::tests` for that half, unit-level,
/// since the tiny fixture here loads too fast to reliably observe the false
/// window over a real socket), every response carries `x-request-id`, and a
/// SIGTERM drains and exits 0 well inside the configured drain timeout.
#[test]
fn healthz_readyz_and_sigterm_drain() {
    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());

    let mut cmd = StdCommand::new(env!("CARGO_BIN_EXE_serve"));
    cmd.args([
        "--data",
        data.to_str().unwrap(),
        "--bind",
        "127.0.0.1:18480",
        // Short so a hung drain fails the test quickly rather than timing
        // out the whole suite; no in-flight request here, so an orderly
        // shutdown should finish in well under this.
        "--shutdown-drain",
        "2s",
    ])
    .env_remove("HORNDB_CONFIG")
    .env_remove("HORNDB_SERVER__BIND")
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();

    wait_for_connect("127.0.0.1:18480", Duration::from_secs(10));

    let (status, _) = http_get("127.0.0.1:18480", "/healthz");
    assert_eq!(status, 200, "/healthz must answer while the process is up");

    // /readyz must eventually flip to 200 (the real signal set at the end of
    // the startup load), bounded so a regression to "never ready" fails
    // instead of hanging.
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut ready_status, mut ready_resp) = http_get("127.0.0.1:18480", "/readyz");
    while ready_status != 200 {
        if Instant::now() >= deadline {
            panic!("/readyz never reached 200: last response {ready_resp:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
        let r = http_get("127.0.0.1:18480", "/readyz");
        ready_status = r.0;
        ready_resp = r.1;
    }
    assert!(
        ready_resp.to_ascii_lowercase().contains("x-request-id"),
        "every response must carry x-request-id: {ready_resp}"
    );

    let kill_status = StdCommand::new("kill")
        .args(["-s", "TERM", &child.id().to_string()])
        .status()
        .expect("send SIGTERM to the serve process");
    assert!(kill_status.success(), "kill -TERM itself failed to run");

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(exit) = child.try_wait().unwrap() {
            assert!(
                exit.success(),
                "a clean SIGTERM drain must exit 0, got {exit:?}"
            );
            return;
        }
        if Instant::now() >= wait_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("serve did not exit within 5s of SIGTERM (drain timeout was 2s)");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// SPEC-26 S3 (HDB-65) end to end, against the real `serve` binary: a hot key
/// edited on disk takes effect on the next request, a bad edit keeps the
/// previous config live, and a changed restart-only key is stored and logged
/// rather than re-applied.
///
/// `rdf12` is the hot key under test because it is cleanly binary over HTTP —
/// the same triple-term query is a 400 with it off and a 200 with it on, so a
/// status flip is unambiguous proof the handler read the *new* config.
#[test]
fn live_reload_applies_hot_keys_keeps_bad_edits_out_and_flags_restart_only() {
    const ADDR: &str = "127.0.0.1:18481";
    const MOVED_ADDR: &str = "127.0.0.1:18482";
    const TRIPLE_TERM_QUERY: &str =
        "SELECT ?s WHERE { ?s <http://ex/claims> <<( <http://ex/Bob> <http://ex/age> 30 )>> }";

    let dir = tempdir().unwrap();
    let data = write_data_file(dir.path());
    let cfg = dir.path().join("config.toml");
    let write_cfg = |body: &str| {
        std::fs::write(
            &cfg,
            format!("[reload]\ndebounce = \"50ms\"\n[server]\nbind = \"{ADDR}\"\n{body}"),
        )
        .unwrap();
    };
    write_cfg("[server.limits]\nrdf12 = false\n");

    // stderr goes to a file rather than /dev/null so the "requires restart"
    // line is observable — it is the only signal a restart-only change made.
    let log = dir.path().join("serve.err");
    let mut cmd = StdCommand::new(env!("CARGO_BIN_EXE_serve"));
    cmd.args([
        "--data",
        data.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
    ])
    .env_remove("HORNDB_CONFIG")
    .env_remove("HORNDB_SERVER__BIND")
    .stdout(Stdio::null())
    .stderr(Stdio::from(std::fs::File::create(&log).unwrap()));
    let _guard = ServeGuard(cmd.spawn().unwrap());
    wait_for_connect(ADDR, Duration::from_secs(10));

    /// Poll `/metrics` until it contains `needle`, or panic.
    fn wait_for_metric(addr: &str, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (_, body) = http_get(addr, "/metrics");
            if body.contains(needle) {
                return;
            }
            if Instant::now() >= deadline {
                panic!("metric {needle:?} never appeared; last scrape:\n{body}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    let (status, body) = http_post_sparql_query(ADDR, "/query", TRIPLE_TERM_QUERY);
    assert_eq!(status, 400, "rdf12 starts off: {body}");
    assert!(
        http_get(ADDR, "/metrics")
            .1
            .contains("config_active_generation 1"),
        "the startup config is generation 1"
    );

    // 1. Hot key: flip rdf12 on. The next request must see it.
    write_cfg("[server.limits]\nrdf12 = true\n");
    wait_for_metric(ADDR, "config_active_generation 2");
    wait_for_metric(ADDR, "config_reload_total{result=\"applied\"} 1");
    let (status, body) = http_post_sparql_query(ADDR, "/query", TRIPLE_TERM_QUERY);
    assert_eq!(
        status, 200,
        "a hot [server.limits] key must take effect on the next request: {body}"
    );

    // 2. Bad edit: an unknown key fails validation. The live config must not
    //    move — if it reverted to the built-in default, rdf12 would be off
    //    again and the query would 400.
    write_cfg("[server.limits]\nrdf_twelve = true\n");
    wait_for_metric(ADDR, "config_reload_total{result=\"rejected\"} 1");
    let (status, body) = http_post_sparql_query(ADDR, "/query", TRIPLE_TERM_QUERY);
    assert_eq!(
        status, 200,
        "a rejected reload must keep the previous config live: {body}"
    );
    assert!(
        http_get(ADDR, "/metrics")
            .1
            .contains("config_active_generation 2"),
        "a rejected reload is not a new generation"
    );

    // 3. Restart-only key: a changed bind is stored and logged, never rebound.
    std::fs::write(
        &cfg,
        format!(
            "[reload]\ndebounce = \"50ms\"\n[server]\nbind = \"{MOVED_ADDR}\"\n\
             [server.limits]\nrdf12 = true\n"
        ),
    )
    .unwrap();
    wait_for_metric(ADDR, "config_active_generation 3");
    assert_not_listening(MOVED_ADDR);
    let (status, _) = http_post_sparql_query(ADDR, "/query", TRIPLE_TERM_QUERY);
    assert_eq!(status, 200, "the original bind must keep serving");

    let stderr = std::fs::read_to_string(&log).unwrap();
    assert!(
        stderr.contains("[server].bind") && stderr.contains("requires restart to take effect"),
        "a changed restart-only key must say so on stderr:\n{stderr}"
    );
}

/// Write a `config.toml` that turns named-graph reasoning on with the
/// GraphBLAS backend, without `--materialize`.
#[cfg(feature = "reasoner")]
fn write_graphblas_views_config(dir: &Path, addr: &str) -> std::path::PathBuf {
    let cfg = dir.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[server]\nbind = \"{addr}\"\n\
             [reasoning]\nenabled = true\nbackend = \"graphblas\"\n\
             spine = [\"http://ex/spine/\"]\n"
        ),
    )
    .unwrap();
    cfg
}

/// `[reasoning].backend` reaches the named-graph views: with `graphblas`
/// configured, a server that never runs `--materialize` still reports it.
/// That the views then close with it is pinned by the unit tests in
/// `src/reasoning/derive.rs`.
#[cfg(all(feature = "reasoner", feature = "graphblas"))]
#[test]
fn reasoning_views_start_with_the_graphblas_backend() {
    const ADDR: &str = "127.0.0.1:18483";
    let dir = tempdir().unwrap();
    let cfg = write_graphblas_views_config(dir.path(), ADDR);
    let data = write_data_file(dir.path());
    let _guard = spawn_serve(
        &[
            "--data",
            data.to_str().unwrap(),
            "--config",
            cfg.to_str().unwrap(),
        ],
        &[],
    );
    wait_for_connect(ADDR, Duration::from_secs(30));
    let (_, metrics) = http_get(ADDR, "/metrics");
    assert!(
        metrics.contains("horndb_reasoning_backend{backend=\"graphblas\"} 1"),
        "{metrics}"
    );
}

/// On a build without the feature, the same config stops `serve` at startup
/// and names the feature. Before HDB-364 the views ignored the key and used
/// rule firing.
#[cfg(all(feature = "reasoner", not(feature = "graphblas")))]
#[test]
fn reasoning_views_reject_graphblas_without_the_feature() {
    let dir = tempdir().unwrap();
    let cfg = write_graphblas_views_config(dir.path(), "127.0.0.1:18484");
    let data = write_data_file(dir.path());
    let out = StdCommand::new(env!("CARGO_BIN_EXE_serve"))
        .args(["--data", data.to_str().unwrap()])
        .args(["--config", cfg.to_str().unwrap()])
        .env_remove("HORNDB_CONFIG")
        .env_remove("HORNDB_SERVER__BIND")
        .output()
        .unwrap();
    assert!(!out.status.success(), "serve should have failed: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("`graphblas` feature"), "{stderr}");
}
