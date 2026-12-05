// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Behaviour of `STRINGFORMAT` derived from Warp 10 (Copyright 2018-2025 SenX S.A.S., Apache-2.0).

//! The date/time conversions (`%t` and `%T`) of `STRINGFORMAT`, applied to a `LONG` of epoch
//! milliseconds in UTC.
//!
//! Warp 10 formats them with `java.util.GregorianCalendar`: the Julian calendar before
//! 1582-10-15 and the Gregorian calendar after it, with the year of a date before the common era
//! written as an era year (`1 - y`). The day count is continuous across the switch.

use super::stringformat::{Locale, Names};

/// A validated Java date/time conversion suffix.
#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub(super) enum Suffix {
    Hour = b'H',
    Hour12 = b'I',
    HourPlain = b'k',
    Hour12Plain = b'l',
    Minute = b'M',
    Second = b'S',
    Millis = b'L',
    Nanos = b'N',
    AmPm = b'p',
    Offset = b'z',
    Zone = b'Z',
    EpochSeconds = b's',
    EpochMillis = b'Q',
    Month = b'B',
    ShortMonth = b'b',
    ShortMonthAlias = b'h',
    Weekday = b'A',
    ShortWeekday = b'a',
    Century = b'C',
    Year = b'Y',
    ShortYear = b'y',
    YearDay = b'j',
    MonthNumber = b'm',
    Day = b'd',
    DayPlain = b'e',
    ShortClock = b'R',
    Clock = b'T',
    AmPmClock = b'r',
    ShortDate = b'D',
    IsoDate = b'F',
    FullDate = b'c',
}

impl Suffix {
    /// Validates a suffix, retaining the original letter on error.
    pub(super) fn parse(c: char) -> Result<Self, crate::error::format::FormatError> {
        match c {
            'H' => Ok(Self::Hour),
            'I' => Ok(Self::Hour12),
            'k' => Ok(Self::HourPlain),
            'l' => Ok(Self::Hour12Plain),
            'M' => Ok(Self::Minute),
            'S' => Ok(Self::Second),
            'L' => Ok(Self::Millis),
            'N' => Ok(Self::Nanos),
            'p' => Ok(Self::AmPm),
            'z' => Ok(Self::Offset),
            'Z' => Ok(Self::Zone),
            's' => Ok(Self::EpochSeconds),
            'Q' => Ok(Self::EpochMillis),
            'B' => Ok(Self::Month),
            'b' => Ok(Self::ShortMonth),
            'h' => Ok(Self::ShortMonthAlias),
            'A' => Ok(Self::Weekday),
            'a' => Ok(Self::ShortWeekday),
            'C' => Ok(Self::Century),
            'Y' => Ok(Self::Year),
            'y' => Ok(Self::ShortYear),
            'j' => Ok(Self::YearDay),
            'm' => Ok(Self::MonthNumber),
            'd' => Ok(Self::Day),
            'e' => Ok(Self::DayPlain),
            'R' => Ok(Self::ShortClock),
            'T' => Ok(Self::Clock),
            'r' => Ok(Self::AmPmClock),
            'D' => Ok(Self::ShortDate),
            'F' => Ok(Self::IsoDate),
            'c' => Ok(Self::FullDate),
            _ => Err(crate::error::format::FormatError::UnknownDateTimeConversion(c)),
        }
    }

    /// Returns the original conversion letter.
    pub(super) fn letter(self) -> char {
        char::from(self as u8)
    }
}

const MILLIS_PER_DAY: i64 = 86_400_000;
/// The Julian day number of 1970-01-01.
const EPOCH_JDN: i64 = 2_440_588;
/// The Julian day number of 1582-10-15, the first day of the Gregorian calendar.
const GREGORIAN_START: i64 = 2_299_161;

/// The Julian day number of a date of the Julian calendar.
fn julian_jdn(year: i64, month: i64, day: i64) -> i64 {
    let a = (14 - month).div_euclid(12);
    let y = year + 4800 - a;
    let m = month + 12 * a - 3;
    day + (153 * m + 2).div_euclid(5) + 365 * y + y.div_euclid(4) - 32083
}

/// The Julian day number of a date of the Gregorian calendar.
fn gregorian_jdn(year: i64, month: i64, day: i64) -> i64 {
    let a = (14 - month).div_euclid(12);
    let y = year + 4800 - a;
    let m = month + 12 * a - 3;
    day + (153 * m + 2).div_euclid(5) + 365 * y + y.div_euclid(4) - y.div_euclid(100)
        + y.div_euclid(400)
        - 32045
}

/// The (astronomical year, month, day) of a Julian day number, in the calendar of that day.
fn calendar_date(jdn: i64) -> (i64, i64, i64) {
    if jdn >= GREGORIAN_START {
        let days = jdn + 32044;
        let centuries = (4 * days + 3).div_euclid(146_097);
        let century_day = days - (146_097 * centuries).div_euclid(4);
        let years = (4 * century_day + 3).div_euclid(1461);
        let year_day = century_day - (1461 * years).div_euclid(4);
        let month_index = (5 * year_day + 2).div_euclid(153);
        let day = year_day - (153 * month_index + 2).div_euclid(5) + 1;
        let month = month_index + 3 - 12 * month_index.div_euclid(10);
        let year = 100 * centuries + years - 4800 + month_index.div_euclid(10);
        (year, month, day)
    } else {
        let c = jdn + 32082;
        let d = (4 * c + 3).div_euclid(1461);
        let e = c - (1461 * d).div_euclid(4);
        let m = (5 * e + 2).div_euclid(153);
        let day = e - (153 * m + 2).div_euclid(5) + 1;
        let month = m + 3 - 12 * m.div_euclid(10);
        let year = d - 4800 + m.div_euclid(10);
        (year, month, day)
    }
}

/// The fields of a `GregorianCalendar` for one instant.
struct Time {
    /// The astronomical year (`0` is 1 BC).
    year: i64,
    month: i64,
    day: i64,
    day_of_year: i64,
    /// Sunday is 0.
    weekday: usize,
    hour: i64,
    minute: i64,
    second: i64,
    millis: i64,
    epoch_millis: i64,
}

impl Time {
    fn new(epoch_millis: i64) -> Time {
        let days = epoch_millis.div_euclid(MILLIS_PER_DAY);
        let of_day = epoch_millis.rem_euclid(MILLIS_PER_DAY);
        let jdn = days + EPOCH_JDN;
        let (year, month, day) = calendar_date(jdn);
        let start = if year > 1582 {
            gregorian_jdn(year, 1, 1)
        } else {
            julian_jdn(year, 1, 1)
        };
        Time {
            year,
            month,
            day,
            day_of_year: jdn - start + 1,
            // 1970-01-01 was a Thursday.
            weekday: (days + 4).rem_euclid(7) as usize,
            hour: of_day / 3_600_000,
            minute: of_day / 60_000 % 60,
            second: of_day / 1000 % 60,
            millis: of_day % 1000,
            epoch_millis,
        }
    }

    /// Render a validated conversion.
    fn field(&self, names: &Names, suffix: Suffix) -> String {
        let era = if self.year <= 0 {
            1 - self.year
        } else {
            self.year
        };
        let hour12 = match self.hour % 12 {
            0 => 12,
            hour => hour,
        };
        let ampm = if self.hour < 12 { names.am } else { names.pm };

        match suffix {
            Suffix::Hour => format!("{:02}", self.hour),
            Suffix::HourPlain => self.hour.to_string(),
            Suffix::Hour12 => format!("{hour12:02}"),
            Suffix::Hour12Plain => hour12.to_string(),
            Suffix::Minute => format!("{:02}", self.minute),
            Suffix::Second => format!("{:02}", self.second),
            Suffix::Millis => format!("{:03}", self.millis),
            Suffix::Nanos => format!("{:09}", self.millis * 1_000_000),
            Suffix::AmPm => ampm.to_owned(),
            Suffix::Offset => "+0000".to_owned(),
            Suffix::Zone => "GMT".to_owned(),
            Suffix::EpochSeconds => (self.epoch_millis / 1000).to_string(),
            Suffix::EpochMillis => self.epoch_millis.to_string(),
            Suffix::Month => names.months[(self.month - 1) as usize].to_owned(),
            Suffix::ShortMonth | Suffix::ShortMonthAlias => {
                names.short_months[(self.month - 1) as usize].to_owned()
            }
            Suffix::Weekday => names.days[self.weekday].to_owned(),
            Suffix::ShortWeekday => names.short_days[self.weekday].to_owned(),
            Suffix::Century => format!("{:02}", era / 100),
            Suffix::Year => format!("{era:04}"),
            Suffix::ShortYear => format!("{:02}", era % 100),
            Suffix::YearDay => format!("{:03}", self.day_of_year),
            Suffix::MonthNumber => format!("{:02}", self.month),
            Suffix::Day => format!("{:02}", self.day),
            Suffix::DayPlain => self.day.to_string(),
            Suffix::ShortClock => format!("{:02}:{:02}", self.hour, self.minute),
            Suffix::Clock => format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second),
            Suffix::AmPmClock => format!(
                "{hour12:02}:{:02}:{:02} {}",
                self.minute,
                self.second,
                ampm.to_uppercase()
            ),
            Suffix::ShortDate => format!("{:02}/{:02}/{:02}", self.month, self.day, era % 100),
            Suffix::IsoDate => format!("{era:04}-{:02}-{:02}", self.month, self.day),
            Suffix::FullDate => format!(
                "{} {} {:02} {:02}:{:02}:{:02} GMT {era:04}",
                names.short_days[self.weekday],
                names.short_months[(self.month - 1) as usize],
                self.day,
                self.hour,
                self.minute,
                self.second
            ),
        }
    }
}

/// The text of the date/time conversion `suffix` (the letter after `%t`) of the instant
/// `epoch_millis`, in `locale`.
pub(super) fn format_datetime(locale: Locale, suffix: Suffix, epoch_millis: i64) -> String {
    Time::new(epoch_millis).field(locale.names, suffix)
}
