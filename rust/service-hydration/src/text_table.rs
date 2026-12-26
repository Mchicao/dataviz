use std::path::Path;

use chrono::{NaiveDate, NaiveTime};
use csv::ReaderBuilder;
use dataviz_pycompat::{parse_float, py_lower, strip};
use serde::Deserialize;

use crate::materialize::parse_integral_i64;
use crate::model::PackagedDataError;
use crate::table::ColumnData;

const DAY_MICROS: i64 = 86_400_000_000;
const WINDOWS_1252: [char; 32] = [
    '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}', '\u{8f}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}', '\u{178}',
];
const COMMA_LANGUAGES: [&str; 18] = [
    "bg", "cs", "da", "de", "el", "es", "fi", "fr", "hr", "it", "nb", "nl", "pl", "pt", "ru", "sk",
    "sv", "tr",
];
const POINT_REGIONS: [&str; 11] = [
    "CH", "DO", "GT", "HN", "LI", "MX", "NI", "PA", "PE", "SV", "US",
];

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct TextFormat {
    pub separator: String,
    pub charset: String,
    pub locale: String,
    pub header: bool,
}

fn decoded(bytes: &[u8], charset: &str) -> Result<String, PackagedDataError> {
    let malformed = || PackagedDataError::new("A packaged text file does not match its encoding");
    let wide = |bytes: &[u8], is_big: bool| {
        let (pairs, rest) = bytes.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(malformed());
        }
        let units: Vec<u16> = pairs
            .iter()
            .map(|pair| match is_big {
                true => u16::from_be_bytes(*pair),
                false => u16::from_le_bytes(*pair),
            })
            .collect();
        String::from_utf16(&units).map_err(|_| malformed())
    };
    match bytes {
        [0xef, 0xbb, 0xbf, rest @ ..] => {
            return String::from_utf8(rest.to_vec()).map_err(|_| malformed());
        }
        [0xff, 0xfe, rest @ ..] => return wide(rest, false),
        [0xfe, 0xff, rest @ ..] => return wide(rest, true),
        _ => {}
    }
    match charset.to_ascii_lowercase().as_str() {
        "" | "utf-8" | "us-ascii" => String::from_utf8(bytes.to_vec()).map_err(|_| malformed()),
        "utf-16" | "utf-16le" => wide(bytes, false),
        "utf-16be" => wide(bytes, true),
        "windows-1252" | "iso-8859-1" => Ok(bytes
            .iter()
            .map(|&byte| match byte {
                0x80..=0x9f => WINDOWS_1252[usize::from(byte - 0x80)],
                _ => char::from(byte),
            })
            .collect()),
        _ => Err(PackagedDataError::new(
            "A packaged text file uses an encoding that is not supported",
        )),
    }
}

pub(crate) fn read_text_rows(
    path: &Path,
    format: &TextFormat,
    max_rows: usize,
) -> Result<Vec<Vec<String>>, PackagedDataError> {
    let [separator] = *format.separator.as_bytes() else {
        return Err(PackagedDataError::new(
            "A packaged text file uses a separator that is not supported",
        ));
    };
    let bytes = std::fs::read(path)
        .map_err(|err| PackagedDataError::new(format!("Failed to open CSV: {err}")))?;
    let text = decoded(&bytes, &format.charset)?;
    ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(separator)
        .from_reader(text.as_bytes())
        .records()
        .take(max_rows.saturating_add(1))
        .map(|record| {
            record
                .map(|record| record.iter().map(ToOwned::to_owned).collect())
                .map_err(|err| PackagedDataError::new(format!("Failed to read CSV row: {err}")))
        })
        .collect()
}

fn uses_comma(locale: &str) -> bool {
    let (language, region) = locale.split_once(['_', '-']).unwrap_or((locale, ""));
    COMMA_LANGUAGES.contains(&language) && !POINT_REGIONS.contains(&region)
}

fn plain_number(text: &str, is_comma: bool) -> Option<String> {
    let currency = ['$', '\u{20ac}', '\u{a3}', '\u{a5}'];
    let (is_negative, body) = match text
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
    {
        Some(inner) => (true, inner),
        None => (false, text),
    };
    let body = body.trim_matches(currency).trim();
    let (is_negative, body) = match body.strip_prefix('-') {
        Some(rest) if !is_negative => (true, rest),
        _ => (is_negative, body.strip_prefix('+').unwrap_or(body)),
    };
    let body = body.trim_matches(currency).trim();
    let (point, groups): (char, &[char]) = match is_comma {
        true => (',', &['.', ' ', '\u{a0}', '\u{202f}']),
        false => ('.', &[',']),
    };
    let (whole, fraction) = body.split_once(point).unwrap_or((body, ""));
    let mut sections = whole.split(groups);
    let first = sections.next().unwrap_or("");
    let rest: Vec<&str> = sections.collect();
    let is_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !is_digits(first)
        || (!rest.is_empty() && !(1..=3).contains(&first.len()))
        || !rest.iter().all(|part| part.len() == 3 && is_digits(part))
        || (first.is_empty() && fraction.is_empty())
        || !fraction.starts_with(|c: char| c.is_ascii_digit()) && !fraction.is_empty()
    {
        return None;
    }
    let sign = if is_negative { "-" } else { "" };
    let mut number = format!("{sign}{first}{}", rest.concat());
    if !fraction.is_empty() {
        number.push('.');
        number.push_str(fraction);
    }
    Some(number)
}

fn number_text(text: &str, is_comma: bool) -> String {
    plain_number(text, is_comma).unwrap_or_else(|| match is_comma {
        true => String::new(),
        false => text.to_owned(),
    })
}

fn parse_day(text: &str, locale: &str) -> Option<i32> {
    let separator = text.find(|c: char| !c.is_ascii_digit())?;
    let parts: Vec<&str> = text.split(char::from(text.as_bytes()[separator])).collect();
    let [first, second, third] = parts.as_slice() else {
        return None;
    };
    if !matches!(text.as_bytes()[separator], b'-' | b'/' | b'.')
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let (year, month, day) = if first.len() == 4 {
        (first, second, third)
    } else if locale.is_empty() || locale.ends_with("US") {
        (third, first, second)
    } else {
        (third, second, first)
    };
    let year = match (year.len(), year.parse::<i32>().ok()?) {
        (4, year) => year,
        (2, year) if year < 70 => 2000 + year,
        (2, year) => 1900 + year,
        _ => return None,
    };
    let day = NaiveDate::from_ymd_opt(year, month.parse().ok()?, day.parse().ok()?)?;
    i32::try_from(day.signed_duration_since(NaiveDate::default()).num_days()).ok()
}

fn parse_time(text: &str) -> Option<i64> {
    let text = text.trim().trim_end_matches('Z').to_ascii_uppercase();
    let (clock, half) = match (text.strip_suffix("AM"), text.strip_suffix("PM")) {
        (Some(clock), _) => (clock.trim(), Some(0)),
        (_, Some(clock)) => (clock.trim(), Some(12)),
        _ => (text.as_str(), None),
    };
    let (hour, rest) = clock.split_once(':')?;
    let mut hour: u32 = hour.parse().ok()?;
    if let Some(half) = half {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + half;
    }
    let clock = match rest.contains(':') {
        true => format!("{hour:02}:{rest}"),
        false => format!("{hour:02}:{rest}:00"),
    };
    let time = NaiveTime::parse_from_str(&clock, "%H:%M:%S%.f").ok()?;
    time.signed_duration_since(NaiveTime::MIN)
        .num_microseconds()
}

fn parse_moment(text: &str, locale: &str) -> Option<i64> {
    let (day, time) = match text.split_once(['T', ' ']) {
        Some((day, time)) => (day, parse_time(time)?),
        None => (text, 0),
    };
    Some(i64::from(parse_day(day, locale)?) * DAY_MICROS + time)
}

fn parsed<T>(values: &[Option<&str>], parse: impl Fn(&str) -> Option<T>) -> Option<Vec<Option<T>>> {
    let mut has_text = false;
    let found: Vec<Option<T>> = values
        .iter()
        .map(|value| {
            let text = strip(value.unwrap_or(""));
            has_text |= !text.is_empty();
            if text.is_empty() { None } else { parse(text) }
        })
        .collect();
    (!has_text || found.iter().any(Option::is_some)).then_some(found)
}

pub(crate) fn coerce_text(values: &[Option<&str>], datatype: &str, locale: &str) -> ColumnData {
    let is_comma = uses_comma(locale);
    let typed = match datatype {
        "real" | "float" | "decimal" => {
            parsed(values, |text| parse_float(&number_text(text, is_comma)))
                .map(ColumnData::Float64)
        }
        "integer" | "int" | "long" => parsed(values, |text| {
            parse_integral_i64(&number_text(text, is_comma))
        })
        .map(ColumnData::Int64),
        "boolean" => parsed(values, |text| match py_lower(text).as_str() {
            "true" | "t" | "yes" | "y" | "1" => Some(true),
            "false" | "f" | "no" | "n" | "0" => Some(false),
            _ => None,
        })
        .map(ColumnData::Bool),
        "date" => parsed(values, |text| {
            let day = parse_moment(text, locale)?.div_euclid(DAY_MICROS);
            i32::try_from(day).ok()
        })
        .map(ColumnData::Date32),
        "datetime" => {
            parsed(values, |text| parse_moment(text, locale)).map(ColumnData::TimestampMicros)
        }
        _ => None,
    };
    typed.unwrap_or_else(|| {
        ColumnData::Utf8(
            values
                .iter()
                .map(|value| {
                    value
                        .filter(|text| !strip(text).is_empty())
                        .map(ToOwned::to_owned)
                })
                .collect(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(datatype: &str, locale: &str, values: &[&str]) -> ColumnData {
        let values: Vec<Option<&str>> = values.iter().map(|value| Some(*value)).collect();
        coerce_text(&values, datatype, locale)
    }

    #[test]
    fn numbers_follow_the_locale_of_the_file() {
        let ColumnData::Float64(values) = whole(
            "real",
            "en_US",
            &["$2,000", "-$20,000.5", "(12)", "1e3", "1,23", ""],
        ) else {
            panic!("numbers");
        };
        assert_eq!(
            values,
            [
                Some(2000.0),
                Some(-20000.5),
                Some(-12.0),
                Some(1000.0),
                None,
                None
            ]
        );
        let ColumnData::Float64(values) = whole("real", "de_DE", &["1.234,5", "1.5"]) else {
            panic!("numbers");
        };
        assert_eq!(values, [Some(1234.5), None]);
        let ColumnData::Int64(values) = whole("integer", "en_GB", &["1,234", "7.0"]) else {
            panic!("whole numbers");
        };
        assert_eq!(values, [Some(1234), Some(7)]);
        assert!(matches!(
            whole("integer", "en_US", &["a"]),
            ColumnData::Utf8(_)
        ));
    }

    #[test]
    fn dates_follow_the_locale_of_the_file() {
        let day = |locale: &str, text: &str| match whole("date", locale, &[text]) {
            ColumnData::Date32(values) => values[0],
            _ => None,
        };
        assert_eq!(day("en_US", "12/1/2018"), Some(17_866));
        assert_eq!(day("en_GB", "1/12/2018"), Some(17_866));
        assert_eq!(day("en_US", "2018-12-01"), Some(17_866));
        assert_eq!(day("en_US", "12/1/18"), Some(17_866));
        assert_eq!(day("en_US", "13/1/2018"), None);
        let ColumnData::TimestampMicros(values) = whole(
            "datetime",
            "en_US",
            &["1/2/1970 1:00:01 PM", "1970-01-01 00:00:02.5", "1/1/1970"],
        ) else {
            panic!("moments");
        };
        assert_eq!(values, [Some(133_201_000_000), Some(2_500_000), Some(0)]);
    }

    #[test]
    fn encodings_are_read_and_unknown_ones_are_refused() {
        assert_eq!(
            decoded(b"a\xe9\x80", "windows-1252").unwrap(),
            "a\u{e9}\u{20ac}"
        );
        assert_eq!(decoded(b"a\0b\0", "UTF-16LE").unwrap(), "ab");
        assert_eq!(decoded(b"\xff\xfea\0", "UTF-8").unwrap(), "a");
        assert_eq!(decoded(b"\xfe\xff\0a", "UTF-8").unwrap(), "a");
        for (cut, charset) in [
            (&b"a\0b"[..], "UTF-16LE"),
            (&b"\0a\0"[..], "UTF-16BE"),
            (&b"\xff\xfea\0b"[..], "UTF-8"),
            (&b"\xfe\xff\0a\0"[..], "UTF-8"),
        ] {
            assert!(decoded(cut, charset).is_err());
        }
        assert!(decoded(b"a\xe9", "UTF-8").is_err());
        assert!(decoded(b"a", "Shift_JIS").is_err());
    }
}
