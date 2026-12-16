// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2024 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Bounded, unsigned EgressFetchHandler 3.5.0 text, TSV, raw, pack and null data reads.

use std::collections::VecDeque;
use std::ops::Range;

use indexmap::IndexMap;
use warpscript::datastore::{
    Datastore, FetchRequest, RangeNames, Selector, compute_time_range, thin_range,
};
use warpscript::datastore_auth::{AuthorizationError, ReadOperation, ReadPrincipal};
use warpscript::encoder::{
    DEFAULT_COMP_RATIO_THRESHOLD, EncodedValue, GtsEncoder, encoder_to_wrapper,
};
use warpscript::encoding::opb64_encode;
use warpscript::error::datastore::DatastoreError;
use warpscript::finite::{NotFinite, ensure_finite};
use warpscript::format::{double_to_text, url_encode};
use warpscript::functions::runtime::current_time;
use warpscript::functions::time::parse_duration;
use warpscript::geoxp;
use warpscript::gts::{
    GeoTimeSerie, Metadata, NO_ELEVATION, NO_LOCATION, Type, Values, encode_value,
};
use warpscript::selector::parse_selector;
use warpscript::thrift::serialize_wrapper;
use warpscript::{Stack, Value};

use super::{Rejection, Request, Response, decode_url_component};
use crate::HostConfig;

const MAX_SELECTORS: usize = 16;
const MAX_SERIES: i64 = 100;
const MAX_POINTS: i64 = 1000;
const MAX_TOTAL_POINTS: usize = 10_000;
const MAX_CANDIDATES: i64 = 10_000;
const MAX_TOTAL_CANDIDATES: i64 = 100_000;
const MAX_GSKIP: i64 = 1000;
const MAX_SKIP: i64 = 100_000;
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
const DEFAULT_PACKED_MAXSIZE: i32 = 65_536;
const DEFAULT_PACKED_SUFFIX: &str = ":packed";

#[derive(Debug, thiserror::Error)]
enum FetchError {
    #[error("Missing token.")]
    MissingToken,
    #[error("FETCH requires configured datastore token validation.")]
    Unconfigured,
    #[error("invalid URL encoding in fetch parameters")]
    Encoding(#[source] Rejection),
    #[error("fetch form body is not UTF-8")]
    FormEncoding(#[source] std::str::Utf8Error),
    #[error("missing, conflicting or invalid fetch parameter: {0}")]
    Parameter(&'static str),
    #[error("invalid integer fetch parameter: {name}")]
    Number {
        name: &'static str,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("unsupported fetch option (see DATASTORE.md): {0}")]
    Unsupported(&'static str),
    #[error("invalid fetch selector")]
    Selector(#[source] warpscript::Error),
    #[error("invalid fetch time range")]
    Time(#[source] warpscript::Error),
    #[error("fetch failed")]
    Fetch(#[source] warpscript::Error),
    #[error("fetch result contains a non-finite value")]
    NotFinite(#[from] NotFinite),
    #[error("fetch resource limit exceeded: {0}")]
    Limit(&'static str),
    #[error("fetch backend returned an invalid page")]
    BackendPage,
}

impl FetchError {
    fn response(&self) -> Response {
        let (status, reason, message) = match self {
            Self::MissingToken | Self::Unconfigured => (403, "Forbidden", self.to_string()),
            Self::Fetch(warpscript::Error::DatastoreAuthorization(cause))
                if !matches!(cause, AuthorizationError::UnsupportedBackend(_)) =>
            {
                (403, "Forbidden", "Missing or invalid token.".to_owned())
            }
            Self::Fetch(_) | Self::NotFinite(_) | Self::BackendPage => {
                (500, "Internal Server Error", self.to_string())
            }
            Self::Limit(_) => (413, "Payload Too Large", self.to_string()),
            _ => (400, "Bad Request", self.to_string()),
        };
        Response::text(status, reason, &message)
    }
}

fn form(encoded: &str, values: &mut IndexMap<String, String>) -> Result<(), FetchError> {
    for pair in encoded.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded_name = decode_url_component(name).map_err(FetchError::Encoding)?;
        let decoded_value = decode_url_component(value).map_err(FetchError::Encoding)?;
        values.entry(decoded_name).or_insert(decoded_value);
    }
    Ok(())
}

fn parameters(request: &Request) -> Result<IndexMap<String, String>, FetchError> {
    let mut values = IndexMap::new();
    if let Some((_, query)) = request.path.split_once('?') {
        form(query, &mut values)?;
    }
    if request.method == "POST"
        && request.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-type")
                && value.split(';').next().is_some_and(|media| {
                    media
                        .trim()
                        .eq_ignore_ascii_case("application/x-www-form-urlencoded")
                })
        })
    {
        form(
            std::str::from_utf8(&request.body).map_err(FetchError::FormEncoding)?,
            &mut values,
        )?;
    }
    Ok(values)
}

fn number(
    values: &IndexMap<String, String>,
    name: &'static str,
    default: i64,
) -> Result<i64, FetchError> {
    values.get(name).map_or(Ok(default), |text| {
        text.parse()
            .map_err(|source| FetchError::Number { name, source })
    })
}

/// `maxsize`, `suffix` and `chunksize` of `format=pack`.
struct Pack {
    max_size: i32,
    suffix: String,
    chunk_size: i64,
}

#[derive(Clone, Copy)]
enum Format {
    Text,
    FullText,
    Tsv,
    FullTsv,
    Raw,
    Pack,
    Null,
}

struct Options {
    selectors: Vec<Selector>,
    request: FetchRequest,
    format: Format,
    pack: Pack,
    dedup: bool,
    show_attributes: bool,
    sort_metadata: bool,
    explicit_series_count: bool,
    explicit_point_count: bool,
}

impl Options {
    fn parse(values: &IndexMap<String, String>, request: &Request) -> Result<Self, FetchError> {
        for name in values.keys() {
            match name.as_str() {
                "token" | "selector" | "start" | "stop" | "now" | "end" | "timespan" | "count"
                | "gskip" | "gcount" | "skip" | "step" | "timestep" | "format" | "showattr"
                | "sortmeta" | "dedup" => (),
                "maxsize" | "suffix" | "chunksize" => {
                    if values.get("format").map(String::as_str) != Some("pack") {
                        return Err(FetchError::Unsupported("pack options without format=pack"));
                    }
                }
                "sample" => return Err(FetchError::Unsupported("sample")),
                "boundary.pre" | "boundary.post" => {
                    return Err(FetchError::Unsupported("boundary points"));
                }
                "activeafter" | "quietafter" => {
                    return Err(FetchError::Unsupported("activity filters"));
                }
                "showerrors" => return Err(FetchError::Unsupported("showerrors")),
                _ if name.starts_with("attr.") || name.starts_with("find.attr.") => {
                    return Err(FetchError::Unsupported("backend attributes"));
                }
                _ => return Err(FetchError::Unsupported("unknown parameter")),
            }
        }
        if request.headers.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("x-warp10-fetch-signature")
                || name.to_ascii_lowercase().starts_with("x-warp10-attr-")
                || name
                    .to_ascii_lowercase()
                    .starts_with("x-warp10-fetch-attr-")
                || name.to_ascii_lowercase().starts_with("x-warp10-find-attr-")
        }) {
            return Err(FetchError::Unsupported("fetch signatures/backend headers"));
        }
        let format = match values.get("format").map(String::as_str) {
            None | Some("text") => Format::Text,
            Some("fulltext") => Format::FullText,
            Some("tsv") => Format::Tsv,
            Some("fulltsv") => Format::FullTsv,
            Some("raw") => Format::Raw,
            Some("pack") => Format::Pack,
            Some("null") => Format::Null,
            Some("json") => return Err(FetchError::Unsupported("json requires keyed labels IDs")),
            Some("wrapper") => {
                return Err(FetchError::Unsupported(
                    "wrapper requires signed fetch and keyed IDs",
                ));
            }
            Some(_) => return Err(FetchError::Unsupported("format")),
        };
        let max_size = values
            .get("maxsize")
            .map_or(Ok(DEFAULT_PACKED_MAXSIZE), |text| {
                text.parse::<i32>().map_err(|source| FetchError::Number {
                    name: "maxsize",
                    source,
                })
            })?;
        let chunk_size = number(values, "chunksize", i64::MAX)?;
        if chunk_size <= 0 {
            return Err(FetchError::Parameter("chunksize"));
        }
        let pack = Pack {
            max_size,
            suffix: values
                .get("suffix")
                .cloned()
                .unwrap_or_else(|| DEFAULT_PACKED_SUFFIX.to_owned()),
            chunk_size,
        };
        let mut end = None;
        for name in ["end", "stop", "now"] {
            if let Some(text) = values.get(name) {
                if end.is_some() {
                    return Err(FetchError::Parameter("end/stop/now aliases"));
                }
                end = Some(Value::from(text.as_str()));
            }
        }
        let mut count = values
            .get("count")
            .map(|_| number(values, "count", -1))
            .transpose()?;
        let mut span = values
            .get("timespan")
            .map(|text| Value::from(text.as_str()));
        if let Some(text) = values.get("timespan").filter(|text| text.starts_with('-')) {
            let negative = text.parse::<i64>().map_err(|source| FetchError::Number {
                name: "timespan",
                source,
            })?;
            if negative < 0 {
                if count.is_some() {
                    return Err(FetchError::Parameter("count and negative timespan"));
                }
                count = Some(
                    negative
                        .checked_neg()
                        .ok_or(FetchError::Parameter("timespan overflow"))?,
                );
                span = None;
            }
        }
        let start = values.get("start").map(|text| Value::from(text.as_str()));
        let count_value = count.map(Value::Long);
        let range = compute_time_range(
            start.as_ref(),
            end.as_ref(),
            span.as_ref(),
            count_value.as_ref(),
            RangeNames {
                start: "start",
                end: "end",
                timespan: "timespan",
                count: "count",
            },
            current_time(),
        )
        .map_err(FetchError::Time)?;
        let step = number(values, "step", 1)?;
        let timestep = values.get("timestep").map_or(Ok(1), |text| {
            if text.starts_with('P') {
                parse_duration(text).map_err(FetchError::Time)
            } else {
                number(values, "timestep", 1)
            }
        })?;
        if step < 1 || timestep < 1 {
            return Err(FetchError::Parameter("step/timestep"));
        }
        // thin_range subtracts ticks in i64; refuse extreme ranges when that difference is used.
        if timestep > 1 && range.end.checked_sub(range.start).is_none() {
            return Err(FetchError::Parameter("timestep range overflow"));
        }
        let point_count = count.filter(|value| *value >= 0);
        let series_count = number(values, "gcount", MAX_SERIES)?.max(0);
        let series_skip = number(values, "gskip", 0)?.max(0);
        let skip = number(values, "skip", 0)?.max(0);
        if point_count.is_some_and(|value| value > MAX_POINTS) {
            return Err(FetchError::Limit("count > 1000"));
        }
        if series_count > MAX_SERIES {
            return Err(FetchError::Limit("gcount > 100"));
        }
        if series_skip > MAX_GSKIP {
            return Err(FetchError::Limit("gskip > 1000"));
        }
        if skip > MAX_SKIP {
            return Err(FetchError::Limit("skip > 100000"));
        }
        let selector_text = values
            .get("selector")
            .ok_or(FetchError::Parameter("selector"))?;
        let mut selectors = Vec::new();
        for text in selector_text.split_ascii_whitespace() {
            if selectors.len() >= MAX_SELECTORS {
                return Err(FetchError::Limit("selectors > 16"));
            }
            let (class, labels) = parse_selector(text)
                .ok_or(FetchError::Parameter("selector"))?
                .map_err(FetchError::Selector)?;
            selectors.push(Selector { class, labels });
        }
        if selectors.is_empty() {
            return Err(FetchError::Parameter("selector"));
        }
        Ok(Self {
            selectors,
            request: FetchRequest {
                selectors: Vec::new(),
                start: range.start,
                end: range.end,
                count: Some(point_count.unwrap_or(MAX_POINTS + 1)),
                value_type: None,
                boundary_pre: 0,
                boundary_post: 0,
                keep_empty: true,
                skip,
                step,
                // The implicit timestep=1 is redundant for distinct stored ticks.
                timestep: (timestep > 1).then_some(timestep),
                series_skip,
                series_count,
            },
            format,
            pack,
            dedup: values.contains_key("dedup"),
            show_attributes: values.contains_key("showattr"),
            sort_metadata: values.contains_key("sortmeta"),
            explicit_series_count: values.contains_key("gcount"),
            explicit_point_count: point_count.is_some(),
        })
    }
}

fn entries(output: &mut String, entries: &IndexMap<String, String>, sort: bool) {
    let mut ordered: Vec<_> = entries.iter().collect();
    if sort {
        ordered.sort_by(|left, right| left.0.encode_utf16().cmp(right.0.encode_utf16()));
    }
    for (index, (name, value)) in ordered.into_iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str(&url_encode(name));
        output.push('=');
        output.push_str(&url_encode(value));
    }
}

fn labels(output: &mut String, values: &IndexMap<String, String>, sort: bool) {
    output.push('{');
    entries(output, values, sort);
    output.push('}');
}

fn metadata_text(metadata: &Metadata, options: &Options) -> String {
    let mut output = url_encode(metadata.name.as_deref().unwrap_or(""));
    labels(&mut output, &metadata.labels, options.sort_metadata);
    if (options.show_attributes || matches!(options.format, Format::Tsv | Format::FullTsv))
        && !matches!(options.format, Format::Raw)
    {
        labels(&mut output, &metadata.attributes, options.sort_metadata);
    }
    output
}

/// Bound expansion before calling native value/encoder serializers, including percent encoding.
fn check_size(series: &GeoTimeSerie, fulltext: bool) -> Result<(), FetchError> {
    let metadata_bytes = series
        .metadata
        .labels
        .iter()
        .chain(&series.metadata.attributes)
        .fold(
            series.metadata.name.as_ref().map_or(0, String::len),
            |total, (name, value)| {
                total
                    .saturating_add(name.len())
                    .saturating_add(value.len())
                    .saturating_add(2)
            },
        );
    let strings = match &series.values {
        Values::String(values) => values
            .iter()
            .fold(0usize, |total, text| total.saturating_add(text.len())),
        Values::Double(values) => {
            for value in values {
                ensure_finite(*value)?;
            }
            0
        }
        _ => 0,
    };
    let repetitions = if fulltext { series.size().max(1) } else { 1 };
    let expanded = metadata_bytes
        .saturating_mul(3)
        .saturating_mul(repetitions)
        .saturating_add(strings.saturating_mul(3))
        .saturating_add(series.size().saturating_mul(192));
    if expanded > MAX_OUTPUT {
        return Err(FetchError::Limit("expanded series > 8 MiB"));
    }
    Ok(())
}

fn append_tsv_point(output: &mut String, series: &GeoTimeSerie, index: usize) {
    output.push_str(&series.tick_at(index).to_string());
    output.push('\t');
    let location = series.location_at(index);
    if location == NO_LOCATION {
        output.push('\t');
    } else {
        let (latitude, longitude) = geoxp::from_geoxp_point(location);
        output.push_str(&double_to_text(latitude));
        output.push('\t');
        output.push_str(&double_to_text(longitude));
    }
    output.push('\t');
    let elevation = series.elevation_at(index);
    if elevation != NO_ELEVATION {
        output.push_str(&elevation.to_string());
    }
    output.push('\t');
    encode_value(output, &series.value_at(index));
    output.push('\n');
}

/// Chunk boundaries of `packedDump`: consecutive points sharing `ts / chunksize` (floored).
fn pack_chunks(series: &GeoTimeSerie, chunk_size: i64) -> VecDeque<Range<usize>> {
    let mut chunks = VecDeque::new();
    if chunk_size == i64::MAX {
        chunks.push_back(0..series.size());
        return chunks;
    }
    let mut start = 0;
    let mut last = None;
    for index in 0..series.size() {
        let tick = series.tick_at(index);
        let chunk = if tick >= 0 {
            tick / chunk_size
        } else {
            (tick + 1) / chunk_size - 1
        };
        if last.is_some_and(|previous| previous != chunk) {
            chunks.push_back(start..index);
            start = index;
        }
        last = Some(chunk);
    }
    chunks.push_back(start..series.size());
    chunks
}

fn pack_encoder(series: &GeoTimeSerie, range: &Range<usize>) -> GtsEncoder {
    let mut encoder = GtsEncoder::new(0);
    for index in range.clone() {
        encoder.add_value(
            series.tick_at(index),
            series.location_at(index),
            series.elevation_at(index),
            &EncodedValue::of_series(series, index),
        );
    }
    encoder
}

/// `packedDump`: one `tick//count class{labels} 'OPB64 wrapper'` record per chunk, with chunks
/// whose wrapper reaches 75% of `maxsize` recursively split at the first point after half of
/// their encoded bytes. The reference loops forever when the split cannot make progress and
/// streams partial data after an oversized value; both are refusals here.
fn render_pack(
    series: &GeoTimeSerie,
    options: &Options,
    output: &mut String,
) -> Result<(), FetchError> {
    let mut header = url_encode(&format!(
        "{}{}",
        series.metadata.name.as_deref().unwrap_or(""),
        options.pack.suffix
    ));
    labels(&mut header, &series.metadata.labels, options.sort_metadata);
    let threshold = 0.75 * f64::from(options.pack.max_size);
    let mut pending = pack_chunks(series, options.pack.chunk_size);
    while let Some(range) = pending.pop_front() {
        if range.is_empty() {
            continue;
        }
        let encoder = pack_encoder(series, &range);
        let wrapper = encoder_to_wrapper(&encoder, true, DEFAULT_COMP_RATIO_THRESHOLD, true);
        let serialized = serialize_wrapper(&wrapper);
        let length = serialized.len() as f64;
        if length >= threshold.floor() && encoder.count() > 2 {
            let limit = encoder.size() / 2;
            let mut splits = Vec::new();
            let mut start = range.start;
            let mut current = GtsEncoder::new(0);
            for index in range.clone() {
                current.add_value(
                    series.tick_at(index),
                    series.location_at(index),
                    series.elevation_at(index),
                    &EncodedValue::of_series(series, index),
                );
                if current.size() > limit {
                    splits.push(start..index + 1);
                    start = index + 1;
                    current = GtsEncoder::new(0);
                }
            }
            splits.push(start..range.end);
            if splits.contains(&range) {
                return Err(FetchError::Limit("pack split cannot reduce a chunk"));
            }
            for split in splits.into_iter().rev() {
                pending.push_front(split);
            }
            continue;
        }
        if length > threshold.ceil() {
            return Err(FetchError::Limit("packed value exceeds maxsize"));
        }
        output.push_str(&format!(
            "{}//{} {header} '{}'\r\n",
            series.tick_at(range.start),
            encoder.count(),
            opb64_encode(&serialized)
        ));
        if output.len() > MAX_OUTPUT {
            return Err(FetchError::Limit("response > 8 MiB"));
        }
    }
    Ok(())
}

fn render(
    series: &GeoTimeSerie,
    options: &Options,
    output: &mut String,
    display_name: &mut bool,
) -> Result<(), FetchError> {
    if matches!(options.format, Format::Null) {
        return Ok(());
    }
    if matches!(options.format, Format::Pack) {
        return render_pack(series, options, output);
    }
    let metadata = metadata_text(&series.metadata, options);
    if matches!(options.format, Format::Raw) {
        if series.size() > 0 {
            let mut encoder = GtsEncoder::new(0);
            encoder.encode(series);
            output.push_str(&format!(
                "0//{} {metadata} {}\r\n",
                encoder.count(),
                opb64_encode(encoder.bytes())
            ));
        }
    } else if matches!(options.format, Format::Tsv | Format::FullTsv) {
        let full = matches!(options.format, Format::FullTsv);
        let class = url_encode(series.metadata.name.as_deref().unwrap_or(""));
        let mut label_entries = String::new();
        entries(
            &mut label_entries,
            &series.metadata.labels,
            options.sort_metadata,
        );
        let mut attribute_entries = String::new();
        entries(
            &mut attribute_entries,
            &series.metadata.attributes,
            options.sort_metadata,
        );
        for index in 0..series.size() {
            if full {
                output.push_str(&class);
                output.push('\t');
                output.push_str(&label_entries);
                output.push('\t');
                output.push_str(&attribute_entries);
                output.push('\t');
            } else if *display_name {
                output.push_str("# ");
                output.push_str(&metadata);
                output.push('\n');
                *display_name = false;
            }
            append_tsv_point(output, series, index);
            if output.len() > MAX_OUTPUT {
                return Err(FetchError::Limit("response > 8 MiB"));
            }
        }
    } else {
        for index in 0..series.size() {
            let full = *display_name || matches!(options.format, Format::FullText);
            if !full {
                output.push('=');
            }
            output.push_str(&series.tick_at(index).to_string());
            output.push('/');
            let location = series.location_at(index);
            if location != NO_LOCATION {
                let (latitude, longitude) = geoxp::from_geoxp_point(location);
                output.push_str(&double_to_text(latitude));
                output.push(':');
                output.push_str(&double_to_text(longitude));
            }
            output.push('/');
            let elevation = series.elevation_at(index);
            if elevation != NO_ELEVATION {
                output.push_str(&elevation.to_string());
            }
            output.push(' ');
            if full {
                output.push_str(&metadata);
                output.push(' ');
            }
            encode_value(output, &series.value_at(index));
            output.push('\n');
            *display_name = false;
            if output.len() > MAX_OUTPUT {
                return Err(FetchError::Limit("response > 8 MiB"));
            }
        }
    }
    if output.len() > MAX_OUTPUT {
        return Err(FetchError::Limit("response > 8 MiB"));
    }
    Ok(())
}

/// The storage trait returns single-type GTS and can coerce mixed stored values. Probe the
/// supported types under the same scope/page rather than expose a lossy successful response.
fn require_single_type(
    principal: &ReadPrincipal,
    datastore: &dyn Datastore,
    page: &FetchRequest,
    metadata: &Metadata,
    expected_type: Type,
) -> Result<i64, FetchError> {
    let mut probe = page.clone();
    probe.count = Some(1);
    probe.skip = 0;
    let mut types_found = 0;
    let mut found_type = None;
    for value_type in [Type::Long, Type::Double, Type::Boolean, Type::String] {
        probe.value_type = Some(value_type);
        let found = principal
            .fetch(datastore, &mut probe)
            .map_err(FetchError::Fetch)?;
        let [sample] = found.as_slice() else {
            return Err(FetchError::BackendPage);
        };
        if sample.metadata != *metadata || sample.size() > 1 {
            return Err(FetchError::BackendPage);
        }
        if sample.size() > 0 {
            if sample.values.type_of() != value_type {
                return Err(FetchError::BackendPage);
            }
            types_found += 1;
            found_type = Some(value_type);
        }
    }
    if types_found > 1 {
        return Err(FetchError::Unsupported(
            "mixed stored value types; lossless decoder reads unavailable",
        ));
    }
    if found_type != Some(expected_type) {
        return Err(FetchError::BackendPage);
    }
    Ok(types_found)
}

fn selected_points(
    series: &GeoTimeSerie,
    indices: impl IntoIterator<Item = usize>,
) -> GeoTimeSerie {
    let mut selected = GeoTimeSerie::new();
    selected.metadata = series.metadata.clone();
    for index in indices {
        selected.set_value(
            series.tick_at(index),
            series.location_at(index),
            series.elevation_at(index),
            &series.value_at(index),
            false,
        );
    }
    selected
}

/// Egress textDump / GTSDecoder.dedup compare adjacent tuples, ignoring timestamps.
/// Keep the first point, changes, and the final point (not the end of every run).
fn deduplicate(series: &GeoTimeSerie) -> GeoTimeSerie {
    selected_points(
        series,
        (0..series.size()).filter(|&index| {
            if index == 0 || index + 1 == series.size() {
                return true;
            }
            if series.location_at(index) != series.location_at(index - 1)
                || series.elevation_at(index) != series.elevation_at(index - 1)
            {
                return true;
            }
            // Value equality implements Java equals, including distinct signed zeros.
            series.value_at(index - 1) != series.value_at(index)
        }),
    )
}

fn thin(series: &GeoTimeSerie, request: &FetchRequest) -> Result<GeoTimeSerie, FetchError> {
    let mut thinning = request.clone();
    thinning.skip = 0; // The bounded backend request has already skipped these points.
    let candidate_limit = MAX_CANDIDATES as usize;
    let indices = thin_range(
        series
            .ticks
            .iter()
            .copied()
            .enumerate()
            .take(candidate_limit)
            .map(|(index, tick)| (tick, index)),
        &thinning,
    );
    // At most MAX_CANDIDATES (10000) indices can be selected, so this conversion is exact.
    let selected_count = indices.len() as i64;
    if series.size() > candidate_limit && request.count.is_none_or(|limit| selected_count < limit) {
        return Err(FetchError::Limit("thinning candidates > 10000 per series"));
    }
    Ok(selected_points(
        series,
        indices.into_iter().map(|(_, index)| index),
    ))
}

fn fetch(
    request: &Request,
    datastore: Option<&dyn Datastore>,
    host: &HostConfig,
) -> Result<Response, FetchError> {
    let values = parameters(request)?;
    // EgressFetchHandler, unlike FIND, gives the header precedence even when empty/invalid.
    let token = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-warp10-token"))
        .map(|(_, value)| value.as_str())
        .or_else(|| values.get("token").map(String::as_str))
        .ok_or(FetchError::MissingToken)?;
    let mut stack = Stack::new();
    host.install(&mut stack);
    let resolver = stack
        .datastore_token_resolver()
        .ok_or(FetchError::Unconfigured)?;
    let principal = ReadPrincipal::authorize(resolver.as_ref(), token, ReadOperation::Fetch)
        .map_err(FetchError::Fetch)?;
    let options = Options::parse(&values, request)?;
    let mut skip = options.request.series_skip;
    let mut remaining = options.request.series_count;
    let mut total_points = 0;
    let mut total_candidates = 0;
    let needs_thinning = options.request.step > 1 || options.request.timestep.is_some();
    let mut output = String::new();
    let mut previous: Option<Metadata> = None;
    let mut previous_count = 0;
    for selector in &options.selectors {
        if remaining == 0 && options.explicit_series_count {
            break;
        }
        let connected = datastore.ok_or_else(|| {
            FetchError::Fetch(
                DatastoreError::NotConnected {
                    function: "FETCH".into(),
                }
                .into(),
            )
        })?;
        let mut page = options.request.clone();
        page.selectors = vec![selector.clone()];
        page.series_skip = 0;
        page.series_count = 1;
        // Keep native backend requests SQL-limitable even when the caller requests thinning.
        page.step = 1;
        page.timestep = None;
        let mut display_name = true;
        loop {
            if remaining == 0 && options.explicit_series_count {
                break;
            }
            // Metadata-only skip/sentinel pages preserve series pagination even for empty series,
            // without an unbounded directory read or fetching skipped datapoints.
            let metadata_only = skip > 0 || remaining == 0;
            page.skip = if metadata_only {
                0
            } else {
                options.request.skip
            };
            page.count = if metadata_only {
                Some(0)
            } else if needs_thinning {
                Some(MAX_CANDIDATES + 1)
            } else {
                options.request.count
            };
            let mut found = principal
                .fetch(connected, &mut page)
                .map_err(|cause| match cause {
                    warpscript::Error::Text(_) => FetchError::Selector(cause),
                    _ => FetchError::Fetch(cause),
                })?;
            if found.len() > 1 {
                return Err(FetchError::BackendPage);
            }
            let Some(mut series) = found.pop() else {
                break;
            };
            let returned_count = series.size();
            // Every page has a nonnegative count <= 10001. Check it before narrowing.
            if page
                .count
                .is_some_and(|limit| returned_count > limit as usize)
            {
                return Err(FetchError::BackendPage);
            }
            total_candidates += returned_count as i64;
            if total_candidates > MAX_TOTAL_CANDIDATES {
                return Err(FetchError::Limit("total candidates > 100000"));
            }
            page.series_skip += 1;
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if remaining == 0 {
                return Err(FetchError::Limit("selected series > 100; specify gcount"));
            }
            remaining -= 1;
            check_size(
                &series,
                match options.format {
                    Format::FullText | Format::FullTsv => true,
                    // Every chunk repeats the class and labels.
                    Format::Pack => options.pack.chunk_size != i64::MAX,
                    _ => false,
                },
            )?;
            if series.size() > 0 {
                let mut probe_page = page.clone();
                probe_page.series_skip -= 1;
                total_candidates += require_single_type(
                    &principal,
                    connected,
                    &probe_page,
                    &series.metadata,
                    series.values.type_of(),
                )?;
                if total_candidates > MAX_TOTAL_CANDIDATES {
                    return Err(FetchError::Limit("total candidates > 100000"));
                }
            }
            if needs_thinning {
                series = thin(&series, &options.request)?;
            }
            if !options.explicit_point_count && series.size() > MAX_POINTS as usize {
                return Err(FetchError::Limit("series points > 1000; specify count"));
            }
            if series.size() == 0 {
                continue;
            }
            // The reference carries count across consecutive identical metadata, including
            // selector overlap. Other repeated series are separate reads, not a global union.
            let previous_metadata = previous.as_ref();
            let metadata_changed = previous_metadata != Some(&series.metadata);
            if metadata_changed {
                previous_count = 0;
            }
            // TSV compares only class and labels, so attribute-only changes keep the header.
            let display_changed = if matches!(options.format, Format::Tsv) {
                previous_metadata.is_none_or(|previous| {
                    previous.name != series.metadata.name
                        || previous.labels != series.metadata.labels
                })
            } else {
                metadata_changed
            };
            if display_changed {
                display_name = true;
            }
            let dedup_first = options.dedup && matches!(options.format, Format::Raw | Format::Pack);
            if dedup_first {
                // rawDump deduplicates each decoder before enforcing its carried count.
                // Charge the whole input to the work cap, not just the retained points.
                total_points += series.size();
                series = deduplicate(&series);
            }
            if let Some(limit) = options
                .request
                .count
                .filter(|_| options.explicit_point_count)
            {
                // limit <= 1000 and previous_count >= 0, so allowed fits in usize.
                let allowed = (limit - previous_count).max(0) as usize;
                if options.dedup
                    && !dedup_first
                    && allowed == 0
                    && !matches!(options.format, Format::Null)
                {
                    // Non-raw dump tail flushes emit a synthetic null at tick 0 at zero budget.
                    // A scalar GTS cannot represent that decoder artifact losslessly.
                    return Err(FetchError::Unsupported(
                        "dedup with exhausted text count across consecutive metadata",
                    ));
                }
                if series.size() > allowed {
                    // rawDump has already called next() before its shrinking loop calls
                    // next() again, so a shortened raw decoder starts at its second point.
                    // packedDump shrinks identically, whatever dedup does, for a decoder of known count.
                    let start = usize::from(dedup_first || matches!(options.format, Format::Pack));
                    series = selected_points(&series, start..start + allowed);
                }
            }
            // The page and selection caps above bound this length to at most 1000.
            previous_count += series.size() as i64;
            if !dedup_first {
                total_points += series.size();
            }
            if total_points > MAX_TOTAL_POINTS {
                return Err(FetchError::Limit("total points > 10000"));
            }
            previous = Some(series.metadata.clone());
            if options.dedup && !dedup_first {
                // text/fulltext count decoded input points, including suppressed duplicates.
                series = deduplicate(&series);
            }
            principal.redact_metadata(&mut series.metadata);
            render(&series, &options, &mut output, &mut display_name)?;
        }
    }
    Ok(Response::text(200, "OK", &output))
}

pub(super) fn response(
    request: &Request,
    datastore: Option<&dyn Datastore>,
    host: &HostConfig,
) -> Response {
    let mut response = fetch(request, datastore, host).unwrap_or_else(|cause| cause.response());
    response
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    response
        .headers
        .push(("X-Warp10-Timeunit".to_owned(), "1000000".to_owned()));
    response
}
