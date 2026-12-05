// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Geo Time Series: the Warp 10 `GeoTimeSerie` model — ticks, optional locations and
//! elevations, values of a single type, bucketization parameters and metadata — with the
//! `GTSHelper` primitives every GTS function builds on (`setValue`, `sort`, accessors…).

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use base64::Engine as _;
use indexmap::IndexMap;

use crate::encoder::Decimal;
use crate::error::series::SeriesError;
use crate::format::{double_to_text, url_encode};
use crate::geoxp;
use crate::position::position;
use crate::value::Value;

/// The elevation of a datapoint without elevation (`GeoTimeSerie.NO_ELEVATION`).
pub const NO_ELEVATION: i64 = i64::MIN;
/// The location of a datapoint without location (`GeoTimeSerie.NO_LOCATION`).
pub const NO_LOCATION: i64 = 0x0145_0145_0145_0145;

/// A Geo Time Series as held by the stack: shared and mutable, like the Java object.
pub type Gts = Rc<RefCell<GeoTimeSerie>>;

/// The type of the values of a series (`GeoTimeSerie.TYPE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    /// No value was ever added.
    Undefined,
    /// `LONG` values.
    Long,
    /// `DOUBLE` values.
    Double,
    /// `BOOLEAN` values.
    Boolean,
    /// `STRING` values.
    String,
}

/// The values of a series, stored by type like the Java arrays (`longValues`,
/// `doubleValues`, `booleanValues`, `stringValues`).
#[derive(Clone, Debug, Default)]
pub enum Values {
    /// No value was ever added (`TYPE.UNDEFINED`).
    #[default]
    Undefined,
    /// `LONG` values.
    Long(Vec<i64>),
    /// `DOUBLE` values.
    Double(Vec<f64>),
    /// `BOOLEAN` values (a `BitSet` in Java).
    Boolean(Vec<bool>),
    /// `STRING` values.
    String(Vec<Rc<str>>),
}

impl Values {
    /// The type of the values.
    pub fn type_of(&self) -> Type {
        match self {
            Values::Undefined => Type::Undefined,
            Values::Long(_) => Type::Long,
            Values::Double(_) => Type::Double,
            Values::Boolean(_) => Type::Boolean,
            Values::String(_) => Type::String,
        }
    }

    /// The values of a `DOUBLE` series; the other types hold none.
    pub fn doubles(&self) -> &[f64] {
        match self {
            Values::Double(values) => values,
            Values::Undefined | Values::Long(_) | Values::Boolean(_) | Values::String(_) => &[],
        }
    }

    /// The numbers of a `LONG` or `DOUBLE` series as doubles (`((Number) value).doubleValue()`);
    /// the other types hold none.
    pub fn to_doubles(&self) -> Vec<f64> {
        match self {
            Values::Long(values) => values.iter().map(|&value| value as f64).collect(),
            Values::Double(values) => values.clone(),
            Values::Undefined | Values::Boolean(_) | Values::String(_) => Vec::new(),
        }
    }

    /// The value at `idx` (`GTSHelper.valueAtIndex`): `null` when out of range.
    pub fn get(&self, idx: usize) -> Value {
        match self {
            Values::Undefined => Value::Null,
            Values::Long(v) => v.get(idx).map_or(Value::Null, |l| Value::Long(*l)),
            Values::Double(v) => v.get(idx).map_or(Value::Null, |d| Value::Double(*d)),
            Values::Boolean(v) => v.get(idx).map_or(Value::Null, |b| Value::Boolean(*b)),
            Values::String(v) => v
                .get(idx)
                .map_or(Value::Null, |s| Value::String(Rc::clone(s))),
        }
    }

    /// The value array, `None` for an untyped series (which has no datapoint).
    fn column(&mut self) -> Option<Column<'_>> {
        match self {
            Values::Undefined => None,
            Values::Long(v) => Some(Column::Long(v)),
            Values::Double(v) => Some(Column::Double(v)),
            Values::Boolean(v) => Some(Column::Boolean(v)),
            Values::String(v) => Some(Column::String(v)),
        }
    }

    fn reverse(&mut self) {
        if let Some(column) = self.column() {
            column.reverse();
        }
    }

    /// Keep the values at indexes `start..end` only.
    fn keep_range(&mut self, start: usize, end: usize) {
        if let Some(column) = self.column() {
            column.keep_range(start, end);
        }
    }

    /// Store `value` at `idx` (appending when `idx` is the length), converting it to the type
    /// of the series like `GTSHelper.setValue`; the first value fixes the type.
    fn store(&mut self, idx: usize, value: &Scalar) {
        match self {
            Values::Undefined => {
                *self = match value {
                    Scalar::Boolean(_) => Values::Boolean(Vec::new()),
                    Scalar::Long(_) => Values::Long(Vec::new()),
                    Scalar::Double(_) | Scalar::Decimal(_) | Scalar::Big(_) => {
                        Values::Double(Vec::new())
                    }
                    Scalar::String(_) => Values::String(Vec::new()),
                };
                self.store(idx, value);
            }
            Values::Long(v) => put(v, idx, value.to_long()),
            Values::Double(v) => put(v, idx, value.to_double()),
            Values::Boolean(v) => put(v, idx, value.to_boolean()),
            Values::String(v) => put(v, idx, value.to_text()),
        }
    }
}

/// A mutable view on the value array of a typed series.
enum Column<'a> {
    Long(&'a mut Vec<i64>),
    Double(&'a mut Vec<f64>),
    Boolean(&'a mut Vec<bool>),
    String(&'a mut Vec<Rc<str>>),
}

impl Column<'_> {
    fn swap(&mut self, i: usize, j: usize) {
        match self {
            Column::Long(v) => v.swap(i, j),
            Column::Double(v) => v.swap(i, j),
            Column::Boolean(v) => v.swap(i, j),
            Column::String(v) => v.swap(i, j),
        }
    }

    fn reverse(self) {
        match self {
            Column::Long(v) => v.reverse(),
            Column::Double(v) => v.reverse(),
            Column::Boolean(v) => v.reverse(),
            Column::String(v) => v.reverse(),
        }
    }

    fn keep_range(self, start: usize, end: usize) {
        fn keep<T>(v: &mut Vec<T>, start: usize, end: usize) {
            v.truncate(end);
            v.drain(..start);
        }
        match self {
            Column::Long(v) => keep(v, start, end),
            Column::Double(v) => keep(v, start, end),
            Column::Boolean(v) => keep(v, start, end),
            Column::String(v) => keep(v, start, end),
        }
    }
}

/// A value a series can store.
enum Scalar {
    Boolean(bool),
    Long(i64),
    Double(f64),
    String(Rc<str>),
    /// A `BigDecimal` decoded from an optimized encoding.
    Decimal(Decimal),
    /// A `BIGDECIMAL` value.
    Big(Rc<crate::bigdecimal::BigDecimal>),
}

impl Scalar {
    /// The value stored into a `LONG` series.
    fn to_long(&self) -> i64 {
        match self {
            Scalar::Boolean(b) => i64::from(*b),
            Scalar::Long(l) => *l,
            Scalar::Double(d) => crate::value::double_to_long(*d),
            Scalar::String(s) => string_to_long(s),
            Scalar::Decimal(d) => d.long_value(),
            Scalar::Big(bd) => bd.long_value(),
        }
    }

    /// The value stored into a `DOUBLE` series.
    fn to_double(&self) -> f64 {
        match self {
            Scalar::Boolean(b) => f64::from(u8::from(*b)),
            Scalar::Long(l) => *l as f64,
            Scalar::Double(d) => *d,
            Scalar::String(s) => string_to_double(s),
            Scalar::Decimal(d) => d.double_value(),
            Scalar::Big(bd) => bd.double_value(),
        }
    }

    /// The value stored into a `BOOLEAN` series.
    fn to_boolean(&self) -> bool {
        match self {
            Scalar::Boolean(b) => *b,
            Scalar::Long(l) => *l != 0,
            Scalar::Double(d) => *d != 0.0,
            Scalar::String(s) => !s.is_empty(),
            Scalar::Decimal(d) => d.double_value() != 0.0,
            Scalar::Big(bd) => bd.double_value() != 0.0,
        }
    }

    /// The value stored into a `STRING` series.
    fn to_text(&self) -> Rc<str> {
        match self {
            Scalar::Boolean(b) => Rc::from(if *b { "T" } else { "F" }),
            Scalar::Long(l) => Rc::from(l.to_string()),
            Scalar::Double(d) => Rc::from(double_to_text(*d)),
            Scalar::String(s) => Rc::clone(s),
            Scalar::Decimal(d) => Rc::from(d.to_string()),
            Scalar::Big(bd) => Rc::from(bd.to_string()),
        }
    }
}

/// Write `item` at `idx`, appending when `idx` is the length.
fn put<T>(v: &mut Vec<T>, idx: usize, item: T) {
    if idx == v.len() {
        v.push(item);
    } else {
        v[idx] = item;
    }
}

/// Append `extra_n` entries to an optional locations or elevations column of `base_n` entries,
/// the missing side being filled with `missing` (`GTSHelper.merge`).
fn append_column(
    column: &mut Option<Vec<i64>>,
    base_n: usize,
    extra: Option<&[i64]>,
    extra_n: usize,
    missing: i64,
) {
    if column.is_none() && extra.is_none() {
        return;
    }
    let column = column.get_or_insert_with(|| vec![missing; base_n]);
    match extra {
        Some(extra) => column.extend_from_slice(extra),
        None => column.resize(base_n + extra_n, missing),
    }
}

/// A string stored into a `LONG` series: `Long.parseLong`, else the truncated
/// `Double.parseDouble`, else `0`.
fn string_to_long(s: &str) -> i64 {
    match s.parse::<i64>() {
        Ok(long) => long,
        // Warp 10 stores what a `LONG` series cannot read as a number as 0.
        Err(_not_a_long) => match crate::functions::operators::parse_double_text(s) {
            Ok(double) => crate::value::double_to_long(double),
            Err(_not_a_number) => 0,
        },
    }
}

/// A string stored into a `DOUBLE` series: `Double.parseDouble`, else `Long.parseLong`
/// (which `parseDouble` already accepts), else `0.0`.
fn string_to_double(s: &str) -> f64 {
    crate::functions::operators::parse_double_text(s).unwrap_or(0.0)
}

/// The metadata of a series (`io.warp10.continuum.store.thrift.data.Metadata`).
#[derive(Clone, Debug, Default, Eq)]
pub struct Metadata {
    /// The class name (`null` for a series that was never named).
    pub name: Option<String>,
    /// The labels, part of the identity of the series.
    pub labels: IndexMap<String, String>,
    /// The attributes, free-form metadata.
    pub attributes: IndexMap<String, String>,
    /// The class id (`classId`), computed by the datastore.
    pub class_id: i64,
    /// The labels id (`labelsId`), computed by the datastore.
    pub labels_id: i64,
    /// The last activity timestamp (`lastActivity`).
    pub last_activity: i64,
    /// Whether `classId` is set (Thrift `isSetClassId`), which `WRAP` serializes.
    pub class_id_set: bool,
    /// Whether `labelsId` is set (Thrift `isSetLabelsId`).
    pub labels_id_set: bool,
    /// Whether `lastActivity` is set (Thrift `isSetLastActivity`).
    pub last_activity_set: bool,
    /// The `source` field, only carried through wrapped series.
    pub source: Option<String>,
}

impl PartialEq for Metadata {
    /// The Thrift `equals`: the ids are always compared, the optional last activity only
    /// when set.
    fn eq(&self, other: &Metadata) -> bool {
        self.name == other.name
            && self.labels == other.labels
            && self.attributes == other.attributes
            && self.class_id == other.class_id
            && self.labels_id == other.labels_id
            && self.source == other.source
            && self.last_activity_set == other.last_activity_set
            && (!self.last_activity_set || self.last_activity == other.last_activity)
    }
}

impl Metadata {
    /// `GTSHelper.rename` on the class name: a name starting with `+` is appended to the
    /// current one.
    pub fn rename(&mut self, name: &str) {
        let new_name = match name.strip_prefix('+') {
            // `null + suffix` is `"null" + suffix` in Java.
            Some(suffix) => format!("{}{suffix}", self.name.as_deref().unwrap_or("null")),
            None => name.to_owned(),
        };
        self.name = Some(new_name);
    }

    /// `GTSHelper.relabel`: apply `changes` to the labels. A `null` key means the existing
    /// labels are discarded first; a `null` or empty value removes the label.
    pub fn relabel(&mut self, changes: &[(Option<&str>, Option<&str>)]) {
        apply_changes(&mut self.labels, changes);
    }

    /// `SETATTRIBUTES.updateAttribute`: apply `changes` to the attributes, with the same
    /// `null` key and `null` / empty value conventions as [`Metadata::relabel`].
    pub fn update_attributes(&mut self, changes: &[(Option<&str>, Option<&str>)]) {
        apply_changes(&mut self.attributes, changes);
    }
}

/// Apply label / attribute `changes` to `map`.
fn apply_changes(map: &mut IndexMap<String, String>, changes: &[(Option<&str>, Option<&str>)]) {
    if changes.iter().any(|(name, _)| name.is_none()) {
        map.clear();
    }
    for (name, value) in changes {
        match (name, value) {
            (Some(name), Some(value)) if !value.is_empty() => {
                map.insert((*name).to_owned(), (*value).to_owned());
            }
            (Some(name), _) => {
                map.shift_remove(*name);
            }
            (None, _) => {}
        }
    }
}

/// A Geo Time Series.
#[derive(Debug, Default)]
pub struct GeoTimeSerie {
    /// Name, labels and attributes.
    pub metadata: Metadata,
    /// Timestamps, in time units.
    pub ticks: Vec<i64>,
    /// GeoXP points, once a datapoint has a location (`NO_LOCATION` elsewhere).
    pub locations: Option<Vec<i64>>,
    /// Elevations, once a datapoint has one (`NO_ELEVATION` elsewhere).
    pub elevations: Option<Vec<i64>>,
    /// The values, one per tick.
    pub values: Values,
    /// Bucket span of a bucketized series (`0` otherwise).
    pub bucketspan: i64,
    /// Bucket count of a bucketized series (`0` otherwise).
    pub bucketcount: i64,
    /// Last bucket of a bucketized series (`0` otherwise).
    pub lastbucket: i64,
    /// Whether the ticks are known to be sorted (in the `reversed` direction).
    pub sorted: bool,
    /// Whether the sort order is descending.
    pub reversed: bool,
    /// Set by `RENAME` (the series no longer matches its original selector).
    pub renamed: bool,
}

impl Clone for GeoTimeSerie {
    /// `GeoTimeSerie.clone`: everything but the `renamed` flag.
    fn clone(&self) -> Self {
        GeoTimeSerie {
            metadata: self.metadata.clone(),
            ticks: self.ticks.clone(),
            locations: self.locations.clone(),
            elevations: self.elevations.clone(),
            values: self.values.clone(),
            bucketspan: self.bucketspan,
            bucketcount: self.bucketcount,
            lastbucket: self.lastbucket,
            sorted: self.sorted,
            reversed: self.reversed,
            renamed: false,
        }
    }
}

impl GeoTimeSerie {
    /// An empty, unnamed series (`new GeoTimeSerie()`).
    pub fn new() -> Self {
        GeoTimeSerie::default()
    }

    /// An empty, unnamed series with bucketization parameters
    /// (`new GeoTimeSerie(lastbucket, bucketcount, bucketspan, sizehint)`).
    pub fn with_buckets(lastbucket: i64, bucketcount: i64, bucketspan: i64) -> Self {
        GeoTimeSerie {
            bucketspan,
            bucketcount,
            lastbucket,
            ..GeoTimeSerie::default()
        }
    }

    /// Append datapoint `idx` of `source` (`GTSHelper.setValue` with the tick, location,
    /// elevation and value at that index).
    pub fn copy_datapoint(&mut self, source: &GeoTimeSerie, idx: usize) {
        self.set_value(
            source.tick_at(idx),
            source.location_at(idx),
            source.elevation_at(idx),
            &source.value_at(idx),
            false,
        );
    }

    /// Keep the datapoints at indexes `start..end` only.
    pub fn keep_range(&mut self, start: usize, end: usize) {
        self.ticks.truncate(end);
        self.ticks.drain(..start);
        if let Some(locations) = &mut self.locations {
            locations.truncate(end);
            locations.drain(..start);
        }
        if let Some(elevations) = &mut self.elevations {
            elevations.truncate(end);
            elevations.drain(..start);
        }
        self.values.keep_range(start, end);
    }

    /// `GTSHelper.subSerie(gts, start, stop, false)`: a new series with the datapoints whose
    /// tick lies in `[start, stop]`, carrying the name, labels and attributes but not the
    /// bucketization. The series is sorted (ascending) in place beforehand.
    #[must_use]
    pub fn subserie(&mut self, start: i64, stop: i64) -> GeoTimeSerie {
        // Warp 10 only sorts when there is something to extract.
        if !self.ticks.is_empty() && start <= stop {
            self.sort(false);
        }
        let (first, end) = self.window_range(start, stop);
        let mut sub = GeoTimeSerie {
            metadata: Metadata {
                name: self.metadata.name.clone(),
                labels: self.metadata.labels.clone(),
                attributes: self.metadata.attributes.clone(),
                ..Metadata::default()
            },
            ..self.clone()
        };
        sub.bucketspan = 0;
        sub.bucketcount = 0;
        sub.lastbucket = 0;
        sub.keep_range(first, end);
        if first == end {
            // An empty result is a fresh series in Warp 10: untyped, not flagged as sorted.
            sub.values = Values::Undefined;
            sub.locations = None;
            sub.elevations = None;
            sub.sorted = false;
            sub.reversed = false;
        }
        sub
    }

    /// The indexes `first..end` of the datapoints of a series sorted in ascending order whose
    /// tick lies in `[start, stop]`, searched like `subSerie` does (binary searches then
    /// scans over the duplicates of the bounds); `(0, 0)` when there is none.
    pub fn window_range(&self, start: i64, stop: i64) -> (usize, usize) {
        if self.ticks.is_empty() || start > stop {
            return (0, 0);
        }
        let n = self.ticks.len() as i64;
        let mut lastidx = binary_search_range(&self.ticks, 0, n, stop);
        if lastidx == -1 {
            return (0, 0);
        } else if lastidx < 0 {
            lastidx = -lastidx - 2;
        } else if lastidx < n - 1 {
            let mut lastlastidx = lastidx + 1;
            while lastlastidx < n && self.ticks[lastlastidx as usize] == stop {
                lastlastidx += 1;
            }
            lastidx = lastlastidx - 1;
        }
        let mut firstidx = binary_search_range(&self.ticks, 0, lastidx + 1, start);
        if firstidx == -n - 1 {
            return (0, 0);
        } else if firstidx < 0 {
            firstidx = -firstidx - 1;
        } else if firstidx > 0 {
            let mut firstfirstidx = firstidx - 1;
            while firstfirstidx >= 0 && self.ticks[firstfirstidx as usize] == start {
                firstfirstidx -= 1;
            }
            firstidx = firstfirstidx + 1;
        }
        if firstidx > lastidx {
            return (0, 0);
        }
        (firstidx as usize, lastidx as usize + 1)
    }

    /// A shared handle on `self`.
    pub fn shared(self) -> Gts {
        Rc::new(RefCell::new(self))
    }

    /// `GTSHelper.clear`: drop every datapoint and the type, keeping the metadata, the
    /// bucketization parameters and the sort flags.
    pub fn clear(&mut self) {
        self.ticks = Vec::new();
        self.locations = None;
        self.elevations = None;
        self.values = Values::Undefined;
    }

    /// Number of datapoints (`GeoTimeSerie.size`).
    pub fn size(&self) -> usize {
        self.ticks.len()
    }

    /// The type of the values.
    pub fn type_of(&self) -> Type {
        self.values.type_of()
    }

    /// `GTSHelper.isBucketized`: bucket span, count and last bucket all set.
    pub fn is_bucketized(&self) -> bool {
        self.bucketcount != 0 && self.bucketspan != 0 && self.lastbucket != 0
    }

    /// The name (`null` when the series was never named).
    pub fn name(&self) -> Option<&str> {
        self.metadata.name.as_deref()
    }

    /// `GTSHelper.tickAtIndex`: `Long.MIN_VALUE` when out of range.
    pub fn tick_at(&self, idx: usize) -> i64 {
        self.ticks.get(idx).copied().unwrap_or(i64::MIN)
    }

    /// `GTSHelper.locationAtIndex`: `NO_LOCATION` when out of range or without locations.
    pub fn location_at(&self, idx: usize) -> i64 {
        self.locations
            .as_ref()
            .and_then(|l| l.get(idx).copied())
            .unwrap_or(NO_LOCATION)
    }

    /// `GTSHelper.elevationAtIndex`: `NO_ELEVATION` when out of range or without elevations.
    pub fn elevation_at(&self, idx: usize) -> i64 {
        self.elevations
            .as_ref()
            .and_then(|e| e.get(idx).copied())
            .unwrap_or(NO_ELEVATION)
    }

    /// `GTSHelper.valueAtIndex`: `null` when out of range.
    pub fn value_at(&self, idx: usize) -> Value {
        self.values.get(idx)
    }

    /// `GTSHelper.setValue`: add a datapoint, or replace the value at `tick` when `overwrite`
    /// is set and the tick exists. `null` values and values of unsupported types are ignored;
    /// the first value fixes the type of the series and later ones are converted to it.
    pub fn set_value(
        &mut self,
        tick: i64,
        location: i64,
        elevation: i64,
        value: &Value,
        overwrite: bool,
    ) {
        let value = match value {
            Value::Boolean(b) => Scalar::Boolean(*b),
            Value::Long(l) => Scalar::Long(*l),
            Value::Double(d) => Scalar::Double(*d),
            Value::BigDecimal(bd) => Scalar::Big(Rc::clone(bd)),
            Value::String(s) => Scalar::String(Rc::clone(s)),
            // `new String(bytes, ISO_8859_1)`
            Value::Bytes(bytes) => Scalar::String(Rc::from(
                bytes.iter().map(|b| *b as char).collect::<String>(),
            )),
            Value::Null => return,
            // Ignored, but Warp 10 still fixes the type of an untyped series to BOOLEAN.
            _ => {
                if self.type_of() == Type::Undefined {
                    self.values = Values::Boolean(Vec::new());
                }
                return;
            }
        };
        self.set_scalar(tick, location, elevation, &value, overwrite);
    }

    /// `GTSHelper.setValue` of a `BigDecimal` (appended, never overwriting): converted to the
    /// type of the series, an untyped series becoming a `DOUBLE` one.
    pub(crate) fn set_decimal(&mut self, tick: i64, location: i64, elevation: i64, value: Decimal) {
        self.set_scalar(tick, location, elevation, &Scalar::Decimal(value), false);
    }

    fn set_scalar(
        &mut self,
        tick: i64,
        location: i64,
        elevation: i64,
        value: &Scalar,
        overwrite: bool,
    ) {
        let n = self.size();
        let idx = if overwrite {
            self.index_of_tick(tick).unwrap_or(n)
        } else {
            n
        };
        if idx == n {
            // Keep the `sorted` flag when the new tick extends the order.
            match n {
                0 => {
                    self.sorted = true;
                    self.reversed = false;
                }
                1 => {
                    self.sorted = true;
                    self.reversed = self.ticks[0] > tick;
                }
                _ if self.sorted => {
                    let last = self.ticks[n - 1];
                    self.sorted = if self.reversed {
                        last >= tick
                    } else {
                        last <= tick
                    };
                }
                _ => {}
            }
        }
        if location != NO_LOCATION && self.locations.is_none() {
            self.locations = Some(vec![NO_LOCATION; n]);
        }
        if elevation != NO_ELEVATION && self.elevations.is_none() {
            self.elevations = Some(vec![NO_ELEVATION; n]);
        }
        self.values.store(idx, value);
        put(&mut self.ticks, idx, tick);
        if let Some(locations) = &mut self.locations {
            put(locations, idx, location);
        }
        if let Some(elevations) = &mut self.elevations {
            put(elevations, idx, elevation);
        }
    }

    /// The index of the first datapoint at `tick`, by binary search when the series is sorted
    /// (`GTSHelper.binarySearchTick` with `FIRST`), by a scan otherwise.
    fn index_of_tick(&self, tick: i64) -> Option<usize> {
        if !self.sorted {
            return self.ticks.iter().position(|t| *t == tick);
        }
        let mut low = 0i64;
        let mut high = self.size() as i64 - 1;
        let mut found = None;
        while low <= high {
            let mid = (low + high) >> 1;
            let mut comp = self.ticks[mid as usize].cmp(&tick);
            if self.reversed {
                comp = comp.reverse();
            }
            match comp {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid - 1,
                std::cmp::Ordering::Equal => {
                    found = Some(mid as usize);
                    high = mid - 1;
                }
            }
        }
        found
    }

    /// `GTSHelper.sort`: sort the datapoints by tick, descending when `reversed`. A series
    /// already sorted the other way is simply reversed; the quicksort used otherwise is the
    /// one of Warp 10, so that datapoints sharing a tick end up in the same order.
    pub fn sort(&mut self, reversed: bool) {
        if self.sorted && self.reversed != reversed {
            self.ticks.reverse();
            if let Some(locations) = &mut self.locations {
                locations.reverse();
            }
            if let Some(elevations) = &mut self.elevations {
                elevations.reverse();
            }
            self.values.reverse();
            self.reversed = reversed;
            return;
        }
        if !self.sorted {
            self.quicksort(reversed);
        }
        self.sorted = true;
        self.reversed = reversed;
    }

    /// `GTSHelper.fullsort`: sort by tick, then value, location and elevation (descending
    /// when `reversed`). A sorted series is only sorted within its runs of equal ticks, after
    /// being flipped if needed.
    pub fn fullsort(&mut self, reversed: bool) {
        let n = self.ticks.len();
        if self.sorted {
            if self.reversed != reversed {
                self.sort(reversed);
            }
            let mut ranges = Vec::new();
            let mut start = 0usize;
            for i in 1..n {
                if self.ticks[i] != self.ticks[start] {
                    if i - 1 > start {
                        ranges.push((start as i64, i as i64 - 1));
                    }
                    start = i;
                }
            }
            if start + 1 < n {
                ranges.push((start as i64, n as i64 - 1));
            }
            self.full_quicksort(ranges, reversed);
        } else {
            self.full_quicksort(vec![(0, n as i64 - 1)], reversed);
        }
        self.sorted = true;
        self.reversed = reversed;
    }

    /// `GTSHelper.compareAllAtTick`: tick, then value (`<` / `>`, so `NaN`s compare equal),
    /// then location and elevation (absent ones first).
    fn compare_all_at(&self, a: usize, b: usize) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        fn absent_first(x: i64, y: i64, absent: i64) -> Ordering {
            match x.cmp(&y) {
                Ordering::Less if y == absent => Ordering::Greater,
                Ordering::Greater if x == absent => Ordering::Less,
                other => other,
            }
        }
        fn partial<T: PartialOrd>(x: &T, y: &T) -> Ordering {
            x.partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        let by_value = match &self.values {
            Values::Long(v) => partial(&v[a], &v[b]),
            Values::Double(v) => partial(&v[a], &v[b]),
            Values::Boolean(v) => v[a].cmp(&v[b]),
            // `String.compareTo` decides, whatever the locations and elevations.
            Values::String(v) => {
                return self.ticks[a]
                    .cmp(&self.ticks[b])
                    .then_with(|| v[a].encode_utf16().cmp(v[b].encode_utf16()));
            }
            Values::Undefined => Ordering::Equal,
        };
        self.ticks[a]
            .cmp(&self.ticks[b])
            .then(by_value)
            .then_with(|| {
                self.locations
                    .as_ref()
                    .map_or(Ordering::Equal, |l| absent_first(l[a], l[b], NO_LOCATION))
            })
            .then_with(|| {
                self.elevations
                    .as_ref()
                    .map_or(Ordering::Equal, |e| absent_first(e[a], e[b], NO_ELEVATION))
            })
    }

    /// `GTSHelper.fullquicksort`: the iterative quicksort of `quicksort` on the given index
    /// ranges, comparing every element of the datapoints with the (tracked) pivot datapoint.
    fn full_quicksort(&mut self, mut ranges: Vec<(i64, i64)>, reversed: bool) {
        if self.ticks.is_empty() {
            return;
        }
        let compare = |gts: &GeoTimeSerie, a: i64, b: i64| {
            let ordering = gts.compare_all_at(a as usize, b as usize);
            if reversed {
                ordering.reverse()
            } else {
                ordering
            }
        };
        let mut next = 0;
        while next < ranges.len() {
            let (low, high) = ranges[next];
            next += 1;
            let (mut i, mut j) = (low, high);
            let mut pivot = low + (high - low) / 2;
            while i <= j {
                while compare(self, i, pivot).is_lt() {
                    i += 1;
                }
                while compare(self, j, pivot).is_gt() {
                    j -= 1;
                }
                if i <= j {
                    if i != j {
                        let (a, b) = (i as usize, j as usize);
                        self.ticks.swap(a, b);
                        if let Some(locations) = &mut self.locations {
                            locations.swap(a, b);
                        }
                        if let Some(elevations) = &mut self.elevations {
                            elevations.swap(a, b);
                        }
                        if let Some(mut values) = self.values.column() {
                            values.swap(a, b);
                        }
                        if pivot == i {
                            pivot = j;
                        } else if pivot == j {
                            pivot = i;
                        }
                    }
                    i += 1;
                    j -= 1;
                }
            }
            if low < j {
                ranges.push((low, j));
            }
            if i < high {
                ranges.push((i, high));
            }
        }
    }

    /// `GTSHelper.quicksort`: iterative Hoare partitioning around the middle tick. An untyped
    /// series (no datapoint) and a typed one left empty by ignored values have nothing to
    /// sort.
    fn quicksort(&mut self, reversed: bool) {
        let Some(mut values) = self.values.column() else {
            return;
        };
        let ticks = &mut self.ticks;
        if ticks.is_empty() {
            return;
        }
        let mut ranges = vec![(0i64, ticks.len() as i64 - 1)];
        let mut next = 0;
        while next < ranges.len() {
            let (low, high) = ranges[next];
            next += 1;
            let (mut i, mut j) = (low, high);
            let pivot = ticks[(low + (high - low) / 2) as usize];
            while i <= j {
                while before(ticks[i as usize], pivot, reversed) {
                    i += 1;
                }
                while before(pivot, ticks[j as usize], reversed) {
                    j -= 1;
                }
                if i <= j {
                    if i != j {
                        let (i, j) = (i as usize, j as usize);
                        ticks.swap(i, j);
                        if let Some(locations) = &mut self.locations {
                            locations.swap(i, j);
                        }
                        if let Some(elevations) = &mut self.elevations {
                            elevations.swap(i, j);
                        }
                        values.swap(i, j);
                    }
                    i += 1;
                    j -= 1;
                }
            }
            if low < j {
                ranges.push((low, j));
            }
            if i < high {
                ranges.push((i, high));
            }
        }
    }

    /// A series with the same metadata and bucketization holding the datapoints at the given
    /// `indexes` of `self`, in that order (flags recomputed by the appends).
    #[must_use]
    pub fn select(&self, indexes: &[usize]) -> GeoTimeSerie {
        let mut out = self.clone_empty();
        for &i in indexes {
            out.copy_datapoint(self, i);
        }
        out
    }

    /// `GTSHelper.merge`: append the datapoints of `other` to `self`, which keeps its metadata
    /// and bucketization. An untyped `self` takes the type of `other`; otherwise both must have
    /// the same type.
    pub fn merge(&mut self, other: &GeoTimeSerie) -> Result<(), SeriesError> {
        let base_type = self.type_of();
        if base_type != Type::Undefined && base_type != other.type_of() {
            return Err(SeriesError::MergeIncompatibleTypes);
        }
        let extra_n = other.size();
        if extra_n == 0 {
            return Ok(());
        }
        let base_n = self.size();
        if base_n == 0 {
            self.sorted = other.sorted;
            self.reversed = other.reversed;
        } else if self.sorted && other.sorted && self.reversed == other.reversed {
            let last = self.ticks[base_n - 1];
            self.sorted = if self.reversed {
                last >= other.ticks[0]
            } else {
                last <= other.ticks[0]
            };
        } else {
            self.sorted = false;
        }
        append_column(
            &mut self.locations,
            base_n,
            other.locations.as_deref(),
            extra_n,
            NO_LOCATION,
        );
        append_column(
            &mut self.elevations,
            base_n,
            other.elevations.as_deref(),
            extra_n,
            NO_ELEVATION,
        );
        self.ticks.extend_from_slice(&other.ticks);
        match (&mut self.values, &other.values) {
            (Values::Long(v), Values::Long(extra)) => v.extend_from_slice(extra),
            (Values::Double(v), Values::Double(extra)) => v.extend_from_slice(extra),
            (Values::Boolean(v), Values::Boolean(extra)) => v.extend_from_slice(extra),
            (Values::String(v), Values::String(extra)) => v.extend_from_slice(extra),
            (base, extra) => *base = extra.clone(),
        }
        Ok(())
    }

    /// `GTSHelper.valueSort`: order the datapoints by value then tick (descending when
    /// `reversed`), in place, with the quicksort of Warp 10 (so that `NaN`s, which compare
    /// with nothing, land where they do in Warp 10). A `BOOLEAN` series is split into its
    /// `false` and `true` datapoints (each sorted by tick) and reassembled. The series is no
    /// longer flagged as sorted.
    pub fn value_sort(&mut self, reversed: bool) {
        self.sorted = false;
        let order = match &self.values {
            Values::Undefined => return,
            Values::Boolean(_) => None,
            Values::Long(v) => Some(value_sort_permutation(&self.ticks, reversed, |a, b| {
                v[a].partial_cmp(&v[b])
            })),
            Values::Double(v) => Some(value_sort_permutation(&self.ticks, reversed, |a, b| {
                v[a].partial_cmp(&v[b])
            })),
            Values::String(v) => Some(value_sort_permutation(&self.ticks, reversed, |a, b| {
                v[a].encode_utf16().partial_cmp(v[b].encode_utf16())
            })),
        };
        let Some(order) = order else {
            self.boolean_value_sort(reversed);
            return;
        };
        let mut sorted = self.select(&order);
        sorted.sorted = false;
        sorted.reversed = self.reversed;
        sorted.renamed = self.renamed;
        *self = sorted;
    }

    /// `GTSHelper.quicksortByValue` on a `BOOLEAN` series: `booleanGTSSplit`, a tick sort of
    /// each half that is not flagged as sorted, then the `false` datapoints followed by the
    /// `true` ones (the other way round when `reversed`), each half read backwards when its
    /// (possibly stale) `reversed` flag does not match.
    fn boolean_value_sort(&mut self, reversed: bool) {
        let mut halves = [self.clone_empty(), self.clone_empty()];
        for i in 0..self.size() {
            let half = usize::from(self.value_at(i) == Value::Boolean(true));
            halves[half].copy_datapoint(self, i);
        }
        for half in &mut halves {
            if !half.sorted {
                half.quicksort(reversed);
            }
        }
        if reversed {
            halves.swap(0, 1);
        }
        let renamed = self.renamed;
        let mut out = self.clone_empty();
        for half in &halves {
            if half.reversed == reversed {
                for j in 0..half.size() {
                    out.copy_datapoint(half, j);
                }
            } else {
                for j in (0..half.size()).rev() {
                    out.copy_datapoint(half, j);
                }
            }
        }
        out.sorted = false;
        out.reversed = self.reversed;
        out.renamed = renamed;
        *self = out;
    }

    /// `GeoTimeSerie.cloneEmpty`: the metadata and bucketization parameters without any
    /// datapoint (nor type).
    #[must_use]
    pub fn clone_empty(&self) -> GeoTimeSerie {
        GeoTimeSerie {
            metadata: self.metadata.clone(),
            bucketspan: self.bucketspan,
            bucketcount: self.bucketcount,
            lastbucket: self.lastbucket,
            ..GeoTimeSerie::default()
        }
    }

    /// `GTSHelper.firsttick`: the first bucket of a bucketized series, else the smallest tick
    /// (`Long.MAX_VALUE` for an empty series).
    pub fn first_tick(&self) -> i64 {
        if self.is_bucketized() {
            return self
                .lastbucket
                .wrapping_sub((self.bucketcount - 1).wrapping_mul(self.bucketspan));
        }
        if self.sorted && !self.ticks.is_empty() {
            return if self.reversed {
                self.ticks[self.size() - 1]
            } else {
                self.ticks[0]
            };
        }
        self.ticks.iter().copied().min().unwrap_or(i64::MAX)
    }

    /// `GTSHelper.lasttick`: the last bucket of a bucketized series, else the greatest tick
    /// (`Long.MIN_VALUE` for an empty series).
    pub fn last_tick(&self) -> i64 {
        if self.is_bucketized() {
            return self.lastbucket;
        }
        if self.sorted && !self.ticks.is_empty() {
            return if self.reversed {
                self.ticks[0]
            } else {
                self.ticks[self.size() - 1]
            };
        }
        self.ticks.iter().copied().max().unwrap_or(i64::MIN)
    }

    /// `GTSHelper.rename`: set the name, or append to it when `name` starts with `+`.
    pub fn rename(&mut self, name: &str) {
        self.metadata.rename(name);
        self.renamed = true;
    }
}

impl GeoTimeSerie {
    /// `GeoTimeSerie.dump`: the series in the GTS input format, one
    /// `tick/lat:lon/elev value` line per datapoint (CR LF terminated), the first one carrying
    /// ` name{labels}{attributes} ` and the next ones starting with `=`.
    pub fn dump(&self) -> String {
        let encoded_map = |map: &IndexMap<String, String>| {
            let entries: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
                .collect();
            format!("{{{}}}", entries.join(","))
        };
        let class_and_labels = format!(
            " {}{}{} ",
            url_encode(self.name().unwrap_or_default()),
            encoded_map(&self.metadata.labels),
            encoded_map(&self.metadata.attributes)
        );
        let mut out = String::new();
        for i in 0..self.size() {
            if i > 0 {
                out.push('=');
            }
            out.push_str(&self.ticks[i].to_string());
            out.push('/');
            let location = self.location_at(i);
            if location != NO_LOCATION {
                let (lat, lon) = geoxp::from_geoxp_point(location);
                out.push_str(&double_to_text(lat));
                out.push(':');
                out.push_str(&double_to_text(lon));
            }
            out.push('/');
            let elevation = self.elevation_at(i);
            if elevation != NO_ELEVATION {
                out.push_str(&elevation.to_string());
            }
            out.push_str(if i == 0 { &class_and_labels } else { " " });
            encode_value(&mut out, &self.value_at(i));
            out.push_str("\r\n");
        }
        out
    }
}

/// `Arrays.binarySearch`: the index of `key` in the sorted `ticks` (whichever of equal ticks
/// Java's loop lands on), `None` when absent.
pub fn binary_search(ticks: &[i64], key: i64) -> Option<usize> {
    position(
        binary_search_range(ticks, 0, ticks.len() as i64, key),
        ticks.len(),
    )
}

/// `Arrays.binarySearch(ticks, from, to, key)`: the index of `key` in `ticks[from..to]`, or
/// `-(insertion point) - 1` when absent.
pub fn binary_search_range(ticks: &[i64], from: i64, to: i64, key: i64) -> i64 {
    let mut low = from;
    let mut high = to - 1;
    while low <= high {
        let mid = (low + high) >> 1;
        match ticks[mid as usize].cmp(&key) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid - 1,
            std::cmp::Ordering::Equal => return mid,
        }
    }
    -(low + 1)
}

/// Strict ordering of two ticks in the requested direction.
fn before(a: i64, b: i64, reversed: bool) -> bool {
    if reversed { a > b } else { a < b }
}

/// The order `GTSHelper.quicksortByValue` leaves the datapoints in, as the list of their
/// original indexes: the iterative Hoare partitioning of Warp 10 driven by `cmp` on the
/// values (`None` when they do not compare, like `NaN`s) then by the ticks.
fn value_sort_permutation(
    ticks: &[i64],
    reversed: bool,
    cmp: impl Fn(usize, usize) -> Option<std::cmp::Ordering>,
) -> Vec<usize> {
    let n = ticks.len();
    let mut order: Vec<usize> = (0..n).collect();
    if n == 0 {
        return order;
    }
    // `a` strictly before `b` in the requested direction (value, then tick).
    let before = |a: usize, b: usize| {
        let (a, b) = if reversed { (b, a) } else { (a, b) };
        match cmp(a, b) {
            Some(std::cmp::Ordering::Less) => true,
            Some(std::cmp::Ordering::Equal) => ticks[a] < ticks[b],
            _ => false,
        }
    };
    let mut ranges = vec![(0i64, n as i64 - 1)];
    let mut next = 0;
    while next < ranges.len() {
        let (low, high) = ranges[next];
        next += 1;
        let (mut i, mut j) = (low, high);
        let pivot = order[(low + (high - low) / 2) as usize];
        while i <= j {
            while before(order[i as usize], pivot) {
                i += 1;
            }
            while before(pivot, order[j as usize]) {
                j -= 1;
            }
            if i <= j {
                order.swap(i as usize, j as usize);
                i += 1;
                j -= 1;
            }
        }
        if low < j {
            ranges.push((low, j));
        }
        if i < high {
            ranges.push((i, high));
        }
    }
    order
}

/// `GTSHelper.encodeValue`: the text form of a value in the GTS input format.
pub fn encode_value(out: &mut String, value: &Value) {
    match value {
        Value::Long(l) => out.push_str(&l.to_string()),
        Value::Double(d) => out.push_str(&double_to_text(*d)),
        Value::Boolean(b) => out.push(if *b { 'T' } else { 'F' }),
        Value::String(s) => {
            out.push('\'');
            out.push_str(&url_encode(s));
            out.push('\'');
        }
        Value::Bytes(bytes) => {
            out.push_str("b64:");
            out.push_str(&base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes));
        }
        _ => {}
    }
}

impl fmt::Display for GeoTimeSerie {
    /// `GeoTimeSerie.toString`: the name and labels, then one `=tick/lat:lon/elev value`
    /// line per datapoint.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::new();
        if let Some(name) = &self.metadata.name {
            out.push_str(&url_encode(name));
        }
        out.push('{');
        let labels: Vec<String> = self
            .metadata
            .labels
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
            .collect();
        out.push_str(&labels.join(","));
        out.push_str("}\n");
        for i in 0..self.size() {
            out.push('=');
            out.push_str(&self.ticks[i].to_string());
            out.push('/');
            let location = self.location_at(i);
            if location != NO_LOCATION {
                let (lat, lon) = geoxp::from_geoxp_point(location);
                out.push_str(&double_to_text(lat));
                out.push(':');
                out.push_str(&double_to_text(lon));
            }
            out.push('/');
            let elevation = self.elevation_at(i);
            if elevation != NO_ELEVATION {
                out.push_str(&elevation.to_string());
            }
            out.push(' ');
            encode_value(&mut out, &self.value_at(i));
            out.push('\n');
        }
        f.write_str(&out)
    }
}
