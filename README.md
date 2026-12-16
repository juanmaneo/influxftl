**⚠️ Work in progress.**

# influxftl

WarpScript for InfluxDB 3. It is a Rust port of WarpLib, the function library of [Warp 10](https://github.com/senx/warp10-platform). InfluxDB 3 Core replaces Warp 10's storage engine, which is not ported.

Goal: WarpScript programs that run on Warp 10 run unchanged on data stored in InfluxDB 3.

## 1. Status

- All 2193 Warp 10 function names are registered. Per-function status: [docs/FUNCTIONS.md](docs/FUNCTIONS.md).
- Registered does not mean identical. Known differences: [docs/DIVERGENCES.md](docs/DIVERGENCES.md).
- HTTP: exec, find, fetch, update, meta, bounded delete, check and health. Data endpoints require Quasar tokens. FETCH supports bounded text/fulltext/tsv/fulltsv/raw/pack/null reads with deduplication; META replaces attributes. DELETE supports scoped previews and atomic bounded Memory deletion; destructive InfluxDB deletion remains refused. JSON/wrapper fetch and delta META are refused. This is not yet a full network replacement.
- Not ported: the Warp 10 storage engine, Datalog, Plasma, the runner service, HFiles, full Warp 10 token-policy parity, on-disk macro repositories, remote WarpFleet, and Java-only features (`JAVA`, Py4J, class-loader `EXT`), which are absent or refused.
- Configured Quasar tokens enforce read/write identities, label restrictions, expiry and startup revocations. Full token-policy parity and automatic revocation reload are unfinished. Without Quasar configuration, script datastore tokens are still ignored; HTTP data endpoints refuse access.

## 2. Architecture

| Crate | Role |
|---|---|
| `warpscript` | WarpScript runtime and WarpLib. Storage agnostic, no I/O. Embeddable with your own `Datastore`. |
| `influxftl` | Binary: CLI, HTTP endpoint and the InfluxDB 3 datastore. |
| `xtask` | Developer tasks: `cargo xtask <task>`. |

**Compatibility.** The reference is Warp 10 at revision `b5764364679f6ccc40a23632e352d134fab1c2eb`. Its Java sources are read-only sparse checkouts in `reference/` (git-ignored). The port aims to match Warp 10 exactly: stack signatures, type coercions, error messages, text formats and microsecond ticks.

**Mapping to InfluxDB 3.**

| Warp 10 | InfluxDB 3 |
|---|---|
| Class | Table |
| Label | Tag. Labels named `time`, `value_type`, `value_l`, `value_d`, `value_b`, `value_s`, `hhcode` or `elevation` are refused |
| Tick (µs) | `time` (ns) |
| Value | `value_type` (`l`, `d`, `b`, `s`) and its column: `value_l`, `value_d`, `value_b` or `value_s` |
| Location | `hhcode`. `0x0145014501450145` when absent |
| Elevation (mm) | `elevation`. `i64::MIN` when absent |
| Attributes | Rows of `_influxftl_series`; latest snapshot wins. Writes look up one latest row per exact series identity, not class history |
| Datastore token | With Quasar configured: read/write principals and label-only access constraints, with unsupported policies refused (below). Without it: script tokens are deliberately ignored; HTTP data endpoints refuse access. InfluxDB 3 itself authenticates with `INFLUXDB3_AUTH_TOKEN` |

**Limits on InfluxDB 3:**

- With Quasar configured, destructive InfluxDB `DELETE` fails closed (a scoped dry run is supported). Without Quasar, `DELETE` over all time (`NULL NULL`) drops a class table only when every series is selected; tick ranges and partial-table selectors fail.
- InfluxDB 3 Core has no series index. `FIND` and `FETCH` scan the tag columns of a table, and `FETCH` runs one query per series. Expect slow reads on tables with very many series or rows.
- `FETCH` intersects microsecond ranges with signed 64-bit nanoseconds without widening edge ticks; pre/post boundaries stay relative to the requested range. Some `FETCH` and `FIND` parameters remain explicitly refused.
- Writes explicitly disable Core's partial line acceptance. Fresh, memory-only Core 3.12.3 checks cover multiline strings, same-timestamp replacement, seven-day reads and table-name reuse; persisted/compacted history remains unverified. Reproduce with [the disposable compatibility check](docs/INFLUXDB3_COMPATIBILITY.md).

## 3. Getting started

Requires the Rust toolchain pinned in `rust-toolchain.toml`.

```sh
# Run a script file.
cargo run -p influxftl -- run examples/hello.mc2

# Evaluate a one-liner. The stack is printed as JSON, top first.
cargo run -p influxftl -- eval "1 2 + 'hello' 2 ->LIST"    # [[3,"hello"]]
```

Serve the HTTP endpoint on `127.0.0.1:8080` (`--listen ADDR` changes it):

```sh
cargo run -p influxftl -- serve
curl --data-binary "40 2 +" http://127.0.0.1:8080/api/v0/exec    # [42]
```

`POST /api/v0/exec` answers `200` with the stack as JSON, top first, and the `X-Warp10-Elapsed` and `X-Warp10-Ops` headers. A failing script answers `500` with `X-Warp10-Error-Line` and `X-Warp10-Error-Message`, as in Warp 10. A path parameter `/api/v0/exec/<symbol>=<url-encoded script>` stores the script's single result in `<symbol>` before the body runs. Each accepted HTTP connection has a 30-second read and write inactivity timeout; a stalled client is disconnected, while active transfers may continue beyond 30 seconds.

`/api/v0/find` authenticates the read token before validating selectors. A nonpositive effective result count (`gcount` overriding `limit`) skips selector parsing and directory access after authentication. Text preserves the original label block even when only hidden identities remain; HEAD suppresses response bodies even for early decoding/framing failures. [The metadata API contract](docs/DATASTORE.md#http-apiv0find) lists supported parameters and remaining refusals.

`POST /api/v0/update` accepts UTF-8 GTS text (`tick/latitude:longitude/elevation class{labels} value`) using a configured Quasar write token in `X-Warp10-Token`. Values can change type from line to line; repeated ticks follow input order. Attributes require `ingress.parse.attributes=true` in `INFLUXFTL_CONFIG`; without opt-in, attribute blocks are refused rather than discarded. The shared parser's scalar mode refuses extended values before conversion or recursive decoding. Requests are capped at 2,048 points and an 8 MiB expanded-buffer accounting budget, checked before retaining metadata copies; excess returns `413` without writing. These are deliberate bounded-ingress divergences, separate from the 64 MiB body limit. Success is `200` with an empty body. The [text ingress contract](docs/DATASTORE.md#http-post-apiv0update) lists its bounded support and safety differences from Warp 10.

`/api/v0/fetch` requires a configured Quasar read token, using the header before the query/form `token` (unlike FIND). It accepts selectors, time bounds or end/count, series and point pagination, `format=text|fulltext|tsv|fulltsv|raw|pack|null` (pack also takes `maxsize`, `suffix` and `chunksize`), and presence-based `dedup` (including `dedup=false`). Deduplication follows per-format count ordering and never refills suppressed points. Authorization and label-only scope precede pagination; owner/producer identities stay hidden unless `.expose` is present or `warp10.expose.owner.producer` is exactly `true` in host configuration. Limits are 16 selectors, 100 selected series, 1,000 points per series, 10,000 output points, and 8 MiB output/expanded-series accounting. Bounded native thinning also limits candidate work; exceeding a bound returns `413` with no partial data. Like script `FETCH`, thinning applies skip, timestep eligibility/anchor advancement, step, then count; even eligible points discarded by step advance the timestep anchor. JSON (missing keyed labels IDs), wrapper (signed fetch/IDs), mixed stored types, backend request options and other unsupported options return `400`. See the [fetch contract](docs/DATASTORE.md#http-apiv0fetch) for exact semantics, limits and backend caveats.

`/api/v0/delete` requires a configured Quasar write token in `X-Warp10-Token`, one selector and either paired inclusive microsecond/ISO `start`/`end` bounds or the `deleteall` confirmation flag. **GET, POST and HEAD can delete data; only the presence of `dryrun` prevents mutation** (`dryrun=false` is still a preview). HEAD suppresses the response body, not deletion. Memory checks the entire scoped selection against 100-series and 8 MiB metadata/output budgets before mutation under one lock. InfluxDB supports scoped previews but refuses destructive requests rather than dropping tenant-shared tables. See the [DELETE contract](docs/DATASTORE.md#http-apiv0delete) for supported options and remaining gaps.

Other commands: `functions` (registered functions), `help`, `version`.

**InfluxDB 3 Core.** The database is created by the first write.

```sh
export INFLUXFTL_DATASTORE=influxdb3
export INFLUXDB3_DATABASE_NAME=warp
export INFLUXDB3_HOST_URL=http://127.0.0.1:8181      # default
export INFLUXDB3_AUTH_TOKEN=apiv3_<token>            # only if the server needs one

cargo run -p influxftl -- eval "NEWGTS 'cpu' RENAME { 'host' 'a' } RELABEL 10 NaN NaN NaN 42 ADDVALUE 'token' UPDATE [ 'token' 'cpu' { } 100 100 ] FETCH"
```

**In memory**, for trying things out. Data is lost when the process exits:

```sh
INFLUXFTL_DATASTORE=memory cargo run -p influxftl -- serve
```

**Embedding** the runtime:

```rust
use warpscript::{Error, Stack, Value};

fn main() -> Result<(), Error> {
    let mut stack = Stack::new();
    stack.exec("1 2 +")?;
    assert_eq!(stack.peek()?, &Value::Long(3));
    Ok(())
}
```

## 4. Configuration and security

The binary reads these once, at startup.

| Variable | Purpose |
|---|---|
| `INFLUXFTL_DATASTORE` | `influxdb3` or `memory`. Unset: no datastore, so datastore functions fail |
| `INFLUXDB3_HOST_URL` | InfluxDB 3 URL. Default `http://127.0.0.1:8181` |
| `INFLUXDB3_DATABASE_NAME` | Database. Required with `influxdb3` |
| `INFLUXDB3_AUTH_TOKEN` | InfluxDB 3 token, sent as a bearer token |
| `INFLUXFTL_HTTP_BEARER_TOKEN` | Bearer token required on `/api/v0/exec`. Mandatory for a non-loopback listener |
| `INFLUXFTL_CAPABILITIES` | JSON object of capabilities granted to every script |
| `INFLUXFTL_CONFIG` | JSON object of WarpScript configuration properties, including optional Quasar keys and TRL settings below |
| `INFLUXFTL_METASETS_KEY` | AES key for MetaSets: `hex:` with 32, 48 or 64 digits, or `base64:` for a 16, 24 or 32-byte key. Overrides `warp.aes.metasets` |
| `INFLUXFTL_CAPADD_TOKENS` | Legacy exact-token map of `.cap:` attributes for `CAPADD` and `X-Warp10-Capabilities`; explicit entries override Quasar, bypassing expiry and revocation |

`INFLUXFTL_CAPABILITIES` and `INFLUXFTL_CONFIG` map strings to strings. `INFLUXFTL_CAPADD_TOKENS` maps strings to objects of strings.

Secure scripts (`SECURE`, `UNSECURE`, `EVALSECURE`) need an AES key in `INFLUXFTL_CONFIG`. Without one, they fail:

```sh
INFLUXFTL_CONFIG='{"warp.aes.scripts":"hex:<32, 48 or 64 hex digits>"}'
```

The key may also be `base64:` encoded. `warp.aes.securescripts` is accepted as a legacy alias, used only when `warp.aes.scripts` is absent. An invalid selected key stops startup.

### Quasar tokens

`CAPADD` and the `X-Warp10-Capabilities` header share the host token resolver. It first checks `INFLUXFTL_CAPADD_TOKENS` for an exact match (including entries with empty attribute maps). Otherwise, when Quasar is configured, it accepts authenticated, unexpired Warp 10 read or write tokens and grants only their `.cap:` attributes. Tokens without attributes are valid no-ops. Invalid, expired or revoked tokens are denied; request capability tokens are validated before the script runs. Without either configuration, capability tokens are denied. Existing capability grant precedence is unchanged.

Set keys as string properties in `INFLUXFTL_CONFIG`, injected through the environment or a secret manager:

| Property | Contract |
|---|---|
| `warp.hash.token` | 16-byte SipHash token key |
| `warp.aes.token` | 16, 24 or 32-byte AES token wrapping key |
| `warp.hash.app` | 16-byte SipHash application-id key (`SIPHASH_APPID`, not the token-hash slot) |
| `warp.trl.dir` | Optional directory loaded synchronously once at startup; no automatic reload |
| `warp.trl.startup.delay` | Only `0` is supported, requiring a usable `warp.trl.dir`; other values fail startup |
| `warp.trl.scan.period` | Unsupported: explicitly setting it fails startup rather than implying periodic reload |

These property names and key sizes were verified against the Warp 10 `3.5.0` tag (`WarpDist.extractKeys` and `QuasarConfiguration`). All three keys are required if **any** of these six properties is present, even with a legacy token map. Keys accept `hex:` or standard padded `base64:` data (ASCII whitespace is accepted in Base64, data URIs are not). Missing, undecodable or wrong-length selected keys fail startup with typed errors retaining decoding/length causes, without printing key values. OSS-wrapped keys and other keystore encodings are not supported. The host does not provision keys or issue tokens; use trusted tooling and matching keys.

Without `warp.trl.dir`, Quasar checks integrity and expiry only: there is **no revocation checking**. With a directory, the host selects the newest `<warp>.<read|write|full>.<timestamp>-<md5>.trl` file per `<warp>.<type>` and merges them;  token hashes and `+application` revocations apply to both read and write tokens, for capabilities and datastore access. A missing/unreadable directory, no matching file, or any malformed/unreadable selected file fails startup, with no partial list or fail-open grace period. Even an empty revocation list needs a correctly named file (a comment-only file suffices). This is stricter than the reference's partial/error-tolerant loader. The md5 in filenames is not verified. Changes to files or keys do not affect an existing `HostConfig`: restart the binary or construct a new configuration to reload. There is no host configuration for application refresh cutoffs, no delayed startup or periodic scanning; the reference's default 60000 ms scan period is not implemented.

This is legacy Quasar cryptography, not an independently audited security boundary. The capability resolver API exposes only acceptance or denial. Datastore validation retains typed `AuthorizationError` and `QuasarError` causes through the public execution API (`ScriptError::cause` / `Error::source`); HTTP messages do not expose decoding details or token values. Startup errors retain typed causes too. There is no practical token-size limit in the codec itself.

### Configured datastore principals (bounded slice, not full parity)

This slice was checked against the **3.5.0 tag**: [`Tokens.labelSelectorsFromReadToken`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/continuum/Tokens.java), the FIND/FETCH implementations, and the ingress/standalone update, metadata and [DELETE handlers](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/standalone/StandaloneDeleteHandler.java). UPDATE/META/DELETE script functions delegate to endpoints in that reference; the endpoint authorization matters too.

Configuring Quasar installs a **separate datastore token resolver** on every host-created stack (CLI and HTTP, including path-parameter execution). `FIND`/`FETCH` require read tokens; `UPDATE`/`META`/`DELETE` require write tokens. Integrity, token type, expiry and the configured startup TRL snapshot are checked on each use, including empty writes and DELETE dry runs. `INFLUXFTL_CAPADD_TOKENS`, `CAPADD`, request capability grants and HTTP bearer authentication **never substitute for a datastore token**.

| Operation | Enforced contract |
|---|---|
| `FIND`, `FETCH` | All token owner, producer and application restrictions are conjunctive; multiple values within a field are alternatives. UUIDs must be exactly 16 bytes and become canonical UUID labels. Application names are literals, not regexes. Empty restriction lists deliberately mean unrestricted access, as in 3.5.0. |
| Read token labels | Positive exact/plain and regex selectors match **actual labels only**, never attributes. Absence (`''` or `=`) requires the name to be absent from both labels and attributes. Token constraints replace conflicting script selectors; script `.owner`/`.producer`/`.app` selectors are discarded, as in `Tokens.labelSelectorsFromReadToken`. Scope is enforced before pagination and data reads. |
| `UPDATE`, `META` | Token labels are literal values and override script labels. `.owner`, `.producer`, `.app` are stamped from the validated token after those labels; script values cannot forge identity. Owned copies are stamped, not the caller's GTS/encoder. |
| `DELETE` | Requires producer equal to owner. Scope is owner + application + literal token labels; stored producers may vary, but a caller's `.producer` filter still narrows the selection, matching the 3.5.0 ingress endpoint. Memory rechecks scope under its mutation lock, for both range and whole-series deletion. Expected-count lookup and deletion remain separate operations, not a transaction. InfluxDB permits scoped dry runs but refuses destructive scoped deletion: table drops cannot isolate concurrent tenants. |
| Aliases/output | `FINDSETS`, `FINDSTATS`, typed FETCH variants, encoder FETCH, encoder UPDATE and `METADIFF` use the same enforcement. Read results and DELETE dry runs hide `.owner`/`.producer` unless `.expose` is present, regardless of its string value, or `warp10.expose.owner.producer` is exactly `true` in host configuration. |
| Denials | Presence of `.nofind`, `.nofetch`, `.noupdate`, `.nometa`, `.nodelete` denies the relevant operation regardless of value; `.nofind` also denies FETCH. |

**Fail-closed gaps:** configured execution refuses `METASET` creation and FETCH with a `metaset` parameter, nonempty read hooks, true lookup/Groovy/dataviz flags, any `maxFetchSize`, nonempty write indices and empty write application names. Unsupported dot-prefixed attributes (including `.scope`, time/count/boundary policies, size/age limits and tenant prefixes) and the non-dot persistence policies `accel.nocache` / `accel.nopersist` reject the token for datastore use; they are not silently ignored. `.cap:` attributes and other non-dot descriptive attributes impose no datastore policy. False legacy flags and empty hooks/indices add no policy. Host properties `warp.token.banned.attributes`, `warp.token.read.attributes.default` and `warp.token.write.attributes.default` also fail startup rather than being ignored, even without Quasar keys. These refusals and positive label-only matching are deliberate divergences, not full policy, plugin, quota, billing or tenancy parity. No periodic revocation refresh is added.

**Embedding/defaults:** `Stack::new()`, `HostConfig::default()` and host configurations without Quasar deliberately preserve the previous permissive behavior: datastore token strings are ignored and no identity labels are added. A legacy capability map alone does not enable datastore authorization. Embedders opt in with the production `DatastoreTokenResolver` / `Stack::set_datastore_token_resolver` API; its decoder must validate tokens. Backend `Datastore::find_scoped`, `fetch_scoped` and `delete_scoped` methods default to typed refusal, never fallback to unscoped operations. Memory implements all three; InfluxDB implements the two reads. Direct Rust datastore calls are trusted storage APIs, not authentication endpoints.

**Migration:** data written without enforcement has no principal labels and is not automatically assigned to a tenant. Restricted tokens will not see it unless its real labels satisfy their constraints; an intentionally unrestricted read token can still read it. Backfill identities only through a trusted migration, and do not mix permissive and configured host entry points on a security-sensitive datastore.

### Security

- **No TLS.** The built-in server speaks plain HTTP. Listen on loopback, or put a TLS-terminating proxy in front. A non-loopback listener refuses to start without `INFLUXFTL_HTTP_BEARER_TOKEN`.
- **The bearer token protects only `/api/v0/exec`.** `/api/v0/check` and `/health` stay public. The token is not a Warp 10 token and grants no capabilities.
- **Datastore authorization is bounded.** Quasar-configured host execution enforces the principal slice above and refuses unsupported policies. `/api/v0/find` and `/api/v0/fetch` require a validated Quasar read token via `X-Warp10-Token` or the `token` parameter; without Quasar they return `403`, never permissive metadata or datapoints. Prefer the header because query/form credentials may appear in proxy logs. `POST /api/v0/update` and `POST /api/v0/meta` require a validated write-token header and stamp its identity. META accepts literal `class{labels}{attributes}` lines, gzip and `{}` to clear attributes; it validates the complete batch before writing. It limits bodies/retained metadata to 8 MiB and records to 2,048. Empty-valued attributes are preserved; delta META is refused. Backend failures are not transactional. The exec bearer and capability grants do not authorize any data endpoint. Scripts without Quasar still deliberately ignore datastore tokens: do not expose an unconfigured or mixed permissive/configured datastore as tenant-isolated.
- **Capabilities are grants, not authentication.** `INFLUXFTL_CAPABILITIES` applies to every script that the process runs.
- **InfluxDB 3 over plain HTTP.** The client refuses `https://` rather than downgrading it. Use a trusted network or a TLS-terminating proxy, because `INFLUXDB3_AUTH_TOKEN` travels on that connection.
- **Request headers.** `X-Warp10-ExposeHeaders: <symbol>` puts the request headers into that symbol. The older `X-Warp10-Expose-Headers` spelling also works. `Authorization`, `Proxy-Authorization`, `Cookie` and `X-Warp10-Capabilities` are never exposed.
- **Secrets.** Keep tokens and keys out of source control and command lines. Inject them through the environment or a secret manager.

## 5. Quality gates

Run `cargo xtask dev-check` before calling work done. No git hook runs it.

| Command | Runs |
|---|---|
| `dev-check` | `security-audit`, `check`, `fmt`, `clippy`, `test`, `coverage` and `proof`, in that order. Stops at the first failure |
| `security-audit` | `cargo deny` (licenses, advisories, bans, sources) and `cargo audit` |
| `check` | `cargo check` on the workspace, all targets and features, `--locked` |
| `fmt` | `cargo fmt --check` |
| `clippy` | Clippy, with warnings as errors |
| `test` | The test suite |
| `coverage` | `cargo llvm-cov`. Fails unless every file is at 100% lines, regions and functions |
| `proof` | Kani proofs (`crates/warpscript/src/proofs.rs`) |
| `functions` | Regenerates [docs/FUNCTIONS.md](docs/FUNCTIONS.md) |

- Test files, `proofs.rs` and `xtask` are not measured by coverage.
- The Kani proofs cover Java-compatible arithmetic, number detection, the OPB64 alphabet and `java.util.Random`.
- `deny.toml` allows only licenses compatible with Apache-2.0, denies yanked crates and known advisories, and accepts crates.io as the only registry. `rstar` is patched from a local copy in `vendor/rstar/`. Accepted advisories are listed, with reasons, in `deny.toml`.

Live compatibility checks (separate from the gate):

```sh
cargo build --locked -p influxftl --bin influxftl
python3 -B xtask/warp10_compatibility.py --oracle-url http://127.0.0.1:18080
INFLUXFTL_TEST_INFLUXDB3_URL=http://127.0.0.1:18181 cargo test -p influxftl --test influxdb3 -- --test-threads=1
```

The oracle check requires Warp 10 3.5.0 and compares 34 interpreter programs; it does not certify data endpoints. The Core tests write disposable fixtures to `influxftl_it`. Oracle setup and provenance: [docs/WARP10_COMPATIBILITY.md](docs/WARP10_COMPATIBILITY.md).

`dev-check` takes several minutes. Run it detached, so that closing the editor does not kill it:

```sh
setsid nohup cargo xtask dev-check > /tmp/devcheck.log 2>&1 &
```

## 6. Docker, Podman, Buildah

```sh
docker build -t influxftl .        # or: podman build, buildah build
podman build --target dev -t influxftl-dev . && podman run --rm influxftl-dev
```

The `Dockerfile` is plain OCI. Its stages:

- `runtime`: the default, last stage. Minimal Debian image, non-root user.
- `dev`: toolchain plus cargo-deny, cargo-audit, cargo-llvm-cov and Kani. Its default command runs `cargo xtask dev-check`.
- `builder`: builds the release binary.

Build args: `RUST_VERSION` (default `1.99.1`; keep it equal to `rust-toolchain.toml`) and `DEBIAN_VERSION` (default `bookworm`).

## 7. Development

To port a function:

1. Read the Java source in `reference/warp10/`.
2. Implement it in `crates/warpscript/src/functions/<group>.rs` and add it to that module's `FUNCTIONS` table. A new group goes in `TABLES` in `functions/mod.rs`.
3. Add tests in `<group>_tests.rs` that cover every branch.
4. Run `cargo xtask functions`, then `cargo xtask dev-check`.

Full guide: [docs/PORTING.md](docs/PORTING.md).

Code rules: [docs/RUST_RULES.md](docs/RUST_RULES.md). In short:

- No `unsafe`.
- No `unwrap`, `expect` or `panic` in library code. Errors are typed with `thiserror` and propagated with `?`.
- NaN and infinities are refused where values enter or leave the evaluator. Inside it they are `DOUBLE` values, as in Warp 10.

Keep every commit green: `cargo xtask dev-check` must pass.

## 8. License and credits

influxftl is licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

A file derived from another work starts with a header that names the work. Apache-2.0 requires modified files to say so. The Warp 10 form is:

```rust
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.
```

Third-party works:

| Work | License | Used for |
|---|---|---|
| [Warp 10](https://github.com/senx/warp10-platform), SenX S.A.S. | Apache-2.0 | WarpLib: names, semantics, algorithms, error messages |
| [GeoXP](https://github.com/senx/geoxplib), SenX S.A.S. | Apache-2.0 | HHCode geo indexing (`geoxp.rs`) |
| [InfluxDB 3 Core](https://github.com/influxdata/influxdb), InfluxData | MIT or Apache-2.0 | Runtime dependency only, used over its HTTP API. No InfluxDB source is included |
| [mustache.java](https://github.com/spullara/mustache.java) 0.9.6 | Apache-2.0 | `TEMPLATE` |
| [Apache Commons Math](https://commons.apache.org/math/) 3.6.1 | Apache-2.0 | `cmath.rs`, `interpolation.rs`, `curvefit.rs`, `distribution.rs` |
| [Bouncy Castle](https://www.bouncycastle.org) | MIT-style | `ARGON2`, `openpgp/` |
| [Pyrolite](https://github.com/irmen/pickle) 4.30 | MIT | `->PICKLE`, `PICKLE->` |
| fdlibm (Sun Microsystems) | Permissive Sun notice | `jmath.rs`: inverse and hyperbolic trigonometry, and other `Math` functions |
| Noto Sans, Noto Serif, Noto Sans Mono | SIL OFL 1.1 | Glyph advance widths of the Processing typography functions |
| Joda-Time, Jackson, Guava | Apache-2.0 | Behaviour reproduced for dates, JSON and encodings |
| [Processing](https://github.com/processing/processing4) core | LGPL-2.1 | Not a dependency. The `P*` functions are written from observed behaviour |

Java behaviour is re-implemented from public specifications and checked against the JDK. No OpenJDK code is used.

Warp 10, WarpScript, WarpLib, WarpFleet, Geo Time Series and SenX are trademarks of SenX S.A.S. InfluxDB and InfluxData are trademarks of InfluxData, Inc. They are used only to describe compatibility. This project is not endorsed by SenX or InfluxData.

WarpScript, WarpLib and the Geo Time Series model are the work of SenX and the Warp 10 community. influxftl ports that work, on top of Rust crates such as RustCrypto, chrono, geo, image and fancy-regex.
