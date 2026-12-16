# Documented divergences from Warp 10

`influxftl` aims for behavioural compatibility with Warp 10 (reference revision
`b5764364679f6ccc40a23632e352d134fab1c2eb`). This document lists the places where the Rust
port deliberately or unavoidably differs, so that users porting WarpScript programs know what
to expect. Anything not listed here is intended to match Warp 10 exactly; please report
mismatches that are not documented.

## 1. Platform and runtime

### 1.1 `DOUBLE` text formatting

Doubles are rendered with Rust's shortest round-tripping algorithm wrapped to reproduce
`java.lang.Double.toString` (plain notation in `[1e-3, 1e7)`, computerized scientific notation
otherwise, always at least one fractional digit). This matches the JDK for every value we
test. Should a value ever differ from a specific legacy JVM, the digits are still the shortest
decimal that round-trips to the same `f64`, so numeric equality is preserved.

### 1.2 `BYTES` `TOSTRING`

Calling Java `toString()` on a `byte[]` yields something like `[B@1b6d3586`, i.e. the JVM
identity hash code of the array, which is non-deterministic. We render `BYTES` as `[B@<len>`
(the length in hexadecimal) so the output is deterministic and testable. Programs should never
have relied on the Java form; use `->HEX`, `->B64` or `->OPB64` for a stable representation.

### 1.3 Time unit

The platform time unit is **microseconds**, as in a default Warp 10 (`time.units = us`). This
is a configuration choice in Warp 10; here it is the fixed default. A deployment configured for
`ms` or `ns` upstream will see scaled tick values.

## 2. Security scripts (`SECURE` / `UNSECURE` / `EVALSECURE`)

Warp 10 encrypts secure scripts with the instance's AES key (configuration property
`warp.aes.scripts`, stored in its keystore as `warp.aes.securescripts`), serialising them with
Compact Thrift, using GZIP only when it reduces the payload, wrapping with AES, and encoding the
result as OPB64. The Rust `WarpSecureCodec` implements this format and the host installs it when
`warp.aes.scripts` is configured in `INFLUXFTL_CONFIG` (`hex:` or `base64:` encoded 128-, 192- or
256-bit key). `SECUREKEY` is stored inside the encrypted payload and checked by `UNSECURE`.

The name `warp.aes.securescripts` is accepted as a legacy influxftl alias, used only when
`warp.aes.scripts` is absent; an invalid `warp.aes.scripts` is rejected without falling back to it.
Warp 10 itself does not read that name from its configuration.

Without either property, the host does not install a codec, so `SECURE` / `UNSECURE` / `EVALSECURE`
fail with `Missing secure script encryption key.` A custom `SecureCodec` can still be installed
when embedding the `warpscript` crate, but its format is interoperable with Warp 10 only if the
custom implementation follows the same wire protocol.

## 3. Not-supported Java features

The following families exist in Warp 10 because of its Java runtime and have no equivalent
here. The functions are either absent or raise a clear "not supported" error rather than
silently misbehaving:

- `JAVA`, the Py4J bridge, and class-loader based extension/plugin loading (`EXT`…);
- `COMPILE` / `COMPILED` (JVM bytecode compilation of macros) — raise `Not supported.`;

- JVM-specific introspection whose output is an implementation detail (stack traces in
  `ERROR` carry the WarpScript message but an empty Java stack trace list).

## 4. Macro repositories and WarpFleet

Warp 10 resolves `@name` macros through, in order: the local symbol table, the on-disk macro
repository, the macro library, WarpFleet (remote), and the macro resolver. The runtime only
resolves macros stored in the **symbol table** (as `MACRO` values). On-disk repositories and
remote WarpFleet fetching are a storage/deployment concern and are out of scope; `@name` for an
unknown macro fails with `Unknown macro 'name'` as it would on an instance with no repositories
configured.

## 5. Floating point mathematics

### 5.1 Transcendental functions may differ from the JDK by one ulp

`java.lang.Math` is allowed to deviate from the correctly rounded result by up to 1 ulp. On
x86-64, HotSpot uses its own intrinsics for `sin`, `cos`, `tan`, `exp`, `log`, `log10` and
`pow`, and delegates the other transcendental functions to `StrictMath` (fdlibm 5.3).
`ASIN`, `ACOS`, `ATAN`, `ATAN2`, `CBRT`, `COSH`, `EXPM1`, `HYPOT`, `LOG1P`, `SINH` and `TANH`
follow fdlibm. The remaining functions call host math through Rust's `f64` methods, so results may
differ from the JDK by 1 ulp and may differ between hosts. A historical measurement against
OpenJDK 27 on 100 000 random arguments with glibc, before these fdlibm ports, found differences in 0.02 % (`TANH`), 0.03 % (`LOG`),
0.1–0.4 % (`SIN`, `COS`, `TAN`, `EXP`, `EXPM1`, `LOG1P`, `**`, `SINH`, `CBRT`), 2.4 % (`ATAN`),
8.6–8.8 % (`ATAN2`, `LOG10`) and 11.6–13.1 % (`HYPOT`, `COSH`, `ASIN`, `ACOS`) of cases. Those
percentages are baseline figures, not measurements of the current fdlibm-backed implementation.
`SQRT`, `FLOOR`, `CEIL`, `RINT`, `ROUND`, `ULP`,
`NEXTUP`, `NEXTDOWN`, `NEXTAFTER`, `COPYSIGN`, `SCALB`, `GETEXPONENT`, `IEEEREMAINDER`, `SIGNUM`,
`ABS`, `MAX`, `MIN`,
`TORADIANS` and `TODEGREES` are exact and match the JDK bit for bit.

The Commons Math `erfInv` used by `NBOUNDS` calls `FastMath.log`, ported as `f64::ln`; the
bounds match the reference values we test bit for bit, but the same 1 ulp caveat applies.

Pure Rust ports of fdlibm remain planned for the other `StrictMath`-delegated functions, to make
them bit-identical to the JDK and reproducible across hosts. `ASIN`, `ACOS`, `ATAN`, `ATAN2`,
`CBRT`, `COSH`, `EXPM1`, `HYPOT`, `LOG1P`, `SINH` and `TANH` follow their fdlibm algorithms and
match raw-bit reference cases. `COSH` and `SINH` use local ports of fdlibm `exp` and `expm1`; `TANH`
also uses the local `expm1` port. `CBRT` matches OpenJDK 8 `Math.cbrt` and `StrictMath.cbrt`.
The seven intrinsified functions will then be equal to `StrictMath`, which HotSpot's intrinsics match
in about 90–97 % of the cases.

### 5.2 `RANGE` with a step overflowing a `LONG`

`[ 9223372036854775800 9223372036854775807 10 ] RANGE` wraps around in Java and keeps
appending elements until the JVM runs out of memory. The port stops the sequence when the
next element would overflow. Non-`LONG` list elements raise `RANGE expects a list of 1 to 3
longs on top of the stack.` (Java raises a bare `ClassCastException`).

### 5.3 Random numbers

`RAND` / `RANDOM` draw 53 bits of operating-system entropy (`getrandom`) instead of
`java.security.SecureRandom`; the distribution (uniform on the doubles of `[0, 1)` with a
2^-53 granularity) is the same. `PRNG` / `SRAND` replay `java.util.Random` bit for bit; the
generator state is stored in the `seeded.prng` stack attribute as a `LONG` rather than as a
`Random` object.

### 5.4 Non-finite values in Processing

Processing computes in Java `float` arithmetic, where an overflow gives `Infinity` and `0/0` gives
`NaN`, without an error. The port refuses each result that is not finite, with `not a finite
number`, so a Processing function never pushes `Infinity` or `NaN` and never draws with one.
Checked against Warp 10 3.5.0:

- A result that Warp 10 pushes as `NaN` or `Infinity` is refused: for example `Pnorm` of three
  equal values (`0/0`), `Pmag` of `1e30 1e30` (an overflow), and `Pmap` with an empty input range.
- A shape, a curve or an image placed where its coordinates overflow a float is refused. Warp 10
  answers OK and draws nothing, for the shapes (`Pshape`, `Prect`, `Pellipse`, `Parc`), the curves
  (`Pbezier`, `Pcurve`) and the `CORNERS` image mode of `Pimage`.

A script that runs to the end on Warp 10 with an `Infinity` in its Processing values fails here.
Matching Warp 10 would mean carrying `Infinity` and `NaN` through the stack and drawing nothing for
an out-of-range coordinate; the port does not do this.

## 6. Concurrency of `TIMEBOX`

Warp 10 runs the boxed macro on a separate thread and interrupts it on timeout. WarpScript
values are not thread-safe in this port (they use `Rc`/`RefCell`), so `TIMEBOX` runs the macro
on the **calling thread** and enforces the deadline cooperatively: the interpreter checks the
clock between statements and aborts when the deadline has passed. Observable behaviour (a
`TIMEBOX reached the execution time limit (...)` error, `STOP` swallowed, the stack left as the
macro left it) matches; a single statement that blocks forever in native code cannot be
interrupted, whereas the JVM version could.

## 7. Strings, encodings and byte serialisations

### 7.1 Strings are UTF-16 in Java, UTF-8 here

Java indexes strings by UTF-16 code unit; Rust strings cannot hold lone surrogates. The index
based functions (`SUBSTRING`, the length-1 check of `SPLIT`'s delimiter, the odd-length check of
`HEX->` / `HEXTOB64`, the length check of `B64->` / `B64URL->` / `B64TOHEX`) count UTF-16 units
so that results and error messages match Warp 10, but a `SUBSTRING` that cuts a surrogate pair
in half yields U+FFFD where Java would carry a lone surrogate. `REPLACEALL` with a pattern that
matches the empty string advances by one character after an empty match (Java advances by one
UTF-16 unit, so `'😀' '' '-' REPLACEALL` gives `-😀-` here and three dashes in Java).
`REOPTALT` sorts and factors its alternatives on Unicode scalar values instead of UTF-16 units:
the generated expression is identical for text of the Basic Multilingual Plane and still matches
exactly the alternatives otherwise. `URLDECODE` reports an invalid hexadecimal digit outside the
BMP as the whole character (Java prints the lone high surrogate); the numeric value is the same.

### 7.2 Case mapping and trimming

`TOUPPER` / `TOLOWER` use the Unicode default case mapping (the JDK root locale behaviour, e.g.
`ß` → `SS`, `İ` → `i̇`). Warp 10 calls `toUpperCase()` / `toLowerCase()` without a locale, which
depends on the JVM default locale: on a Turkish locale `i` maps to `İ` there, never here.

### 7.3 Charsets of `->BYTES` / `BYTES->`

Only `UTF-8`, `ISO-8859-1`, `US-ASCII`, `UTF-16`, `UTF-16BE`, `UTF-16LE`, `windows-1252` and
the UTF-32 family (`UTF-32`, `UTF_32`, `UTF32`, `UTF-32BE`, `UTF_32BE`, `X-UTF-32BE`, `UTF-32LE`,
`UTF_32LE`, `X-UTF-32LE`, and the `-BOM` variants `X-UTF-32BE-BOM`, `UTF-32BE-BOM`,
`UTF_32BE_BOM`, `X-UTF-32LE-BOM`, `UTF-32LE-BOM`, `UTF_32LE_BOM`) are supported, with their JDK
aliases, case-insensitive. Every other name, `UTF32BE`, `UTF32LE`, `X-UTF-32` and `UTF32BE-BOM`
included, raises `->BYTES unsupported encoding 'NAME' (NAME)` like a JVM without that charset
would (oracle-checked). Encoding and decoding, including the `?` substitution for unmappable
characters, the `UTF-16` and `UTF-32` byte order marks and the U+FFFD replacement of malformed
input (including undefined Windows-1252 bytes and the JDK's grouping of malformed UTF-8 and UTF-16
sequences), match the JDK bit for bit, with one exception:

- A lone UTF-32 surrogate unit (`0000D800`) decodes to a lone surrogate in Java, which then encodes
  to `?` in UTF-8. A Rust `String` cannot hold it, so the port decodes it to U+FFFD (UTF-8 `EF BF BD`).
  A high surrogate unit followed by a low one forms one character in both.

### 7.4 Java runtime exceptions

Where Warp 10 lets a Java runtime exception escape, the port raises a descriptive WarpScript
error instead:

- `JOIN` with a `NULL` element in its `n` form raises `JOIN cannot join a NULL element.`
  (Java: `NullPointerException`); the list form renders `NULL` as `null` like `String.valueOf`.
- `REPLACE` / `REPLACEALL` with a `NULL` operand raise `REPLACE cannot operate on NULL.`
  (Java: `NullPointerException`); any other operand type is converted with `toString()` as in
  Java.
- `->LONGBYTES` with a non-`LONG` list element reports the Warp 10 message with the cause
  `Invalid element type STRING, only LONG elements are supported.` (Java: the
  `ClassCastException` text).
- `VARINT->` on a truncated varint raises `VARINT-> error while decoding values. (Buffer
  underflow.)` (Java: an unwrapped `BufferUnderflowException`).
- Guava's base64 decoding errors are reported with the message of the `DecodingException`
  (`Unrecognized character: -`, `Invalid input length 1`) without the
  `com.google.common.io.BaseEncoding$DecodingException:` class prefix Java adds.
- `SUBSTRING` with a negative length reports the JDK 27 messages (`Range [1, 0) out of bounds for
  length 5` for strings, `1 > 0` for byte arrays); older JVMs word them differently.

### 7.5 `RLP->` and oversized or truncated payloads

Java's `Arrays.copyOfRange` zero-pads a string payload that extends past the end of the input
(and could allocate up to 4 GiB for a forged length). The port raises
`RLP-> encountered an error while decoding RLP. (Index 3 out of bounds for length 2)` instead,
the same error Java raises when the bytes of a header or of a nested list are missing.

### 7.6 `BITCOUNT`, `BITSET` values and `MATCHER` rendering

`BITCOUNT` pushes two `LONG` values (Java pushes `Integer`s, which WarpScript treats the same
way). `BITSET` values are immutable and compare by content like `BitSet.equals`. `TOSTRING` /
`SNAPSHOT` of a `MATCHER` render it as `'pattern' MATCHER` (Java's `toString()` of a `Matcher`
is the unhelpful `java.util.regex.Matcher[pattern=… region=0,0 lastmatch=]`).

### 7.7 `UUID`

`UUID` draws its 128 bits from operating-system entropy (`getrandom`) instead of
`java.security.SecureRandom`; the result is a version 4, IETF variant UUID exactly like
`UUID.randomUUID()`.

## 8. Regular expressions

`MATCH`, `MATCHER`, `REPLACE`, `REPLACEALL` (and the expressions generated by `REOPTALT`) use
the `fancy-regex` crate rather than `java.util.regex`. The port adds the Java `\Q…\E` quoting
(translated into escaped literals) and anchors `MATCH` patterns as `\A(?:…)\z` to obtain
`Matcher.matches()` semantics (so `'ab' 'a|ab' MATCH` matches, with backtracking into the
alternation; a verbose `(?x)` pattern ending with a `#` comment is handled). Replacement strings
follow `Matcher.appendReplacement` exactly (`$1`, `${name}`, `\$`, `\\`, the largest legal group
number for `$11`, and the Java error messages such as `No group 2` or `Illegal group reference`).

Supported Java syntax: lookahead and lookbehind, backreferences (`\1`, `\k<name>`), named groups
`(?<name>…)`, atomic groups `(?>…)`, possessive quantifiers (`a*+`), inline flags `(?i)`,
`(?m)`, `(?s)`, `(?x)`, `(?U)`, the anchors `\A`, `\z`, `\Z`, `\G`, `\b`, `\h`, `\R`, POSIX
(`\p{Alpha}`) and Unicode (`\p{L}`) classes, class intersections (`[a-z&&[^b]]`), `\x{…}`,
`\uXXXX`, `\N{…}`.

Known gaps and differences:

- The Java `Character` pseudo-properties `javaLowerCase`, `javaUpperCase`, `javaAlphabetic`,
  `javaIdeographic`, `javaTitleCase`, `javaDigit`, `javaDefined`, `javaLetter`,
  `javaLetterOrDigit`, `javaSpaceChar`, `javaWhitespace`, `javaISOControl`, `javaMirrored`,
  `javaJavaIdentifierStart`, `javaJavaIdentifierPart`, `javaUnicodeIdentifierStart`,
  `javaUnicodeIdentifierPart` and `javaIdentifierIgnorable` are translated to the backend's
  corresponding Unicode classes (general categories, `ID_Start`, `ID_Continue`, and the
  JDK's definitions of ignorable characters). Membership therefore follows the Unicode tables
  bundled with Rust's regex engine and may differ from the target JDK's Unicode version.
  Not supported: `\uXXXX` escapes denoting a lone surrogate.
- `\d`, `\w`, `\s` and `.` / `$` are translated toward Java semantics (ASCII classes unless
  `(?U)`, Java line terminators, `(?d)` Unix lines). Literal leading and trailing hyphens and
  mixed complemented shorthands such as `[^\Dx]` are supported. Oracle tests cover nested
  classes, negated and chained intersections, and empty `&&` operands. Class translation
  falls back to the original pattern when its recursion budget is exhausted. Oracle tests also
  cover a literal hyphen following a predefined class, such as `[\d-z]`.
  Multiline `^` and `\Z` follow Java (line terminators, `\r\n` as one, no `^` at the end of
  the input, `(?d)`); oracle tests cover them.
- `(?u)` (`UNICODE_CASE`) is accepted and ignored: case-insensitive matching follows the
  `fancy-regex` rules, which may differ from Java's ASCII-only folding.
- Syntax errors carry the `fancy-regex` wording (`Parsing error at position 2: Opening
  parenthesis without closing parenthesis`) instead of the `PatternSyntaxException` one
  (`Unclosed group near index 2`).
- Patterns that need catastrophic backtracking fail with `Error executing regex: Max limit for
  backtracking count exceeded` after one million backtracking steps instead of running for an
  unbounded time.

## 9. JSON (`->JSON`, `JSON->`, `MAXJSON`)

The serialiser and the parser reproduce Jackson 2.14.2 (the version Warp 10 pins) configured
like `io.warp10.json.JsonUtils`: `->JSON` output is byte-for-byte what Warp 10 produces for
`LONG`, `DOUBLE`, `BOOLEAN`, `STRING`, `BYTES`, `LIST`, `SET`, `MAP`, macros, named function
objects and `NULL`, in strict and loose mode, compact and pretty. The differences:

- **Line separator.** Pretty printing always uses `\n`; Jackson uses `System.lineSeparator()`
  (`\r\n` on Windows hosts).
- **Nesting depth.** Arrays and objects may be nested 1000 deep, when serialising and when
  parsing (the defaults of Jackson 2.15+ `StreamReadConstraints` / 2.16+
  `StreamWriteConstraints`). Warp 10 with Jackson 2.14 has no explicit limit and fails with a
  `StackOverflowError` several thousand levels deeper, which `->JSON` reports as
  `->JSON failed with to convert to JSON, the structure is too deep or it references itself.
  (StackOverflowError)` — the port uses the same message for its depth limit (self-referencing
  lists and maps hit it too). `JSON->` reports ``Document nesting depth (1001) exceeds the
  maximum allowed (1000, from `StreamReadConstraints.getMaxNestingDepth()`)``. Both are
  recursive: a document nested 1000 deep needs about 1.6 KB of stack per level in debug builds
  (less than 0.5 KB in release builds), more than the 2 MB default stack of a non-main thread.
- **Parser messages.** `JSON->` wraps the parser's message like Java (`JSON-> failed to parse
  JSON (…)`), and the inner text follows Jackson's wording (`Unrecognized token 'x': was
  expecting (JSON String, Number (or 'NaN'/'INF'/'+INF'), Array, Object or token 'null',
  'true' or 'false')`, `Unexpected character ('}' (code 125)): was expecting double-quote to
  start field name`, `Illegal unquoted character ((CTRL-CHAR, code 9)): has to be escaped using
  backslash to be included in string value`…) followed by `\n at [line: L, column: C]`. Jackson
  additionally quotes the document in the location (`[Source: (String)"…"; line: 1, column:
  6]`), which the port leaves out. Columns follow Jackson's conventions (1-based, counted after
  the offending character, after an unrecognized token, at the start of a trailing token) but
  may differ by one in some number-literal errors; a character outside the BMP is described by
  its code point (`'😀' (code 128512 / 0x1f600)`) where Java shows its first UTF-16 unit; the
  extent of an unrecognized token uses an approximation of `Character.isJavaIdentifierPart`
  (letters, digits, `_`, `$`, the common currency symbols and the "ignorable" control
  characters).
- **Integers beyond the `LONG` range.** `JSON->` turns `9223372036854775808` into the `DOUBLE`
  `9.223372036854776E18`; Jackson yields a `BigInteger`, which WarpScript functions generally
  cannot use.
- **Lone surrogates.** A `\uD800` escape that is not part of a surrogate pair becomes U+FFFD;
  Java keeps the unpaired UTF-16 unit in the string.
- **Map keys** that are neither strings, `BYTES` (base64), `NULL` (`"null"`), numbers,
  booleans, lists, maps, sets, bit sets, macros nor named functions (`MARK`, saved contexts,
  `MATCHER` objects) are rendered with the runtime's `TOSTRING` text (`MARK`, `CONTEXT`,
  `'re' MATCHER`) instead of Java's default `Object.toString()`.
- **`MAXJSON`** checks the `maxjson` / `limits` capabilities like Warp 10 (see §12); the
  ceiling is the `maxjson` capability value or the hard limit (`warpscript.maxjson.hard` in
  Warp 10, `Stack::hard_limits` here) with the Java message `MAXJSON cannot extend limit past
  <limit>`.
- **Not ported yet.** Audit statements (`io.warp10.json`) and the `JsonUtils.addTransformer`
  extension point: objects without a serializer are written as `null`, like Warp 10 does when
  no transformer handles them. The serializers of Geo Time Series, GTS encoders, `RealVector`
  and `RealMatrix` are in `json.rs` (`NEWGTS`, `NEWENCODER`, `->MAT` and `->VEC` match the
  oracle with `->JSON`). A standalone `Metadata` serializer was not found in `json.rs`; the
  metadata fields are written inside the GTS object.

## 10. Collections (lists, maps, sets, `PACK` / `UNPACK`)

The collection functions reproduce the Java implementations, including their edge cases
(`SUBLIST` bound arithmetic, `int` truncation of `LONG` indices, Java `int` wrap-around of
`PACK` field lengths). The differences:

- **`GROUPBY` order.** Groups follow Java `HashMap` iteration order for keys whose hash codes
  and comparable-key ordering are modelled. Java identity hash codes, used by some object keys
  and tree-bin tie breaks, are process-specific and cannot be reproduced exactly; order for
  those collisions can differ. As in Warp 10, the order is unspecified.
- **Byte arrays are immutable.** `SET` and `REVERSE` on `BYTES` push a modified copy; Java
  modifies the `byte[]` in place, which is observable when the same array is also referenced
  from a variable or another collection. Lists, maps and sets are shared handles exactly like
  in Java.
- **Sorting mixed types.** `LSORT`, `MSORT` and `SORTBY` on elements (or keys) that are not
  mutually comparable raise `LSORT cannot compare LONG and STRING.` / `LSORT cannot sort
  elements of type LIST.`; Java lets the `ClassCastException` (or `NullPointerException`)
  escape with the JVM text. Lists of fewer than two elements are never compared, as in Java.
- **`SORTWITH` with 32 elements or more.** Java's `TimSort` comparison sequence is reproduced
  exactly for fewer than 32 elements (binary insertion sort); beyond that a stable bottom-up
  merge sort is used, so a comparator macro with side effects is called in a different order.
  Inconsistent comparators never raise Java's `Comparison method violates its general
  contract!`.
- **`->V` builds a `LIST`.** Warp 10 pushes a `VLIST` (`[ 1 2 ] ->V TYPEOF` gives `VLIST` on
  the oracle, `LIST` here); `V->` copies it. `->VEC` builds a `VECTOR` (§23).
- **Geo Time Series operands.** `SIZE`, `REMOVE`, `INDEXOF`, `CLONE`, `APPEND`, `SHRINK`,
  `PIVOT` and `PIVOTSTRICT` accept a GTS as operand (`collections.rs`, `gts_time.rs`), and
  some of them a GTS encoder. `SORT` and `RSORT` (`gts.rs`) are implemented. `IMMUTABLE` is
  implemented with the copy-versus-view divergence described in §25. Parity beyond the cases
  in the tests is not claimed.

## 11. Cryptography and compression

The digests (`MD5`, `SHA256`, `KECCAK.*`, `SHA3.*`, `RIPEMD*`, `TIGER`, `WHIRLPOOL`,
`GOST`…), `SHA256HMAC` / `SHA1HMAC`, `HASH`, the Base58 conversions and `AESWRAP` /
`AESUNWRAP` are verified against the BouncyCastle version Warp 10 depends on (1.78.1) and
produce identical bytes. The differences:

- **Compressed bytes.** `GZIP` and `DEFLATE` are produced by the pure Rust `miniz_oxide`
  backend of `flate2`; they decompress to the same data as the JDK streams (and the JDK
  streams decompress here) but the compressed bytes are not identical to those of
  `java.util.zip` (zlib). The gzip header carries no modification time and the `OS` byte is
  `255` (unknown) like JDK 16 and later; earlier JDKs wrote `0`. Scripts must not compare
  compressed output byte for byte (they could not across JDK versions either).
- **Decompression error causes.** `UNGZIP` / `INFLATE` raise Java's `… encountered an error
  while decompressing.` with the decoder's own message as the cause (`corrupt deflate
  stream`, `incomplete deflate stream`…) instead of the `ZipException` texts (`Not in GZIP
  format`, `incorrect header check`…). Like `GZIPInputStream`, `UNGZIP` concatenates all gzip
  members and silently ignores trailing bytes that do not start another member; `INFLATE`
  ignores anything after the end of the zlib stream, like `InflaterInputStream`.
- **Base58 error rendering.** `B58->` reports an invalid character as Java does (`Invalid
  input 'c' at position i.`, positions in UTF-16 units; characters `{`, `|`, `}` and `~` raise
  Java's `Index N out of bounds for length 123`); a character outside the Basic Multilingual
  Plane is rendered as the character itself where Java prints a lone surrogate.
- **`AESWRAP` nonce.** The 8 random bytes come from the operating system (`getrandom`)
  instead of `java.security.SecureRandom`; a failure to obtain entropy is a script error
  (`Unable to obtain random data from the operating system (…)`) rather than a JVM error.
- **`AESUNWRAP` of data without a nonce** (wrapped by a plain `CryptoUtils.wrap`) raises
  `8 > N`, the text of the `IllegalArgumentException` of `Arrays.copyOfRange`.
- **`ARGON2`** is a line-by-line port of BouncyCastle's `Argon2BytesGenerator` (with its own
  BLAKE2b) and produces the same bytes for every type, version, lane count, memory size and
  output length, including the sizes other libraries refuse (salts shorter than 8 bytes,
  memory below 8 KiB). The engine's `IllegalStateException` texts are raised unchanged
  (`iterations is less than: 1`, `memory is less than: 2 expected 2`, `lanes must be greater
  than 1`, `output length less than 4`), as is the `-1` of the `NegativeArraySizeException`
  for a negative `size`. Memory that cannot be allocated raises `Java heap space` (Java: an
  `OutOfMemoryError`, which is not catchable by scripts).

## 12. Capabilities and tokens

Capabilities (`CAPGET`, `CAPCHECK`, `CAPDEL`, `CAPADD`, `CAPEXPORT`, and the `argon2.*`,
`limits`, `maxops`… checks of other functions) follow `io.warp10.warp.sdk.Capabilities`, with
these differences:

- **Source of the capabilities.** Warp 10 reads them from the `.cap:` attributes of the token
  of the request (and from the `warp.capabilities.default` configuration). Here the host installs
  defaults with `Stack::install_default_capabilities` before merging request-token grants. Token
  grants take precedence over defaults; `CAPDEL`, including `NULL CAPDEL`, removes grants and
  reveals the defaults again, as in Warp 10.
- **`CAPADD`** needs a `TokenResolver` installed by the host (`Stack::set_token_resolver`) to
  decode tokens; without one every token is `invalid token.`, like an undecodable token in
  Warp 10.
- **`CAPGET` with a `LIST`** on a stack that was granted no capability at all returns an empty
  map, like a Warp 10 stack without a `Capabilities` object; once at least one capability is
  granted, missing names map to `NULL` as in Warp 10.

## 13. Runtime introspection and control

- **Function objects render as `'name' FUNCREF`.** Like `NamedWarpScriptFunction.toString()`,
  a function object on the stack (`mapper.sum`, the result of `FUNCREF`…) is snapshot and
  JSON-serialised as `'name' FUNCREF`; inside a macro, stack functions keep their bare name.
- **`REV`** reports `3.5.0`, the Warp 10 revision this runtime reproduces (`Stack::REVISION`),
  rather than a build-specific string; `MINREV` / `MAXREV` compare against it.
- **`DEREF`** returns a modified copy of the macro; Warp 10 modifies the macro object in place,
  which was observable through other references to the same macro.
- **`STMTPOS`**, **`LINEON`** / **`LINEOFF`**, **`ECHOON`** / **`ECHOOFF`**, **`TIMEON`** /
  **`TIMEOFF`**, **`DEBUGON`** / **`NDEBUGON`** / **`DEBUGOFF`** and **`TIMINGS`** /
  **`NOTIMINGS`** record their flags as stack attributes for the host (interactive console,
  HTTP endpoint) to honour; statement positions (`last.stmtpos`, `last.errorpos`) and per-line
  timings (`ELAPSED`) are not produced by the interpreter itself.
- **`PEEK`, `PEEKN`, `NPEEK`, `PSTACK`** print to the writer installed by the host
  (`Stack::set_interactive_writer`) and do nothing without one, like Warp 10 without an
  interactive writer attribute.
- **`CALL`** uses Warp 10's URL-encoded line protocol and a process pool configured with
  `INFLUXFTL_CALL_DIRECTORY`, `INFLUXFTL_CALL_MAXCAPACITY` and `INFLUXFTL_CALL_MAXWAIT` (the
  latter can be overridden by the `call.maxwait` capability). It rejects `..` path components
  rather than reproducing Warp 10's vulnerable textual prefix check. Stderr is inherited instead
  of buffered unread, and stray stdout lines are drained without Warp 10's warning log. Operating
  system `IOException` text follows Rust rather than the JVM. **`EXTLOADED`** is always `false`
  (no Java extension can be loaded).
- **`REPORT`** produces the revision and runtime sections only (no JVM memory, Sensision
  metrics, extensions or plugins); it still requires the `report` capability.
- **Symbol-table enumeration after growth and removal.** `SYMBOLS` and the symbol portion of
  `SNAPSHOTALL` use Java string hashes for the currently bound names, but the port rebuilds a
  fresh table and does not retain the persistent Java symbol table's capacity; after growth
  followed by `FORGET`, order can still differ. `SNAPSHOTALL` emits registers by index; the
  other remaining Java-map enumerations use insertion order instead of hash order. `CAPGET`
  output maps use a fresh Java-order table.
- **`IMPORT`** reproduces the Warp 10 rule table keyed by alias length: two aliases of the
  same length share one rule (the later namespace replaces the earlier one under the first
  alias), and removing an alias removes the rule of that length.
- **`GUARD`** failures are `WarpScriptATCException`s wrapped as `Line #n (Exception in GUARDed
  macro.)` at the top level; the exception class is reported by `ERROR` as
  `class io.warp10.script.WarpScriptATCException`.

## 14. Dates, times and durations

`ISO8601`, `TSELEMENTS` / `->TSELEMENTS`, `TSELEMENTS->`, `ADDDAYS`, `ADDMONTHS`,
`ADDYEARS`, `ADDDURATION`, `DURATION`, `ISODURATION`, `HUMANDURATION`, `TOTIMESTAMP`,
`NOTBEFORE` and `NOTAFTER` are implemented on `chrono` and the IANA database embedded by
`chrono-tz`, and verified against Joda-Time 2.13.1 and `java.time` for instants from year 0
to 10000, fixed offsets, historical LMT offsets (`+00:09:21`) and every daylight saving case
(gap, overlap, forward and backward arithmetic, east and west of Greenwich). The zone IDs
returned by `DateTimeZone.getID()` normalize the oracle-checked IANA aliases (`US/Pacific`,
`US/Eastern`, `US/Central`, `US/Mountain`, `US/Alaska`, `US/Hawaii`, `Asia/Calcutta`,
`Europe/Kiev`, `Australia/ACT`, `GMT`, `EST`, `MST`, `HST`, `MET`, `UCT`, `Universal`,
`Zulu`, `GMT0`, `Greenwich`, `ROC`, `ROK`, `PRC`, `Japan`, `Iran`, `NZ`, `NZ-CHAT`,
`Egypt`, `Turkey` and `Singapore`) to the IDs returned by Warp 10. The differences:

- **Range of years.** Joda-Time handles years up to ±292 million and `java.time` up to
  ±999 999 999; `chrono` stops at ±262 143. Instants beyond that raise `The instant N is out
  of range.`, dates `Value N for year must be in the range [-262143,262142]`, and
  `TOTIMESTAMP` reports `Invalid value for Year (valid values -262143 - 262142): N`.
- **Time zone database.** The zone identifiers, offsets and transition rules come from the
  IANA database compiled into `chrono-tz` rather than from the JDK / Joda `tzdata` of the
  Warp 10 host; recent rule changes may differ between the two.
- **Arithmetic overflow** (`ADDDAYS` with billions of days, `ADDDURATION` with huge periods)
  raises `The calculation caused an overflow.`, where Joda would raise an `ArithmeticException`
  with a similar text or wrap silently.
- **`TOTIMESTAMP` error details.** The cause texts follow `java.time`'s
  `DateTimeParseException` wording (`Text '…' could not be parsed at index N`, `Invalid value
  for HourOfDay (valid values 0 - 23): 25`, `Invalid date 'FEBRUARY 30'`…) but a few rare
  cases (an out-of-range year, a zone id that is not followed by `]`) are worded differently.
- **Non-numeric tselements** raise `class java.lang.String cannot be cast to class
  java.lang.Number`, the first part of the JVM's `ClassCastException` message (the JVM adds the
  class loader details).

## 15. `STRINGFORMAT` and counters

`STRINGFORMAT` implements the `java.util.Formatter` specification and is verified against
OpenJDK's `String.format` (flags, widths, precisions, argument indexes, half-up rounding of
the shortest decimal representation, the `IllegalFormatException` messages and the way Java
rebuilds a specifier in them, e.g. `%-2$d`). The differences:

- **Locales.** The locale name is read like `new Locale(name)`: the whole name, in lower case,
  must be a language the oracle's OpenJDK 8 accepts (`ar`, `fr`, `de`, `id`, `he`…, see
  `Locale::for_name`). `fr_FR`, `de-DE`, `en-US`, `nb`, `nn` and `xx` are rejected with
  `STRINGFORMAT expects a valid locale.`, as Warp 10 rejects them. The decimal and grouping
  separators and the month, weekday and am/pm names are those of the oracle's JDK 8 COMPAT
  data (`fr` groups with U+00A0). Without a locale the root symbols apply (Warp 10: the JVM
  default locale).
- **`%t` / `%T` date-time conversions** follow the oracle for every conversion letter, with the
  Julian/Gregorian cutover of `GregorianCalendar`. The time zone is always UTC, where Warp 10
  uses the JVM default zone (GMT on the oracle).
- **`%h`** reproduces Java's `hashCode()` for strings, numbers, booleans, lists, maps and sets;
  objects whose Java hash code is an identity hash (macros, functions, byte arrays…) are
  reported as `0`.
- **`%c`** fails for every WarpScript value (`c != java.lang.Long`), exactly like Warp 10
  where `LONG`s are not `Character`s.
- **`%.1s` cutting a surrogate pair** yields U+FFFD where the JVM writes `?` when encoding the
  lone surrogate.

- **Counters** (`COUNTER`, `COUNTERVALUE`, `COUNTERDELTA`, `COUNTERSET`) are accepted by
  `TOSTRING`, `STRINGFORMAT` and `->JSON` like Java `AtomicLong`s. Scalar arithmetic, ordered
  comparisons, and comparisons between a counter and another numeric value read it through
  `Number.doubleValue()`, so mixed operations produce a `DOUBLE` and large values may lose
  integer precision. Equality between two counters remains identity-based, and arithmetic does
  not mutate a counter. Numeric functions that require a concrete `LONG`, `DOUBLE` or
  `BIGDECIMAL` still require `COUNTERVALUE` to extract the current value.

## 16. `TEMPLATE`

`TEMPLATE` is a port of the subset of mustache.java 0.9.6 that Warp 10 exposes (the
`DefaultMustacheFactory` with inclusion disabled): variables, escaped and unescaped (`{{{x}}}`
and `{{& x}}`), sections, inverted sections, comments, delimiter changes and dotted names,
with the HTML escaping and the `Iterable`/`Boolean`/empty-string truthiness rules of
`BaseObjectHandler.iterate`. The differences:

- **Reflection is emulated for a fixed set of members.** mustache.java resolves a name that
  is not a map key by reflecting on the Java object (`ReflectionObjectHandler`). The port
  recognises the members a template may reasonably use: on strings `length`, `isEmpty`
  / `empty`, `toUpperCase`, `toLowerCase`, `trim`, `toString`; on `LONG`s and counters
  `intValue`, `longValue`, `doubleValue`, `toString`; on `DOUBLE`s the same plus `isNaN` /
  `naN` and `isInfinite` / `infinite`; on booleans `booleanValue`, `toString`; on lists `size`,
  `isEmpty` / `empty`, `toString`. Any other member name resolves to nothing (rendered as the
  empty string, exactly like an unknown name in Java). Maps are only ever queried by string
  key, never reflected: `{{m.size}}` is empty unless the map has a `size` key.
- **Partials and parents** (`{{> name}}`, `{{< name}}`) fail with `TEMPLATE failed.
  (Template inclusion is disabled.)` like Warp 10, whose resolver rejects every inclusion.
- **Accepted scope types.** Only strings, numbers (`LONG`, `DOUBLE`, counters), booleans,
  lists and maps (keys and values, recursively) may appear in the scope; anything else fails
  with `TEMPLATE failed. (Invalid type for template substitution.)`.
- **Error messages** of the mustache.java parser are reproduced, including the JDK 27 texts
  of the exceptions it lets escape (`Index 1 out of bounds for length 1` for a one-character
  delimiter used with `{{{`, `Range [0, -1) out of bounds for length 0` for an empty
  unescaped variable name); the `@[:line]` position suffix of `MustacheException` messages
  (an empty template name, as Warp 10 compiles the template from a string) is reproduced
  with the line number Java computes.

## 17. `ASREGS`

`ASREGS` follows the three passes of Warp 10 (inspection of the registers in use, breadth
first through the nested macros; assignment of the lowest free registers; rewriting), with
the same rules on what aborts the conversion, Java's 32-bit truncation of register numbers
(`4294967296 LOAD` becomes `PUSHR0`) and its `bitIndex < 0: -1` error on negative ones. The
differences:

- **A new macro is returned** (as for `DEREF`); Warp 10 rewrites the macro and its nested
  macros in place, which was observable through other references to the same macro, and it
  also modified list values (`[ 'a' 'b' ] 'STORE' FUNCREF 2 ->LIST ->MACRO`) shared with the
  rest of the script. Macro names are preserved.
- **Register numbers out of range** (`300 LOAD`, `[ 300 ] STORE`) keep their `n LOAD` /
  `n STORE` form instead of becoming a `PUSHR300` / `POPR300` that does not exist as a
  function; both fail identically at run time (`Invalid register number…`).
- **`] STORE` without an opening mark** fails with `ASREGS was unable to convert variables to
  registers.`; Warp 10 either leaves it alone or dies with an internal
  `ArrayIndexOutOfBoundsException`, depending on the elements.

## 18. Geo Time Series

The `GeoTimeSerie` model (`crates/warpscript/src/gts.rs`) reproduces the Java one: typed value
arrays fixed by the first datapoint with the same conversions (`GTSHelper.setValue`), byte
arrays decoded as ISO-8859-1, locations as GeoXP HHCodes and elevations as `LONG`s appearing
on demand, the `sorted` / `reversed` flags maintained exactly as `GTSHelper` does, the
iterative quicksort of Warp 10 (so that datapoints sharing a tick come out in the same,
unstable, order), `GeoTimeSerie.toString` and `dump` (`TOSTRING`), and the JSON form of
`GeoTimeSerieSerializer`. The differences:

- **`LABELS` and `ATTRIBUTES` return Java-style hash order.** `LABELS` is modeled with the
  size-preallocated table of `new HashMap<>(map)`; `ATTRIBUTES` uses a default-capacity table.
  Persistent metadata-map capacity and tree-bin history are not retained. `->JSON`, `TOSTRING`
  and `SNAPSHOT` still list labels and attributes in insertion order here, while Warp 10 lists
  them in the current metadata `HashMap` order.
- **Counters** (`COUNTER`) are accepted as values by `ADDVALUE` / `SETVALUE` and ignored,
  fixing the type of an untyped series to `BOOLEAN`: this is what `GTSHelper.setValue` does
  with a Java `AtomicLong`. As elsewhere (§15) they are not numbers for the tick, latitude,
  longitude and elevation arguments.
- **GTS encoders** are accepted wherever Warp 10 accepts them (`ADDVALUE`, `SETVALUE`,
  `TICKLIST`, `VALUES`, `CLONEEMPTY`, `TICKINDEX`, `SIZE`, `CLONE`, `TOSELECTOR`, `TIMECLIP`,
  `CLIP`, `CHUNK`, `MERGE`, `FOREACH`, `VALUEHISTOGRAM`, `POLYFUNC`, `PIVOT`…). The keys of
  `VALUEHISTOGRAM` follow the Java `HashMap` order.
- **`PIVOT` / `PIVOTSTRICT`** reproduce the Java `HashMap` orders of the result list and of
  the labels of each result (colliding hash buckets aside).
- **`[ value ] ADDVALUE`** (a one-element datapoint list) adds the value at tick `0` as
  `MACROMAPPER.listToObjects` intends; Warp 10 dies with a `ClassCastException` on the
  `Integer` tick that method builds.
- **`MERGE`** is a port of `mergeViaEncoders` (every datapoint appended to a new series
  carrying the metadata of the first one); with a boolean (the sorted merge) it emulates the
  Java `PriorityQueue` so that datapoints sharing a tick come out in the Warp 10 order.
- **`CHUNK` with a chunk width of `0`** fails with `/ by zero` on every path; Warp 10 only
  divides by the width when it has to align the last chunk or skip empty chunks, and loops
  over up to 2³¹ empty chunks otherwise. A non bucketized series **without datapoint**, with
  `keepempty` false and an explicit last chunk, yields an empty list; Warp 10 overflows on
  `Long.MIN_VALUE` and loops almost forever. A chunk of an encoder starting at
  `Long.MIN_VALUE` ends the chunk walk, where Warp 10 wraps around and loops forever.
- **`CROP` of a bucketized series without datapoint on a bucket boundary** fails with the
  JDK message of the `NullPointerException` Warp 10 dies with (`Cannot load from long array
  because "cropped.ticks" is null`).
- **Operators on series** (`+ - * /`, the comparisons, `&& || !`, the bitwise operators,
  `->DOUBLEBITS` and friends, and the numerical functions such as `ABS`, `**`, `MAX` or
  `ATAN2`; `GTSOpsHelper`) follow Warp 10, quirks included: two series are combined on their
  common ticks after being sorted *in place*, the result of two bucketized series is
  bucketized only on aligned grids, `GTS GTS ==` with a series of another type fails with
  the message Warp 10 prints without a space after the operator name, an empty result of a
  bitwise operator or of a `LONG` series compared to `NaN` keeps its type. The only
  difference: the bit conversions of a series build the result directly where Warp 10
  round-trips through a `GTSEncoder` (same datapoints, metadata and order).
- **Selectors** (`PARSESELECTOR`, `TOSELECTOR`, `filter.byselector`) behave as with
  `warp10.absent.label.support` enabled (the oracle configuration): `label=` selects the
  series without that label. `filter.bymetadata` compares the name, labels, attributes and
  ids of the metadata like Thrift's `Metadata.equals`, except that an unset map and an empty
  one are equal; while `FILTER` runs, the series carry the class ids Warp 10 numbers them with
  (so, as in Warp 10, only the first series of the first list can equal a reference series
  with a class id of `0`). Its `SNAPSHOT` lists the reference metadata in insertion order
  where Warp 10 follows the order of a `HashSet`.
- **`CLONE` and the functions returning a copy** (`TIMESHIFT`, `TIMESCALE`, `CROP`…) reset the
  `renamed` flag like `GeoTimeSerie.clone`; the flag is only read by `UPDATE`.
- **`VALUESORT` / `RVALUESORT` / `VALUEDEDUP` on a `BOOLEAN` series** whose `false` or
  `true` datapoints are not in tick order: Warp 10 sorts each half with an off-by-one upper
  bound and reads (and swaps in) the array slot past the last datapoint, producing a bogus
  tick (`0` or a stale value). The port sorts within bounds and otherwise follows Warp 10,
  including the stale `reversed` flag it consults to decide the reading direction of each
  half (`[ 3 1 2 ] true` values come out as ticks `3 2 1`).
- **`DEDUP` with a macro or mapper** runs `GTSHelper.map` in its deduplicating mode (one
  application per distinct tick, on the window of that tick) like Warp 10, with the same
  differences as `MAP` (§19).
- **`LTTB` / `TLTTB`** reproduce Warp 10, quirks included: the reference vertex of every
  triangle stays the first datapoint (Warp 10 never moves it), `TLTTB` divides by a time
  bucket of `0` (`/ by zero`) on series spanning two time units, and small, `STRING` and
  `BOOLEAN` series are returned as they are (the same object). A bucket whose triangles
  all have a `NaN` area is skipped, as in the reference revision; Warp 10 3.5.0 fails with
  an `ArrayIndexOutOfBoundsException` (`-1`) there. `SINGLEEXPONENTIALSMOOTHING` and
  `DOUBLEEXPONENTIALSMOOTHING` sort their input in place and accept a `NaN` factor, as in
  Warp 10.
- **`DTW` / `ZDTW` / `RAWDTW` on `'locations'` or `'elevations'`** compare the locations or
  elevations of the datapoints. Warp 10 reads the whole backing arrays of the series
  (`getOriginalLocations`), whose unused capacity (at least 64 slots for a series built by
  `ADDVALUE`) holds zeros, i.e. extra datapoints at latitude -90, longitude -180 or at
  elevation 0, which skew the min-max normalization of `DTW`; it also fills the elevations of
  the second series using the length of the first one. Otherwise the family follows Warp 10,
  quirks included: `ZDTW` divides the second series by its variance, `DoubleUtils.muvar`
  shifts by the first zero value (and adds back a `n`-th of it), the first row of the warping
  matrix starts from zeros, `OPTDTW` bounds the search with the distance found at position
  `count - 1` of its heap array (not the `count`-th best one), the timestamps of a series
  without datapoint fail with `NullPointerException`. The geographic distances use the JDK
  9+ `Math.toRadians` (a multiplication), as Warp 10 does on a current JDK; on JDK 8 the last
  digits differ.
- **`PATTERNS` / `PATTERNDETECTION` / `DISCORDS`** (and their `Z` forms) produce the bSAX
  words of Warp 10 (`SAXUtils`: Acklam's inverse normal CDF refined with Cody's `erfc`; a
  breakpoint computed by the transcendental functions may differ by an ulp, which only
  matters for an aggregate exactly on it) and keep its quirks: `DISCORDS` only looks for
  nearest neighbours among the windows of the same word and of the words before it in
  lexicographic order, skips the second of two overlapping discords twice, and fails with
  `Index -1 out of bounds for length 0` for a count of `0`. The differences: **a
  non positive window** fails with `Index n out of bounds for length n` (the number of
  datapoints): Warp 10 reads past the datapoints into the tick array, which is exactly sized
  for a series built by `BUCKETIZE` (the usual input) but holds stale slots otherwise; **a
  `DISCORDS` distance ratio** that keeps the last candidate (its distance times the ratio is
  not below the best one) ends the pruning, where Warp 10 loops forever.
- **`POLYFUNC` / `RANDPDF` / `SRANDPDF`** follow Warp 10: `POLYFUNC` drops the trailing
  zero coefficients like `PolynomialFunction`, builds a series without metadata (or
  bucketization) and evaluates a bucketized series on every bucket (or bucket index), most
  recent first; it is a mapper too (`TYPEOF` is `AGGREGATOR`). `RANDPDF` sorts the values
  of the histogram in their natural order (`TreeMap`: they must be of one comparable class)
  and leaves the stack below untouched. The unseeded `RANDPDF` draws from the system entropy
  (§5.3), `SRANDPDF` from the `PRNG` sequence exactly like Warp 10.
- **`PROB` / `CPROB` / `PROBABILITY`** follow Warp 10: `CPROB` with a separator sorts its
  input by value in place and fails with `NullPointerException` when an event has leading or
  trailing blanks (it counts the trimmed events but looks the untrimmed ones up). `PROBABILITY`
  snapshots its values in modeled Java `HashMap` order; identity-hashed object keys remain
  process-dependent.
- **`LOWESS` / `RLOWESS` / `POLYFIT`** compute bit-identical results (the polynomial fits
  of degree two and more go through a port of Commons Math's Levenberg-Marquardt optimizer,
  `curvefit.rs`) and keep Warp 10's quirks: a negative `RLOWESS` radius is truncated to `0`
  (`(long) Math.pow(10, d)` is `0`), a first tick of `-1` is reported as a duplicate tick, a
  tick skipped without radius (a series starting before `-1`) and a bucketized series with
  missing values and locations or elevations fail with `NullPointerException`, and `POLYFIT`
  never limits its iterations (Warp 10 drops the fitter `withMaxIterations` returns). The
  Commons Math exceptions escape unwrapped with their own texts (`illegal state: maximal
  count (2,147,483,647) exceeded: iterations`, `empty polynomials coefficients array`…).
  The difference: **on non finite values** the optimizer cycles through the same state and
  Warp 10 spins through 2³¹ iterations (minutes to hours) before raising
  `TooManyIterationsException`; the port detects the cycle and raises it at once. A degree
  below `-1` fails with the JDK 11+ `NegativeArraySizeException` text (`-1`; JDK 8: none),
  robustness iterations on a series without datapoint with `Index 0 out of bounds for
  length 0` (JDK 8: `0`).
- **`LASTSORT` with series of mixed value types** compares the values as strings (`"10"`
  before `"2"`), an inconsistent order for which Java's TimSort and Rust's merge sort may
  produce different permutations; consistent comparisons (same type, or `LONG` / `DOUBLE`)
  sort identically.
- **JDK exception texts** are those of JDK 11 and later (`Index -1 out of bounds for length
  0` for `[ ] COMMONTICKS`, `Index 0 out of bounds for length 0` for `RESETS` on a numeric
  series without datapoint, `class java.lang.String cannot be cast to class java.lang.Number`
  for `INTEGRATE` on a `STRING` series); a Warp 10 running on JDK 8 prints `-1`, `0` and
  `java.lang.String cannot be cast to java.lang.Number`.
- **`MUSIGMA`, `NSUMSUMSQ` and `LR`** compute with `BigDecimal` like Warp 10 (§22);
  `STANDARDIZE`, `ZSCORE`, `SKEWNESS` and `KURTOSIS` use the plain double arithmetic of their
  Java counterparts.

## 19. `BUCKETIZE`, `MAP` and the aggregators

`BUCKETIZE.CALENDAR` / `UNBUCKETIZE.CALENDAR` are ports of `BUCKETIZECALENDAR` (the search
of the index and offset of the last bucket, `durationBucketize`, `addNonNegativePeriod` and
its error) on the `ADDDURATION` arithmetic of §14. Like Warp 10, `BUCKETIZE.CALENDAR`
removes the time zone from the parameter list it is given, sorts its input series in place,
hands the bucketizers the datapoints of each bucket most recent first and reuses a single
sub-series for the macro bucketizers. The differences:

- **The three calendar attributes are inserted in the order Warp 10's `HashMap` lists
  them** (`.buckettimezone`, `.bucketduration`, `.bucketoffset`), after the attributes of the
  input series (§18: insertion order elsewhere).
- **Periods overflowing the date arithmetic** fail with `The calculation caused an
  overflow.`; Joda reports its own limits (`Value cannot fit in an int: …`, `Value … for
  year must be in the range [-292275054,292278993]`), and `chrono` stops at year ±262143
  where Joda goes on to ±292 million. Periods with a field beyond a Java `int` parse
  differently (Warp 10 ends with `/ by zero`).
- **An empty duration** fails with the JDK 17+ text `Index 0 out of bounds for length 0`
  (JDK 8: `String index out of range: 0`).

`BUCKETIZE` is a port of `GTSHelper.bucketize` (parameter derivation included: a `0` last
bucket aligns the last tick on the span, a `0` span derives from the count and a `-1` span
makes the first tick start the first bucket) with the aggregator and macro bucketizers.
`MAP` is a port of `MAP` / `GTSHelper.map` / `MACROMAPPER` (both parameter forms, pre and
post windows in ticks or in time, occurrences and their backwards form, output ticks, step,
the tick override, the duplicate-tick handling, the Java `int` / `Integer.MAX_VALUE`
cappings and the multi-output maps). The
aggregators (`bucketizer.*`, `mapper.*`, `reducer.*`) are the shared `WarpScriptAggregatorFunction`
classes of Warp 10 (`Sum`, `Mean`, `Min`, `Max`, `First`, `Last`, `Count`, `And`, `Or`, `RMS`,
`Variance` / `VarianceWelford`, `StandardDeviation`, `CircularMean`, `Median`, `MAD`,
`Percentile`, `Join` so far), each registered name keeping its `ignoreNulls` / `forbidNulls`
flag; the parameterized ones (`true bucketizer.var`, `50 'type7' mapper.percentile`,
`'-' reducer.join`, `360 bucketizer.mean.circular`) are built by the same stack functions
as in Warp 10 and snapshot as that builder call. The differences:

- **A macro bucketizer or mapper receives a copy of the result's metadata** with each
  bucket's or window's datapoints; Warp 10 shares the metadata object, so a macro renaming
  or relabelling the sub-series would alter the bucketized or mapped series.
- **Java runtime exceptions escape the frameworks unwrapped.** `MAP` wraps the
  `WarpScriptException`s of a mapper (`MAP was given invalid parameters. (…)`) but lets the
  Java runtime exceptions through, as Warp 10 does: a macro mapper leaving an empty stack
  (`Empty stack.`, an `InformativeEmptyStackException`), a map whose values are not lists
  (`class java.lang.Long cannot be cast to class java.util.List`), a non numeric tick in a
  result list (`class java.lang.String cannot be cast to class java.lang.Number`), or the
  tick override on a single-element list result, whose `0` tick is a Java `Integer` (`class
  java.lang.Integer cannot be cast to class java.lang.Long`). `ERROR` reports the class of
  these as Warp 10 does (`class java.lang.ClassCastException`,
  `class io.warp10.script.InformativeEmptyStackException`,
  `class java.lang.ArrayIndexOutOfBoundsException`, `class java.lang.RuntimeException`),
  with an empty `stacktrace`.
- **A map returned by a macro mapper is read as it is**; Warp 10 replaces each of its list
  values by the array it builds from them (`MACROMAPPER.listToObjects`) — the mutated map is
  unreachable afterwards, so nothing observable differs. The series of the named outputs are
  created in the mapper's order and returned sorted by name (`TreeMap`), as in Warp 10.
- **A `null` result** (alone or as the last element of a list) is left on the stack, like
  Warp 10 does — scripts relying on that garbage behave identically.
- **Java runtime exceptions are reproduced by message**: a non numeric value after a numeric
  first one raises the `ClassCastException` text (`class java.lang.String cannot be cast to
  class java.lang.Number`), `MAD` on a window of booleans or strings fails like Java's
  `Arrays.sort` / `(double)` casts (`class java.lang.Boolean cannot be cast to class
  java.lang.Double`, `Unable to compute median on an even number of non numeric values.`),
  and `median` of no value at all (`Index -1 out of bounds for length 0`) or `mad` of an
  empty window (`Index 0 out of bounds for length 0`) report the JDK 11+
  `ArrayIndexOutOfBoundsException` texts. The `RuntimeException` of a non numeric
  `median` window propagates bare (`bucketizer.median can only operate on numeric Geo Time
  Series.`) while `percentile` wraps it (`java.lang.RuntimeException: … (…)`), as in Warp 10.
- **`median` and `percentile` on mixed `LONG` / `DOUBLE` windows** (only reducers produce
  them) compare the values exactly like `EQ.compare`; Warp 10 fails with `Infinite or NaN`
  when a `LONG` meets a `NaN` or infinite `DOUBLE` in its `BigDecimal` comparison, the port
  orders infinities naturally and puts `NaN` last. `MAD` on such a window fails like Java's
  `Arrays.sort` (`class java.lang.Long cannot be cast to class java.lang.Double`, naming the
  class of the first value and the first other class).
- **Warp 10 quirks reproduced**: the Welford variance divides by the index in the window
  (nulls included), so a skipped `null` skews `reducer.var.welford`; `MAD` keeps the
  `NO_LOCATION` / `NO_ELEVATION` markers that `Arrays.binarySearch` does not land on in its
  location and elevation medians (the median elevation of two elevated datapoints among six
  is `(100 + Long.MIN_VALUE) / 2`); `join` counts a skipped `null` as a first element
  (`-1-2` for `null 1 2`); a `NaN` percentile rank is accepted (and selects the lowest
  value). `MAD` sorts copies of the window's locations and elevations where Warp 10 sorts
  the framework's arrays in place, with no observable difference.
- **The mappers reading the index of the current tick in the window** (`mapper.product`,
  `mapper.dotproduct`…) read `Window::tick_index`; an output tick holding no datapoint
  (index `-1`) raises the `ArrayIndexOutOfBoundsException` Warp 10 raises, with the JDK 11+
  text (`Index -1 out of bounds for length 1`, Warp 10 on JDK 8: `-1`).
- **The change and motion mappers** (`mapper.delta`, `rate`, `highest`, `lowest`, `hdist`,
  `hspeed`, `vdist`, `vspeed`, `truecourse`, which the three frameworks accept) keep the Java
  quirks: `delta` and `rate` are at the tick delta and follow the type of the last value
  (wrapping `long` arithmetic, no result for non numeric values), `hspeed` sums the
  distances in the window's order but divides by its span, `truecourse` uses the first and
  last datapoints of the window and Williams' west-positive formula with the cosine of the
  destination's longitude (heading east gives 270°), and a lone datapoint at
  `Long.MAX_VALUE` / `Long.MIN_VALUE` makes `GTSHelper.getFirstLastTicks` return `-1`
  (`Index -1 out of bounds for length 1`). The degree-to-radian conversion follows JDK 8's
  `x / 180 * PI` operation order, matching Warp 10 3.5.0.
- **The kernel smoothers** (`step width mapper.kernel.*`) use the Java weights (a width of 1
  divides 0 by 0, giving `NaN` weights for the kernels of `u`) and the Java failures: a
  `0` step raises `/ by zero`, a negative one an `ArrayIndexOutOfBoundsException`, the
  `int` width `-1` a `NegativeArraySizeException` (message `-2147483648`, JDK 11+) and
  `-3` / `-5` the `OutOfMemoryError` `Requested array size exceeds VM limit`. The port
  refuses kernels of more than 2^24 weights (a width beyond 2^25) with the
  `OutOfMemoryError` `Java heap space`, where Java allocates as much as its heap allows.
- **The regular expression mappers** use the `MATCH` / `REPLACE` engine (§8): a non
  `STRING` value raises the `ClassCastException` of `Pattern.matcher((String) value)`, and
  the replacement errors (`No group 2`, `Illegal group reference`) are the runtime
  exceptions `MAP` lets through. Both snapshot as a `FUNCREF`, as in Warp 10.
- **`mapper.product` / `reducer.product`** compute the exact `BigDecimal` product: the
  wrapping product when all the values are `LONG`s, the correctly rounded product otherwise
  (`0.1 0.2 0.3` give `0.006`, `1e300 1e300 1e-300` give `1.0000000000000002E300`, a `-0.0`
  factor gives `0.0`), and the `NumberFormatException` `Infinite or NaN` on a non-finite
  value.
- **The single datapoint mappers** (`mapper.abs`, `ceil`, `floor`, `round`, `tanh`,
  `sigmoid`, `finite`, `toboolean`, `tolong`, `todouble`, `tostring`, `lat`, `lon`, `elev`,
  `geo.clear`, `tick`, and the `year`, `month`, `day`, `weekday`, `hour`, `minute`,
  `second` builders) reproduce the Java quirks: `mapper.round` of a `LONG` goes through
  `Math.round(float)` (`123456789` gives `123456792`, `Long.MAX_VALUE` gives
  `2147483647`); `mapper.abs` keeps `Long.MIN_VALUE`; a `LONG` millisecond offset given to
  the date-time builders is truncated to an `int` (`9999999999` fails with `Millis out of
  range: 1410065407`). The differences:
  - Ticks whose instant lies beyond the years `chrono` represents (±262143, i.e. ticks
    beyond about ±8.2 × 10¹⁸ microseconds) make the date-time mappers fail with
    `The instant … is out of range.`; Joda computes them (year `294247` for
    `Long.MAX_VALUE`).
  - `mapper.tolong` and `mapper.todouble` accept Unicode decimal digits, as Java does.
- **The mappers configured with constants** (`mapper.add`, `mul`, `mod`, `min.x`, `max.x`,
  `pow`, `sqrt`, `exp`, `log`, `replace`, `npdf`, `parsedouble`) reproduce the Java
  objects, quirks included: a `LONG` operand of `mapper.add` / `mapper.mul` truncates a
  `DOUBLE` value and gives a `LONG` (`3 mapper.add` maps `2.7` to `5`), the integer
  operations wrap, `0 mapper.mod` on a `LONG` raises the `ArithmeticException` `/ by zero`
  that `MAP` lets through, `mapper.log` and `mapper.sqrt` snapshot as the stored operand
  (`10 mapper.log` as `2.302585092994046 mapper.log`, `mapper.sqrt` as `0.5 mapper.sqrt`),
  `mapper.parsedouble` as `'mapper.parsedouble' FUNCREF`, and `mapper.replace` takes no
  single value check. `mapper.parsedouble` is `DecimalFormat.parse`: the longest numeric
  prefix, grouping separators ignored, an `E` exponent (no `+`; an exponent beyond a
  `long` is ignored, one within is truncated to an `int`), `∞` and `NaN`. The tag is read
  like `Locale.forLanguageTag` (`fr_FR` is the root locale) and the separators are those of
  the `STRINGFORMAT` locales (§15, the oracle's JDK 8 COMPAT data: the French grouping
  separator is U+00A0; the port spells the `NaN` symbol `NaN` where the oracle's JDK 8 prints
  U+FFFD). Unicode decimal digits are accepted in the numeric mantissa and exponent, as in
  Java.
- **`CompareTo`** (`mapper.gt` … `mapper.lt.elev`, accepted by the three frameworks)
  keeps the earliest passing datapoint of the window like Warp 10: a `LONG` reference
  truncates `DOUBLE` values, a `DOUBLE` one uses `Double.compare` (`NaN` greatest), a
  `STRING` one compares the `toString()` of any value by UTF-16 code unit, a `BOOLEAN` one
  only matches booleans, and the latitude / longitude of a datapoint without location are
  those of the `NO_LOCATION` HHCode. A `STRING` reference meeting a `null` value (a
  `REDUCE` window) raises the `NullPointerException` Warp 10 raises; Java's has no message
  (`ERROR` reports `null`), the port's message is `NullPointerException`, which is how Warp
  10 renders it in the error message.
- **`Double.valueOf` is reproduced exactly** wherever Warp 10 uses it (`TODOUBLE`,
  `mapper.todouble`, string series converted to `DOUBLE`): surrounding control characters
  and spaces are trimmed, one `f` / `F` / `d` / `D` suffix is accepted, hexadecimal
  literals (`0x1.8p3`) are parsed and correctly rounded, and the Rust-only forms (`inf`,
  `nan`, `infinity`) are rejected (`For input string: "nan"`, `empty String`).
- **`REDUCE` / `PREDUCE` and `PARTITION` / `STRICTPARTITION`** port `GTSHelper.partition`
  and `GTSHelper.reduceUnflattened`: the classes, their common labels and attributes, the
  bucketization of the results (same span, congruent last buckets), the `Long.MIN_VALUE`
  ticks and `null` values of the series without a datapoint at a tick, the extra label map
  of the class handed to the reducer, repeated ticks reduced once each, the named outputs of
  macro reducers (sorted like a `TreeMap`), the tick override and the in-place sort of the
  input series. Unlike the other `HashMap`s of Warp 10, the order of the classes is
  reproduced: it is computed from the Java hash codes of the label maps and the table sizes
  Java uses (only buckets of eight colliding keys or more, which Java turns into trees,
  could be ordered differently). The reducer reads copies of the series, so a macro reducer
  modifying them does not affect the ticks being reduced; the name of a series that was never
  named is the empty string in the arguments of a macro reducer (Java: `null`).
- **`MACROMAPPER`, `MACROREDUCER` and `MACROBUCKETIZER`** wrap a macro into an aggregator of
  the three roles that receives its arguments as lists (`[ tick [ names ] [ labels ] [ ticks ]
  [ lats ] [ lons ] [ elevations ] [ values ] ]`, one name and label map for `BUCKETIZE`, one
  per datapoint for `MAP`, plus the class labels for `REDUCE`) and snapshots as `<% <% … %>
  MACROMAPPER %> EVAL`. A map result under `BUCKETIZE` raises the `ClassCastException` of
  Java's cast to `Object[]`. `BUCKETIZE` works on a copy of the sorted series so that a
  macro reaching the series cannot interfere with the bucketization.
- **`STRICTMAPPER` / `STRICTREDUCER`, `reducer.argmin` / `argmax` and
  `reducer.shannonentropy.*`** follow Warp 10, snapshots included (the macro form of
  `STRICTMAPPER` is a macro holding the run-time function, `<% <% <% … %> 1 2 STRICTMAPPER
  %> EVAL EVAL %>`). A strict wrapper around a `MACROMAPPER` / `MACROREDUCER` runs the macro
  on the framework's stack. `argmin` / `argmax` under `BUCKETIZE` raise the
  `ArrayIndexOutOfBoundsException` of the single label map Java hands bucketizers
  (`Index 1 out of bounds for length 1`), and the entropy of no value is `-0.0` (`0 /
  log(0)`).
- **`APPLY` / `PAPPLY`** port `GTSHelper.partitionAndApplyUnflattened` and
  `applyNAryFunction`: only the collections of more than one series are partitioned (each
  series once; the first collection when there are none), a collection of a single series
  takes part in every class, the validator macro receives the per-collection lists and the
  class labels, the result is named after the last series of the class (`op.*` receive the
  index of the collection of each series in place of its tick), the class order is Java's
  hash order, and the class and labels ids of the input series are unset afterwards. The
  `op.*` operations reproduce the Java type rules (`true + 1.5` is `2.5`, a first string
  makes `op.add` and `op.mul` concatenate, `NaN` never breaks the order of `op.lt` …
  `op.ge`).
- **`FILTER` / `PFILTER`** partition like `APPLY` and hand each class to the filter:
  `filter.byclass`, `filter.bylabels` / `byattr` / `bylabelsattr`, `filter.bysize`,
  `filter.last.*`, `filter.any.*` / `filter.all.*` and `MACROFILTER` (whose list result is
  taken as is). The selectors `''` and `'='` of `filter.bylabels` require the label to be
  absent, as with `warp10.absent.label.support = true` (the setting of the Warp 10 3.5
  image); Warp 10 configured without it compiles them as exact matches of the empty string.
  The snapshot of `filter.bylabels` reproduces Java's missing spaces (`{ 'a' 'b''c' 'd'}`).
  `filter.bymetadata`, `filter.byselector` and `filter.latencies` are registered (`filters.rs`)
  and tested in `selectors_tests.rs`. Probes of each on the oracle gave the port's output.
  Parity beyond those cases is not claimed.
- **`FILL` and the fillers** port `GTSHelper.fill` in its four forms (cross fill and
  univariate fill, each with a windowed or a single value filler), `FILL.fillerFromMacro`,
  `MACROFILLER` and the `filler.*` objects, with `FILLVALUE`, `FILLPREVIOUS`, `FILLNEXT`,
  `FILLTICKS` and `INTERPOLATE`. The Commons Math 3.6.1 interpolators the fillers build on
  (linear, spline, Akima, divided differences, LOESS) are ported operation for operation
  (`interpolation.rs`), so the filled values are bit-identical. The Warp 10 quirks are
  reproduced: `FILL` sorts its input series in place; the univariate fills return a list
  even for a single series; `FILL.sortDedupTicks` sorts the user's tick list in place and
  drops the first occurrence of the first duplicated tick too (`[ 0 15 15 20 ]` fills `0`
  and `20`); the verification of a single value fill walks the series along the ticks
  (a tick equal to the next tick of the series is filled again, one following an existing
  tick may be skipped); a macro filler adds its datapoints to the original series, which
  the bucket and cross fills keep reading until a limit of the stack stops them;
  `filler.trend` throws the `NullPointerException` of Java whenever a projected window
  slot lacks a location or an elevation, and stores the projected elevation, rounded, as
  the location; `filler.interpolate` rounds elevations where `INTERPOLATE` truncates them,
  and rejects a single located (or elevated) datapoint (`number of points (1)`);
  `FILLVALUE` skips the bucket following a tick that is not on a bucket; `FILLTICKS` adds
  the datapoint at existing ticks too; a single value fill whose ticks deduplicate to none
  falls back to the empty buckets (`/ by zero` on a series that is not bucketized). The
  differences:
  - The messages follow JDK 11+: `class java.lang.Long cannot be cast to class
    java.lang.Double` (JDK 8: `java.lang.Long cannot be cast to java.lang.Double`), and the
    `NotFiniteNumberException` of LOESS reads `NaN is not a finite number` (JDK 8 renders
    the `NaN` of `MessageFormat` as U+FFFD) or `∞ is not a finite number`.
  - A windowed fill of a bucketized series holding a tick on the bucket grid before its
    first bucket enumerates the grid up to that tick around the whole `long` range, like
    Java, until memory runs out (Java: `OutOfMemoryError`).

## 20. Encoders and wrapped series (`GTSEncoder`, `GTSWrapper`)

`encoder.rs` and `thrift.rs` port `GTSEncoder`, `GTSDecoder`, `GTSWrapperHelper` and the
libthrift compact protocol byte for byte, including the errors of malformed payloads (the
Java runtime exceptions — `BufferUnderflowException`, `IllegalArgumentException`… — carry
their JDK 11+ messages). The differences:

- **Gzipped content differs.** The deflate implementation (miniz) does not produce the
  same bytes as the JDK's zlib, so compressed wraps (and the `SNAPSHOT` of large series and
  encoders) differ from Warp 10's, and in borderline
  cases the number of compression passes (or the choice not to compress) may too. Both
  sides read each other's output.
- **Label and attribute order** is the insertion order (§18), where Java serializes its
  `HashMap` order.
- **Nesting depth**: skipping unknown Thrift fields stops at 512 nested levels with a
  `StackOverflowError`, where Java overflows its thread stack after thousands.
- **Huge lengths** in a payload are rejected once they exceed the data, without emulating
  the `OutOfMemoryError` Java may raise first.
- **Metadata are copied, not shared**: after `merge` / `reset` Java encoders share the
  metadata object of their source, so that later renames affect both; here each encoder
  owns its copy.
- **Not ported**: the AES wrapping keys of encoders (encrypted blocks are skipped like a
  decoder without key does) and read-only encoders, neither of which WarpScript can create.
- **`OPTIMIZE` only checks its arguments**: Rust vectors are not over-allocated the way the
  Java arrays of series and encoder buffers are, so there is no spare capacity to release.
- **`ENCODER->` pushes copies** of the labels and attributes maps; Java pushes the maps of
  the decoder metadata themselves, which a later `PUT` on them would modify.
- **Error causes of `PARSEVALUE`** carry the JDK 27 texts (`Index 0 out of bounds for length
  0`, `No digits found.`…) where the oracle prints JDK 8's.

## 21. Outlier tests and the t distribution

`THRESHOLDTEST`, `ZSCORETEST`, `GRUBBSTEST` and `ESDTEST` follow `GTSOutliersHelper`. The
critical values come from a port of Commons Math's `TDistribution` (`distribution.rs`), which
evaluates with `FastMath` where the port uses the standard library: the quantiles may differ
in their last bits (they match Commons Math exactly on the tested values), which can only flip
a test whose statistic equals its critical value to the last bit. Messages of Commons Math
render `NaN` as `NaN` (JDK 11+) where the oracle's JDK 8 prints `\uFFFD`.

## 22. `BIGDECIMAL`

`bigdecimal.rs` ports the `BigDecimal` / `BigInteger` operations WarpScript uses (on
`num-bigint`): scales of the results, rounding, `toString` / `toPlainString`, the exceptions
and their JDK 27 messages (the oracle's JDK 8 throws message-less `NumberFormatException`s
for malformed strings). `->BD`, `BD->`, every `BD*` function, the operators (`+ - * / %`,
the comparisons, `& | ^ << >> >>>`), `STRINGFORMAT` (`%e %f %g` on the exact digits),
`->HEX` / `->BIN`, `PARSEVALUE`, encoders and series accept or produce `BIGDECIMAL`s like
Warp 10. The differences:

- **Probable primes.** `BDISPROBABLEPRIME` and `BDNEXTPROBABLEPRIME` use deterministic
  Miller-Rabin rounds (exact below 3.3 × 10^24) where Java draws random bases; the answers
  only differ for composites Java would wrongly accept with negligible probability.
  `BDPROBABLEPRIME` / `SBDPROBABLEPRIME` draw odd candidates of the requested length until one
  passes, where Java sieves: the primes drawn from a given seed differ from Warp 10's.
- **`BDRAND`** draws from a SHA-256 counter mode generator keyed by the operating system
  (Java: `SecureRandom`); `SBDRAND` reproduces Warp 10's draws from the seeded PRNG.

## 23. Matrices and vectors

`MATRIX` and `VECTOR` values follow Commons Math's `Array2DRowRealMatrix` and
`ArrayRealVector` (arithmetic order, `LUDecomposition` with its `1e-11` singularity threshold,
exception messages, `toString`). Commons Math switches to a `BlockRealMatrix` above 4096
entries, whose products sum in another order (and whose `toString` differs): the port always
computes like `Array2DRowRealMatrix`.

## 24. Platform functions

The runtime runs inside InfluxDB, which authenticates the requests: it knows no Warp 10
token, so `TOKENINFO`, `GETHOOK`, `KVSTORE`, `KVLOAD` and `DUMP` behave as on a Warp 10
instance that did not issue the token (`Invalid token.`), and `RUNNERNONCE` / `RUNNERPATH`,
which need the runner key of a Warp 10 instance, push `NULL`. The manager switches
(`UPDATEON`…), the WarpFleet repositories, the accelerator flags and `SETMACROCONFIG` act on
the stack (attributes and configuration) rather than on a JVM-wide state; `ACCEL.REPORT`
reports no accelerator; `LOGMSG`, `NOLOG` and `LOGINIT` log nothing; `WSAUDITMODE` collects
source-positioned parse warnings and audits the next macro, while top-level statements continue
to execute normally. `[[]]` pushes a `LIST` where Warp 10 pushes a `java.util.Vector` (`VLIST`).

## 25. Immutable collections

`IMMUTABLE` pushes a frozen **copy** of the list, set or map, where Warp 10 pushes an
unmodifiable *view*: later changes to the original collection are not seen through the
immutable one. Every mutating function (`SET`, `PUT`, `REMOVE`, `REVERSE`, `+!`, `LSORT`,
`SHUFFLE`, `SORTBY`, `SORTWITH`, `MSORT`) fails on a frozen collection with the same
`UnsupportedOperationException` as Warp 10, in the same check order; `APPEND` copies a
frozen list or set like Warp 10 does.

## 26. Python pickles

`->PICKLE` reproduces the protocol 2 output of Pyrolite 4.30 byte for byte, including its
memo (by Java `hashCode` / `equals`) and the Java `HashMap` / `HashSet` iteration order of
sets and series maps. Labels and attributes follow the Java `HashMap` order of their keys,
which may differ from Warp 10 when two keys collide in a bucket (§18).

`PICKLE->` decodes protocols 0 to 5 like Pyrolite, but pushes WarpScript values where
Warp 10 pushes opaque Java objects:

- tuples and `array.array`s are `LIST`s (Warp 10: `Object[]` and primitive arrays), and
  `array('u')` / `array('c')` a `STRING` (`char[]`); `float` arrays hold the `DOUBLE` of
  the shortest decimal form of each `float`;
- integers beyond the `LONG` range are `BIGDECIMAL`s (Warp 10: `BigInteger`);
- `datetime` and `date` are their instant in milliseconds, as a `LONG` (Warp 10:
  `GregorianCalendar`); dates before 1582 use the proleptic Gregorian calendar;
- `complex`, `time` and `timedelta` are `MAP`s of their fields; time zones are their id as a
  `STRING`, `tzinfo` objects and constructors `NULL`; Python exceptions are their message;
- byte arrays, tuples, arrays and exceptions, which Java compares by identity, become
  values: equal ones merge as map keys or set members;
- `bytearray(…, encoding)` supports ISO-8859-1, UTF-8 and US-ASCII only;
- a lone UTF-16 surrogate becomes U+FFFD;
- structures nested more than 2000 levels deep fail with `StackOverflowError`.

Error messages follow JDK 11+ (`Index 1 out of bounds for length 1`, helpful
`NullPointerException` messages) where the Warp 10 3.5 oracle runs on JDK 8.

## 27. `SMARTPARSE`

The series of the result come in the Java `HashMap` order of their `Metadata.hashCode`, like
Warp 10. The regular expression is a `fancy-regex` one: its syntax errors do not read like
Java's `PatternSyntaxException` (an unclosed `(` for instance), and a pattern that backtracks
catastrophically fails with the backtrack limit error of `fancy-regex` where Java keeps
searching. A group name such as `(?<V>…)` fails with the JDK 11 message, where the JDK 8
oracle gives another one.

## 28. `GEOSHAPE`

A shape is a sorted set of geocells; `==` compares the cells, but the hash of a shape is its
identity (Warp 10's `GeoXPShape` overrides `equals` and not `hashCode`), so a set keeps two equal
shapes. `->PICKLE` writes a shape as the dictionary of its class, like Pyrolite does for a bean
without property. The message of the `NumberFormatException` of a malformed HHCode string is the
one of JDK 11+ (`For input string: "zz00000000000000" under radix 16`); the JDK 8 oracle reports
the string without its last character.

## 29. `FFT`, `FFTAP`, `IFFT`, `FFTWINDOW` and the wavelet transforms

Warp 10 computes the Fourier transform with JTransforms 2.4.0 (`DoubleFFT_1D`), which is
licensed under the MPL 1.1, the GPL 2 or the LGPL 2.1. Porting it would put those terms on this
Apache-2.0 crate, so `fft.rs` is an independent implementation of the same transform, written
from the mathematics alone (radix-2 Cooley-Tukey for the power-of-two lengths, Bluestein's
chirp-z for the others). The coefficients are the same up to rounding errors (the tests compare
them to the answers of Warp 10 with a relative tolerance of `1e-9`), and these differences are
the only ones:

- the last digits of every coefficient, hence of the amplitudes and the phases, differ, so a
  script that compares or prints them exactly will see other digits;
- the spectrum of real values is made exactly conjugate symmetric, and the mean is real: the
  phase of the mean is `0` or `pi`, like in Warp 10. The Nyquist coefficient (even lengths) of
  Warp 10 carries a leftover of rounding, a zero of either sign (`0.0` or `-0.0`, depending on the
  length) or noise, so when it is negative its phase is `pi` or `-pi` there, `pi` here;
- the phases of the coefficients whose amplitude is rounding noise are noise in both.

`FFTWINDOW` weighs the values with `sin`, `cos` and `pow`, which may differ from the JDK by one ulp
(§5.1). The wavelet transforms (`FDWT`, `IDWT`, `DWTSPLIT`) are a port of the Java classes
and their 76 wavelets (`wavelet_data.rs` is generated from them): they are bit for bit the
results of Warp 10.

## 30. `STL`, `STLESDTEST`, `HYBRIDTEST` and `HYBRIDTEST2`

`STL` is a port of `GTSHelper.stl` onto explicit arrays that behave like the (oversized, shared)
arrays of Warp 10, so that series with missing values, with off-bucket ticks or with negative
ticks give the same decomposition or the same failure, bit for bit (including the quirks:
the trend takes the ticks of the buckets, the robustness weights of a cycle are read in the
other order than the cycle is smoothed, and a series with locations or elevations fails with a
`NullPointerException`). What differs:

- a `PERIOD` in the map given to `STLESDTEST` or `HYBRIDTEST` is accepted when it is the period
  of the test (and fails with `Incoherence between PERIOD parameter of test and PERIOD parameter
  of STL` when it is not): Warp 10 casts it to an `Integer` and fails with a `ClassCastException`
  for the `Long` of a script, but accepts the `Integer` it put there itself on a first call, so
  that a map can be reused. Values here are `Long`s whatever their origin;
- the memory a decomposition needs is limited to 2^25 buckets and periods, beyond which it fails
  with `Java heap space` (`Requested array size exceeds VM limit` above the largest Java array);
- the index of an `ArrayIndexOutOfBoundsException` comes in the JDK 11 form (`Index -4 out of
  bounds for length 17`), where the JDK 8 of the oracle only prints the index;
- `STLESDTEST` of a series with missing values fails with an index out of bounds like Warp 10
  does, which reads the values of the series at the index of its tick in the seasonal series; the
  length it reports is the number of values (the capacity of the array of the series in Warp 10);
- datapoints that share a tick are sorted in a stable order where Java's quicksort is not.

The `FFT`-like caveat of §5.1 does not apply: `STL` and the tests use no transcendental function
but `exp`, `sqrt` and `log` in `HYBRIDTEST2` (the ticks of the outliers are compared).

## 31. `INTERPOLATOR.ND.MICROSPHERE` and `INTERPOLATOR.ND.SMICROSPHERE`

The microsphere is a port of Commons Math's `InterpolatingMicrosphere`. The seeded variant draws
its normals from the `java.util.Random` that `PRNG` seeded, like Warp 10, so it gives the same
sphere (the Gaussian numbers use the logarithm and the square root of the platform, which may
differ from `StrictMath` by an ulp, like §5.1). The unseeded variant draws a random sphere in
Warp 10 as well, from a Mersenne Twister seeded with the clock; here it is a `java.util.Random`
seeded from the operating system's entropy: the results are as random, not the same sequence.
The snapshot of the parameters of a function is built when the function is, so that parameters
too deep to snapshot fail there and not when the snapshot is asked for. Series given in place
of lists fail with the `ClassCastException` Warp 10 raises after it checks them.

## 32. The datastore functions

`FETCH`, `FIND`, `FINDSETS`, `FINDSTATS`, `UPDATE`, `META`, `METADIFF` and `DELETE` work on the
datastore a host connects (InfluxDB 3, or the one in memory) and not on Warp 10's Directory and
Store clients. Unconfigured execution deliberately ignores tokens. Quasar-configured host
execution enforces the bounded read/write principal slice in
[README](../README.md#configured-datastore-principals-bounded-slice-not-full-parity), including
owner/producer/application and label constraints; unsupported token policies and destructive
InfluxDB scoped deletion fail closed. Unsupported host token-attribute policy settings are
rejected at startup rather than ignored, even without Quasar keys. Positive token constraints
match labels only; absence requires the name to be absent from labels and attributes. DELETE
preserves caller producer filters. Authorization errors omit interpreter snippets in HTTP output
so token literals are not echoed; typed causes remain available to Rust callers.
Parameters tied to Warp 10's storage are refused.
Unconfigured `METASET` builds and `FETCH` reads MetaSets (§39); configured datastore
authorization refuses both alternate paths. `docs/DATASTORE.md` lists what is supported. The time range of a fetch is Warp 10's
(`FETCH.computeTimeRange`).

## 33. `->SSSS` and `SSSS->`

The secret sharing is Shamir's scheme over GF(256) with the share format of OSS (the
`(x, y)` pairs, the `(0, random)` pairs that make the shares look random and that `F ->SSSS`
strips), so the shares of Warp 10 are recovered here and the other way round; it is written
from that format and not ported from the polynomial classes of OSS. The coefficients and the
abscissae come from the operating system's entropy (`getrandom`), where Warp 10 uses its own
`SecureRandom`; they cannot be the same sequence, and a failing entropy source is an error.
`SSSS->` of an empty list fails with the `NullPointerException` Warp 10 raises, and of shares
that share an abscissa (they do not belong to the same split) gives `NULL`.

## 34. The InfluxDB 3 datastore

The datastore functions work on InfluxDB 3 Core as `docs/DATASTORE.md` describes (class = table,
labels = tags, one row per datapoint, the attributes in the table `_influxftl_series`). What a
script can see that differs from Warp 10:

- `DELETE` deletes whole tables: a range of ticks fails (`InfluxDB 3 Core only deletes whole
  tables`), and so does a selector that leaves a series in a table it deletes. Core has no
  deletion of datapoints, and keeps a deleted table under another name.
- A label cannot be named like a column of the datapoints (`time`, `value_type`, `value_l`,
  `value_d`, `value_b`, `value_s`, `hhcode`, `elevation`), cannot be empty, and a class cannot
  be `_influxftl_series`: `UPDATE` fails and says why. Class and label names with a line break and
  classes that start with `#` are refused (line protocol cannot write them).
- The labels of a series come back sorted by name (InfluxDB 3 has no order for them).
- A tick is held in nanoseconds: ticks beyond the year 2262 are refused by InfluxDB 3.
- The connection is `http://` only (no TLS in the client; use a proxy).
- A read of a database that does not exist yet fails with InfluxDB 3's `database not found`:
  the first `UPDATE` creates it.

## 35. Elliptic curves and signed macros

`ECGEN`, `ECPRIVATE`, `ECPUBLIC`, `ECSIGN`, `ECVERIFY`, `ECRECOVER`, `ECDH`, `MSIGN`, `MSIG`,
`MSIGCOUNT`, `MSIGINFO`, `MVERIFY`, `MCHECKSIG` and `MDETACH` are checked against Warp 10 3.5.0:
the keys, the secrets of an agreement, the keys `ECRECOVER` finds (in its order), the
signatures it makes (verified here) and the signatures made here (verified by it, signed macros
included: the text a macro is signed on is the same). What differs:

- **Curves.** `secp256k1`, `secp256r1` (`prime256v1`, `P-256`), `secp384r1` (`P-384`) and
  `secp521r1` (`P-521`), named without regard to case as BouncyCastle does. The other curves of
  BouncyCastle (`curve25519`, the Brainpool, binary, GOST… ones) are refused, and the message of
  `ECGEN`, `ECPRIVATE` and `ECPUBLIC` lists the curves of this runtime. The messages of a point
  that cannot be decoded, and of a private number outside of `[1, n - 1]`, are BouncyCastle's.
- **Algorithms.** `ECSIGN` and `ECVERIFY` know `NONEWITHECDSA`, and `SHA1`, `SHA224`, `SHA256`,
  `SHA384`, `SHA512`, `SHA3-224`, `SHA3-256`, `SHA3-384`, `SHA3-512` and `RIPEMD160` with
  `WITHECDSA` (and `ECDSA`, the SHA-1 one), in any case; signatures are DER. The `PLAIN-`,
  `CVC-` and `ECNR` variants, and the algorithms of other kinds of keys, fail with
  `ECSIGN error signing content. (no such algorithm: … for provider BC)`.
- **Keys.** `ECVERIFY` works with every public key. Warp 10 fails with `Point not on curve` with
  a public key made straight from a private key (its point is not normalised yet) and works
  once the key went through `ECPUBLIC` twice (a map and back): the failure is not reproduced.
  Every key is a `KEY` that is not equal to any other object and gives `null` in `->JSON`; the
  class name an error gives for any of them is `io.warp10.script.functions.ECPRIVATE$1`.
- **Signatures.** The nonce comes from the operating system (`getrandom`), as BouncyCastle's
  comes from its `SecureRandom`; a signature is different each time.
- **`MDETACH`** gives a new macro without the signature: Warp 10 shortens the macro it was given.
- **`ECRECOVER`** reads `'r'` and `'s'` as `BigInteger`s; a text that is no number gives the
  message of `new BigInteger` of a JDK 8. The `ecc.h` capability limits the cofactors tried: all
  the curves here have cofactor 1, so it is never needed.

## 36. RSA

`RSAGEN`, `RSAPRIVATE`, `RSAPUBLIC`, `RSAENCRYPT`, `RSADECRYPT`, `RSASIGN` and `RSAVERIFY` are
checked against Warp 10 3.5.0 (BouncyCastle): the keys and their errors, the signatures (every
name and identifier of PKCS#1 v1.5 with MD2, MD4, MD5, SHA-1, SHA-2 or RIPEMD, byte for byte;
PSS with a salt it is given), the verification of signatures crafted apart from both
implementations (bad padding, bad trailer, moduli that are not a whole number of bytes…), the
blocks of an encryption in both directions, and what it says of every argument. What differs:

- **Keys that are not those of RSA.** Warp 10 takes any map of numbers for a key and does what
  the arithmetic gives, including endless loops, `NegativeArraySizeException` and
  `ArrayIndexOutOfBoundsException`. Here an even modulus, a modulus that is not positive, a
  modulus of 88 bits or less (no PKCS#1 block holds a byte of data), and an exponent that is not
  positive, are typed errors: `RSA modulus is even`, `BigInteger: modulus not positive`, `RSA
  modulus of N bits is too small for PKCS#1 blocks`, `RSA exponent is not positive`.
- **`RSAGEN`.** The pairs are drawn from the operating system (`getrandom`) like BouncyCastle's
  `SecureRandom`, and a candidate is redrawn instead of walking up by 2 to the next prime. A
  key is never the same twice. BouncyCastle retries the second prime only when the primes are
  too close or the modulus has too few bits, and it loops forever for the exponent 1; here both
  primes are drawn again and the search stops after 100 pairs
  (`unable to generate prime number for RSA key`). The distribution of the keys is the same.
  The failures of BouncyCastle are reproduced: it rejects every prime up to 211
  (`Primes.hasAnySmallFactors` divides by them, the prime itself included), so strengths 12, 14
  and 16 never give a key, and neither does any odd strength (the square of the second prime is
  always below the bound).
- **`RSAVERIFY` of a `DigestInfo` without `NULL` parameters.** BouncyCastle accepts it but
  leaves the last two bytes of the digest unchecked; here the digest is compared in full.
- **Names that BouncyCastle has and this runtime reports as an invalid algorithm** (`RSASIGN`)
  **or a failed verification** (`RSAVERIFY`): ISO 9796-2 (`SHA1WITHRSA/ISO9796-2`), X9.31
  (`SHA1WITHRSA/X9.31`) and PSS without a digest (`NONEWITHRSAANDMGF1`, `RAWRSASSA-PSS`,
  `NONEWITHRSASSA-PSS`). SHA-3, Whirlpool, SM3, GOST and the like have no RSA name in Warp 10
  either.
- **Class names.** The `ClassCastException` messages of the oracle (a JDK 8) say `java.lang.…`
  differently from a JDK 11; the wording of a JDK 11 and later is the one given.
- **Signatures and encryptions.** PSS salts and the 8 bytes of nonce an encryption starts with
  are random (from the operating system), so those are different each time; PKCS#1 signatures
  are deterministic and equal to Warp 10's.


## 37. Geometry readers and writers (JTS, GeoJSON, GML, KML)

`GEO.BUFFER` has been checked against Warp 10 3.5.0 in the official Docker image. It accepts
`wkb`, `wkt`, `geojson`, `gml` and `kml` input keys, and writes in the input format. `dist` is in
degrees and takes precedence over `mdist`, which is converted from meters using the default
one-meter distance. With neither set, that one-meter distance is used. Non-positive buffer
segments fall back to the default of 8; unknown `cap` and `join` names fall back to round, and
`singlesided` is enabled only by the Boolean `true`. Zero and negative distances produce an empty
polygon for a point. Deferred configurations are stored in the `geo.buffer` stack attribute.

Buffering uses the Rust `geo` crate rather than Warp 10's JTS. Single-sided lineal buffers are
built from flat-ended segment strips with the configured outside joins, then polygon-unioned with
`geo`; in a geometry collection, lineal members use this path and non-lineal members use the
ordinary buffer path. As in Warp 10, positive distances select the directed line's left side,
negative distances its right, and the line cap option does not affect single-sided ends. The
resulting topology, coordinate ordering and floating-point values can still differ from JTS even
when the shapes are equivalent. Exact output-coordinate parity is not claimed.

`GEO.WKT`, `GEO.WKB`, `GEO.JSON`, `GEO.GML`, `GEO.KML` (and their `.UNIFORM` forms), `->WKT`,
`->WKB`, `->GEOJSON`, `->GML` and `->KML` follow Warp 10 3.5.0: the oracle tables in `functions/geoimport_tables_tests.rs` are its answers
to the scripts, and the `jts` tests cover what the tables cannot reach. JTS 1.13 (LGPL/EPL),
Jackson and the GeoJSON binding of Warp 10 are not copied (`docs/PORTING.md` §8): their
behaviour is reproduced from observation, and their messages where the oracle shows them. What
differs:

- **Syntax error texts.** The GeoJSON reader is serde_json, not Jackson. A text that is not
  JSON fails with the serde_json wording (`EOF while parsing an object at line 1 column 1`)
  where Jackson says `Unexpected end-of-input: expected close marker for Object …`. The class
  matches Jackson for the cases the oracle shows (`{` is a `JsonEOFException`, `[1 2]` and
  `{"a" 1}` are `JsonParseException`s), except for a text that ends inside an array: `[1,` is
  a `JsonEOFException` here and a `JsonParseException` in Warp 10.
- **Numbers out of range.** `1e999` in a GeoJSON text is refused by serde_json (`number out of
  range`, a `JsonParseException`). Warp 10 reads it as an infinity and `GEO.JSON` answers `null`.
  `NaN` is refused by both, with other wording (`Non-standard token 'NaN'` in Jackson). A
  non-finite ordinate written in WKT (`NaN`, `Infinity`) or WKB is refused with `NotFinite`
  wherever it is read; Java stores it.
- **WKB limits.** A count that is negative fails with `NegativeSize` (a
  `NegativeArraySizeException`). A count past 2^24 fails with `OutOfMemoryError` at once, where
  the JVM's limit depends on its heap. Collections nested past 512 levels fail with
  `StackOverflowError`, where the JVM's depth depends on its stack. WKT has the same 512-level
  limit; GeoJSON has serde_json's limit of 128 levels.
- **GML and KML.** The XML reader (`jts/xml.rs`) is a pull tokenizer written for the
  geometries, not Xerces. It uses the messages the oracle shows, and Xerces's wording for the
  other failures where the port knows it. What differs:
  - **DTDs.** A `DOCTYPE` is skipped, not read. Its internal subset declares nothing, so only
    the predefined entities (`&lt;`, `&gt;`, `&amp;`, `&quot;`, `&apos;`) and the character
    references are known. An entity declared in a DTD is refused as not declared.
  - **Malformed DTDs and declarations.** A `DOCTYPE` that breaks inside its internal subset
    fails with the structure error (Xerces words it as a markup declaration error). A
    `<!DOCTYPE` inside an element, and an XML declaration with a bad pseudo-attribute, fail
    with the port's markup or structure error, not with Xerces's wording. The class is the
    same in each case.
  - **Separators.** The `ts` and `cs` attributes of `coordinates` are split as regular
    expressions, as in Warp 10. The defaults (white space and the comma) agree.
  - **Depth.** An element nested past 512 levels fails with `StackOverflowError`. The depth at
    which the JVM fails was not measured.
  - **Non-finite ordinates.** `NaN` and `Infinity` are refused as in WKT and WKB. So is an
    ordinate that a token lacks where the sequence has more: `1,2 3` (`3` has no `y`) and
    `1,2,3 4,5` (no `z`) are `NaN` in Warp 10, which writes the `NaN` or drops the `z`; here
    they are refused as `NotFinite`.
  - **JVM-dependent messages.** The message of a `ClassCastException` or an
    `ArrayStoreException` depends on whether the JVM of the oracle had warmed the throwing
    code (`OmitStackTraceInFastThrow`): a cold JVM gives `X cannot be cast to Y`, a warm one
    gives the class name alone. The port gives the cold form; the tables do not assert the
    warm one.
- **Decimals.** `Double.toString` is the shortest decimal that reads back, the closest one
  when several have that length (`format.rs`). For a power of two whose closest decimal does
  not read back, Warp 10's JDK 8 writes more digits: `TOSTRING` of `5.9604644775390625E-8`
  (2^-24) is `5.9604644775390625E-8` there and `5.960464477539063E-8` here (the shortest form,
  as JDK 27 writes it; JDK-4511638). The same goes for the other values with that property.
- **Cover limits.** A cover whose tolerated distance overflows (an error fraction of
  `f64::MAX`, or a haversine that rounds past 1) fails with `NotFinite` here. Warp 10 goes on
  at resolution 2 instead. A cover that queues more than 2^26 cells fails
  with `ResourceError::OutOfMemory`. Warp 10 fails with `Java heap space`, at resolution 26 for
  a polygon of 0.1 degree, in its JVM; the limit is the port's.
- **`MAXGEOCELLS`.** The limit of cells a script can set cannot be reached through the oracle
  (its default is far above the cells a test can build), so it is unit tested.
- **Inconsistent outlines.** `trace` goes on over an outline graph that is not consistent,
  where Java throws a `NullPointerException`.
- **Geometries in arrays.** Jackson writes a type id for each geometry of a collection held in
  an array (`WRAPPER_ARRAY`), which the oracle shows in some `->WKB` answers. The port does not
  write it; the table generator skips those cases.
- **Map order.** Keys of a tree bin that share a hash code are ordered by `compareTo` when
  they are comparable. Java breaks the other ties by identity hash codes, which the port cannot
  reproduce, so those keys go left. The removed entries of a tree bin stay in its storage until
  the bin turns back into a list.
  See §26 and §27 for the maps that reach scripts.

## 38. Sets and `UNIQUE` of equal shapes

- **Equal shapes.** Warp 10's `GEOXPSHAPE` overrides `equals` (`==` answers `true` for two shapes
  with the same cells) but not `hashCode`, so a `HashSet` tells two equal shapes apart by identity.
  `[ 'b9ad' ] ->GEOSHAPE [ 'b9ad' ] ->GEOSHAPE 2 ->LIST ->SET SIZE` answers `2` on Warp 10, and so
  does `UNIQUE`. The port hashes a shape by its cells, like its `equals`, so a set holds one of two
  equal shapes and those two cases answer `1`. Reproducing Warp 10 needs a set member type that
  compares shapes by identity (about forty call sites hold a `Set`). `==` and `DUP` are unchanged.

## 39. `METASET`

`METASET` builds the MetaSet of `FIND.java` (`store.thrift`): the metadata of the series the
selectors select, with the expiry (the time of the call plus the TTL), the token and the bounds.
The Thrift structure is written with the compact protocol, gzipped, wrapped with the AES key
(RFC 3394 with the PKCS#7 padding of `CryptoUtils.wrap`) and written in OrderPreservingBase64.
The divergences:

- With no datastore token resolver, the token is recorded, not verified, and read-token
  constraints do not apply. Configured Quasar datastore authorization refuses METASET creation
  and FETCH with a MetaSet rather than partially implementing token checks on this alternate path.
- The gzip bytes come from the Rust deflate, not from Java's zlib, so the output can differ from
  Warp 10's for the same series (the bytes were not compared). The unwrapped content is the same
  structure, and the field order is that of the IDL; interoperability with a Warp 10 `FETCH` has
  not been checked.
- `FETCH` reads OPB64 strings as AES-wrapped, gzipped compact Thrift and byte arrays as raw
  compact Thrift. It checks expiry and applies the stored metadata and bounds. The token remains
  recorded but ignored in unconfigured execution; configured datastore authorization refuses it.
- The key is the configuration property `warp.aes.metasets`, supplied by an embedder or through
  the host's `INFLUXFTL_CONFIG`. Without it, METASET and MetaSet-backed FETCH are disabled.
- The series limit that Warp 10 applies to the series of `FIND` and `METASET` is not applied,
  as for `FIND`.

## 40. OpenPGP key rings (`PGPRING`, `PGPINFO`, `PGPPUBLIC`, `PGPPRIVATE`)

The four functions that read and write key rings are checked against Warp 10 3.5.0 (BouncyCastle
`PGPPublicKeyRing`, `PGPSecretKeyRing` and `PGPPublicKey`) on the oracle: 216 generated cases
(`functions/pgp_tables_tests.rs`, from fixtures of RSA, DSA, ElGamal, the nine curves, expiring
and v3 keys, and secret rings), with the errors of each function. The packet layer is the
port's own (`openpgp/`): the `pgp` crate (rPGP) fails `cargo deny` (RUSTSEC-2023-0071,
RUSTSEC-2026-0387) and no advisory is ignored for it. The BouncyCastle code it follows is MIT
licensed and attributed in `NOTICE`. The signing, verification, encryption and decryption
functions (`PGPSIGN`, `PGPVERIFY`, `PGPENCRYPT`, `PGPDECRYPT`) are registered and described in
sections 41 and 42. What differs:

- **Algorithms and versions.** The algorithms 25 to 28 are refused with `UnsupportedAlgorithm`.
  A key of a version other than 2, 3 or 4 is refused with `UnsupportedVersion`, once its material
  is read. A version 2 or 3 key of an algorithm other than RSA is refused with
  `UnsupportedAlgorithm`, where Warp 10 fails with a `ClassCastException` (checked on the oracle
  with a version 3 ElGamal key; the Java text is not reproduced).
- **Attributes.** The user attributes of a key (photo IDs and the like) are given as the raw
  bytes of their packet bodies.
- **User IDs.** A user ID that is not UTF-8 is decoded with `from_utf8_lossy`. The replacement
  of its invalid bytes was not compared with Java's decoder.
- **Armor.** The block type comes from the tag of the first packet: `PUBLIC KEY BLOCK` for a
  public key, `PRIVATE KEY BLOCK` for a secret key, `SIGNATURE` for a signature, and `MESSAGE`
  for anything else, so a subkey is armored as a `MESSAGE`.
- **Errors.** Packets are read in order and the first malformed one gives the error. Where
  BouncyCastle stops on a malformed ring can differ, and so can the message, which is the typed
  error of the packet that failed.
- **Identity.** Keys and rings are reference values like Warp 10's objects, but their identity
  hash is not shown (`@0`), as for `KEY` values, since they hold secret material.
- **`PGPPUBLIC` with a key ID.** `ring LONG PGPPUBLIC` pops both arguments and pushes nothing
  when the key is found. Warp 10 does the same (checked on the oracle), and the port keeps it.

## 41. OpenPGP signatures (`PGPSIGN`, `PGPVERIFY`)

Checked against Warp 10 3.5.0 (BouncyCastle `PGPSignatureGenerator`, `PGPSignature`,
`PGPLiteralData` and `PGPOnePassSignature`) on the oracle, with RSA keys of 2048 bits. The
signing and verification are the port's own (`openpgp/sign.rs`, `openpgp/secret.rs`) on the RSA
code of `rsa.rs`. Both functions take `detached` and `armor` as true by default.

- **Output.** `PGPSIGN` pushes BYTES, even when armored. A detached signature is one signature
  packet. An inline signature is a one-pass packet, a literal packet (format `b`, file name
  `_CONSOLE`, the `date` parameter, in Warp 10 time units and taken in seconds, 0 by default) and the signature
  packet. The armor header is `PGP SIGNATURE` for a detached signature and `PGP MESSAGE` for an
  inline one, with `Version: BCPG v@RELEASE_NAME@`, as Warp 10 writes it.
- **Digests.** `MD2`, `MD5`, `SHA1`, `RIPEMD160`, `SHA224`, `SHA256`, `SHA384`, `SHA512` and
  `SHA3-256` (case-insensitive), as BouncyCastle names them. The port computes SHA3-256 with its
  Keccak-f[1600] sponge; other names are refused with the message BouncyCastle gives, without the
  `PGPSIGN` prefix, as on the oracle.
- **Keys.** RSA (algorithms 1 and 3) of version 2, 3 or 4. Version 3 secret keys are supported
  unprotected; a version 4 secret key is unprotected or protected with the usage byte 254, the
  S2K type 3 (iterated and salted) and
  AES-128, AES-192 or AES-256 in CFB mode. The other algorithms, S2K types, ciphers and usage
  bytes are refused with typed errors. In particular EdDSA (algorithm 22) signs in Warp 10, but
  it is not ported yet, and its signatures are refused here.
- **Verification.** The key is a public key given directly, or a key ID and a ring. A secret ring
  verifies too, with its public part. A wrong key with the right key ID gives `false`, not an
  error. A key ID that is not in the ring gives `key with id 0x... not found.` The flag selects
  detached (`true`) or inline (`false`) verification; without a flag it is inline.
- **Armored BYTES.** `PGPVERIFY` does not parse armored BYTES, as on the oracle. Pass
  `'armor' false` to `PGPSIGN` to verify its output directly.
- **Errors.** The messages are Warp 10's, with the cause of a failed key decryption (a wrong
  passphrase gives `unable to extract private key.`). The cases where Warp 10 fails with a Java
  exception text (garbage bytes given as a signature, which gives a `NullPointerException`, or a
  detached signature verified with the inline flag, which gives a `ClassCastException`) give
  typed errors in the port instead. The Java text is not reproduced.
- **Not checked against the oracle yet.** The text of the `PGPSIGN` failure when signing fails
  (`exception creating signature.`), and the text for a digest that is neither a name nor a
  number (`unable to map  to a hash id`, with an empty name) are the port's, not verified.
- **Creation time.** A signature carries the current time as its creation time, so it is not
  byte-identical to the oracle's; verification of both is checked instead.
- **Scope.** EdDSA (algorithm 22) remains unported. RSA key packets of versions 2 through 4,
  version 3 RSA signatures, and SHA3-256 signatures are now read, computed or verified as
  applicable. Version 3 signature verification and SHA3-256 are covered by fixtures through the
  public API; they have not been checked against
  the Warp 10 oracle. A key too small for its signature block makes signing fail with `exception
  creating signature.`; this is not checked against the oracle yet.

## 42. Symmetric encryption (`PGPENCRYPT`, `PGPDECRYPT`)

Checked against Warp 10 3.5.0 (BouncyCastle `PGPEncryptedDataGenerator`, `PGPEncryptedDataList`
and `PGPPublicKeyEncryptedData`) on the oracle, with the ALICE key of the fixtures. The port's
own packet code is `openpgp/symmetric.rs` (the ciphers), `openpgp/encrypt.rs` and
`openpgp/decrypt.rs`, on the RSA code of `rsa.rs`. Both functions take a map, and the flags
they read follow the rule of `PGPSIGN`: a flag that is absent is true (`armor`, `throw_keyid`),
a flag that is not a BOOLEAN is false.

- **Output.** `PGPENCRYPT` pushes a STRING armored as `PGP MESSAGE` with `Version: BCPG
  v@RELEASE_NAME@`, unless `armor` is false: then BYTES. A non-BOOLEAN `armor` (`'yes'`, `1`,
  `NULL`) gives BYTES. The message is one PKESK (version 3, tag 1), one SEIPD (version 1, tag
  18) and nothing else. The SEIPD holds a random prefix of a block and 2 bytes, a literal packet
  (format `b`, name `_CONSOLE`, the date), then the MDC (`d3 14` and its SHA-1). The session key
  and the prefix are random. The format is checked on the oracle's bytes, not on the random
  values.
- **`throw_keyid`.** Absent or true: the PKESK key ID is eight zero bytes. False (or not a
  BOOLEAN): the key ID of the key. Checked on the oracle.
- **`date`.** Warp 10 time units in micros, taken in seconds for the literal (`date`
  `1500000000000000` writes `59682f00`, which is 1 500 000 000, checked on the oracle). A
  `date` that is not a LONG is 0.
- **Recipient.** A key ID of a key of the `keyring`: a LONG, or a hexadecimal STRING without a
  `0x` prefix (with one, the hexadecimal decoding fails), or a `PGPPublicKey` value, which needs
  no keyring. The
  master key and an encryption subkey both work (checked with the subkey `7BDFE3E20D4709CD`).
  A keyring may be a public or a secret ring.
- **Algorithms.** The default is `AES_256`. The names Warp 10 reads: `IDEA`, `TRIPLE_DES` (and
  `3DES`), `CAST5`, `BLOWFISH`, `DES`, `AES_128`, `AES_192`, `AES_256`, `TWOFISH`,
  `CAMELLIA_128`, `CAMELLIA_192` and `CAMELLIA_256`. A name that is not one of them (`AES128`,
  `aes_256`, `NULL`, `NOPE`, a number) gives `Invalid encryption algorithm '…'.`. `SAFER` is a
  name of Warp 10 with no cipher behind it: `cannot recognise cipher`. Session key lengths, which
  are the ones written in the PKESK: 16 for `IDEA`, `CAST5`, `BLOWFISH`, `AES_128` and
  `CAMELLIA_128`; 24 for `TRIPLE_DES`, `AES_192` and `CAMELLIA_192`; 32 for `AES_256`, `TWOFISH`
  and `CAMELLIA_256`; 8 for `DES`. The block sizes are 8 bytes for `IDEA`, `TRIPLE_DES`,
  `CAST5`, `BLOWFISH` and `DES` (so `'hello'` gives 327 bytes) and 16 for the others (335
  bytes). Each cipher is run in CFB mode with a zero IV, as RFC 4880 §13.9 gives for SEIPD.
- **Session key.** PKCS#1 v1.5 block type 2 with random non-zero padding, as BouncyCastle's
  `PKCS1Encoding` writes it. The session info is the algorithm byte, the key and a two-byte
  checksum (the sum of the key bytes modulo 65536). The port writes the block with its own
  random source, so the padding is not the oracle's bytes.
- **Errors of `PGPENCRYPT`.** The checks run in this order, and the first one wins: the map
  (`PGPENCRYPT expected a parameter MAP.`), the recipient (`missing recipient PGP public key or
  key ring and key id.`), the keyring (`missing PGP secret key ring.` when there is none and the
  recipient is an ID), the key (`key with id 0x… not found.`), the data (`PGPENCRYPT expects
  data to encrypt to be either STRING or BYTES.`), the algorithm, then the encryption (`PGPENCRYPT
  error while encrypting data.` with the cause). A hexadecimal key ID that does not decode gives
  `exception decoding Hex string: invalid characters encountered in Hex string`, with the text
  repeated in brackets, as the other functions do. A `PGPPublicKey` recipient is used even when
  the keyring is not a ring.
- **Input of `PGPDECRYPT`.** The stack is `content keyring keyid passphrase`. A STRING is read
  as armor and a BYTES as the binary message: the armor of a BYTES is not read, as with
  `PGPVERIFY`. The checks run in this order: the passphrase (`missing passphrase.`), the key ID
  (`missing PGP secret key id.`), the keyring (`missing PGP secret key ring.`, which a public ring
  gives), the key (`key with id 0x… not found.`), the key unlock (`unable to extract private key.`,
  with the cause, so a wrong passphrase is seen here), then the content (`expected encrypted
  content as STRING or BYTES.`). The key ID of the PKESK is not compared with the key used:
  a PKESK that names another key ID decrypts with the key that the script gives, as on the
  oracle.
- **The output of `PGPDECRYPT`** is the BYTES of the literal data. Its format, name and date are
  not returned. A literal that is compressed is inflated first: ZIP (raw DEFLATE, 1), ZLIB (2) and
  BZIP2 (3). One level of compression only: a compressed packet inside a compressed one is
  `no encrypted content found`, as Warp 10 gives for any packet that is not a literal.
- **The MDC is not verified.** Warp 10 decrypts a message whose MDC is wrong and returns its data:
  BouncyCastle's `PGPEncryptedData.verify` is guarded by `if (true || …)`. The port does the
  same, to match the oracle. This is a security decision for the user (a modified message
  decrypts), and it is not a choice the port makes alone: see the note under PORTING §9.
- **Packets that Warp 10 refuses or ignores.** A PKESK of version 2 or 4 is ignored, as if it
  were absent: a message with no usable PKESK gives Java's `Index: 0, Size: 0`. The port refuses
  it as `no encrypted session key found` (the Java text is not reproduced). An ElGamal session
  key (algorithm 16) against an RSA key gives a Java `ClassCastException`; the port refuses it
  as an unported algorithm (ElGamal is not ported). A SEIPD follows the PKESKs; a PKESK with
  nothing after it gives `unexpected packet in stream: null`, and an empty input gives a Java
  `NullPointerException`: the port gives `unexpected packet in stream: null` for both. A packet
  other than a SEIPD after the PKESKs (a signature, a marker, a compressed packet) gives `no
  encrypted content found`. Legacy SED (tag 9) has not been probed on the oracle. The port
  decrypts it by applying the same zero-IV CFB mode and stripping its random prefix. SED has no
  integrity check, and this behavior has not been checked against the Warp 10 oracle. A PKESK
  with an algorithm unknown to the port gives `cannot recognise cipher`.
- **Decryption failures.** A session key whose checksum does not match gives `key checksum
  failed`. A RSA block that does not decode gives `exception decrypting session info:` and the
  block error. The port's block messages are its own (`block truncated`, `no data in block`…);
  BouncyCastle's `block incorrect` is not reproduced. A wrong session key that passes the
  checksum fails in the parse: the port gives `premature end of stream in PartialInputStream`,
  the text Warp 10 gives, or the parse error that the garbage gives (`invalid header
  encountered`). The prefix is not checked first, as on the oracle.
- **Session key length.** BouncyCastle does not check the length of the session key against
  its cipher: an AES_256 message with a 16-byte key decrypts with that key and fails in the
  parse. The port refuses a session key whose length is not the cipher's, with a typed error
  before it decrypts. This is a divergence, and it changes no answer that Warp 10 gives
  without an error.
- **Input.** A STRING that is not valid armor gives a Java `NullPointerException` on the oracle;
  the port gives the armor error (`unable to decode base64 data…`, or `invalid armor`). An
  empty BYTES gives the same `NullPointerException`; the port gives `unexpected packet in stream:
  null`.
- **Not checked on the oracle.** The text of `PGPENCRYPT` with an ElGamal or DSA recipient (the
  port refuses them as unported algorithms), an RSA key that cannot hold a session key (the port
  gives `input data too large`), and the bzip2 decompression, which is checked against the
  reference decoder of the `bz2` module of Python rather than against the oracle.

## 43. Processing (`PGRAPHICS`, `PIMAGE`, `PSHAPE`)

The renderer is written from the documented behaviour of the Processing API, not ported from its
source. Where Warp 10 3.5.0 gives an answer that can be compared, the functions are checked on the
oracle; the points below differ from Warp 10, or are not checked on the oracle.

- **Non-finite values.** Refused rather than computed, see section 5.4.
- **Anti-aliasing and edges.** Shapes are not anti-aliased: a pixel is covered when its centre lies
  inside the outline (non-zero fill). A pixel whose centre lies exactly on an edge may be decided
  the other way by Java2D's rasteriser; this is not compared on the oracle.
- **Rounded corners.** `Prect` builds each rounded corner as Processing's quadratic Bézier, with
  the corner itself as its control point. Edge pixels still differ from Warp 10 3.5.0 because its
  Java2D scan conversion differs from the port's centre-sampled fill: for `0 0 8 8 1 Prect`, the
  oracle leaves `(0, 0)` and `(7, 0)` unpainted, while the port paints both. For radius 2, the
  oracle's top row is `BBWWWWBB`; the port's is `WWWWWWWB`.
- **Strokes.** Joins follow Java2D's miter limit (10). A miter tip whose coordinates overflow a
  float is refused as not finite (section 5.4), where Warp 10 would compute an infinite tip; the
  bevel is used when the tip is beyond the limit, as in Java2D.
- **3D contexts.** Not checked on the oracle: Warp 10 3.5.0 throws a `NullPointerException` on any
  `'3D'` `PGRAPHICS`. The port draws a 3D context in the plane of its transform: the `z`
  coordinates of a shape or a curve are checked for presence, as Warp 10 checks them, but not
  drawn. `box` and `sphere` draw nothing, and a 3D `box` is not drawn yet. An image is drawn
  flat, neither in perspective nor against the depth buffer.
- **`Pdecode`.** Data that is not an image: Warp 10 3.5.0 answers OK with a broken image of size
  -1 by -1 (`Psize` gives `[-1,-1]`). The port has no image of negative size and refuses the data
  with `Pdecode cannot read the image`.
- **Codecs.** `Pencode` writes PNG or JPEG bytes that are not Java's: the compressor and the JPEG
  tables differ, so an encoding is compared with Warp 10 by what it decodes to, not by its bytes.
- **SVG.** `loadShape` reads the `svg` root, its groups, the basic shapes, all path commands and
  inline `fill`, `stroke` and `stroke-width` style declarations through the port's own reader.
  Presentation attributes and inline styles inherit through groups, with inline styles taking
  precedence. Curves, including elliptical arcs, are flattened to line segments at a fixed
  resolution, so exact point parity is not claimed. SVG `matrix`, `translate`, `scale`, `rotate`
  (with or without a pivot), `skewX` and `skewY` transforms are composed through groups; stroke
  widths follow their geometric-mean scale because the renderer represents stroke width as a
  scalar. Linear and radial gradients support object-bounding-box and user-space coordinates,
  gradient and element transforms, alpha stops, and `pad`, `repeat` and `reflect` spread methods.
  Radial gradients support focal centres and focal radii; user-space radius percentages use the
  normalized viewport diagonal. Local `href` / `xlink:href` templates inherit shared attributes and
  stops across gradient types, and geometry from templates of the matching type. Cyclic, missing,
  external, and unsupported template targets leave local values and SVG defaults in effect. Negative radial radii
  and singular radial transforms are refused. Gradient rasterisation samples pixel centres without
  anti-aliasing, so edge and colour rounding may differ from Java2D. A malformed document (an
  unclosed construct, a missing or unpaired number, a command with too few numbers, a second root)
  is refused. These malformed cases are not compared on the oracle.
- **`CORNERS` placement overflow.** See section 5.4: Warp 10 draws nothing for a `CORNERS` image
  whose corners overflow a float, and the port refuses it.

## 44. Processing typography (`PcreateFont`, `Ptext`, `PtextAlign`, `PtextAscent`, `PtextDescent`, `PtextFont`, `PtextLeading`, `PtextMode`, `PtextSize`, `PtextWidth`)

The port follows the observation rule of `docs/PORTING.md` §9. The answers that Warp 10 3.5.0
gives in the JSON (font sizes, widths, ascents, descents, error messages) are checked on the
oracle. The glyph shapes are not: the JSON does not carry them, and the port's glyphs are not
Processing's fonts.

- **Glyphs.** Each printable ASCII character (U+0020 to U+007E) is a 5 by 7 bitmap written for
  this product (`processing/glyph.rs`), scaled to the text size. The bitmaps are not the outlines
  of any font. A character outside ASCII draws no ink.
- **Advances.** A character's advance comes from the Regular faces of Noto Sans, Noto Serif and
  Noto Sans Mono, for U+0020 to U+00FF (`processing/font_advances.rs`; SIL OFL 1.1, see
  `NOTICE`). The family is chosen by the font's name, without regard to case: `Serif` selects
  Noto Serif, `Monospaced` and `DialogInput` select Noto Sans Mono, and any other name selects
  Noto Sans. `PtextWidth` matches Warp for the default font, `Serif` and `Monospaced` on the
  oracle, and for CJK characters (one em).
- **Unlisted characters.** U+1F600 is modeled at 1.1 em (13 pixels at size 12), matching Warp.
  Other unlisted characters, except CJK, controls and combining marks, take one em and are not
  checked.
- **Fonts.** `PcreateFont` rounds its size half up to a whole pixel. A name that is a URL is
  refused, as no font resolver is set. A font file (`.ttf`, `.otf`) answers `null`, as fonts are
  not loaded from files, and so does a size that rounds to zero or less. The default font of
  `PtextSize` is named `Lucida Sans`, as in Warp's messages.
- **Huge sizes.** Processing fails to create the image of a very large font, and the port does
  not model these failures. On the oracle, `3e38 PtextSize` gives a `NullPointerException` after
  Processing reports `Dimensions (width=2147483645 height=2147483645) are too large`. The port
  accepts any positive size.
- **Metrics.** `PtextAscent` is `ceil(1.069 × size − 0.05)` and `PtextDescent` is
  `ceil(0.293 × size − 0.05)`, in pixels. The constants are fitted to the oracle's answers, not
  read from a font, and checked at the sizes the tests use.
- **Drawing.** Text is drawn in the fill only, never the stroke. `MODEL` and `SHAPE` draw the
  same bitmaps, where Processing draws `SHAPE` text as outlines; `textMode(SHAPE)` prints a
  warning to stderr once.
- **Depth.** Text is drawn in the plane of its graphics, and `z` is read but not drawn. On a 2D
  graphics a non-zero `z` prints the `translate()` warning to stderr once. 3D graphics are as in
  section 43.
- **Boxes.** `Ptext` with a width and a height wraps the text at line breaks and at spaces, and
  breaks a word wider than the box where it overflows. A line whose baseline lies below the box
  is not drawn. This is an approximation: the JSON does not show the drawn text, so the layout of
  a box is not compared with Warp.
- **Warnings.** The port prints only the two warnings above. Processing prints other messages in
  some cases, such as the `Problem with createFont` message at huge sizes, which are not
  reproduced.

## 45. Bounded HTTP FETCH deduplication and DELETE

The full supported contracts, refusals and resource bounds are in
[`DATASTORE.md`](DATASTORE.md#http-apiv0fetch). These source-backed implementations have public
Rust integration tests, not fresh live Warp 10 endpoint proof.

- HTTP FETCH accepts `tsv` and `fulltsv` alongside text/fulltext/raw, preserving source field order,
  metadata-comment behavior and unconditional attributes. Presence-based `dedup` works across all
  five formats without refilling removed points. It reproduces per-format count order, adjacent tuple
  comparison and final-point preservation. A nonempty consecutive non-raw decoder with no remaining
  count is refused: the reference emits a synthetic tick-zero/null tail in this case, outside the
  scalar result model. Physical
  storage decoder chunk boundaries are not reproduced. Existing mixed-type/binary/decimal value
  and unsupported-format refusals remain. Bounds charge suppressed inputs, so dedup cannot rescue
  an otherwise over-budget request. Raw keeps the native encoder's signed-zero compression.
- HTTP FETCH `format=pack` reproduces `packedDump` record layout, class suffix, chunking (including
  floored negative ticks), 75% `maxsize` splitting and OPB64 wrapper encoding, with dedup and the
  consecutive-metadata count applied before shrinking as in raw. Deliberate differences: (1) an
  oversized value or a split that makes no progress is a `413` with no data, whereas the reference
  streams a partial `200` and can loop forever when the last point holds half of the encoded bytes;
  (2) the model decoder has a known count, as with the in-memory/Influx scalar series, so a
  shrinking page skips its first point like the reference. Real Warp 10 store decoders created
  without a count (`getCount() == 0`) always take the reference's shrink path in `packedDump`, which
  therefore drops their first point; this is not reproduced. Base timestamps/stream bytes of a real
  store's encoder are not reproduced either: records are re-encoded from base zero. `unpack`
  remains refused. Not live-compared.
- HTTP FETCH `format=null` mirrors the reference sink: it consumes the selected series and returns an
  empty `200`. Authorization, selector validation, pagination and the conservative series/point/work
  limits still apply, so requests the sink could cheaply drain may be refused. Dedup never reaches the
  synthetic-tail refusal because nothing is rendered.
- HTTP DELETE requires configured Quasar and only the token header authorizes it; its private
  errors use 403/400/413/500 rather than the reference's mostly 500 auth/parameter errors. Only
  GET/POST/HEAD and the existing OPTIONS preflight are accepted, whereas the source handler
  itself has no method whitelist. **GET and HEAD can mutate**, matching the source; HEAD only
  suppresses output. `dryrun=false` still means preview and `deleteall=false` still confirms
  whole-series deletion, because both flags use presence semantics.
- Destructive DELETE is available only to backends implementing the atomic bounded scoped
  operation (currently Memory). InfluxDB table drops remain refused rather than risking other
  tenants; scoped previews are supported. Limits of 100 series and 8 MiB conservative metadata
  accounting apply to the entire unredacted selection before mutation. Directory work/allocation
  and datapoint-processing time are not bounded by these limits. Ranged deletes retain metadata,
  even over the full integer domain. Results use backend lexical order, not keyed directory IDs.
- DELETE refuses selector-like/empty token labels/application values rather than silently treating
  the reference's token selectors as literals. Its positive token constraints cannot be supplied
  by attributes. Unsupported scopes, metadata-only/activity/accelerator modes, header aliases,
  plugins and operational policies remain refused. Global identity exposure is supported through the
  exact `warp10.expose.owner.producer=true` setting; non-microsecond time units are not implemented.
  See the [DELETE contract](DATASTORE.md#http-apiv0delete).
