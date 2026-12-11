# Live Warp 10 3.5.0 compatibility lane

`xtask/warp10_compatibility.py` compares the **same public WarpScript program**
on a real Warp 10 oracle (`POST /api/v0/exec`) and a local `influxftl eval -`
child. It is standard-library-only Python 3.12+, offline-testable, read-only,
and independent of the Rust quality gate. No production hooks are installed.

There are no stored golden answers. A live `REV` must return exactly
`["3.5.0"]` before any comparison programs or eval children run. Each program
must then succeed on **both** implementations. Identical HTTP errors, child
failures, malformed JSON, or connection failures never count as matches.

## Reproduce against the preserved local oracle

The existing `w10` container and all its storage must be preserved. Do not
remove, recreate, reset, import over, or replace it. Do not pull a replacement
image under its mutable tag. These commands inspect only safe identity fields,
not environment, configuration, keys, tokens, container logs, or image history:

```sh
podman container inspect w10 --format 'name={{.Name}} status={{.State.Status}} image_id={{.Image}} image_name={{.ImageName}} ports={{json .NetworkSettings.Ports}}'
podman image inspect be2eeda2c49eca2172bf7be545dd91cc207696df8fd209854d1aa53807a287d1 --format 'id={{.Id}} created={{.Created}} digests={{json .RepoDigests}} tags={{json .RepoTags}}'
```

If stopped, resume through user systemd so the oracle survives the requesting
terminal's lifetime:

```sh
systemd-run --user --unit=influxftl-oracle-20261211-resume --remain-after-exit -p KillMode=none podman start w10
```

That exact unit was created during restoration. If it already exists and the
container later needs resuming, reuse it with
`systemctl --user restart influxftl-oracle-20261211-resume.service` rather than
attempting to create another unit with the same name. Do not stop the oracle
as part of test cleanup. Inspect runtime version without printing process
arguments or configuration:

```sh
podman exec w10 java -version
```

Build the current source immediately before comparing; the driver does not
build implicitly and does not certify source freshness itself:

```sh
cargo build --locked -p influxftl --bin influxftl
python3 -B xtask/warp10_compatibility.py --oracle-url http://127.0.0.1:18080
```

The default executable is the repository's `target/debug/influxftl`, regardless
of working directory. `--binary /absolute/path/to/influxftl` overrides it.
The report records its SHA-256, each program's SHA-256, the oracle's live
version response, each execution outcome, and successful stack JSON.
Image provenance is **not** inferred from an HTTP version string.

List case IDs without contacting anything, or select a small subset:

```sh
python3 -B xtask/warp10_compatibility.py --list-cases
python3 -B xtask/warp10_compatibility.py --oracle-url http://127.0.0.1:18080 --case parse.continuation --case selection.timeclip_bounds
```

### Network, authentication and process boundaries

- `--oracle-url` is mandatory for live comparisons. It accepts only numeric
  loopback HTTP(S) **origins**, including IPv6. Paths, URL credentials, queries,
  fragments, non-loopback addresses, and hostnames are refused. The exec path
  is fixed. There are no redirects, retries, proxies, or netrc lookups.
- If a local reverse proxy requires a bearer, supply it via the environment
  variable `WARP10_ORACLE_BEARER_TOKEN`, populated by your existing secret
  mechanism. There is deliberately no token CLI argument. No datastore token
  is required; bearer auth here is not a Warp 10 read/write principal.
- Programs are fixed, credential-free constants, sent on HTTP bodies and child
  stdin, never child argv. There is no arbitrary-script/file option. Reports
  omit scripts, HTTP error/header text, and child stderr. Error evidence uses
  kinds, status/exit codes, exception class/errno where available, byte counts,
  and hashes. Successful response strings are also bearer-redacted before
  serializing the report. Do not add credential-bearing programs to the catalog.
- `--timeout` defaults to 5 seconds and must be finite, positive, and at most
  30 seconds. HTTP has a socket timeout plus a joined wall-deadline timer that
  shuts down the connected socket, including during slow header/body reads.
  Each eval child has a `communicate` timeout and is killed and reaped on expiry.
  All selected cases run, even after individual case failures; `REV` failure
  stops the lane immediately. A complete 34-case run has up to 35 HTTP requests
  and 34 children, not one shared total deadline.
- Each child receives only `PATH` (the OS default), `LANG=C.UTF-8`, and `TZ=UTC`.
  Ambient `INFLUXFTL_CONFIG`, datastore, token/key, and CALL settings are **not**
  inherited. This intentionally exercises the unconfigured public interpreter,
  not the parent's production host or an InfluxDB instance.
- Program size is at most 16 KiB. Accepted JSON responses are at most 128 KiB.
  HTTP reads stop at that bound plus one byte; `body_truncated` identifies this
  limited evidence, whose hash/byte count describe the received prefix only.
  Child output is collected before checking its size. The executable must be
  trusted: this lane is not an OS sandbox or a memory limit for malicious
  binaries, and the fixed programs do not spawn other processes.
- Stdout is one JSON report; stderr contains only case IDs/verdicts and safe
  setup diagnostics. Exit status is **0** for all matches, **1** for any value
  difference or case execution failure, **2** for invocation/setup/version
  failure. There are no expected-failure exemptions or silent skips.

## Comparison semantics

Decode strict UTF-8 JSON arrays, keeping all numbers as exact `Decimal`s.
Reject duplicate object keys, raw JSON `NaN`/infinities, non-array stacks,
malformed input, excessive nesting, and unrepresentable decimal exponents.

Only object member order, JSON whitespace/escape spelling, and mathematically
equivalent finite numeric spelling (`1`, `1.0`, `1e0`) are ignored. Array/stack/
series/point order, strings, null, booleans versus numbers, exact large integer
values, and negative numeric zero are preserved. There is no float tolerance,
rounding, Unicode normalization, blanket sorting, or GTS field removal.

JSON cannot preserve every WarpScript numeric type, so dedicated public
`TYPEOF` and `TOSTRING` programs test decimal scale and decimal/double cutoffs.
Nonfinite values are compared through public `TOSTRING`, not by conflating
JSON null with NaN. Binary and nested encoder values use public `->HEX`.

## Cases and coverage limits

The parser programs reuse the public programs already in
`crates/warpscript/src/functions/gts_parse_tests.rs` and `encoders_tests.rs`,
**not their stored expectations**. Time selection programs follow existing
`gts_time_tests.rs` semantics. The repository has no separate ready-to-run
live Warp 10 fixture runner or external conformance fixture bundle to reuse.

The exact 34 case IDs, also available from `--list-cases`, are:

| Group | Cases |
|---|---|
| Stack (1) | `stack.order` |
| Numeric (4) | `numeric.long_wrap`, `numeric.large_integer`, `numeric.division_remainder`, `numeric.signed_zero` |
| Scalar/extended value parsing (9) | `parsevalue.long_bounds`, `parsevalue.decimal_scale`, `parsevalue.double_cutoff`, `parsevalue.nonfinite`, `parsevalue.booleans`, `parsevalue.unicode_plus`, `parsevalue.binary`, `parsevalue.nested_encoder`, `parsevalue.extended_geo` |
| Datastore text grammar via public PARSE (12) | `parse.continuation`, `parse.line_endings`, `parse.comments_trim`, `parse.attributes`, `parse.group_boundaries`, `parse.string_coercion`, `parse.location_elevation`, `parse.negative_tick`, `parse.escaped_name`, `parse.extended_binary`, `parse.extended_nested`, `parse.empty` |
| In-memory GTS selection (4) | `selection.timeclip_bounds`, `selection.timeclip_storage_order`, `selection.shrink_first`, `selection.shrink_last` |
| Collections (4) | `collection.sublist_stride`, `collection.sublist_negative`, `collection.flatten`, `collection.map_null_bool` |

Important limits, rather than implied coverage:

- `PARSE`/`PARSEVALUE` use the interpreter's **extended** value grammar. Binary,
  nested encoder, HHCode, and quaternion acceptance here is intentional. These
  programs cannot invoke or validate the scalar-only HTTP ingress restriction
  (`ValueMode::Scalar`), its value-boundary hardening, or its typed refusals.
- `TIMECLIP` and `SHRINK` test actual public GTS boundary/order behavior, not
  the datastore's `thin_range`. No claim is made about combined FETCH
  `skip`/`step`/`timestep` anchors, backend pagination, scalar-only update HTTP,
  authentication, or persisted writes. Validating those against this oracle
  would require a separately authorized data/principal fixture. This lane
  neither reads existing stored user series nor writes fixture data.
- This is a selected compatibility lane, not certification of all WarpScript
  functions, JVM behavior, or datastore/HTTP compatibility.

## Observed restoration and live result

On **2026-12-11**, the existing snapshot was resumed without deleting or
replacing any container or data:

| Evidence | Observed value |
|---|---|
| Container / state | `w10` / running |
| Published exec listener | `127.0.0.1:18080` to container `8080/tcp` |
| Snapshot tag | `localhost/w10-oracle-snapshot:latest` |
| Local immutable image ID | `be2eeda2c49eca2172bf7be545dd91cc207696df8fd209854d1aa53807a287d1` |
| Local snapshot RepoDigest | `localhost/w10-oracle-snapshot@sha256:b852362ae7f872f88efd9727745f2eff0511a9735dc8d9505f11602532046a90` |
| Image creation timestamp | `2026-12-10 09:29:55.8116229 +0000 UTC` |
| Live public `REV` | `["3.5.0"]` |
| Container Java | OpenJDK `1.8.0_442-b06` (Temurin); 64-bit Server VM `25.442-b06` |
| Latest parent-built target binary SHA-256 | `6ea5d9beee84be0ded99241c69a8381be901f6b2b13eca52d2d11a93ade6fc1b` |
| Comparison | **34 matches, 0 divergences, 0 execution failures** |

The snapshot image has no recorded parent in its inspected image metadata.
The local ID/RepoDigest identify this preserved snapshot; they do **not**
establish an upstream publisher, registry digest, signed release, or build
recipe. Its original upstream-image provenance remains unverified. No image
history, environment, configuration, key material, or token was dumped to
obtain these observations.

## Offline validation

No oracle, Podman, Cargo, external package, or network service is needed for
the tests. They use owned loopback fixtures and short-lived fake executables
below the same public HTTP/process APIs as production. Fake replies are only
transport/driver tests; they are never compatibility goldens for the live lane.
The suite checks exact-number/type/order handling, refusal to match equal
failures, version gating, typed network/process errors, response bounds,
source/secret-safe reporting, slow-header wall deadlines, environment
isolation, frozen/slotted records, preserved URL exception causes, and
killing/reaping a real timed-out child. Child I/O failures remain distinct
from spawn failures; interruption also reaps the child and propagates.

```sh
python3 -B -m unittest xtask.tests.test_warp10_compatibility
python3 -B -O -m unittest xtask.tests.test_warp10_compatibility
```

For a syntax check without leaving bytecode in the source tree, select an
existing writable directory outside the repository for `PYTHONPYCACHEPREFIX`:

```sh
PYTHONPYCACHEPREFIX=/tmp python3 -m py_compile xtask/warp10_compatibility.py xtask/tests/test_warp10_compatibility.py
ruff format --check --no-cache
ruff check --no-cache
```

The final validation run passed **36 tests normally and 36 under `python -O`**,
`py_compile`, Ruff formatting, and the full mandated Ruff rule selection with
**preview enabled** (79-column code, 72-column doc/comment limit, standard test
exemptions for docstrings, assertions and magic-number linting). The root
`pyproject.toml` scopes these checks to the new oracle lane; the older Core
probe retains its separate validation.

Strict type checking also passed for both files using **mypy 2.4.1** through
`uv`, without installing anything into the system Python. With `uv` on PATH:

```sh
uv tool run --from mypy==2.4.1 mypy --strict \
  --explicit-package-bases --python-version 3.12 \
  xtask/warp10_compatibility.py xtask/tests/test_warp10_compatibility.py
```

The root configuration also supplies these flags. The package-base flag
is necessary when no configuration supplies it:
`xtask` uses namespace packages, and checking these two paths without it
reports the driver twice under different module names. The Python-version
flag selects this lane's documented 3.12 baseline rather than the isolated
mypy tool environment's older interpreter target. Neither flag suppresses
type errors.

The final live recheck against the parent's freshly rebuilt binary still
returned **34 matches and no divergences or execution failures**; its binary
hash is recorded above. Only scoped Rust binary builds were run, not the full
Cargo gate; the original build succeeded with pre-existing vendored `rstar`
lifetime warnings. No production Rust or root tool configuration was changed
by this lane.
