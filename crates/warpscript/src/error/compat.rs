// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! Warp 10 compatibility of the errors: the Java exception class a script reads in the `type`
//! of `ERROR`. Nothing else in the crate names a Java class of an error.

use super::aggregator::AggregatorError;
use super::call::CallError;
use super::fault::{BoundsError, ResourceError};
use super::geo::GeoError;
use super::geojson::{GeoJsonError, StringTarget};
use super::geometry::GeometryError;
use super::gml::GmlError;
use super::math::MathError;
use super::processing::ProcessingError;
use super::text::ReplacementClass;
use super::{Class, Error};
use crate::encoder::EncoderError;
use crate::pickle::PickleError;
use crate::thrift::ThriftError;
use crate::unpickle::PyKind;
use crate::value::ValueKind;

/// `WarpScriptException`, the exception of every failure Warp 10 reports itself.
const WARP_SCRIPT_EXCEPTION: &str = "io.warp10.script.WarpScriptException";

// The Java names that the messages of Warp 10 quote. The errors of the crate use these constants
// in their wording, so that the names are spelled out in this module only.

/// `java.io.IOException`.
pub const JAVA_IO_EXCEPTION: &str = "java.io.IOException";
/// `java.io.UnsupportedEncodingException`.
pub const JAVA_UNSUPPORTED_ENCODING_EXCEPTION: &str = "java.io.UnsupportedEncodingException";
/// `java.lang.Object`.
pub const JAVA_OBJECT: &str = "java.lang.Object";
/// `java.lang.String`.
pub const JAVA_STRING: &str = "java.lang.String";
/// `java.lang.NullPointerException`.
pub const JAVA_NULL_POINTER_EXCEPTION: &str = "java.lang.NullPointerException";
/// `java.lang.NoSuchMethodException`.
pub const JAVA_NO_SUCH_METHOD_EXCEPTION: &str = "java.lang.NoSuchMethodException";
/// `java.lang.ClassCastException`.
pub const JAVA_CLASS_CAST_EXCEPTION: &str = "java.lang.ClassCastException";
/// `java.lang.IllegalArgumentException`.
pub const JAVA_ILLEGAL_ARGUMENT_EXCEPTION: &str = "java.lang.IllegalArgumentException";
/// `java.lang.reflect.InvocationTargetException`.
pub const JAVA_INVOCATION_TARGET_EXCEPTION: &str = "java.lang.reflect.InvocationTargetException";
/// `java.util.LinkedHashMap`.
pub const JAVA_LINKED_HASH_MAP: &str = "java.util.LinkedHashMap";
/// The type of the properties of a feature, as Jackson writes it.
pub const JAVA_PROPERTIES_TYPE: &str = "java.util.LinkedHashMap<java.lang.String,java.lang.Object>";
/// `org.wololo.geojson`, the package of the GeoJSON binding of Warp 10.
pub const GEOJSON_PACKAGE: &str = "org.wololo.geojson";
/// `org.wololo.geojson.Geometry`, the abstract class of the geometries.
pub const GEOMETRY_CLASS: &str = "org.wololo.geojson.Geometry";
/// `[Lorg.wololo.geojson.Geometry;`, how Jackson writes a `Geometry[]`.
pub const GEOMETRY_ARRAY_DESCRIPTOR: &str = "[Lorg.wololo.geojson.Geometry;";

/// The Java class of a failure of the GeoJSON reader, as Jackson names the exception it throws.
fn geojson_class(err: &GeoJsonError) -> &'static str {
    match err {
        GeoJsonError::Syntax {
            end_of_input: true, ..
        } => "com.fasterxml.jackson.core.io.JsonEOFException",
        GeoJsonError::Syntax { .. } => "com.fasterxml.jackson.core.JsonParseException",
        GeoJsonError::NoClass(_) => "java.lang.ClassNotFoundException",
        GeoJsonError::AbstractClass
        | GeoJsonError::NoStringConstructor {
            target: StringTarget::Doubles(_) | StringTarget::Geometries,
            ..
        } => "com.fasterxml.jackson.databind.exc.InvalidDefinitionException",
        GeoJsonError::UnknownProperty { .. } => {
            "com.fasterxml.jackson.databind.exc.UnrecognizedPropertyException"
        }
        GeoJsonError::Mismatch { .. }
        | GeoJsonError::NoStringConstructor {
            target: StringTarget::Properties,
            ..
        } => "com.fasterxml.jackson.databind.exc.MismatchedInputException",
        GeoJsonError::NotANumber { .. } => {
            "com.fasterxml.jackson.databind.exc.InvalidFormatException"
        }
        GeoJsonError::UnknownTypeId { .. }
        | GeoJsonError::NotSubtype { .. }
        | GeoJsonError::MissingTypeId { .. } => {
            "com.fasterxml.jackson.databind.exc.InvalidTypeIdException"
        }
        GeoJsonError::NotAGeometry(_) => "java.lang.ClassCastException",
    }
}

/// The Java class of a failure of the GML or KML reader: the SAX parser's, or the JTS builder's.
fn gml_class(err: &GmlError) -> &'static str {
    match err {
        GmlError::Xml(_) => "org.xml.sax.SAXParseException",
        GmlError::Sax { .. } => "org.xml.sax.SAXException",
        GmlError::Illegal(_) => JAVA_ILLEGAL_ARGUMENT_EXCEPTION,
        GmlError::Cast { .. } => JAVA_CLASS_CAST_EXCEPTION,
        GmlError::Store(_) => "java.lang.ArrayStoreException",
        GmlError::Assertion => "com.vividsolutions.jts.util.AssertionFailedException",
    }
}

/// The Java class of the exception `err` stands for.
pub fn exception_class(err: &Error) -> &'static str {
    match err {
        Error::Call(CallError::MissingCapacity { .. })
        | Error::Aggregator(AggregatorError::NotNumeric(_))
        | Error::Geo(GeoError::InvalidGeoHash { .. }) => "java.lang.RuntimeException",
        Error::Context { .. }
        | Error::Line { .. }
        | Error::Usage { .. }
        | Error::Stack(_)
        | Error::Time(_)
        | Error::Series(_)
        | Error::Aggregator(_)
        | Error::Collection(_)
        | Error::Crypto(_)
        | Error::Platform(_)
        | Error::Call(_)
        | Error::Datastore(_)
        | Error::DatastoreAuthorization(_)
        | Error::TimeRange(_)
        | Error::Geo(_)
        | Error::Format(_)
        | Error::Wrapped { .. }
        | Error::NotFinite(_) => WARP_SCRIPT_EXCEPTION,
        Error::Processing(err) => processing_class(err),
        Error::Geometry(err) => geometry_class(err),
        Error::GeoJson(err) => geojson_class(err),
        Error::Gml(err) => gml_class(err),
        Error::Thrift(err) => thrift_class(err),
        Error::Encoder(err) => encoder_class(err),
        Error::Math(err) => math_class(err),
        Error::Pickle(err) => pickle_class(err),
        Error::Arithmetic(_) => "java.lang.ArithmeticException",
        Error::NumberFormat(_) => "java.lang.NumberFormatException",
        Error::Bounds(err) => bounds_class(err),
        Error::IllegalArgument(_) => "java.lang.IllegalArgumentException",
        Error::ResourceExhausted(err) => match err {
            ResourceError::StackOverflow => "java.lang.StackOverflowError",
            ResourceError::ArrayTooLong | ResourceError::OutOfMemory => {
                "java.lang.OutOfMemoryError"
            }
        },
        Error::Text(err) => match err.replacement_class() {
            Some(ReplacementClass::IndexOutOfBounds) => "java.lang.IndexOutOfBoundsException",
            Some(ReplacementClass::IllegalArgument) => "java.lang.IllegalArgumentException",
            None => WARP_SCRIPT_EXCEPTION,
        },
        Error::Io(_) | Error::Pgp(_) => "java.io.IOException",
        Error::Immutable => "java.lang.UnsupportedOperationException",
        Error::Parse { .. } => "java.text.ParseException",
        Error::Return => "io.warp10.script.WarpScriptReturnException",
        Error::Stop(_) => "io.warp10.script.WarpScriptStopException",
        Error::Break => "io.warp10.script.WarpScriptLoopBreakException",
        Error::Continue => "io.warp10.script.WarpScriptLoopContinueException",
        Error::Guarded(_) => "io.warp10.script.WarpScriptATCException",
        Error::EmptyStack => "io.warp10.script.InformativeEmptyStackException",
        Error::ClassCast { .. } => "java.lang.ClassCastException",
        Error::NullPointer => "java.lang.NullPointerException",
    }
}

/// The class of the exception a Processing failure stands for: Warp 10's own for a refused
/// argument, the JDK's for what Processing itself throws.
fn processing_class(err: &ProcessingError) -> &'static str {
    match err {
        ProcessingError::Arity { .. }
        | ProcessingError::Refused { .. }
        | ProcessingError::TooManyPixels { .. }
        | ProcessingError::PixelCount { .. }
        | ProcessingError::PixelNotLong { .. }
        | ProcessingError::NonPositiveMaximum
        | ProcessingError::Decode(_)
        | ProcessingError::Encode(_)
        | ProcessingError::UnsupportedFormat
        | ProcessingError::ChunkNotList
        | ProcessingError::ChunkNotMap { .. }
        | ProcessingError::ChunkFields { .. }
        | ProcessingError::UnknownChunk
        | ProcessingError::QualityType
        | ProcessingError::FontResolver => WARP_SCRIPT_EXCEPTION,
        ProcessingError::EmptyImage { .. }
        | ProcessingError::NegativeWidth
        | ProcessingError::ResizeWithoutSize
        | ProcessingError::FilterTakesNoParam { .. }
        | ProcessingError::PosterizeNeedsLevels
        | ProcessingError::PosterizeLevels
        | ProcessingError::QualityOutOfBounds => JAVA_ILLEGAL_ARGUMENT_EXCEPTION,
        ProcessingError::NegativeRegion => "java.lang.NegativeArraySizeException",
        ProcessingError::Svg(crate::processing::svg::SvgError::Xml { .. }) => {
            "org.xml.sax.SAXParseException"
        }
        ProcessingError::StyleUnderflow
        | ProcessingError::MatrixUnderflow
        | ProcessingError::MatrixOverflow
        | ProcessingError::BackgroundWithoutPixels
        | ProcessingError::ShapeState { .. }
        | ProcessingError::NullFont
        | ProcessingError::Svg(_) => "java.lang.RuntimeException",
        ProcessingError::OutOfMemory { .. } => "java.lang.OutOfMemoryError",
    }
}

/// The class of the JTS / JDK exception a geometry failure stands for.
fn geometry_class(err: &GeometryError) -> &'static str {
    match err {
        GeometryError::UnknownType { .. }
        | GeometryError::Expected { .. }
        | GeometryError::InvalidNumber { .. }
        | GeometryError::UnknownWkbType(_)
        | GeometryError::WkbMemberType(_) => "com.vividsolutions.jts.io.ParseException",
        GeometryError::LineStringTooShort
        | GeometryError::RingNotClosed
        | GeometryError::RingTooShort(_)
        | GeometryError::HolesWithoutShell
        | GeometryError::NullElement
        | GeometryError::CollectionArgument
        | GeometryError::EmptyPointWkb => "java.lang.IllegalArgumentException",
        GeometryError::UnknownGeometryType => {
            "com.vividsolutions.jts.util.AssertionFailedException"
        }
        GeometryError::Unsupported => "java.lang.UnsupportedOperationException",
        GeometryError::UnknownFormat => WARP_SCRIPT_EXCEPTION,
    }
}

/// The class of the `libthrift` / JDK exception a reader failure stands for.
fn thrift_class(err: &ThriftError) -> &'static str {
    match err {
        ThriftError::EndOfInput { .. } | ThriftError::MessageTooLarge => {
            "org.apache.thrift.transport.TTransportException"
        }
        ThriftError::NegativeLength(_)
        | ThriftError::UnrecognizedType(_)
        | ThriftError::UnknownCompactType(_) => "org.apache.thrift.protocol.TProtocolException",
        ThriftError::VarintOverrun { .. } => "java.lang.ArrayIndexOutOfBoundsException",
        ThriftError::NegativeBinaryLength => "java.lang.IndexOutOfBoundsException",
        ThriftError::SkipTooDeep => "java.lang.StackOverflowError",
    }
}

/// The name of `class`, as a `ClassCastException` message gives it.
pub fn class_name(class: Class) -> &'static str {
    match class {
        Class::Value(kind) => value_class(kind),
        Class::Number => "java.lang.Number",
        Class::Comparable => "java.lang.Comparable",
        Class::List => "java.util.List",
        Class::Integer => "java.lang.Integer",
        Class::ObjectArray => "[Ljava.lang.Object;",
        Class::Map => "java.util.Map",
        Class::HashMap => "java.util.HashMap",
        Class::TimeZone => "java.util.TimeZone",
        Class::ObjectConstructor => "net.razorvine.pickle.IObjectConstructor",
        Class::ArrayConstructor => "net.razorvine.pickle.objects.ArrayConstructor",
        Class::Pickled(kind) => py_class(kind),
        Class::Graphics => "processing.core.PGraphics",
        Class::Image => "processing.core.PImage",
        Class::Shape => "processing.core.PShape",
        Class::Font => "processing.core.PFont",
        Class::Coordinate => "com.vividsolutions.jts.geom.Coordinate",
        Class::CoordinateSequence => "com.vividsolutions.jts.geom.CoordinateSequence",
        Class::ArraySequence => "com.vividsolutions.jts.geom.impl.CoordinateArraySequence",
        Class::Envelope => "com.vividsolutions.jts.geom.Envelope",
        Class::Geometry => "com.vividsolutions.jts.geom.Geometry",
        Class::Point => "com.vividsolutions.jts.geom.Point",
        Class::LineString => "com.vividsolutions.jts.geom.LineString",
        Class::LinearRing => "com.vividsolutions.jts.geom.LinearRing",
        Class::Polygon => "com.vividsolutions.jts.geom.Polygon",
        Class::MultiPoint => "com.vividsolutions.jts.geom.MultiPoint",
        Class::MultiLineString => "com.vividsolutions.jts.geom.MultiLineString",
        Class::MultiPolygon => "com.vividsolutions.jts.geom.MultiPolygon",
        Class::GeometryCollection => "com.vividsolutions.jts.geom.GeometryCollection",
        Class::Double => "java.lang.Double",
    }
}

/// `getClass().getName()` of a value of `kind`.
pub fn value_class(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Null => "null",
        ValueKind::Boolean => "java.lang.Boolean",
        ValueKind::Long => "java.lang.Long",
        ValueKind::Double => "java.lang.Double",
        ValueKind::BigDecimal => "java.math.BigDecimal",
        ValueKind::Matrix => "org.apache.commons.math3.linear.Array2DRowRealMatrix",
        ValueKind::Vector => "org.apache.commons.math3.linear.ArrayRealVector",
        ValueKind::String => "java.lang.String",
        ValueKind::Bytes => "[B",
        ValueKind::BitSet => "java.util.BitSet",
        ValueKind::List => "java.util.ArrayList",
        ValueKind::Map => "java.util.LinkedHashMap",
        ValueKind::Set => "java.util.HashSet",
        ValueKind::Macro => "io.warp10.script.WarpScriptStack$Macro",
        ValueKind::Function => "io.warp10.script.NamedWarpScriptFunction",
        ValueKind::Mark => "io.warp10.script.WarpScriptStack$Mark",
        ValueKind::Context => "io.warp10.script.MemoryWarpScriptStack$StackContext",
        ValueKind::Counter => "java.util.concurrent.atomic.AtomicLong",
        ValueKind::Gts => "io.warp10.continuum.gts.GeoTimeSerie",
        ValueKind::Encoder => "io.warp10.continuum.gts.GTSEncoder",
        ValueKind::GeoShape => "com.geoxp.GeoXPLib$GeoXPShape",
        ValueKind::Key => "io.warp10.script.functions.ECPRIVATE$1",
        ValueKind::PgpSecretRing => "org.bouncycastle.openpgp.PGPSecretKeyRing",
        ValueKind::PgpPublicRing => "org.bouncycastle.openpgp.PGPPublicKeyRing",
        ValueKind::PgpKey => "org.bouncycastle.openpgp.PGPPublicKey",
        ValueKind::Graphics => "processing.core.PGraphicsJava2D",
        ValueKind::Image => "processing.core.PImage",
        ValueKind::Shape => "processing.core.PShapeJava2D",
        ValueKind::Font => "processing.core.PFont",
    }
}

/// The class of the exception a decoder failure stands for.
fn encoder_class(err: &EncoderError) -> &'static str {
    match err {
        EncoderError::UnsupportedValue(_)
        | EncoderError::InvalidStringLength
        | EncoderError::InvalidBoolean
        | EncoderError::InvalidCompressedContent(_) => "java.lang.RuntimeException",
        EncoderError::BufferUnderflow => "java.nio.BufferUnderflowException",
        EncoderError::VarintTooLong
        | EncoderError::PositionBeforeStart { .. }
        | EncoderError::PositionAfterLimit { .. } => "java.lang.IllegalArgumentException",
        EncoderError::NegativeStringLength(_) => "java.lang.NegativeArraySizeException",
        EncoderError::DecoderNotStarted => "java.io.IOException",
    }
}

/// The class of the Commons Math exception a failure stands for.
fn math_class(err: &MathError) -> &'static str {
    match err {
        MathError::TooManyIterations { .. } => {
            "org.apache.commons.math3.exception.TooManyIterationsException"
        }
        MathError::QrDecomposition { .. } => {
            "org.apache.commons.math3.exception.ConvergenceException"
        }
        MathError::NotStrictlyPositive { .. } => {
            "org.apache.commons.math3.exception.NotStrictlyPositiveException"
        }
        MathError::NotPositive { .. } => "org.apache.commons.math3.exception.NotPositiveException",
        MathError::NoData
        | MathError::EmptyPolynomialCoefficients
        | MathError::MatrixWithoutColumn => "org.apache.commons.math3.exception.NoDataException",
        MathError::OutOfRange { .. } => "org.apache.commons.math3.exception.OutOfRangeException",
        MathError::NoBracketing { .. } => {
            "org.apache.commons.math3.exception.NoBracketingException"
        }
        MathError::DimensionMismatch { .. } => {
            "org.apache.commons.math3.exception.DimensionMismatchException"
        }
        MathError::NonSquareMatrix { .. } => {
            "org.apache.commons.math3.linear.NonSquareMatrixException"
        }
        MathError::MatrixDimensionMismatch { .. } => {
            "org.apache.commons.math3.linear.MatrixDimensionMismatchException"
        }
        MathError::SingularMatrix => "org.apache.commons.math3.linear.SingularMatrixException",
        MathError::NonMonotonic { .. } => {
            "org.apache.commons.math3.exception.NonMonotonicSequenceException"
        }
        MathError::TooFewPoints(_)
        | MathError::TwoPointsRequired(_)
        | MathError::BandwidthTooSmall(_) => {
            "org.apache.commons.math3.exception.NumberIsTooSmallException"
        }
        MathError::NotFiniteNumber(_) => {
            "org.apache.commons.math3.exception.NotFiniteNumberException"
        }
    }
}

/// The class of the exception an index or size failure stands for.
fn bounds_class(err: &BoundsError) -> &'static str {
    match err {
        BoundsError::NegativeSize(_) => "java.lang.NegativeArraySizeException",
        BoundsError::ArrayIndex { .. } | BoundsError::ArrayRange(_) => {
            "java.lang.ArrayIndexOutOfBoundsException"
        }
        BoundsError::ListIndex { .. }
        | BoundsError::ListEnd(_)
        | BoundsError::NegativeBitIndex(_) => "java.lang.IndexOutOfBoundsException",
        BoundsError::StringIndex { .. }
        | BoundsError::StringSlice { .. }
        | BoundsError::StringEnd { .. }
        | BoundsError::StringRange { .. } => "java.lang.StringIndexOutOfBoundsException",
    }
}

/// The class of the exception a pickle failure stands for.
fn pickle_class(err: &PickleError) -> &'static str {
    match err {
        PickleError::PrematureEof | PickleError::ExpectedMoreBytes => "java.io.IOException",
        PickleError::HashRecursion
        | PickleError::ConversionTooDeep
        | PickleError::SaveRecursion => "java.lang.StackOverflowError",
        PickleError::PersistentIdNull | PickleError::NullArrayConstructor => {
            "java.lang.NullPointerException"
        }
        _ => "net.razorvine.pickle.PickleException",
    }
}

/// The class of an object Pyrolite unpickled.
pub fn py_class(kind: PyKind) -> &'static str {
    match kind {
        PyKind::Bool => "java.lang.Boolean",
        PyKind::Int => "java.lang.Integer",
        PyKind::Long => "java.lang.Long",
        PyKind::BigInteger => "java.math.BigInteger",
        PyKind::Float => "java.lang.Double",
        PyKind::Str => "java.lang.String",
        PyKind::Bytes => "[B",
        PyKind::Tuple => "[Ljava.lang.Object;",
        PyKind::IntArray => "[I",
        PyKind::List => "java.util.ArrayList",
        PyKind::Dict => "java.util.HashMap",
        PyKind::ClassDict => "net.razorvine.pickle.objects.ClassDict",
        PyKind::Set => "java.util.HashSet",
        PyKind::Decimal => "java.math.BigDecimal",
        PyKind::Complex => "net.razorvine.pickle.objects.ComplexNumber",
        PyKind::Calendar => "java.util.GregorianCalendar",
        PyKind::Time => "net.razorvine.pickle.objects.Time",
        PyKind::TimeDelta => "net.razorvine.pickle.objects.TimeDelta",
        PyKind::Zone => "sun.util.calendar.ZoneInfo",
        PyKind::Tzinfo => "net.razorvine.pickle.objects.Tzinfo",
        PyKind::ClassDictConstructor => "net.razorvine.pickle.objects.ClassDictConstructor",
        PyKind::ExceptionConstructor => "net.razorvine.pickle.objects.ExceptionConstructor",
        PyKind::AnyClassConstructor => "net.razorvine.pickle.objects.AnyClassConstructor",
        PyKind::ArrayConstructor => "net.razorvine.pickle.objects.ArrayConstructor",
        PyKind::ByteArrayConstructor => "net.razorvine.pickle.objects.ByteArrayConstructor",
        PyKind::SetConstructor => "net.razorvine.pickle.objects.SetConstructor",
        PyKind::DateTimeConstructor => "net.razorvine.pickle.objects.DateTimeConstructor",
        PyKind::TimeZoneConstructor => "net.razorvine.pickle.objects.TimeZoneConstructor",
        PyKind::Reconstructor => "net.razorvine.pickle.objects.Reconstructor",
        PyKind::AttrGetter => "net.razorvine.pickle.objects.OperatorAttrGetterForCalendarTz",
        PyKind::AttrGetterForTz => {
            "net.razorvine.pickle.objects.OperatorAttrGetterForCalendarTz$AttrGetterForTz"
        }
        PyKind::CalendarLocalizer => {
            "net.razorvine.pickle.objects.OperatorAttrGetterForCalendarTz$CalendarLocalizer"
        }
        PyKind::Exception => "net.razorvine.pickle.PythonException",
        PyKind::Object => "java.lang.Object",
    }
}

/// The classes of `kinds`, comma separated like a Java signature.
pub fn py_classes(kinds: &[PyKind]) -> String {
    kinds
        .iter()
        .map(|kind| py_class(*kind))
        .collect::<Vec<_>>()
        .join(", ")
}
