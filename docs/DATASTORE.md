# The datastore functions

Warp 10 reads and writes through its own storage (Directory and Store clients, a token for each
request). `influxftl` replaces storage with InfluxDB 3 and its service credential; configured
host execution additionally enforces the bounded Quasar principal slice described under Tokens.
The datastore functions are therefore adapted rather than ported to the letter. This page says
what scripts and metadata HTTP callers can rely on.

## The host contract

`warpscript::datastore::Datastore` is what a host plugs into a `Stack` (`Stack::set_datastore`):

| method            | used by                       | what it does                                                       |
|-------------------|-------------------------------|--------------------------------------------------------------------|
| `find`            | `FIND`, `FINDSETS`, `FINDSTATS`, `DELETE` | the metadata of the series a selector selects, by class then labels |
| `fetch`           | `FETCH`, `FETCHLONG`…         | the datapoints of a `FetchRequest`, most recent first               |
| `update`          | `UPDATE`                      | write datapoints (those at the same ticks are replaced)             |
| `update_metadata` | `META`, `METADIFF`            | replace or change attributes; creates unknown series                |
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
FIND/FETCH and the HTTP metadata endpoint share this API; there are no separate HTTP policies.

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
restrictions, unsupported policies and `.expose` use the same production authorization as
script FIND. Authorization precedes selector validation: invalid tokens return `403` even
when the selector is missing or malformed. With a nonpositive result count, a supplied selector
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
  is present on the token, regardless of its value. An originally nonempty label map retains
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
early rejections) and explicit refusals. This is source-verified compatibility, not a live Warp 10 or InfluxDB 3 oracle run.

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
datapoint, `keepempty` gives it). `METADIFF` reads the current attributes and writes the changed
ones.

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
boundaries with one more query each, then applies `skip`, `step`, `timestep` and `count` like the
datastore in memory. `type` is a condition on `value_type`.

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
