# Roadmap: drop-in replacement for Warp 10

Goal: an existing Warp 10 client or WarpScript program runs unchanged against influxftl on InfluxDB 3 Core.

Reference: Warp 10 revision `b5764364679f` (one commit after tag 3.5.0). Oracle: the Warp 10 3.5.0 container (see decision 1).

Last verified: 2026-12-10.

## Status

| Area | Today |
|---|---|
| WarpScript | 2193 names registered. 18 are stubs and 21 are partial. `docs/FUNCTIONS.md` counts all of them as ported, so "2193 / 2193" means registered, not identical |
| HTTP | `POST /api/v0/exec`, `/api/v0/check` and `GET /health`. 11 of 13 Warp 10 endpoints are missing |
| Tokens | Accepted and ignored. No Quasar verification anywhere |
| Config | Environment variables only. Warp 10 reads `etc/conf.d/*.conf`. `warpscript.max*` keys are never read |
| Storage | InfluxDB 3 Core. Unbounded reads and same-tick replace are not verified on Core |
| Docker | Image has ENTRYPOINT only. With no arguments it prints a count and exits 0. `serve` binds 127.0.0.1 |
| Gates | The p521 security advisory is fixed. The coverage gate still fails on existing gaps |

## Phases

Each phase ends with its exit criteria met and `cargo xtask dev-check` green. One step per commit. Never push.

| Phase | Work | Exit |
|---|---|---|
| P0 Safety | Refuse to serve a datastore without a bearer token, or gate writes (decision 3). Socket read and write timeouts. Cap connections. Stop keeping finished thread handles. Drop `Access-Control-Allow-Origin: *` from exec. Read `warpscript.max*` and `.hard` from config, with the standalone template values as defaults (100000 ops). Docker: default `serve`, bind `0.0.0.0` only with a token, `EXPOSE 8080`. | `security-audit` passes. Each fix has a test |
| P1 Conformance | Decide the oracle version (decision 1). Record image digest and Warp 10 revision in every golden. `cargo xtask conformance`: goldens under `tests/conformance/` with a manifest, offline `--check`, oracle-backed `--regenerate`. Replace port-snapshot expectations (`pk_accept.json`, `/tmp` paths) with oracle or Java-recorded records | A fresh clone runs `dev-check` and `conformance --check` with no ignored files |
| P2 Core spike | Disposable `influxdb:3.12.3-core`. Test: LF and CR in string fields; same tick, same tags (replace or keep); reuse of deleted-table names; `format=json` nulls; database auto-create; reads over 72 h; batch limits; 413 and 429 statuses | Results written in `docs/DATASTORE.md`. Decision 2 closed |
| P3 Storage | Per P2 result: time-bounded reads, or a series registry with read-side dedupe. Write attributes only when they change. FETCH as one query per class and time chunk, not per series. Define range DELETE (Core deletes whole tables only). Writes: `accept_partial=false`, retry 429 and 5xx, keep-alive, byte-sized batches. Fix the end-tick bound near 1677 (`store.rs:449-450`). Encoder same-tick ordering fixed in `crates/warpscript/src/functions/datastore.rs` (consecutive type runs; see `docs/DATASTORE.md`); live Core replacement remains unverified | Store tests on a fake and on a live Core lane. Oracle goldens for FETCH, FIND and META |
| P4 HTTP data API | `update`, `find`, `fetch`, `sfetch`, `delete`, `meta`, `splits`. OPTIONS on all paths. GTS text parser for update, gzip. Output formats `text`, `fulltext`, `json`, `raw`, `wrapper` | Each endpoint has oracle-compared golden tests and a curl example in the docs |
| P5 Tokens | Quasar codec: palindromic SipHash, AES key wrap, OPB64, Thrift read and write. TRL loader. Check order: revoked token id, expiry, app revocation. Enforce on HTTP and datastore functions. `CAPADD` uses real tokens. Needs your keys: `warp.hash.token`, `warp.hash.app`, `warp.aes.token` | Known-answer tests from Java test vectors (SipHash and OPB64 first). Token round trip |
| P6 WarpScript sweep | Close stub and partial functions. Accept the datastore parameters refused today (`gts`, `extra`, `typeattr`, `selpairs`, `active.after`, `quiet.after`, `sample`, `wtimestamp`, `ttl`, `showuuid`). Match label order (Warp 10 iterates a hash map). Fix CAPDEL and CAPGET default precedence, or the doc (Java: grants beat defaults). Review math ulp differences (DIVERGENCES 5.1) | `FUNCTIONS.md` has a status column. No open P0 in `DIVERGENCES.md` |
| P7 Config and ops | Read `etc/conf.d`-style files with `--config`. Env allowlist; secrets stay in env. Log levels. Graceful shutdown on SIGTERM. Healthcheck. Metrics (decision 7). Backup runbook for InfluxDB 3 Core | Container runs from a config file. SIGTERM drains requests. Runbook tested by a restore |
| P8 Migration | Path A: export with `/api/v0/fetch?format=fulltext&showattr=true`, replay through `/api/v0/exec` with `UPDATE` in chunks. Requires re-runnable replace, proven in P2. Fix the collision between class names and deleted-table names first. Freeze source writes with `warp.update.disabled`. Verify each class by counts and value samples | Dry run on a copy of real data. Counts match per class |
| P9 Hardening | TLS: document a terminating proxy, or add rustls. Coverage to 100% (batches B1 to B5 in the coverage report). Remove dead-code candidates. Rules cleanup: `anyhow` out of the library, `Result<_, String>` in `call.rs`, `io::Error::other(text)`, `let _ =` review. NOTICE: add `rstar` and `heapless` | `dev-check` green. Release image |

## Out of scope unless you say so

- WebSocket endpoints: `plasma`, `streamupdate`, `mobius`, `interactive` (decision 8).
- Runner, WarpFleet remote macros, Datalog, LevelDB and FDB admin functions.
- Warp 10 storage formats. We do not read LevelDB.

## Decisions needed

1. **Oracle version.** Keep the 3.5.0 image and mark REXECX and REXECZX as reference-only, or rebuild the oracle at `b57643646`.
2. **Storage model.** Time-bounded reads, or a series registry. Decide after P2.
3. **Datastore without a bearer token.** Refuse to start, or start with a warning.
4. **Missing TRL.** Fail closed (recommended), or fail open like Warp 10.
5. **Time units.** Keep µs only and reject other settings (current plan), or implement ms and ns scaling.
6. **Test layout.** About 200 `#[cfg(test)] mod X_tests;` declarations. Confirm that separate test files satisfy rule 6.1.
7. **Metrics.** Sensision-compatible output, or none.
8. **WebSocket endpoints.** In scope or out.

## Working rules

- One step per commit. `cargo xtask dev-check` green before each commit. Never push.
- Parallel work only with disjoint write scopes.
- Oracle probes are read-only. No secrets in logs, commits or docs.
- Effective defaults follow the standalone template (what the oracle runs), not the Java code defaults.
