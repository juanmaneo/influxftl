# InfluxDB 3 Core disposable compatibility contract (P2)

[`xtask/influxdb3_compatibility.py`](../xtask/influxdb3_compatibility.py) is a bounded,
standard-library-only probe for **Core 3.12.3**, requiring Python 3.11+ (tested with
3.14.10). Offline tests live in
[`xtask/tests/test_influxdb3_compatibility.py`](../xtask/tests/test_influxdb3_compatibility.py).
These are observed Core contracts, not claims of Warp 10 parity or a complete P2/P3 exit.

## Reproduction and safety

**Destructive: use a disposable, memory-only fixture, never a user database.**

```sh
docker run --rm --name influxftl-core-contract \
  --publish 127.0.0.1:18181:8181 \
  influxdb:3.12.3-core@sha256:9788c9100e0b53a6510214f8891648a6e71b7e088810ba4aa7fda89e0cfc6004 \
  influxdb3 serve --node-id contract --object-store memory --without-auth
```

Do not mount user data or expose this unauthenticated fixture beyond loopback. Use the
same host clock for Python and Core. From the repository root:

```sh
# Offline: no network, credential files, or bytecode-cache writes.
python3 -B -m unittest discover -s xtask/tests -p test_influxdb3_compatibility.py
python3 -B -O -m unittest discover -s xtask/tests -p test_influxdb3_compatibility.py

# Live: the Core identity is checked before database access.
python3 -B xtask/influxdb3_compatibility.py \
  --url http://127.0.0.1:18181 --database influxftl_contract --disposable

# Also send ONE comment-only request to check the fixture's 413 response.
python3 -B xtask/influxdb3_compatibility.py \
  --url http://127.0.0.1:18181 --database influxftl_contract --disposable --probe-413
```

The URL, database, and `--disposable` acknowledgement are mandatory. Only numeric
loopback HTTP(S) origins are accepted; userinfo, DNS names, path prefixes, queries and
fragments are refused. The database must be `influxftl_contract` or
`influxftl_contract_<suffix>` (1–32 lowercase ASCII letters, digits, or underscores).
Authentication is optional and comes **only** from `INFLUXDB3_AUTH_TOKEN` in the
environment. Authorization headers are not recorded; token values and their JSON-escaped
spellings are redacted. No redirects, proxies, netrc, or credential files are used.

Each run uses a random `contract_<uuid>_` table namespace, writes 10,101 batch points
plus small fixtures, and DELETEs exactly one generated table to test name reuse. No
database or previous run's table is deleted; other databases are neither queried nor
modified. A normal run adds 15 catalog entries including the renamed deleted table.
Core allows at most five databases: reuse the dedicated database and restart the
disposable fixture periodically rather than allocating databases or accumulating tables.

Progress/warnings go to stderr; stdout is redacted JSON containing check outcomes,
request methods/paths, byte sizes, SHA-256 hashes, small request bodies, response
statuses/bodies, and selected headers. Large request bodies are reproducible from the
recorded table prefix and starting tick. The script writes no report file. Exit 0 means
no assertions failed, **not** that skipped checks passed; exit 1 means contract/transport
failure, and invalid arguments exit 2. Assertions remain active under `python -O`.

Normal requests are capped at 2 MiB, responses at 128 KiB, and requests time out after
5 seconds (`--timeout` accepts up to 30). There are no automatic retries or concurrent
workers. The opt-in 413 request is exactly 10 MiB + 1 byte of LP comment, storing no
points even if accepted; a different server limit fails the pinned assertion.

## Recorded evidence

Observed **2026-12-11**, without authentication:

| Property | Evidence |
|---|---|
| Origin / database | `http://127.0.0.1:18181` / `influxftl_contract` |
| `/ping` product / version / revision | `InfluxDB 3 Core` / `3.12.3` / `51f4ac865b` |
| `/ping` process ID | `3f64d831-477b-436a-905b-41b64e044270` |
| Supplied image | `influxdb:3.12.3-core` |
| Supplied image digest | `sha256:9788c9100e0b53a6510214f8891648a6e71b7e088810ba4aa7fda89e0cfc6004` |
| Supplied storage mode | Memory only |
| Final live table prefix | `contract_404008a99ba9480f87451c02ed270c95` |
| Starting tick / report time | `1796990409838500000` ns / `2026-12-11T12:00:35.022033+00:00` |
| Final live result | Exit 0: **16 passes, 0 failures, 2 skips**, 59 HTTP requests |
| HTTP status counts | **29 × 200, 22 × 204, 7 × 400, 1 × 413** |

Version/revision/process identity were verified over HTTP; image digest and memory-only
configuration are supplied fixture metadata, not independently verified by the HTTP API.
Expected error responses count as passing assertions, not failed checks.

Database auto-create was proven on the first invocation, prefix
`contract_1b39bb91d08a426ba88de40f5ef2a9b5`, report time
`2026-12-11T11:57:59.035879+00:00`: preflight SQL returned a database-not-found **404**,
the first write **204**, and reading the written value **200**. That exploratory run
exited 1 on incorrect expectations of explicit JSON nulls and a deleted-table 404;
the final contracts below assert the observed omissions and 400 instead.
On repeats, auto-create is explicitly **skipped** because the database already exists.
Use a fresh fixture to repeat that proof; the script never allocates another database
to force it. The other final-run skip is live 429 generation.

## Observed contracts

### Quoted strings

Seven values round-trip byte-for-byte: plain text; embedded LF, CR, and CRLF; quotes
plus backslashes and both controls; literal backslash-`n`/backslash-`r` with a trailing
backslash; and backslash/quote/control combinations. LP escapes backslashes first, then
quotes, preserving **literal LF/CR inside quotes** rather than converting them to
backslash-letter sequences. Literal `\\n` text remains distinct from an LF byte.

### Same tick and tags

A single HTTP batch and separate acknowledged requests both write the same point as:

| Write | `value_type` | Written value | `hhcode` | `elevation` |
|---|---|---|---|---|
| 1 | `l` | `value_l=1` | 10 | 100 |
| 2 | `s` | `value_s="middle"` | 20 | 200 |
| 3 | `l` | `value_l=3` | 30 | 300 |

Each separate-request read yields one merged row. Write 2 retains `value_l=1`;
the final fields are:

```json
{"value_type":"l","value_l":3,"value_s":"middle","hhcode":30,"elevation":300}
```

This is **field merge, not whole-row replacement**: the last marker/location wins,
while unused value columns survive. `WHERE value_type = 's'` after `l/s/l` returns
`[]` despite the old `value_s`. An identical separate-request replay of write 3 leaves
the row unchanged. Different tags at the same tick produce a second row. Decode by
marker, not by presence of an old value column. Concurrent-writer ordering is untested.

### `format=json` nulls

Selecting `value_type, value_l, value_s` for long-only and string-only points returns:

```json
[{"value_type":"l","value_l":7},{"value_type":"s","value_s":"seven"}]
```

SQL nulls become **absent keys**, not explicit JSON `null`; the script asserts that
exact representation.

### Reads beyond 72 hours

Points from seven days ago, four days ago, and now write successfully. Both unbounded
SQL and `WHERE time >= now() - INTERVAL '8 days'`, ordered by time, return
`[{"age_days":7},{"age_days":4},{"age_days":0}]`. This proves fresh memory behavior
only, not persisted/compacted history, restart durability, or large-cardinality queries.
It is insufficient by itself to close the storage-model decision.

### Deleted table-name reuse

Deleting the run-owned reuse table returns **200**. SQL at its original name then
returns **400**, `table ... not found`. `information_schema.tables` retains:

```text
contract_404008a99ba9480f87451c02ed270c95_reuse-20261211T120020
```

Writing the original name again returns **204**, and reading it yields only the new
`[{"value_l":2}]`, not the old `1`. This proves immediate reuse and data separation,
not range/series deletion, schema-reset guarantees, or repeated same-second deletion
of the same name. The renamed entry is left alone.

### Partial writes and errors

Six cases seed `value_l=1`, then submit a valid `value_l=2` at a new tick plus either
malformed LP or an integer/string schema conflict on line 2:

| `accept_partial` | HTTP | Values afterward | Response `error` |
|---|---|---|---|
| `false` | 400 | `[1]` | `line protocol parsing error` |
| `true` | 400 | `[1,2]` | `partial write of line protocol occurred` |
| omitted | 400 | `[1,2]` | `partial write of line protocol occurred` |

Both invalid-line kinds follow this pattern. Malformed LP reports `No fields were
provided`; a schema conflict identifies the expected integer and supplied string types.
Responses identify line 2, with truncated `original_line` text. Explicit
`accept_partial=false` prevents persistence of the valid line in these cases;
**HTTP 400 under the default does not imply nothing was written**. This is not a
transactionality guarantee for all runtime/storage failures.

### Batches, 413 and 429

| Lines | UTF-8 bytes | HTTP | Cumulative verified rows |
|---|---|---|---|
| 1 | 96 | 204 | 1 |
| 100 | 9,789 | 204 | 101 |
| 10,000 | 998,889 | 204 | 10,101 |

These are accepted sizes, **not a maximum line-count limit**. Wider rows may hit the
byte limit earlier. The 10,485,761-byte comment-only request returns **413**:

```text
max request size (10485760 bytes) exceeded
```

This records the fixture's 10 MiB request limit, not a universal configuration or
successful ingestion of a 10 MiB data batch.

**Live 429 was not induced:** no flood, exhaustion, or fault injection was attempted.
Offline tests cover capture of 301/400/401/413/422/429/503 and `Retry-After` without
implicit follow/retry; mocks do not prove that Core emits those statuses in a given
scenario. Live throttling, persisted-history checks, and production retry policy remain
follow-up work.
