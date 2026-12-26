use chrono::{Datelike, NaiveDate, NaiveTime, TimeDelta, Timelike};
use serde_json::Value;
use std::cmp::Ordering;

pub const TEXT: usize = 4096;
const EPOCH: NaiveDate = NaiveDate::from_ymd_opt(1899, 12, 30).unwrap();
const DAY_MS: f64 = 86_400_000.0;
const DAY_NANOS: f64 = 86_400_000_000_000.0;
const FIRST_SERIAL: f64 = -657_434.0;
const END_SERIAL: f64 = 2_958_466.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Blank,
    Bool(bool),
    Int(i64),
    Real(f64),
    Date(f64),
    Text(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Binary {
    Or,
    And,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Concat,
    Add,
    Subtract,
    Multiply,
    Divide,
}

#[derive(Clone, Copy)]
pub enum Interval {
    Day,
    Month,
    Quarter,
    Year,
}

#[derive(Clone, Copy)]
pub enum Function {
    Blank,
    Date,
    Year,
    Quarter,
    Month,
    Day,
    Weekday,
    Weeknum,
    Difference(Interval),
    Format,
    Left,
    Right,
    RoundDown,
    Int,
    IsBlank,
}

impl Scalar {
    pub fn kind(&self) -> Option<u8> {
        match self {
            Self::Blank => None,
            Self::Bool(_) => Some(0),
            Self::Int(_) | Self::Real(_) => Some(1),
            Self::Date(_) => Some(2),
            Self::Text(_) => Some(3),
        }
    }

    pub fn json(self) -> Option<Value> {
        Some(match self {
            Self::Blank => Value::Null,
            Self::Bool(flag) => Value::from(flag),
            Self::Int(number) => Value::from(number),
            Self::Real(number) => Value::from(number + 0.0),
            Self::Text(text) => Value::from(text),
            Self::Date(serial) => {
                let offset = TimeDelta::try_milliseconds((serial * DAY_MS).round() as i64)?;
                let stamp = EPOCH.and_time(NaiveTime::MIN).checked_add_signed(offset)?;
                Value::from(stamp.format("%Y-%m-%dT%H:%M:%S%.f").to_string())
            }
        })
    }
}

fn serial(day: NaiveDate) -> f64 {
    day.signed_duration_since(EPOCH).num_days() as f64
}

fn date(serial: f64) -> Option<Scalar> {
    ((FIRST_SERIAL..END_SERIAL).contains(&serial) && (serial >= 0.0 || serial.fract() == 0.0))
        .then_some(Scalar::Date(serial))
}

fn real(number: f64) -> Option<Scalar> {
    number.is_finite().then_some(Scalar::Real(number))
}

fn number(value: &Scalar) -> Option<f64> {
    match value {
        Scalar::Int(number) => Some(*number as f64),
        Scalar::Real(number) => Some(*number),
        _ => None,
    }
}

fn day(value: &Scalar) -> Option<NaiveDate> {
    let Scalar::Date(serial) = value else {
        return None;
    };
    EPOCH.checked_add_signed(TimeDelta::try_days(serial.floor() as i64)?)
}

fn text(value: &Scalar) -> Option<String> {
    match value {
        Scalar::Blank => Some(String::new()),
        Scalar::Int(number) => Some(number.to_string()),
        Scalar::Text(text) => Some(text.clone()),
        _ => None,
    }
}

pub fn parse_date(raw: &str) -> Option<Scalar> {
    let shape = b"0000-00-00T00:00:00";
    let valid = matches!(raw.len(), 10 | 19 | 21..=29)
        && raw
            .bytes()
            .enumerate()
            .all(|(index, byte)| match shape.get(index) {
                Some(b'0') => byte.is_ascii_digit(),
                Some(b'T') => byte == b'T' || byte == b' ',
                Some(expected) => byte == *expected,
                None if index == shape.len() => byte == b'.',
                None => byte.is_ascii_digit(),
            });
    if !valid {
        return None;
    }
    let days = serial(raw[..10].parse().ok()?);
    let Some(clock) = raw.get(11..) else {
        return date(days);
    };
    let time = clock.parse::<NaiveTime>().ok()?;
    if time.nanosecond() >= 1_000_000_000 {
        return None;
    }
    let nanos = f64::from(time.num_seconds_from_midnight()) * 1e9 + f64::from(time.nanosecond());
    date(days + nanos / DAY_NANOS)
}

pub fn signed(negative: bool, value: &Scalar) -> Option<Scalar> {
    match value {
        Scalar::Int(_) | Scalar::Real(_) if !negative => Some(value.clone()),
        Scalar::Int(number) => number.checked_neg().map(Scalar::Int),
        Scalar::Real(number) => Some(Scalar::Real(-number)),
        _ => None,
    }
}

fn arithmetic(op: Binary, left: &Scalar, right: &Scalar) -> Option<Scalar> {
    if let (Scalar::Int(a), Scalar::Int(b)) = (left, right) {
        match op {
            Binary::Add => return a.checked_add(*b).map(Scalar::Int),
            Binary::Subtract => return a.checked_sub(*b).map(Scalar::Int),
            Binary::Multiply => return a.checked_mul(*b).map(Scalar::Int),
            _ => (),
        }
    }
    match (op, left, right) {
        (Binary::Subtract, Scalar::Date(a), Scalar::Date(b)) => date(a - b),
        (Binary::Subtract, Scalar::Date(a), b) => date(a - number(b)?),
        (Binary::Add, Scalar::Date(a), b) | (Binary::Add, b, Scalar::Date(a)) => {
            date(a + number(b)?)
        }
        (Binary::Divide, Scalar::Date(a), b) => real(a / number(b)?),
        (Binary::Add, a, b) => real(number(a)? + number(b)?),
        (Binary::Subtract, a, b) => real(number(a)? - number(b)?),
        (Binary::Multiply, a, b) => real(number(a)? * number(b)?),
        (Binary::Divide, a, b) => real(number(a)? / number(b)?),
        _ => None,
    }
}

pub fn order(left: &Scalar, right: &Scalar) -> Option<Ordering> {
    match (left, right) {
        (Scalar::Int(a), Scalar::Int(b)) => Some(a.cmp(b)),
        (Scalar::Date(a), Scalar::Date(b)) => a.partial_cmp(b),
        _ => number(left)?.partial_cmp(&number(right)?),
    }
}

fn equal(left: &Scalar, right: &Scalar) -> Option<bool> {
    match (left, right) {
        (Scalar::Bool(a), Scalar::Bool(b)) => Some(a == b),
        (Scalar::Text(a), Scalar::Text(b)) => {
            (a.is_ascii() && b.is_ascii()).then(|| a.eq_ignore_ascii_case(b))
        }
        _ => Some(order(left, right)?.is_eq()),
    }
}

pub fn binary(op: Binary, left: &Scalar, right: &Scalar) -> Option<Scalar> {
    let flag = match op {
        Binary::Equal => equal(left, right)?,
        Binary::NotEqual => !equal(left, right)?,
        Binary::Less => order(left, right)?.is_lt(),
        Binary::LessEqual => order(left, right)?.is_le(),
        Binary::Greater => order(left, right)?.is_gt(),
        Binary::GreaterEqual => order(left, right)?.is_ge(),
        Binary::Concat => {
            let joined = text(left)? + &text(right)?;
            return (joined.len() <= TEXT).then_some(Scalar::Text(joined));
        }
        _ => return arithmetic(op, left, right),
    };
    Some(Scalar::Bool(flag))
}

fn construct(year: i64, month: i64, offset: i64) -> Option<Scalar> {
    let span = -32_767..=32_767;
    if !(1900..=9999).contains(&year) || !span.contains(&month) || !span.contains(&offset) {
        return None;
    }
    let months = year * 12 + month - 1;
    let first = NaiveDate::from_ymd_opt(
        i32::try_from(months.div_euclid(12)).ok()?,
        u32::try_from(months.rem_euclid(12) + 1).ok()?,
        1,
    )?;
    date(serial(first) + (offset - 1) as f64)
}

fn week(day: NaiveDate, system: i64) -> Option<i64> {
    let first = day.with_ordinal(1)?.weekday();
    let lead = match system {
        1 => first.num_days_from_sunday(),
        2 => first.num_days_from_monday(),
        21 => return Some(i64::from(day.iso_week().week())),
        _ => return None,
    };
    Some(i64::from((day.ordinal0() + lead) / 7 + 1))
}

fn difference(interval: Interval, start: &Scalar, end: &Scalar) -> Option<i64> {
    let position = |day: NaiveDate| {
        let year = i64::from(day.year());
        match interval {
            Interval::Day => day.signed_duration_since(EPOCH).num_days(),
            Interval::Month => year * 12 + i64::from(day.month0()),
            Interval::Quarter => year * 4 + i64::from(day.month0() / 3),
            Interval::Year => year,
        }
    };
    Some(position(day(end)?) - position(day(start)?))
}

fn format_value(value: &Scalar, mask: &str) -> Option<String> {
    if mask.is_empty() || mask.len() > 64 {
        return None;
    }
    if let Scalar::Int(number) = value {
        let width = mask.len();
        return (*number >= 0 && width <= 18 && mask.bytes().all(|byte| byte == b'0'))
            .then(|| format!("{number:0width$}"));
    }
    let day = day(value)?;
    if mask.len() == 1 {
        return None;
    }
    let mut pattern = String::new();
    let mut rest = mask;
    while let Some(first) = rest.chars().next() {
        let width = rest
            .chars()
            .take_while(|next| next.eq_ignore_ascii_case(&first))
            .count();
        pattern.push_str(match (first.to_ascii_lowercase(), width) {
            ('y', 4) => "%Y",
            ('y', 2) => "%y",
            ('m', 4) => "%B",
            ('m', 3) => "%b",
            ('m', 2) => "%m",
            ('m', 1) => "%-m",
            ('d', 4) => "%A",
            ('d', 3) => "%a",
            ('d', 2) => "%d",
            ('d', 1) => "%-d",
            (' ' | '-' | '/' | ',', _) => &rest[..width],
            _ => return None,
        });
        rest = &rest[width..];
    }
    Some(day.format(&pattern).to_string())
}

impl Function {
    pub fn apply(self, args: &[Scalar]) -> Option<Scalar> {
        let integer = match (self, args) {
            (Self::Blank, []) => return Some(Scalar::Blank),
            (Self::IsBlank, [value]) => return Some(Scalar::Bool(*value == Scalar::Blank)),
            (Self::Date, [Scalar::Int(year), Scalar::Int(month), Scalar::Int(offset)]) => {
                return construct(*year, *month, *offset);
            }
            (Self::Format, [value, Scalar::Text(mask)]) => {
                return format_value(value, mask).map(Scalar::Text);
            }
            (Self::Left | Self::Right, [value, Scalar::Int(count)]) => {
                let source = text(value)?;
                let count = usize::try_from(*count).ok()?;
                let skipped = if matches!(self, Self::Left) {
                    0
                } else {
                    source.chars().count().saturating_sub(count)
                };
                return Some(Scalar::Text(
                    source.chars().skip(skipped).take(count).collect(),
                ));
            }
            (Self::RoundDown, [Scalar::Real(number), Scalar::Int(0)]) => {
                return Some(Scalar::Real(number.trunc()));
            }
            (Self::RoundDown, [Scalar::Int(number), Scalar::Int(0)]) => *number,
            (Self::Int, [Scalar::Int(number)]) => *number,
            (Self::Int, [Scalar::Real(number) | Scalar::Date(number)]) => {
                let floor = number.floor();
                if floor.abs() > 9_007_199_254_740_992.0 {
                    return None;
                }
                floor as i64
            }
            (Self::Year, [value]) => i64::from(day(value)?.year()),
            (Self::Quarter, [value]) => i64::from(day(value)?.month0() / 3 + 1),
            (Self::Month, [value]) => i64::from(day(value)?.month()),
            (Self::Day, [value]) => i64::from(day(value)?.day()),
            (Self::Weekday, [value, Scalar::Int(system)]) => {
                let weekday = day(value)?.weekday();
                i64::from(match *system {
                    1 => weekday.number_from_sunday(),
                    2 => weekday.number_from_monday(),
                    3 => weekday.num_days_from_monday(),
                    _ => return None,
                })
            }
            (Self::Weeknum, [value, Scalar::Int(system)]) => week(day(value)?, *system)?,
            (Self::Difference(interval), [start, end]) => difference(interval, start, end)?,
            _ => return None,
        };
        Some(Scalar::Int(integer))
    }
}
