# influxftl

WarpScript for InfluxDB 3. It is a Rust port of WarpLib, the function library of [Warp 10](https://github.com/senx/warp10-platform). InfluxDB 3 Core replaces Warp 10's storage engine, which is not ported.

Goal: WarpScript programs that run on Warp 10 run unchanged on data stored in InfluxDB 3.

## 1. Status

- All 2193 Warp 10 function names are registered. Per-function status: [docs/FUNCTIONS.md](docs/FUNCTIONS.md).
- Registered does not mean identical. Known differences: [docs/DIVERGENCES.md](docs/DIVERGENCES.md).
- Not a full network replacement. The HTTP endpoints are `POST /api/v0/exec`, `/api/v0/check` and `GET /health`. There is no `/api/v0/update` or `/api/v0/find`: scripts write with `UPDATE` and read with `FETCH` and `FIND`.
- Not ported: the Warp 10 storage engine, Datalog, Plasma, the runner service, HFiles, datastore token authorization, on-disk macro repositories, remote WarpFleet, and Java-only features (`JAVA`, Py4J, class-loader `EXT`), which are absent or refused.
- `warpscript::quasar` is a codec for Warp 10 3.5.0 read and write tokens, now used by the host for `CAPADD` and request capability tokens when configured (see below). It checks integrity, expiry and, through `decode_read_with_trl` and `decode_write_with_trl`, a caller-supplied revocation snapshot (`TokenRevocationList::parse(text, app_key)` accepts token hashes and `+app` application revocations, hashing application names with the `SIPHASH_APPID` key as Warp 10 does; `set_application_refresh` supplies issuance cutoffs). TRL entries accept LF, CRLF and bare CR line endings as in the reference. `TokenRevocationList::load_directory(dir, app_key)` loads a snapshot once from a directory of `<warp>.<read|write|full>.<timestamp>-<md5>.trl` files: like the 3.5.0 loader it reads only the newest file per `<warp>.<type>` and merges them, but any unreadable or malformed selected file, or no TRL file, is an error and returns no partial list. It does not verify the md5 in the name or reload periodically; callers must handle errors and stale snapshots, and reapply refresh cutoffs when reloading. The `decode_read_unvalidated` and `decode_write_unvalidated` methods check integrity but not expiry or revocation; callers must check expiry with `ensure_unexpired_at` and apply revocation and authorization checks before use. The host wiring grants capabilities only: no automatic TRL reload, no datastore authorization, no policies or owner/producer/application/label access-right checks. The refresh cutoff API is caller-managed: the Warp 10 3.5.0 reference checks cutoffs but has no source that populates them.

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
| Attributes | Rows of table `_influxftl_series`. The latest row of a series is current |
| Datastore token | Accepted and ignored, even when Quasar capability validation is configured. InfluxDB 3 is authenticated with `INFLUXDB3_AUTH_TOKEN` |

**Limits on InfluxDB 3:**

- `DELETE` over all time (`NULL NULL`) drops the table of a class, and only when the selector selects every series of that table. A tick range, or a selector that leaves out a series, fails.
- InfluxDB 3 Core has no series index. `FIND` and `FETCH` scan the tag columns of a table, and `FETCH` runs one query per series. Expect slow reads on tables with very many series or rows.
- Some `FETCH` and `FIND` parameters are refused with an error. The list is in [docs/DATASTORE.md](docs/DATASTORE.md).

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

### Quasar capability tokens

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

Without `warp.trl.dir`, Quasar checks integrity and expiry only: there is **no revocation checking**. With a directory, the host uses the codec's newest-file-per-`<warp>.<type>` snapshot loader described above; token hashes and `+application` revocations apply to both read and write capability tokens. A missing/unreadable directory, no matching file, or any malformed/unreadable selected file fails startup, with no partial list or fail-open grace period. Even an empty revocation list needs a correctly named file (a comment-only file suffices). This is stricter than the reference's partial/error-tolerant loader. The md5 in filenames is not verified. Changes to files or keys do not affect an existing `HostConfig`: restart the binary or construct a new configuration to reload. There is no host configuration for application refresh cutoffs, no delayed startup or periodic scanning; the reference's default 60000 ms scan period is not implemented.

This is legacy Quasar cryptography, not an independently audited security boundary. The existing resolver API exposes only acceptance or denial, so runtime decoding causes are intentionally reduced to a generic invalid-token response. Startup errors retain typed causes. There is no practical token-size limit in the codec itself. **None of this enforces datastore tokens or token-scoped data access.**

### Security

- **No TLS.** The built-in server speaks plain HTTP. Listen on loopback, or put a TLS-terminating proxy in front. A non-loopback listener refuses to start without `INFLUXFTL_HTTP_BEARER_TOKEN`.
- **The bearer token protects only `/api/v0/exec`.** `/api/v0/check` and `/health` stay public. The token is not a Warp 10 token and grants no capabilities.
- **Datastore tokens are still not enforced.** Datastore functions accept any string as a token and ignore it, so there is no per-token data access control, even with Quasar configured. Only `CAPADD` and `X-Warp10-Capabilities` use the capability-token resolver described above. Do not expose the datastore as though Quasar restricted its data access.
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
