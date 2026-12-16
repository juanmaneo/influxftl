# The datastore functions

Warp 10 reads and writes through its own storage (Directory and Store clients, a token for each
request). `influxftl` replaces storage with InfluxDB 3 and its service credential; configured
host execution additionally enforces the bounded Quasar principal slice described under Tokens.
The datastore functions are therefore adapted rather than ported to the letter. This page says
what scripts and data HTTP callers can rely on.

## The host contract

`warpscript::datastore::Datastore` is what a host plugs into a `Stack` (`Stack::set_datastore`):

| method            | used by                       | what it does                                                       |
|-------------------|-------------------------------|--------------------------------------------------------------------|
| `find`            | `FIND`, `FINDSETS`, `FINDSTATS`, `DELETE` | the metadata of the series a selector selects, by class then labels |
| `fetch`           | `FETCH`, `FETCHLONG`…, HTTP fetch         | the datapoints of a `FetchRequest`, most recent first               |
| `update`          | `UPDATE`, HTTP update        | write datapoints (those at the same ticks are replaced)             |
| `update_metadata` | `META`, `METADIFF`, HTTP update attributes | replace or change attributes; creates unknown series                |
| `delete`          | `DELETE`                      | delete a range of ticks, or everything (series included)            |

Configured datastore principals use the additional `find_scoped`, `fetch_scoped` and
`delete_scoped` methods. Their `LabelScope` must be enforced alongside caller selectors before
pagination, data reads or mutation; positive constraints match labels only, while absence requires
both the label and attribute to be absent. Default implementations refuse, never
fall back to unscoped access. Memory implements all three; InfluxDB implements the two reads
and refuses destructive scoped deletion because its table drops cannot isolate concurrent tenants.
Writes receive token-stamped identities from the runtime. These are trusted storage APIs;
direct `Datastore` calls do not authenticate tokens.

Embedders can use `ReadPrincipal::authorize(resolver, token, ReadOperation::Find/Fetch)` to
validate a read token and its complete supported policy without parsing a caller selector or
contacting storage. Create a fresh principal per request; it is bound to that operation, and
its `find`/`fetch` methods enforce label-only scope through the backend's scoped methods, never
an unscoped fallback. Those methods return owned, **unredacted** metadata. Record any original
output structure needed by an encoding, then call `redact_metadata` before exposing it. Script
FIND/FETCH and the HTTP metadata/fetch endpoints share this API; there are no separate HTTP policies.

`WritePrincipal::authorize(resolver, token, WriteOperation::Update/Meta/Delete)` validates a write
token without inspecting input or contacting storage. `stamp` overrides caller labels with literal
token labels, then forces canonical owner/producer UUIDs and the application. Script writes and
HTTP text ingress share this production API; HTTP never opts into the unconfigured script fallback.

`MemoryDatastore` implements it in memory: it is the reference of the semantics below, and what
`INFLUXFTL_DATASTORE=memory` connects to the `influxftl` binary (data lasts as long as the
process: a script, or a `serve`). `InfluxDatastore` (`crates/influxftl/src/influx`) implements it
on InfluxDB 3 (`INFLUXFTL_DATASTORE=influxdb3`, next section). A script without a datastore
fails with `<FUNCTION> needs a datastore, and none is connected to this runtime.`

### Encoder update order

`UPDATE` preserves the decoder order of points within each encoder, including repeated ticks.
Because the host contract accepts single-type GTS, the adapter splits encoders into consecutive
same-type runs, not one global group per type. Thus `LONG → STRING → LONG` at the same tick
writes the final `LONG` last, together with its location and elevation. Type-filtered reads of
`MemoryDatastore` cannot recover values that have been replaced.

This was checked against the upstream **3.5.0 tag** by source inspection:

- [`UPDATE.java`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/script/functions/UPDATE.java)
  calls `GTSHelper.dump` for each encoder.
- [`GTSHelper.dump`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/continuum/gts/GTSHelper.java)
  emits points in `decoder.next()` order, without grouping by type.
- [`StandaloneStoreClient.store`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/standalone/StandaloneStoreClient.java)
  builds keys from class ID, labels ID and timestamp, and puts values into the write batch in
  decoder order. Type is not part of the key, so later points at the same tick replace earlier ones.

`crates/warpscript/tests/update_order.rs` exercises public `UPDATE` and fetch APIs on
`MemoryDatastore`: all 16 ordered pairs of LONG, DOUBLE, BOOLEAN and STRING in an A-B-A
sequence (including same-type duplicates), winning position data and metadata, type-filtered
reads, interleaved ticks, multiple encoders, and subsequent update calls. The old global grouping
fails all three tests. Fresh, memory-only Core 3.12.3 probes also confirm same-timestamp field
merging across separate requests: the latest type marker and position win, although unused
value columns remain. Typed reads must use the marker, not merely a non-null value column.
Persisted/compacted history still needs validation.

## HTTP `/api/v0/find`

This endpoint is a bounded port of Warp 10 **3.5.0**, verified by `git show` of
`EgressFindHandler`, `MetadataSerializer`, `PARSESELECTOR`, `SNAPSHOT` and
`GTSHelper.buildSelector` / `labelsToString` / `parse` in the reference repository. It uses
the configured host's production `ReadPrincipal::authorize` with typed `ReadOperation::Find`,
the shared selector parser and `ReadPrincipal::find`. Script FIND/FETCH use the same principal
API and policies. No token, selector, parameter or request body becomes executable input source.
Both Memory and InfluxDB use their existing authorized directory read APIs.

### Requests and authorization

The path must be exactly `/api/v0/find` (no trailing slash). Like the reference handler,
it does not restrict the method: normally use GET or POST; HEAD sends the corresponding
headers and content length without a body (including header/framing and body-decoding
rejections once the request line is recognized), and OPTIONS uses the server's fixed preflight.
Parameters come from the query and, for POST with `application/x-www-form-urlencoded`,
the UTF-8 form body. The first value wins; query values precede body values. HTTP form
encoding decodes `%HH` and `+` as space. Names/values inside the selector have a separate
percent-encoding layer, as in Warp 10; encode literal `+`, commas, braces, whitespace and `%`
in those components before form-encoding the whole selector.

A read token is **required**, even for an empty page. `token` takes precedence over the
case-insensitive `X-Warp10-Token` header, including an empty `token` value (which is invalid).
Quasar must be configured: unlike the legacy unconfigured script API, this endpoint never
ignores datastore tokens. Integrity, kind, expiry, startup TRL revocations, `.nofind`, principal
restrictions and unsupported policies use the same production authorization as script FIND.
Owner/producer labels are exposed when token `.expose` is present or the exact global setting
`warp10.expose.owner.producer=true` is configured; other global-setting values do not enable
exposure. Authorization precedes selector validation: invalid tokens return `403` even when the
selector is missing or malformed. With a nonpositive result count, a supplied selector
is not parsed and no directory/datastore access occurs, even if storage is absent or failing.
Legacy CAPADD entries, capability grants and the exec bearer cannot substitute.
Only the standard token header is recognized; configurable Warp 10 header aliases are not ported.

| Parameter | Supported behavior |
|---|---|
| `selector` | Required; nonempty when the result count is positive. One or more whitespace-separated `class{labels}` selectors, processed in request order. Overlapping selectors can return a series repeatedly. Token constraints replace conflicting caller constraints before pagination. An authenticated nonpositive-count request skips parsing, including an empty or malformed supplied selector. |
| `gskip` | Signed 64-bit integer; one shared series-skip budget across selectors. Negative values act as zero, matching the HTTP handler (not the stricter script map API). |
| `limit`, `gcount` | Signed 64-bit result budget shared across selectors. `gcount` overrides `limit`; absent both means no explicit limit. Zero/negative gives an empty result. Both parameters must parse when present. |
| `showattr` | Presence includes attributes in text, even `showattr=false`. JSON and both script formats always include attributes. |
| `sortmeta` | Presence sorts text labels and attributes by key, even `sortmeta=false`. Clear WarpScript always sorts labels, as `buildSelector` does. |
| `format` | Absent or `text`, `json`, `warpscript`, `clearwarpscript`. Other values are explicitly refused, rather than the reference's fallback to text. |

### Responses

- **Text:** one percent-encoded class/label selector per line; `showattr` appends an attribute
  block (including `{}` when empty). `.owner` and `.producer` are hidden unless `.expose`
  is present on the token, regardless of its value, or the exact global setting
  `warp10.expose.owner.producer=true` is configured. An originally nonempty label map retains
  its `{}` block even when all its labels are hidden; `showattr` adds a separate block after it.
  An originally empty label map still omits its label block. `sortmeta` does not sort the result list.
- **JSON:** an array of metadata objects with `c` (class), `l` (labels), `a` (attributes),
  `la` (backend last activity). This is **not** the exec stack's GTS JSON; there are no
  datapoints or IDs. `Content-Type: application/json;charset=utf-8`. Object key order and
  whitespace are not promised. Current Memory/InfluxDB metadata writes do not maintain Warp 10
  activity timestamps, so their `la` is normally `0`; the HTTP layer preserves a supplied value.
- **WarpScript:** one snapshot of an empty metadata-bearing **encoder** per line, using
  the production wrapper/snapshot encoder and `UNWRAPENCODER`.
- **Clear WarpScript:** percent-encoded metadata followed by the reference's constant
  `'0// ' SWAP + ' T' + PARSE 0 GET` expression. Evaluating a line creates a GTS with a dummy
  Boolean sample at tick `0`, not an empty encoder. The reference `buildSelector` prefix
  quirk is retained: classes starting with `=` or `~` gain an extra leading `=` on this
  reconstruction. Use JSON or encoder WarpScript for lossless metadata in that case.

Success is `200`; handler-level successes and failures have `Access-Control-Allow-Origin: *`.
Missing/unconfigured/invalid/expired/revoked/wrong-kind tokens, denied operations and unsupported
token policies are `403`. Missing/malformed parameters or selector syntax and unsupported
request options are `400`. A missing/failing datastore or unsupported scoped backend is `500`.
Causes remain typed internally; HTTP errors never print token values, token selector/policy
context, backend messages or interpreter source. Error bodies are plain text, not Jetty HTML.
Ordinary server framing/encoding rejections occur before this handler and retain their existing
HTTP behavior.

### Explicit refusals and remaining gaps

`activeafter`, `quietafter`, `showuuid`, `showerrors`, `find.attr.*` and
`X-Warp10-Find-Attr-*` return `400`. Activity indexing, Warp 10 keyed directory IDs/UUIDs,
Java stack-trace diagnostics and directory extension attributes are not implemented. Unknown
parameters also fail rather than implying a supported policy. `showerrors` is never an escape
hatch for private authorization or backend details. Existing unsupported Quasar policies remain
fail-closed; this does not add token plugins, quotas, billing, tenant prefixes or periodic TRL reload.

Results are buffered and all-or-error: no partial JSON, streaming iterator, trailing Java
`# ERROR:` line or directory-side skip optimization. The datastore returns deterministic
class/label ordering even when pagination is absent; this is not Warp 10's keyed directory ID
ordering. Each selector is a separate read, not a cross-selector snapshot. There is no response
compression or new TLS support.

`crates/influxftl/tests/http_find.rs` exercises the public HTTP server over TCP with generated
Quasar tokens, Memory and directory simulators. It covers all four encodings, hostile metadata,
encoding layers, pagination/overlap, form/query/header precedence, identity visibility, label-only
scope, private authentication/regex/backend failures, authentication-before-selector errors,
empty pages without directory access, original label-block preservation, HEAD/CORS (including
early rejections) and explicit refusals. The optional `influxdb3` integration target also runs
an authenticated UPDATE → FIND → FETCH flow on disposable Core. This is not a live Warp 10
comparison of this endpoint.

## HTTP `/api/v0/fetch`

This is a **bounded, source-verified subset** of Warp 10 **3.5.0**
[`EgressFetchHandler`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/continuum/egress/EgressFetchHandler.java),
checked with `FETCH.computeTimeRange`, `GTSHelper.tickToString` / `encodeValue`, and the
handler's `textDump`, `rawDump`, `jsonDump` and `wrapperDump`. It does not evaluate generated
WarpScript: it uses `ReadPrincipal::authorize(..., ReadOperation::Fetch)`, real scoped
`FetchRequest`s, the runtime time-range parser, native thinning, scalar serializers and encoder.
Script FETCH uses the same shared thinning order described below. FIND, HTTP FIND and UPDATE
are unchanged.

### Request and authentication

The exact path is `/api/v0/fetch`, without a trailing slash. Like the reference handler it
accepts methods without a handler-level method restriction; use GET or POST. HEAD computes
status/headers/content length but suppresses the body, including early framing/decoding errors
once the request line is recognized. OPTIONS uses the server-wide preflight.
Query parameters precede UTF-8 POST `application/x-www-form-urlencoded` body parameters;
the first value wins. Form `%HH` / `+` decoding and the separate selector-component encoding
layer are the same as FIND.

**Unlike FIND, the first case-insensitive `X-Warp10-Token` header takes precedence over `token`,
even when empty or invalid.** Query/form `token` is used only when the header is absent.
Quasar configuration is mandatory (`403` without it), even for an empty page or no matching
series. The shared principal validates integrity, read kind, expiry, startup token/application
revocations, `.nofetch` and `.nofind` presence, identity/label scope and unsupported policies
before inspecting fetch options/selectors or accessing storage. Malformed form/URL encoding
can fail earlier. Exec bearer credentials, capabilities and legacy CAPADD tokens cannot authorize
fetch. Unsupported Quasar policies remain fail-closed; no policies are silently downgraded.

Scope is enforced by the backend before series pagination or datapoint reads. Positive token
constraints match labels only; absence also checks attributes. Token constraints replace
conflicting caller constraints; caller owner/producer/application selectors cannot forge scope.
Owned metadata is redacted before serialization: `.owner` / `.producer` are hidden unless
`.expose` is present, including `.expose=false`, or the exact global setting
`warp10.expose.owner.producer=true` is configured. Backend metadata is never mutated.

### Supported options

| Parameter | Contract |
|---|---|
| `selector` | Required nonempty whitespace-separated `class{labels}` selectors, at most 16, processed in request order. Separate reads, not a union or cross-selector snapshot. |
| `start`, `end` | Inclusive microsecond ticks, numeric timestamp strings, runtime-supported ISO 8601 timestamps, or `now` (one clock sample). Reversed explicit endpoints are swapped by the shared parser. |
| `stop`, `now` | Aliases for `end`. Any two of `end` / `stop` / `now` conflict, even if equal. The value `now` is distinct from the parameter name. |
| `timespan` | Microseconds or unambiguous ISO 8601 duration. With `end`, start is `end-timespan+1`; with `start`, end is `start+timespan-1`. All three bounds conflict. Years/months are refused by the runtime parser. Numeric negative timespan aliases positive `count`; combining it with `count` or negating the minimum i64 is invalid. |
| `count` | Most recent points **per series**, after skip/thinning; signed i64. End plus count starts at the beginning of time. Zero gives no points. Negative counts mean all points subject to server bounds, not an unbounded backend request. Without count a finite time range is required. |
| `gskip`, `gcount` | One shared series skip/count budget across selectors. Negative values act as zero. Empty series still consume the series page, although they have no output. A nonpositive explicit `gcount` still validates parameters/selector syntax and authentication, but does not contact storage. |
| `skip` | Most recent points to skip **before** thinning/count, per series. Negative acts as zero. |
| `step` | At least 1; one in every `step` **timestep-eligible** points after skip, starting with the first eligible point. Ineligible points do not consume the step counter. |
| `timestep` | Positive microseconds or unambiguous ISO 8601 duration; minimum distance from the previous timestep-eligible point, before step. Every eligible point advances the anchor, even if step then discards it. A range whose width overflows signed i64 is refused with `400` when timestep exceeds 1 (the shared thinning implementation subtracts ticks in i64). Supply a representable explicit start for end/count requests with timestep. |
| `format` | Absent / `text`, `fulltext`, `tsv`, `fulltsv`, `raw`, `pack`, or `null`. `null` runs the same authorization, selection and limit checks and returns an empty `200` body. Unknown formats fail rather than falling back to text. |
| `maxsize`, `suffix`, `chunksize` | Only with `format=pack`, otherwise refused. `maxsize` is a 32-bit integer (default 65536), `suffix` is appended to each class (default `:packed`) and `chunksize` (positive, default none) groups consecutive ticks by `floor(tick / chunksize)`. Each record is `firsttick//count class{labels} 'OPB64 GTSWrapper'`, CRLF-terminated, with the wrapper carrying no metadata or attributes. A wrapper of at least `floor(0.75 * maxsize)` bytes holding more than two points is split recursively at the first point past half of its encoded bytes. A wrapper above `ceil(0.75 * maxsize)` or a split that cannot shrink a chunk is refused with `413` and no data. `unpack` stays refused. |
| `showattr`, `sortmeta` | Presence-based, even `=false`. `showattr` includes an attribute block in text/fulltext, including `{}` if empty; TSV formats always include attributes. `sortmeta` orders label/attribute keys by UTF-16, not the result list. Raw never includes attributes. |
| `dedup` | Presence-based, including `dedup=false`. After backend skip/thinning/count, compares adjacent location/elevation/value tuples, ignoring ticks. Retains the first point, changes, and the final point, not every run's endpoint. Finite signed zeros compare distinctly. Never refills removed points or bypasses input/work limits. |

Selectors can overlap. The handler preserves the reference's consecutive-metadata count budget:
with explicit nonnegative count, an immediately repeated identical series does not get a fresh
point budget. A repeat separated by another nonempty series can appear again. Each selector
starts a new compact-text naming context. Ordering is the datastore's deterministic class/label
order, **not** Warp 10's keyed directory ID ordering.

Deduplication resets for each returned decoder/series page. Text/fulltext/tsv/fulltsv charge the
consecutive metadata count budget for consumed points, including suppressed duplicates. Raw and pack first deduplicate,
then enforces that carried budget; when it shrinks an overlapping page it reproduces the reference's
already-read-first-point skip. A nonempty repeated decoder with an exhausted non-raw count is
refused (`400`): the reference flushes a synthetic tick-zero/null record in this case, which the scalar
API cannot represent losslessly. Physical backend decoder chunk boundaries are not reproduced.
Native raw encoding retains its existing identical-double compression behavior, including signed-zero
inheritance; retaining distinct zero ticks does not imply distinct encoded signs.

### Output and explicit refusals

- **Text:** `tick/location/elevation class{labels} value` on the first sample, then
  `=tick/location/elevation value` while the series is unchanged. Optional attributes follow
  labels. LF line endings; absent position components are empty. Strings use native quoted,
  percent-encoded scalar serialization, booleans `T` / `F` and numeric values native rendering.
- **Fulltext:** class/labels and optional attributes on every line, without `=` prefixes.
- **TSV:** a `# class{labels}{attributes}` comment when class/labels change, then timestamp,
  latitude, longitude, elevation and encoded value as tab-separated columns. Attributes are always
  included in the comment; absent position/elevation fields are empty.
- **Full TSV:** class, labels, attributes, timestamp, latitude, longitude, elevation and encoded
  value as tab-separated columns on every point. Attributes are always present; absent fields are
  empty.
- **Raw:** `base//count class{labels} OPB64-encoder` followed by CRLF. The production
  `GtsEncoder` re-encodes returned points at base `0`; bytes need not equal an upstream store's
  compression choices. This is encoder data, **not** a Thrift wrapper or executable source.
- **JSON is refused (`400`)**: the reference emits `c`, `l`, `a`, `la`, `v` **and `i`**, a
  randomly masked keyed labels ID. Current backends do not supply those keyed IDs. The handler
  neither invents IDs nor silently returns the interpreter's different GTS JSON schema.
- **Wrapper is refused (`400`)**: the reference requires signed fetch and emits wrapper ID,
  SipHash MAC and OPB64 compact-Thrift. Fetch signing/PSK and keyed IDs are not implemented;
  the native wrapper codec alone is insufficient. `X-Warp10-Fetch-Signature` is also refused.
- `pack`, `null`, `sample`, `boundary.pre`, `boundary.post`, `activeafter`, `quietafter`,
  `showerrors`, `attr.*`, `find.attr.*`, backend attribute headers,
  accelerator options, `unpack`, packing options (`maxsize`, `suffix`, `chunksize`), `limit`,
  unknown parameters and other formats are explicitly refused (`400`). Boundary/count and
  unsupported decoder/value semantics are not approximated. There is no split-fetch `/api/v0/sfetch`.

Success is `200`; handler successes/errors include `Access-Control-Allow-Origin: *` and
`X-Warp10-Timeunit: 1000000`. Missing/unconfigured/invalid/expired/revoked/wrong-kind/denied
or unsupported-policy credentials give `403`. Bad options/selector syntax give `400`;
resource limits give `413`; absent/failing storage, unsupported scoped backends, invalid backend
pages and non-finite values give `500`. Typed authorization, parsing and backend causes remain
internal. HTTP never prints credentials, policy/regex details, backend messages or source.
Server-level framing/encoding failures retain the existing server error/header behavior.

### Resource bounds and backend caveats

- Maximum **16 selectors**, **100 selected series** (including empty/overlapping selections),
  **1,000 selected points per series**, **10,000 total selected points** and **8 MiB response bytes**.
  Dedup-suppressed input still counts toward these limits; raw charges its full dedup input.
- `gskip` is capped at **1,000**, point `skip` at **100,000**. Explicit count/gcount above their
  maxima return `413`; absent/negative count or absent gcount use bounded sentinel reads to
  detect overflow and refuse, **not** silently truncate. Explicit allowed counts/pages do
  intentionally select a limited result.
- Reads request one scoped series at a time. Skipped and series-overflow sentinel pages use
  count/point-skip zero; selected series use an explicit bounded count. Thinning never asks
  InfluxDB for an unlimited point query: backend step/timestep are disabled, then native
  `thin_range` processes at most **10,000 candidates per series**, with one overflow sentinel.
  If the requested result cannot be established within that budget, the entire request fails
  `413`. All returned candidates, including sentinel points and type-probe samples, count toward a
  **100,000 total candidate** budget. InfluxDB SQL limits also include the bounded point skip.
- A conservative **8 MiB expanded-series accounting** check precedes metadata cloning/output
  encoding, including threefold percent expansion, repeated fulltext/fulltsv metadata and per-point
  overhead. It includes candidate values and metadata even when ultimately hidden or omitted,
  so a request may be refused below the final byte limit. All doubles must be finite.
- Output is buffered and all-or-error: no partial successful JSON/text/TSV, streaming iterator,
  `# ERROR:` trailer, response compression or snapshot isolation. Paging may repeatedly scan
  the directory. The trait returns owned vectors and does not bound backend directory scan
  allocations, network response allocation, regex CPU, query execution or total wall time;
  these HTTP limits are **not** a datastore-wide memory/CPU quota. Memory's internal range
  scan and InfluxDB's schema/directory work retain their existing behavior.
- The datastore trait returns **single-type GTS**, not Warp 10's heterogeneous decoder stream.
  To avoid silently exposing its mixed-type coercions, each nonempty selected series is probed
  with four bounded, scoped, typed reads (one sample each, before point skip/thinning). More
  than one stored type anywhere in the requested time range returns **`400`**, even if an
  explicit count/skip would otherwise isolate one type. Mismatched/missing probe pages fail
  `500`, including concurrent directory changes. Thus mixed-type reads are explicitly unsupported,
  not lossy successes. Type probes add backend work and do not create snapshot isolation.
  InfluxDB retains its existing schema restrictions, timestamp range and storage limitations.
  These caveats are not claims of full EgressFetchHandler compatibility.

`crates/influxftl/tests/http_fetch.rs` exercises the public HTTP server over TCP, with Quasar
credentials, Memory and backend simulators, including all five text/TSV/raw output formats. The
optional `influxdb3` integration target checks homogeneous text/fulltext/raw output, time/count bounds
and mixed-type refusal on disposable Core. These are not live Warp 10 endpoint comparisons or
persisted-history validation.
No private tests, production test hooks, generated executable source or coverage exclusions are used.

## HTTP `POST /api/v0/update`

This is a **bounded, source-verified** Warp 10 **3.5.0** text-ingress port. Reference sources:
[`StandaloneIngressHandler`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/standalone/StandaloneIngressHandler.java),
[`Ingress`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/continuum/ingress/Ingress.java),
[`GTSHelper.parse`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/continuum/gts/GTSHelper.java),
`Constants`, `Configuration`, `MetadataUtils` and `AcceleratorConfig`. This is not full ingress,
quota, plugin, replication or token-policy parity.

### Requests, authentication and identity

- Use **POST** to `/api/v0/update`, with a write token in `X-Warp10-Token`. The reference path
  credential `/api/v0/update/<token>` is also accepted, percent-decoded once, and takes precedence
  over the header even if invalid. Prefer the header: URL credentials can leak through access logs.
  Header names are case-insensitive; the first duplicate header wins, like servlet `getHeader`.
- There are **no query parameters** in either reference update handler. Any nonempty query here
  returns `400`, including `token`, `now`, `timeshift`, `ignoor`, or unknown options; query credentials
  never authorize a write. The body is GTS text, not a form or a script.
- Configured Quasar validation is mandatory, even for an empty/comment-only body. Missing,
  malformed, wrong-key, wrong-kind, expired or startup-TRL-revoked tokens, malformed identifiers,
  denied operations and unsupported token policies return `403`. Without Quasar this endpoint
  refuses access, unlike legacy script `UPDATE`. The exec bearer, capabilities and legacy token map
  do not authorize ingress.
- `.noupdate` denies on **presence**, even with value `false`. Other operation denial flags do not
  deny UPDATE; in particular, `.nometa` applies to META, not attributes embedded in an UPDATE,
  matching the reference. Delegated writes (different owner and producer) are valid. Unsupported
  policies including `.scope`, `.maxsize`, `.maxpast`, `.maxfuture`, `.ignoor`, `.fdbtp`,
  `accel.nocache` and `accel.nopersist` fail closed. The last two are policies despite lacking a dot.
- Every series receives literal token labels, overriding text labels. Canonical `.owner`,
  `.producer`, and `.app` are then forced from the validated token, overriding both text labels
  and conflicting reserved labels inside the token. Continuations reuse the stamped identity.

### Supported text and headers

Ingress uses the public `warpscript::gtsparse::parse_line_with_mode` with
`ValueMode::Scalar`, sharing metadata/continuation parsing and
`valueparse::parse_value_with_mode` with the evaluator. For example:

```text
10/48.0:2.0/123 cpu{host=a}{unit=percent} 42
=11// 2.5
=12// T
=13// 'quoted%20UTF-8%20text'
```

- The four storage scalars are LONG, DOUBLE (including parsed decimal values), BOOLEAN and STRING.
  Different types may be interleaved on the same series. Points are sent to storage in **input
  order**, not grouped globally by type; the final input at a repeated tick wins. Typed reads
  must not recover an overwritten type. The HTTP adapter does not run generated WarpScript.
- Names, labels, attributes and quoted strings use the existing parser's percent decoding.
  Quoted text stays data, including quotes, newlines encoded as `%0A`, and script-looking content.
  Missing location/elevation, numeric HHCode locations, finite decimal latitude/longitude and
  integer elevation are supported. Non-finite coordinates and scalar values are rejected before
  storage; an empty location is not a NaN input.
- `=...` continuation and the parser's implicit reuse of preceding metadata are supported.
  Empty lines and `#` comments are ignored after Java-style trimming (characters through U+0020).
  LF, CRLF and CR line endings are accepted. Missing ticks use a single request-time microsecond
  clock; `T+delta` / `T-delta` are relative to that same clock.
- `X-Warp10-Timeshift` accepts a signed decimal `i64` in microseconds, added to all timestamps,
  including explicit and relative ticks, with Java-long wrapping. ISO duration timeshifts are refused.
- Attribute blocks require **`ingress.parse.attributes=true`** in `INFLUXFTL_CONFIG`. Without it
  (or with `false`) blocks return `400`, rather than the reference's silent discard. A supplied
  block replaces all attributes; `{}` clears them. Omission, including on subsequent calls,
  preserves stored attributes. Delta attributes and empty-valued entries such as `{key=}` are
  explicitly refused: the current datastore API would otherwise remove empty values during full
  replacement. Attribute names cannot hide labels, including token-stamped identities.
- Gzip is decoded by the existing bounded reader, selected by `Content-Type: application/gzip`
  or `Content-Encoding: gzip`. Identity encoding also works. Both compressed and decompressed
  bodies have the existing 64 MiB limit. Chunked transfer is not supported; send `Content-Length`.
- Fixed ceilings: 65,536 UTF-8 bytes per string value; class names 1,024 UTF-16 units; label
  key/value total 2,048 UTF-16 units plus the reference's reserved identity allowance (91);
  attribute key/value total 8,192 UTF-16 units. Metadata is checked on every line, not only above
  the reference's fast-path threshold. These are deliberately conservative safety checks.
- Scalar mode selects value syntax at the parser's actual value boundary, not by scanning for the
  first closing brace. Literal class names such as `cpu}x` remain legal, but cannot bypass extended
  value refusal. Nested encoders, `HH:`, `Q:` and binary values are rejected before recursive
  parsing, decoding or conversion can hide their original type or non-finite inputs. Quoted strings
  containing those prefixes remain ordinary text. The default `parse_line` and `parse_value` APIs
  retain Extended mode for existing evaluator callers.

### Buffered-ingress budgets

Two additional fixed limits deliberately bound this adapter's whole-request buffering, unlike the
reference's streaming ingress:

- At most **2,048 input datapoints**, counting continuations and repeated ticks even when they would
  overwrite a buffered point.
- At most **8 MiB of cumulative expanded-buffer accounting**. Every point charges 1,024 bytes for
  containers/spare capacity, plus class UTF-8 bytes, plus **256 bytes + key UTF-8 bytes + value UTF-8
  bytes for every label and attribute**, plus string-scalar UTF-8 bytes. Inherited attributes are
  charged again on every continuation. Each explicit attribute replacement additionally charges
  512 bytes plus that same class/label/attribute charge for its retained metadata snapshot.

The budget is reserved after individual line limits are validated, **before cloning metadata into
retained point/snapshot buffers or allocating/pushing the point**. Both budgets apply cumulatively
across the request and are not reset by a class/type change. Exceeding either returns `413` with
`Update point budget exceeded.` or `Update expanded buffer budget exceeded.` and performs no writes.
These are accounting allowances, not an exact process RSS limit: input-body storage (separately
bounded at 64 MiB), current parsed metadata and other transient parser allocations are outside this
expanded-buffer accounting.

### Responses, explicit refusals and failure semantics

Success is `200` with an **empty body**, including an authenticated empty update without a
connected datastore. A nonempty valid update without a datastore returns `500`. Unsupported
methods return `405` with `Allow: POST,OPTIONS`; HEAD suppresses the entity, including early
framing/decoding errors. OPTIONS uses the existing public preflight without authentication.
Ingress responses, including early recognized framing errors, carry `Access-Control-Allow-Origin: *`.

Malformed or unsupported input returns `400`; backend/metadata-write failure returns `500`.
Framing/body limits retain the existing statuses (`411`, `413`, `415`, `431` where applicable).
Typed errors retain parser, Quasar, UTF-8, numeric, gzip I/O and backend causes until the HTTP
boundary. Responses expose neither credentials nor input lines, policy values, decoder details,
backend messages or stack traces. Authentication failures use `Missing or invalid token.`;
backend failures use `Update failed.`. Early framing/decoding failures use `Invalid update request.`.

**Refused:** all nonempty queries; `X-Warp10-Attributes` (including delta mode),
`X-Warp10-Accelerator`, `X-Warp10-Datalog`, `X-Warp10-Update-Signature`, `X-Warp10-Now`,
and all other `X-Warp10-*` headers except Token and Timeshift. Although both reference handlers
contain a base-time-header branch, the **3.5.0 `Constants` map omits `http.header.now`**, so this
port does not invent a working mapping. Binary, nested-encoder, `HH:`, `Q:`, custom value encoders
and delete-marker values are outside this core-text slice, not silently coerced.

The following configured properties cause `400` on update rather than being silently ignored,
**even when false/empty**: `ingress.maxpast.default/override`, `ingress.maxfuture.default/override`,
`ingress.outofrange.ignore`, `ingress.attributes.allowdelta`, `ingress.plugin.class`,
`ingress.value.maxsize`, `standalone.value.maxsize`, `ingress.activity.update/meta/window`,
`warp.class.maxsize`, `warp.labels.maxsize`, `warp.attributes.maxsize`,
`warp.relax.value.maxsize`, `warp.relax.metadata.maxsize`, `warp.update.disabled`,
`http.header.token`, `http.header.token.UPDATE`, `http.header.attributes`, `http.header.now`,
`accelerator`, `accelerator.default.write`, `accelerator.ephemeral`, `datalog.manager`,
and `fdb.use.tenant.prefix`. The supported attribute opt-in accepts only `true` or `false`.
This is endpoint refusal, not startup validation or implementation of these policies.

**Mutation boundary:** the complete request is parsed, authorized and validated before the first
write. A bad late line therefore writes nothing, unlike the reference streaming handler's possible
accepted prefix. Once storage starts this is **not a transaction**: datapoints are written first,
then supplied attribute replacements. Backend batches can partially succeed, and metadata failure
can leave datapoints committed; a `500` does not prove rollback. Concurrent requests have no shared
snapshot. Input buffering also consumes more memory than the reference's streaming encoder.

`crates/influxftl/tests/http_update.rs` drives the configured public TCP server, generated Quasar
credentials, Memory, a refusing backend and the real `InfluxDatastore` + `HttpTransport` against a
wire-level backend mock. It covers all ordered scalar type pairs, identities, continuations,
attributes, gzip, timeshift, request clocks, revocation, failures, limits and refusals. Scalar-mode
regressions use literal closing braces and shallow nested values; budget regressions use small
bodies with dense attributes, not process-crashing recursion or GiB allocation probes. The wire
check verifies ordered line protocol, stamped metadata and `accept_partial=false`. The optional
`influxdb3` integration target verifies same-tick replacement, encoded strings, scoped identities,
attribute replacement and private authentication failures on disposable Core. It reuses the
`influxftl_it` database; this is not a live Warp 10 endpoint comparison.

## HTTP `POST /api/v0/meta`

A bounded port of Warp 10 **3.5.0** `StandaloneIngressHandler.handleMeta` /
`Ingress.handleMeta`, `MetadataUtils`, `GTSHelper.parseLabels` and `WarpURLDecoder`.
It parses literal metadata, never executable WarpScript. Both Memory and InfluxDB use
`WritePrincipal::authorize(..., WriteOperation::Meta)` and the existing metadata-write API.

Send UTF-8 lines with the first `X-Warp10-Token` header:

```text
cpu{host=web1}{unit=percent,description=CPU%20load}
cpu{host=web2}{}
```

Each record **replaces** that exact series' attributes; `note=` stores an empty string and
`{}` clears the entire map. Script `METADIFF` instead removes explicitly named empty-valued
attributes, leaving untouched stored empty strings intact. Class names,
label/attribute names and values use percent encoding, with literal `+` preserved. Duplicate
entries use the last value. The shared parser retains the reference's `a=b=c` → `a=b` quirk.
Empty lines and lines beginning with `#` are skipped; CR, LF and CRLF separate records.
Token labels override input labels, then authenticated owner/producer/application are forced.
Attributes cannot collide with labels or reserved identity fields. Backend-specific identity
restrictions still apply, including InfluxDB's refusal of empty tag values.

Authorization precedes body reading and gzip decoding, after valid HTTP framing. Quasar is
mandatory, even for empty input. Missing, invalid, expired, revoked, wrong-kind and `.nometa`
tokens, unconfigured authorization and unsupported token policies return `403`. Exec bearer
credentials and capability tokens cannot authorize META. Query parameters are deliberately
ignored, including `token` and `attributes`; only headers select credentials and attribute mode.

- Exact path `/api/v0/meta`, method POST. Other methods return `405` with
  `Allow: POST,OPTIONS`; HEAD suppresses the body, including recognized early refusals.
  OPTIONS uses the existing public preflight. Responses carry CORS headers.
- Gzip works through `Content-Encoding: gzip` or `Content-Type: application/gzip`,
  including concatenated members. Wire and decompressed bodies are each limited to **8 MiB**.
- At most **2,048 records**, **256 KiB per line**, and **8 MiB retained-metadata accounting**.
  Each record charges 512 bytes plus class UTF-8 bytes, and 256 bytes plus key/value UTF-8
  bytes per label/attribute, including stamped labels. These bounds do not cover backend
  reads or serialization of already stored metadata.
- Class names are limited to 1,024 UTF-16 code units; attributes to 8,192 combined name/value
  units; labels to 2,048 units plus the reference's reserved-identity allowance.
- The entire batch is validated before storage. A malformed suffix writes nothing. Repeated
  identities preserve input order. Empty/comment-only input succeeds without a datastore.

**Explicit refusals:** exact `X-Warp10-Attributes: delta` returns `400` before input or storage,
even with `ingress.attributes.allowdelta=true`. Patch-only limits cannot bound merged state,
repeated snapshot expansion or concurrent read/modify/write operations. Other values retain
replacement mode, matching the reference. The OPTIONS response does not advertise the
unsupported attributes header.

Configured plugins, activity indexing, metadata-size overrides, header aliases, disabled-meta,
accelerator, Datalog and tenant-prefix policies are refused, including explicit false/empty
settings. Other `X-Warp10-*` headers are refused. This is not full ingress policy parity.

Success is `200` with an empty body. Malformed input/options return `400`, ingress-budget
failures `413`, and absent/failing storage `500`. Framing/encoding retain their existing
statuses. Typed failures stay internal; HTTP messages omit input lines, credentials, decoder
and backend details. Once submitted, backend batches are **not transactional**: a failure can
leave earlier writes committed. Metadata upserts can create unknown identities, unlike the
reference directory's existing-series behavior. Concurrent metadata writes can still race.

`crates/influxftl/tests/http_meta.rs` exercises public TCP and in-memory server APIs with real
Quasar tokens, Memory, refusing backends and the production Influx HTTP transport. It checks
identity isolation, replacement/clear order, encoding, gzip, authentication before input,
framing, budgets and private failures. The optional `influxdb3` integration target also checks
HTTP META → FIND/FETCH on live Core: empty strings survive replacements, `{}` clears them,
stamped identity is retained and datapoints stay unchanged. These are not live Warp 10
endpoint comparisons or persisted-Core validation.

## HTTP `/api/v0/delete`

A bounded port of the pinned `StandaloneDeleteHandler`, using configured Quasar write principals
and the datastore's label-only authorization. **GET, POST and HEAD can all mutate**, as in the
reference; HEAD suppresses only the entity. OPTIONS uses the existing public preflight. Other
methods return `405` with `Allow: GET,POST,HEAD,OPTIONS`. Do not probe this URL as a health check.

### Authentication and parameters

Only `X-Warp10-Token` authorizes deletion. Query/form `token` values are ignored, never a fallback.
Missing/unconfigured, expired, revoked, wrong-kind, `.nodelete`, delegated (producer != owner), and
unsupported-policy tokens give `403`. Authorization precedes form-body reading and selector
inspection, after HTTP framing validation. Bearer and capability credentials do not authorize it.

One `selector` is required. Query parameters precede POST UTF-8
`application/x-www-form-urlencoded` body parameters; the first repeated value wins. The body is
limited to **64 KiB**. Nonempty bodies without POST form encoding, gzip, duplicate singleton
headers, transfer encoding, other `X-Warp10-*` headers and unknown parameters are refused.

| Parameter | Contract |
|---|---|
| `selector` | One nonempty class/label selector, with separate form and selector decoding layers. Invalid syntax/regular expressions fail even on empty storage. |
| `start`, `end` | Both present or both absent. Inclusive signed-i64 microseconds or runtime-supported timezone-qualified ISO timestamps containing `T`. Reversed bounds, `now`, whitespace-padded numeric values, empty bounds and overflow are refused. A range retains metadata even when all points are deleted. |
| `deleteall` | Presence confirms removal of the entire series when bounds are absent, including `deleteall=false`. Does not override supplied bounds. Required without bounds even for a preview. |
| `dryrun` | Presence prevents mutation, including `dryrun=false`. Returns selected metadata, not point counts. Does not waive authentication, bounds/confirmation or budgets. |
| `token` | Ignored; only the header is authoritative. |

Token labels override conflicting caller filters. Owner/application constraints are forced, while
caller producer filters survive. Positive authorization constraints use labels, never attributes.
Ambiguous empty or `=`/`~`-prefixed token label/application values are refused: the reference
interprets them as selectors, not literal write labels. Unsupported `.scope` and other token
policies remain fail-closed.

### Output, bounds and backend guarantees

Success is `200` with percent-encoded `class{labels}{attributes}\r\n`, including both brace blocks.
Owner/producer labels are hidden unless `.expose` is present (even `.expose=false`) or the exact
`warp10.expose.owner.producer=true` global setting is configured; attributes are not redacted.
Results use backend lexical order, not keyed Warp 10 class/labels-ID order.
All responses include CORS. Invalid/unsupported options give `400`, auth `403`, limits `413`,
and missing/failing/unsupported storage `500`. Messages do not disclose credentials, selectors,
configuration values or backend causes. These private error/status conventions deliberately differ
from the reference's predominantly `500` authentication/parameter errors.

At most **100 selected series** and **8 MiB conservative metadata/output accounting** are allowed.
The byte budget charges unredacted class, labels, attributes and source at threefold UTF-8 expansion,
plus record/entry overhead; it can refuse an encoded response smaller than 8 MiB. Range selections
count series even when no points lie within the range. Over-limit selections mutate nothing.

Destructive requests use `Datastore::delete_scoped_bounded`, which defaults to refusal and must
select, validate the complete selection, and mutate that exact selection under one lock/transaction
or equivalent guarantee. It never falls back to a lookup followed by unbounded or unscoped deletion.
Memory implements this atomically. The old `delete_scoped` method alone does not opt a backend in.
**InfluxDB destructive requests remain refused without even contacting its transport**: table drops
cannot enforce tenant isolation. Scoped dry-runs use its existing directory API.

Directory scan allocation/work and datapoint-processing time remain unbounded; these are not a
process-memory, concurrency or wall-time quota. There is no cross-request snapshot. A third-party
backend is trusted to honor the pre-mutation contract; post-result validation cannot roll back a
backend that violates it. Response transmission can fail after deletion has completed.

### Explicit policy refusals and validation

`minage`, `metaonly`, activity filters, accelerator options and all other non-allowlisted parameters
are refused. Configured plugins, Datalog, accelerator defaults, header aliases, token files,
tenant-prefix and activity policies are refused, including empty/false settings. `warp.delete.disabled`
presence denies access even when its value is `false`; a configured `standalone.delete.disable`
also refuses operation. Only `warp.timeunits=us` and `warp10.absent.label.support=true` are accepted
when explicitly set. `warp10.expose.owner.producer` is supported: only the exact value `true` enables
owner/producer output; other values leave identities redacted. No plugin veto, metadata-only delete
or operational policy is silently ignored.

`crates/influxftl/tests/http_delete.rs` exercises public TCP, Quasar, Memory, refusing backends and
the production Influx transport's non-contact refusal. `crates/warpscript/tests/delete_principal.rs`
covers operation-bound grants, direct backend checks and concurrent additions at the series limit.
Tests cover actual HEAD bytes, withheld unauthorized bodies, isolation/redaction, encoding,
inclusive ranges, flag presence, budget atomicity and private failures. These are source-backed
Rust tests, **not live Warp 10 deletion conformance or persisted-Core validation**.

## InfluxDB 3

### Connecting

| variable                  | meaning                                                              |
|---------------------------|----------------------------------------------------------------------|
| `INFLUXFTL_DATASTORE`     | `influxdb3` (or `memory`)                                            |
| `INFLUXDB3_DATABASE_NAME` | the database; required. InfluxDB 3 creates it on the first write: until then a read fails with its `database not found` |
| `INFLUXDB3_HOST_URL`      | `http://host[:port][/prefix]`, `http://127.0.0.1:8181` by default     |
| `INFLUXDB3_AUTH_TOKEN`    | sent as `Authorization: Bearer …`; none by default                    |

The client is a small HTTP/1.1 client on `std` (one request per connection, 120 s without an
answer is a failure). It does not speak TLS: `https://` is refused, not downgraded. Put a TLS
terminating proxy in front of InfluxDB 3 when the network is not one you trust. Nothing is
connected before the first function that needs it, so a wrong URL is reported by that function
(`find failed on the datastore: cannot connect to …`). InfluxDB 3 Core allows five databases.

### Layout

A class is a table, its labels are tags, and each datapoint is a row with these columns:
`time` (the tick in nanoseconds), `value_type` (`l`, `d`, `b` or `s`), the value in `value_l`,
`value_d`, `value_b` or `value_s`, `hhcode` and `elevation` (integers; `hhcode` is
`0x0145014501450145` and `elevation` is `i64::MIN` when the datapoint has none). Every column but
the value of the other types is written each time, so that a datapoint written again replaces the
one at its tick whatever its type was. A class has the columns its datapoints have used so far.
Several types in a series are several types in its table, and a fetch converts them to the type
of the first datapoint it reads, as `GTS` does.

The attributes of the series are rows of the table `_influxftl_series`: tags `class` and `labels`
(a JSON object, sorted by name), fields `attributes` (a JSON object) and `deleted`. The latest row
of a series is its current attributes; each row of a series is written after the one it replaces.
`META` can therefore create a series that only has attributes (`FIND` shows it, `FETCH` finds no
datapoint, `keepempty` gives it). Metadata writes read at most one latest row per exact class and
canonical label map, once per identity per batch, using `ORDER BY time DESC LIMIT 1`. They do not
load another series' history. Repeated identities in a batch update the same state in input order;
`METADIFF` merges against that state, removing explicitly empty patch entries. Full replacements
preserve supplied empty strings, while an empty replacement map clears attributes. Concurrent requests still have no atomic compare-and-swap,
and the latest stored snapshot itself can be large; this is not a general backend memory bound.

Refused, with the reason in the error: a label named `time`, `value_type`, `value_l`, `value_d`,
`value_b`, `value_s`, `hhcode` or `elevation` (they are columns); a label with an empty value, a
class or a name with a line break, a class that starts with `#` or is `_influxftl_series`
(line protocol cannot carry them); a `DOUBLE` that is not finite; a tick whose nanoseconds do not
fit 64 bits (InfluxDB 3 holds times up to the year 2262).

### Reads

`FIND` lists the tables with the `value_type` column and the series of each (`SELECT DISTINCT`
over its tags); the selectors are evaluated by `influxftl` on those series and their attributes,
because a label selector also selects on an attribute and the regular expressions are Java's. A
selector with a class that is not a regular expression reads only that table. The tables that
are not written by `influxftl` (no `value_type`) are ignored, and so are those InfluxDB 3 deleted
(`name-20261110T132233`), which it keeps listing.

`FETCH` reads each series with `ORDER BY time DESC` over `[start, end]` (a tick holds the 1000
nanoseconds from its microsecond), a `LIMIT` when only `count` and `skip` thin it, and the
boundaries with one more query each, then applies `skip`, `timestep`, `step` and `count` like the
datastore in memory. `type` is a condition on `value_type`. Bucket arithmetic is exact before
intersection with signed 64-bit nanoseconds: out-of-domain ranges are empty, partially
representable edge ticks include only their own nanoseconds, and pre/post boundaries remain
relative to the requested ticks even when those ticks are outside storage.

The series of a table are found with `SELECT DISTINCT` over its tag columns (InfluxDB 3 Core
has no series index to ask), a scan of those columns each time a function needs them, and a
`FETCH` runs one query per series (plus one per boundary). Both are fine for the tables a script
selects by class and labels, and worth knowing for a table with very many rows or series.

### Writes and deletions

`UPDATE` is line protocol (batches of 10 000 lines, nanosecond precision). Each HTTP write uses
`accept_partial=false`: Core's default can retain valid lines even while returning HTTP 400.
This prevents partial acceptance within a rejected request, not across separate batches or the
separate metadata write. Successful earlier requests are not rolled back.

The [disposable Core compatibility check](INFLUXDB3_COMPATIBILITY.md) records live 3.12.3 results
for quoted LF/CR strings, mixed-type replacement, JSON omitted-null fields, auto-creation,
seven-day reads, table-name reuse, 10 000-line batches and HTTP 413. Live 429 handling and
persisted/compacted data are not verified.

`DELETE` is limited by
what InfluxDB 3 Core does: it has no deletion of datapoints, only of tables, and it keeps a
deleted table under another name. `DELETE` with `NULL NULL` deletes the table of each class
selected, provided every series of the table is selected, and marks the series with attributes
as deleted. A range of ticks, or a selector that leaves a series of the table, fails with
`InfluxDB 3 Core only deletes whole tables`. The table can be written again afterwards.

## Tokens

In scripts without a datastore token resolver, tokens deliberately remain ignored. The new
HTTP `/api/v0/find` instead requires configured token validation and refuses access without it.
With Quasar configured in `HostConfig`, script FIND/FETCH require validated read tokens and UPDATE/META/DELETE require
validated write tokens. Read owner/producer/application restrictions and token label selectors
match actual labels, never attribute fallbacks. Absence selectors require both the label and
attribute to be missing. Writes stamp `.owner`,
`.producer`, `.app` and literal token labels. Capability grants and legacy CAPADD entries do
not authorize datastore access. Unsupported policies fail closed.

The exact supported policies, DELETE restrictions, identity visibility, permissive defaults and
migration caveats are in [README: Configured datastore principals](../README.md#configured-datastore-principals-bounded-slice-not-full-parity).
This is not full Warp 10 authorization parity. The signatures below describe unconfigured
behavior unless otherwise specified; configured principal checks apply in addition.

## `FETCH`

`[ token class labels end timespan ]`, `[ token class labels 'start' 'end' ]` (ISO 8601 or
numeric strings) or a map: `token`, one of `selector` / `selectors` / `class` and `labels`, and
the time range (`start`, `end`, `timespan`, `count`: `FETCH.computeTimeRange`, ported as is: `now`,
ISO 8601 dates and `P…` durations, a negative `timespan` as a `count`, swapped bounds put right).
Supported: `type` (and the typed `FETCHLONG`, `FETCHDOUBLE`, `FETCHSTRING`, `FETCHBOOLEAN`),
`boundary`, `boundary.pre`, `boundary.post`, `skip`, `step`, `timestep`, `gskip`, `gcount`,
`keepempty`, `merge` and `priority` (read, no effect). `encoders: true` returns `GTSENCODER`
values instead of `GTS` values. The result is a list of series, the most recent datapoint of each
first. A `metaset` string is read as OPB64, AES-unwrapped and gunzipped;
a byte array is read as raw compact Thrift. Both require `warp.aes.metasets`. A MetaSet supplies
the exact class/label identities, expiry, optional time bounds and maximum duration/count; explicit
`boundary.pre` and `boundary.post` are refused.

Thinning matches the **3.5.0** store order: `skip` first, then timestep eligibility and anchor
advancement, then `step`, then output `count`. The anchor advances on every timestep-eligible
point, including points discarded by step; timestep-ineligible points do not consume step.
For ticks `9..1`, `start=1`, `end=9`, `skip=1`, `timestep=2`, `step=2`, `count=2`, both script
and HTTP fetch return ticks **`8,4`**, not `8,6`. This is source-verified against
[`StandaloneStoreClient`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/standalone/StandaloneStoreClient.java)
and [`MultiScanGTSDecoderIterator`](https://github.com/senx/warp10-platform/blob/3.5.0/warp10/src/main/java/io/warp10/continuum/store/MultiScanGTSDecoderIterator.java);
reference script `FETCH` passes both parameters unchanged to the store. Boundary samples remain
outside the range's thinning/count budgets. Public HTTP, datastore and script regressions cover
this ordering, including irregular ticks and standalone step/timestep controls.

Not supported, and refused with `<FUNCTION> does not support the '<parameter>' parameter.`:
`gts`, `extra`, `typeattr`, `selpairs`, `active.after`, `quiet.after`, `sample`, `wtimestamp`,
`ttl`, `showuuid`.

## `FIND`, `FINDSETS`, `FINDSTATS`

`[ token class labels ]` (a fourth element, the UUID flag, is read and ignored), the older
`token class labels`, or a map with `selector` or `class` and `labels` (`gskip` and `gcount`
supported; `selectors` with several selectors and `active.after` / `quiet.after` are refused).
`FIND` gives series without datapoints; `FINDSETS` the classes, the values of each label and of
each attribute; `FINDSTATS` the counts (exact, where Warp 10 estimates) under `gts.estimate`,
`classes.estimate`, `labelnames.estimate`, `labelvalues.estimate`, `per.label.value.estimate`
and `error.rate` (`0.0`).

## `METASET`

`[ token class labels notbefore notafter maxduration ttl ] METASET` seals the series that the
class and labels selectors select into a MetaSet, the way Warp 10 does (DIVERGENCES §39). The
bounds are `NaN` when unset and the TTL is in time units. The result is an OrderPreservingBase64
string. The AES key is the stack's configuration property `warp.aes.metasets` (`hex:` or
`base64:`, 128, 192 or 256 bits): without it `METASET` and `FETCH` of a MetaSet are disabled, as
in Warp 10. The binary can supply this property through `INFLUXFTL_CONFIG`, but configured
Quasar datastore authorization currently refuses both METASET construction and FETCH of a
MetaSet rather than allowing an unscoped or partially validated alternate path.

## `UPDATE`, `META`, `METADIFF`, `DELETE`

`UPDATE` (`gts-or-encoders token UPDATE`) requires a series with a name that was renamed (like
Warp 10); an encoder holding several types is written as one series per type. `META` replaces
the attributes of the series (created when unknown), `METADIFF` changes them (an empty value
removes one). `DELETE` (`token selector start end expected DELETE`) deletes the datapoints of
the range (everything, the series too, for `NULL` `NULL`), refuses to delete more series than
`expected`, and pushes the number of series; `NULL` for `expected` is a dry run that pushes the
series a deletion would touch.
