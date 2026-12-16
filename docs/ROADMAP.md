# Roadmap: Warp 10 on InfluxDB 3

Goal: existing Warp 10 clients and WarpScript programs run unchanged against influxftl, with InfluxDB 3 Core as storage. Registered function names alone do not establish compatibility.

Compatibility baseline: Warp 10 **3.5.0**. The reference checkout also contains one later commit; additions from that revision need separate conformance cases. Last updated: 2026-12-16.

## Implemented

- WarpScript runtime with 2193 registered names; behavioral gaps remain.
- HTTP execution, metadata lookup (`/api/v0/find`), text ingress (`/api/v0/update`), bounded reads (`/api/v0/fetch`), metadata replacement (`/api/v0/meta`), bounded deletion (`/api/v0/delete`), check/health, and OPTIONS. FIND has four output formats. UPDATE supports scalar text, continuations, gzip, numeric timeshift and opt-in attributes, with explicit resource bounds.
- Bounded HTTP FETCH supports scoped Quasar reads, inclusive time ranges, counts/pagination, skip/timestep/step thinning, and text/fulltext/tsv/fulltsv/raw/null output. Selector, series, point, candidate and response-byte limits fail closed. JSON/wrapper, mixed stored types within the requested range, and other unsupported options are explicitly refused; this is not full FETCH compatibility.
- HTTP FETCH additionally supports presence-based `dedup` for text/fulltext/tsv/fulltsv/raw, including per-format count order, adjacent tuple equality, final-point preservation and bounded work. Exhausted consecutive text decoders requiring a synthetic null record are explicitly refused. Physical decoder chunking remains outside the GTS API; live endpoint proof is still required.
- HTTP DELETE supports header-only Quasar write authentication, inclusive numeric/ISO ranges, presence-based dry-run/deleteall, redacted metadata output and 100-series/8 MiB conservative budgets. Memory validates the same scoped selection before mutation under one lock; third-party backends must implement the new default-refusing bounded contract. Influx destructive deletion stays refused. GET/POST/HEAD can mutate; HEAD is not a dry-run.
- HTTP META supports literal metadata, replacement/clear order, stamped write identities and gzip with explicit body/record/buffer bounds. Full replacements preserve empty strings; delta HTTP is refused and backend writes are not transactional.
- Quasar read/write token codec, expiry, application/token revocation snapshots and configured capability grants. Configured datastore functions enforce read/write principals, stamped write identities and scoped reads. The exact `warp10.expose.owner.producer=true` setting and token `.expose` both expose owner/producer labels in authorized results. Unsupported policies fail closed.
- Memory storage and an InfluxDB 3 adapter. Encoder updates preserve same-tick input order. Core writes explicitly disable partial line acceptance. FETCH preserves exact buckets at nanosecond-domain edges; metadata writes read one latest snapshot per exact identity instead of class-wide history.
- A restored live Warp 10 3.5.0 lane compares 34 deterministic interpreter programs, with strict success-only comparisons, version checks and binary/program hashes. All 34 match; this does not certify data endpoints or all WarpScript functions.
- Disposable Core 3.12.3 probes verify multiline strings, same-timestamp merging, seven-day reads, omitted JSON nulls, auto-creation, table-name reuse, batching and HTTP 413. Live Rust tests cover authenticated HTTP UPDATE → FIND → script FETCH and HTTP FETCH on Core, including text/fulltext/raw output and mixed-type refusal.

These are bounded implementations, not a finished drop-in replacement. Without Quasar configuration, script datastore tokens still retain legacy permissive behavior; the HTTP data endpoints refuse unconfigured authentication. InfluxDB destructive scoped deletion is refused.

## Remaining work, in order

1. **Complete data endpoints.** Extend bounded HTTP FETCH beyond its explicit refusals; port `sfetch` and `splits`, finish DELETE's backend/policy parity, then close explicit FIND/UPDATE/META refusals. Match methods, parameter/header precedence, gzip, text/fulltext/JSON/raw/wrapper output, statuses and limits. Compare with the 3.5.0 oracle, not only the Rust implementation.
2. **Complete token and policy enforcement.** Add safe revocation refresh, host banned/default attributes, token hooks/scopes/time/count limits, MetaSet authorization and other currently refused policies. Keep capability and endpoint credentials separate from data credentials. Cover every alternate read/write path.
3. **Finish storage semantics.** Verify persisted/compacted Core history, schema evolution and retries. Implement range and partial-series deletion without crossing tenant boundaries. Address unsupported labels/timestamps, metadata races, byte-sized batches, 429/5xx handling and read-query scaling. Do not infer persisted behavior from fresh in-memory buffers.
4. **Close WarpScript gaps.** Replace remaining stubs and partial behavior, support refused datastore parameters and configurable time units, and compare ordering, numeric edge cases and errors against the oracle. Keep per-function status honest.
5. **Port operational services.** Config-file loading, local/remote macro repositories and WarpFleet, WebSocket endpoints, runner, metrics and Datalog compatibility remain work toward the full replacement. Reproduce externally observable behavior rather than porting the old storage engine or JVM internals.
6. **Make deployment production-ready.** Bound connection concurrency and worker bookkeeping, apply configured runtime limits, validate TLS/proxy arrangements, graceful shutdown, container defaults, observability, backups and restore. Eliminate permissive data access from production configurations without silently breaking embedding APIs.
7. **Prove migration and release.** Repeatable oracle goldens with version/image provenance; real Core integration including restart/compaction; restart-safe export/replay and per-series verification. Close all coverage gaps and run the complete quality gate before a release.

## Validation status

On 2026-12-16, HTTP FETCH `format=null` passed empty-sink, dedup, validation and authorization
tests; the full offline all-feature workspace test/doctest suite, formatting, and strict
all-target/all-feature Clippy passed. No new live endpoint comparison is claimed.

The earlier HTTP FETCH TSV/fullTSV increment passed exact-format, deduplication and expanded-byte
budget tests under the same gate.

The previous 2026-12-16 global owner/producer exposure increment passed focused FIND/FETCH/DELETE
and configured-script tests, the full offline all-feature workspace test/doctest suite, formatting,
and strict all-target/all-feature Clippy. No new live endpoint comparison is claimed.

On 2026-12-15, the DELETE/dedup increment passed the full offline all-feature workspace test
suite (2,601 tests/doctests), formatting, all-target/all-feature checks and strict Clippy, cached
offline dependency security checks, and Kani (336 checks, 12 harnesses). Focused public tests
include 35 HTTP FETCH, 24 HTTP DELETE and 9 DELETE-principal/backend tests; HTTP DELETE also
passed ten consecutive full-target runs. Offline security checks do not refresh the advisory database.
The follow-up `cargo xtask coverage` still fails the unchanged 100% per-file gate in **30 files**.
`delete_api.rs`, `fetch_api.rs` and `datastore_auth.rs` have 100% lines/regions/functions;
`datastore.rs` has 100% lines/functions and 99.87% regions. Reports are in
`target/coverage/html/index.html`. No green release gate is claimed.
The documented Warp 10 and Core loopback endpoints were unreachable, and rootless Podman commands
timed out, so no new live endpoint or persisted-storage proof is claimed. Existing containers and
unrelated untracked work were preserved.

The previous full `cargo xtask dev-check` recorded on 2026-12-11, including bounded FETCH and META, passed audit, compilation, formatting, Clippy and tests, then failed the unchanged **100% per-file coverage** requirement in **31 files**. No green release gate is claimed. A separate Kani run passed **336 checks across 12 harnesses**. A later rerun after the empty-attribute fix exceeded its 120-second command deadline, so it is not recorded as a pass. Those harnesses do not prove the HTTP endpoints.

On 2026-12-11, `INFLUXFTL_TEST_INFLUXDB3_URL=http://127.0.0.1:18181 cargo test -p influxftl --test influxdb3 -- --nocapture --test-threads=1` passed **9/9 tests** against the existing disposable `influxftl-core-compat-20261211`, using only `influxftl_it`. Coverage includes scalar same-tick replacement, encoded strings, stamped identities and attribute replacement, independent read-token scope, private authentication failures, homogeneous HTTP FETCH formats/ranges/counts, mixed-type refusal, and HTTP META empty-string preservation/clearing without changing datapoints. The test target also passed `cargo check`, strict Clippy and a file-scoped formatting check; existing vendored `rstar` lifetime warnings remain. These are live Core checks, not Warp 10 oracle or restart/compaction validation.

The restored oracle passed 34/34 live comparisons. Its driver passed 36 offline tests normally and under `python -O`, Ruff and strict mypy 2.4.1 checks through an isolated `uv` tool environment. `docs/WARP10_COMPATIBILITY.md` records the programs, runtime and local snapshot identity; original upstream-image provenance is unverified.

The disposable Core lane and its unverified cases are recorded in `docs/INFLUXDB3_COMPATIBILITY.md`. Endpoint and storage contracts are in `docs/DATASTORE.md`. Live **data-endpoint** oracle comparison and full persisted-storage coverage remain required; interpreter comparisons and source inspection do not substitute for those.

## Working constraints

- Finish and test one coherent item at a time; commit each step. Never push.
- Parallel agents have disjoint write scopes. Preserve unrelated work and files.
- Use public production APIs for integration tests; no test hooks or weakened gates.
- Provision disposable fixtures autonomously. Never use production data or log/store secrets.
