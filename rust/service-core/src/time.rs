use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};
use serde::Serializer;

const PAIRS: &str = "0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

fn push_pair(out: &mut String, value: u32) {
    let start = (value % 100) as usize * 2;
    out.push_str(&PAIRS[start..start + 2]);
}

pub fn push_date(out: &mut String, value: NaiveDate) {
    let year = value.year().unsigned_abs();
    push_pair(out, year / 100);
    push_pair(out, year);
    out.push('-');
    push_pair(out, value.month());
    out.push('-');
    push_pair(out, value.day());
}

pub fn push_seconds(out: &mut String, value: NaiveDateTime) {
    push_date(out, value.date());
    out.push('T');
    push_pair(out, value.hour());
    out.push(':');
    push_pair(out, value.minute());
    out.push(':');
    push_pair(out, value.second());
}

pub fn push_micros(out: &mut String, value: NaiveDateTime) {
    push_seconds(out, value);
    let micros = value.nanosecond() / 1_000;
    out.push('.');
    push_pair(out, micros / 10_000);
    push_pair(out, micros / 100);
    push_pair(out, micros);
}

pub fn push_nanos(out: &mut String, value: NaiveDateTime) {
    push_micros(out, value);
    let rest = value.nanosecond() % 1_000;
    push_pair(out, rest / 10);
    out.push(char::from(b'0' + (rest % 10) as u8));
}

fn seconds_and_micros(value: DateTime<Utc>) -> String {
    let base = value.format("%Y-%m-%dT%H:%M:%S");
    let micros = value.nanosecond() % 1_000_000_000 / 1_000;
    if micros == 0 {
        base.to_string()
    } else {
        format!("{base}.{micros:06}")
    }
}

pub fn isoformat(value: DateTime<Utc>) -> String {
    format!("{}+00:00", seconds_and_micros(value))
}

pub fn zuluformat(value: DateTime<Utc>) -> String {
    format!("{}Z", seconds_and_micros(value))
}

pub fn iso<S: Serializer>(value: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&isoformat(*value))
}

pub fn iso_option<S: Serializer>(
    value: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => iso(value, serializer),
        None => serializer.serialize_none(),
    }
}

pub fn zulu<S: Serializer>(value: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&zuluformat(*value))
}

pub fn zulu_option<S: Serializer>(
    value: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => zulu(value, serializer),
        None => serializer.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    #[test]
    fn direct_text_matches_the_chrono_formats() {
        let day = 86_400;
        let first = Utc.with_ymd_and_hms(1, 1, 1, 0, 0, 0).unwrap();
        let last = Utc.with_ymd_and_hms(9999, 12, 31, 23, 59, 59).unwrap();
        let steps = (first.timestamp()..=last.timestamp()).step_by(97 * day + 12_345);
        for (n, seconds) in steps.chain([last.timestamp()]).enumerate() {
            let nanos = [0, 7, 120_000_000, 999_999_999, 1_002_003][n % 5];
            let value = DateTime::from_timestamp(seconds, nanos)
                .unwrap()
                .naive_utc();
            for (push, format) in [
                (push_seconds as fn(&mut String, _), "%Y-%m-%dT%H:%M:%S"),
                (push_micros, "%Y-%m-%dT%H:%M:%S%.6f"),
                (push_nanos, "%Y-%m-%dT%H:%M:%S%.9f"),
            ] {
                let mut text = String::new();
                push(&mut text, value);
                assert_eq!(text, value.format(format).to_string());
            }
            let mut text = String::new();
            push_date(&mut text, value.date());
            assert_eq!(text, value.date().to_string());
        }
    }

    #[test]
    fn timestamps_match_python_text() {
        let base = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        assert_eq!(isoformat(base), "2026-01-02T03:04:05+00:00");
        assert_eq!(zuluformat(base), "2026-01-02T03:04:05Z");
        let millis = base + Duration::milliseconds(123);
        assert_eq!(isoformat(millis), "2026-01-02T03:04:05.123000+00:00");
        assert_eq!(zuluformat(millis), "2026-01-02T03:04:05.123000Z");
        let nanos = base + Duration::nanoseconds(7_900);
        assert_eq!(isoformat(nanos), "2026-01-02T03:04:05.000007+00:00");
    }
}
