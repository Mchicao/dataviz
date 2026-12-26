use chrono::{Datelike, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};
use serde_json::{Number, Value, json};
use std::cmp::Ordering;

const TEXT_BYTES: usize = 65536;
const FORMAT_SCALE: usize = 15;

#[derive(Debug, PartialEq)]
pub struct Unsupported;

pub type Outcome<T> = Result<T, Unsupported>;

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Blank,
    Boolean(bool),
    Integer(i64),
    Real(f64),
    Text(String),
    Date(NaiveDateTime),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Boolean,
    Number,
    Text,
    Date,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Comparison {
    Equal,
    Same,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

#[derive(Debug, PartialEq)]
pub enum Pattern {
    Date(String),
    Number {
        whole: usize,
        scale: usize,
        grouped: bool,
        percent: bool,
    },
}

impl Scalar {
    fn kind(&self) -> Option<Kind> {
        match self {
            Scalar::Blank => None,
            Scalar::Boolean(_) => Some(Kind::Boolean),
            Scalar::Integer(_) | Scalar::Real(_) => Some(Kind::Number),
            Scalar::Text(_) => Some(Kind::Text),
            Scalar::Date(_) => Some(Kind::Date),
        }
    }

    pub fn from_json(value: &Value) -> Outcome<Self> {
        match value {
            Value::Null => Ok(Scalar::Blank),
            Value::Bool(value) => Ok(Scalar::Boolean(*value)),
            Value::String(value) => Ok(Scalar::Text(value.clone())),
            Value::Number(value) => {
                if let Some(whole) = value.as_i64() {
                    return Ok(Scalar::Integer(whole));
                }
                if !value.to_string().contains(['.', 'e', 'E']) {
                    return Err(Unsupported);
                }
                real(value.as_f64().ok_or(Unsupported)?)
            }
            Value::Array(_) | Value::Object(_) => Err(Unsupported),
        }
    }

    pub fn to_json(&self) -> Outcome<Value> {
        Ok(match self {
            Scalar::Blank => Value::Null,
            Scalar::Boolean(value) => json!(value),
            Scalar::Integer(value) => json!(value),
            Scalar::Real(value) => {
                Value::Number(Number::from_f64(*value + 0.0).ok_or(Unsupported)?)
            }
            Scalar::Text(value) => json!(value),
            Scalar::Date(value) => json!(value.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
        })
    }

    pub fn truth(&self) -> Outcome<bool> {
        match self {
            Scalar::Blank => Ok(false),
            Scalar::Boolean(value) => Ok(*value),
            Scalar::Integer(value) => Ok(*value != 0),
            Scalar::Real(value) => Ok(*value != 0.0),
            Scalar::Text(_) | Scalar::Date(_) => Err(Unsupported),
        }
    }

    pub fn date(&self) -> Outcome<NaiveDateTime> {
        match self {
            Scalar::Date(value) => Ok(*value),
            _ => Err(Unsupported),
        }
    }

    pub fn absolute(self) -> Outcome<Self> {
        match self {
            Scalar::Integer(value) => value.checked_abs().map(Scalar::Integer).ok_or(Unsupported),
            Scalar::Real(value) => Ok(Scalar::Real(value.abs())),
            _ => Err(Unsupported),
        }
    }

    pub fn negate(self) -> Outcome<Self> {
        match self {
            Scalar::Integer(value) => value.checked_neg().map(Scalar::Integer).ok_or(Unsupported),
            Scalar::Real(value) => Ok(Scalar::Real(-value)),
            _ => Err(Unsupported),
        }
    }

    pub fn floor(self) -> Outcome<Self> {
        match self {
            Scalar::Integer(value) => Ok(Scalar::Integer(value)),
            Scalar::Real(value) => {
                let floor = value.floor();
                let limit = 2_f64.powi(63);
                if floor < -limit || floor >= limit {
                    return Err(Unsupported);
                }
                Ok(Scalar::Integer(floor as i64))
            }
            _ => Err(Unsupported),
        }
    }

    pub fn trim(self) -> Outcome<Self> {
        match self {
            Scalar::Text(value) => Ok(Scalar::Text(
                value
                    .split(' ')
                    .filter(|word| !word.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
            )),
            _ => Err(Unsupported),
        }
    }

    pub fn truncate(self) -> Outcome<Self> {
        match self {
            Scalar::Real(value) => Scalar::Real(value.trunc()).floor(),
            other => other.floor(),
        }
    }

    pub fn round(self, digits: i64) -> Outcome<Self> {
        match (self, digits) {
            (Scalar::Integer(value), 0..) => Ok(Scalar::Integer(value)),
            (Scalar::Real(value), 0) => Ok(Scalar::Real(value.round())),
            _ => Err(Unsupported),
        }
    }

    pub fn whole(&self) -> Outcome<i64> {
        match self {
            Scalar::Integer(value) => Ok(*value),
            _ => Err(Unsupported),
        }
    }

    pub fn count(&self) -> Outcome<usize> {
        usize::try_from(self.whole()?).map_err(|_| Unsupported)
    }

    pub fn characters(&self) -> Outcome<Vec<char>> {
        let text = match self {
            Scalar::Text(value) => value.clone(),
            Scalar::Integer(value) => value.to_string(),
            _ => return Err(Unsupported),
        };
        let characters: Vec<char> = text.chars().collect();
        if characters.iter().any(|character| character.len_utf16() > 1) {
            return Err(Unsupported);
        }
        Ok(characters)
    }

    pub fn slice(self, start: impl Fn(usize) -> Option<usize>, count: usize) -> Outcome<Self> {
        let characters = self.characters()?;
        let start = start(characters.len()).ok_or(Unsupported)?;
        Ok(Scalar::Text(
            characters.into_iter().skip(start).take(count).collect(),
        ))
    }

    pub fn cased(self, upper: bool) -> Outcome<Self> {
        let mut output = String::new();
        for character in self.characters()? {
            if matches!(character, 'İ' | 'ı' | 'µ' | 'ſ') {
                return Err(Unsupported);
            }
            let mapped: Vec<char> = if upper {
                character.to_uppercase().collect()
            } else {
                character.to_lowercase().collect()
            };
            output.push(match mapped.as_slice() {
                [mapped] => *mapped,
                _ if character == 'ß' => character,
                _ => return Err(Unsupported),
            });
        }
        Ok(Scalar::Text(output))
    }

    pub fn substitute(self, old: &Self, new: &Self) -> Outcome<Self> {
        let (Scalar::Text(text), Scalar::Text(old), Scalar::Text(new)) = (self, old, new) else {
            return Err(Unsupported);
        };
        let growth = text.len().saturating_mul(new.len().max(1));
        if old.is_empty() || growth > TEXT_BYTES * 16 {
            return Err(Unsupported);
        }
        let output = text.replace(old, new);
        if output.len() > TEXT_BYTES {
            return Err(Unsupported);
        }
        Ok(Scalar::Text(output))
    }

    fn is_zero(&self) -> bool {
        match self {
            Scalar::Blank | Scalar::Integer(0) | Scalar::Boolean(false) => true,
            Scalar::Real(value) => *value == 0.0,
            _ => false,
        }
    }

    fn approximate(&self) -> Outcome<f64> {
        match self {
            Scalar::Integer(value) => Ok(*value as f64),
            Scalar::Real(value) => Ok(*value),
            _ => Err(Unsupported),
        }
    }

    fn numeric(self) -> Outcome<Self> {
        match self {
            Scalar::Blank => Ok(Scalar::Integer(0)),
            Scalar::Boolean(value) => Ok(Scalar::Integer(i64::from(value))),
            Scalar::Integer(_) | Scalar::Real(_) => Ok(self),
            Scalar::Text(_) | Scalar::Date(_) => Err(Unsupported),
        }
    }

    fn concatenated(&self) -> Outcome<String> {
        match self {
            Scalar::Blank => Ok(String::new()),
            Scalar::Text(value) => Ok(value.clone()),
            Scalar::Integer(value) => Ok(value.to_string()),
            Scalar::Real(value) => real_text(*value),
            Scalar::Boolean(_) | Scalar::Date(_) => Err(Unsupported),
        }
    }
}

fn real(value: f64) -> Outcome<Scalar> {
    if value.is_finite() {
        Ok(Scalar::Real(value))
    } else {
        Err(Unsupported)
    }
}

fn real_text(value: f64) -> Outcome<String> {
    if value == 0.0 {
        return Ok("0".to_owned());
    }
    let text = value.to_string();
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.trim_start_matches('0').len() > 15 || value.abs() < 1e-4 {
        return Err(Unsupported);
    }
    Ok(text)
}

pub fn moment(text: &str) -> Option<NaiveDateTime> {
    let date = text.get(..10)?;
    let shaped = date.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    if !shaped {
        return None;
    }
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let rest = text.get(10..)?;
    if rest.is_empty() {
        return Some(day.and_time(NaiveTime::MIN));
    }
    let clock = rest.strip_prefix(['T', ' '])?;
    let clock = clock
        .strip_suffix('Z')
        .or_else(|| clock.strip_suffix("+00:00"))
        .unwrap_or(clock);
    let bytes = clock.as_bytes();
    let separated =
        bytes.get(2) == Some(&b':') && (bytes.len() == 5 || (bytes.len() >= 8 && bytes[5] == b':'));
    let plain = bytes
        .iter()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b':' | b'.'));
    if !separated || !plain {
        return None;
    }
    let pattern = if bytes.len() == 5 {
        "%H:%M"
    } else {
        "%H:%M:%S%.f"
    };
    let time = NaiveTime::parse_from_str(clock, pattern).ok()?;
    (time.nanosecond() < 1_000_000_000).then(|| day.and_time(time))
}

pub fn moved(start: NaiveDate, months: i64, days: i64) -> Option<NaiveDate> {
    let count = Months::new(u32::try_from(months.unsigned_abs()).ok()?);
    let start = if months < 0 {
        start.checked_sub_months(count)
    } else {
        start.checked_add_months(count)
    };
    start?
        .checked_add_signed(TimeDelta::try_days(days)?)
        .filter(|day| (1..=9999).contains(&day.year()))
}

pub fn calendar_day(year: i64, month: i64, day: i64) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(1900, 1, 1)?;
    let months = year
        .checked_sub(1900)?
        .checked_mul(12)?
        .checked_add(month.checked_sub(1)?)?;
    moved(first, months, day.checked_sub(1)?).filter(|day| day.year() >= 1900)
}

pub fn unify(values: &mut [Scalar]) -> Outcome<()> {
    let mut kinds = values.iter().filter_map(Scalar::kind);
    let Some(first) = kinds.next() else {
        return Ok(());
    };
    if kinds.any(|kind| kind != first) {
        return Err(Unsupported);
    }
    if values.iter().any(|value| matches!(value, Scalar::Real(_))) {
        for value in values {
            if let Scalar::Integer(whole) = value {
                *value = Scalar::Real(*whole as f64);
            }
        }
    }
    Ok(())
}

pub fn load(mut values: Vec<Scalar>) -> Outcome<Vec<Scalar>> {
    unify(&mut values)?;
    let dates: Option<Vec<Scalar>> = values
        .iter()
        .map(|value| match value {
            Scalar::Text(text) => moment(text).map(Scalar::Date),
            other => Some(other.clone()),
        })
        .collect();
    Ok(dates.unwrap_or(values))
}

fn folded(text: &str) -> String {
    text.trim_end_matches(' ').to_lowercase()
}

fn blank_order(other: &Scalar) -> Outcome<Option<Ordering>> {
    Ok(match other {
        Scalar::Blank => Some(Ordering::Equal),
        Scalar::Boolean(value) => Some(false.cmp(value)),
        Scalar::Integer(value) => Some(0_i64.cmp(value)),
        Scalar::Real(value) => 0_f64.partial_cmp(value),
        Scalar::Text(value) => folded(value).is_empty().then_some(Ordering::Equal),
        Scalar::Date(value) => {
            let origin = NaiveDate::from_ymd_opt(1899, 12, 30).ok_or(Unsupported)?;
            Some(origin.and_time(NaiveTime::MIN).cmp(value))
        }
    })
}

fn ordering(left: &Scalar, right: &Scalar) -> Outcome<Option<Ordering>> {
    Ok(match (left, right) {
        (Scalar::Blank, other) => blank_order(other)?,
        (other, Scalar::Blank) => blank_order(other)?.map(Ordering::reverse),
        (Scalar::Boolean(left), Scalar::Boolean(right)) => Some(left.cmp(right)),
        (Scalar::Date(left), Scalar::Date(right)) => Some(left.cmp(right)),
        (Scalar::Integer(left), Scalar::Integer(right)) => Some(left.cmp(right)),
        (Scalar::Text(left), Scalar::Text(right)) => {
            (folded(left) == folded(right)).then_some(Ordering::Equal)
        }
        _ => left.approximate()?.partial_cmp(&right.approximate()?),
    })
}

pub fn compare(op: Comparison, left: &Scalar, right: &Scalar) -> Outcome<Scalar> {
    if op == Comparison::Same && (*left == Scalar::Blank || *right == Scalar::Blank) {
        return Ok(Scalar::Boolean(left == right));
    }
    let order = ordering(left, right)?;
    let ranked = || order.ok_or(Unsupported);
    Ok(Scalar::Boolean(match op {
        Comparison::Equal | Comparison::Same => order == Some(Ordering::Equal),
        Comparison::NotEqual => order != Some(Ordering::Equal),
        Comparison::Less => ranked()?.is_lt(),
        Comparison::LessEqual => ranked()?.is_le(),
        Comparison::Greater => ranked()?.is_gt(),
        Comparison::GreaterEqual => ranked()?.is_ge(),
    }))
}

pub fn arithmetic(op: Arithmetic, left: Scalar, right: Scalar) -> Outcome<Scalar> {
    let blanks = (left == Scalar::Blank, right == Scalar::Blank);
    let left = left.numeric()?;
    let right = right.numeric()?;
    match (op, blanks) {
        (_, (true, true)) | (Arithmetic::Multiply, (true, _) | (_, true)) => {
            return Ok(Scalar::Blank);
        }
        (Arithmetic::Divide, _) if right.is_zero() => return Err(Unsupported),
        (Arithmetic::Divide, (true, _)) => return Ok(Scalar::Blank),
        _ => {}
    }
    if let (Scalar::Integer(left), Scalar::Integer(right)) = (&left, &right) {
        let exact = match op {
            Arithmetic::Add => left.checked_add(*right),
            Arithmetic::Subtract => left.checked_sub(*right),
            Arithmetic::Multiply => left.checked_mul(*right),
            Arithmetic::Divide => return real(*left as f64 / *right as f64),
        };
        return exact.map(Scalar::Integer).ok_or(Unsupported);
    }
    let (left, right) = (left.approximate()?, right.approximate()?);
    real(match op {
        Arithmetic::Add => left + right,
        Arithmetic::Subtract => left - right,
        Arithmetic::Multiply => left * right,
        Arithmetic::Divide => left / right,
    })
}

pub fn divide(left: Scalar, right: Scalar) -> Outcome<Option<Scalar>> {
    if right.is_zero() {
        left.numeric()?;
        return Ok(None);
    }
    arithmetic(Arithmetic::Divide, left, right).map(Some)
}

pub fn concatenate(left: &Scalar, right: &Scalar) -> Outcome<Scalar> {
    if *left == Scalar::Blank && *right == Scalar::Blank {
        return Err(Unsupported);
    }
    let text = left.concatenated()? + &right.concatenated()?;
    if text.len() > TEXT_BYTES {
        return Err(Unsupported);
    }
    Ok(Scalar::Text(text))
}

pub fn period(unit: Unit, value: NaiveDateTime) -> i64 {
    let seconds = value.and_utc().timestamp();
    let days = i64::from(value.num_days_from_ce());
    let year = i64::from(value.year());
    match unit {
        Unit::Second => seconds,
        Unit::Minute => seconds.div_euclid(60),
        Unit::Hour => seconds.div_euclid(3600),
        Unit::Day => days,
        Unit::Week => days.div_euclid(7),
        Unit::Month => year * 12 + i64::from(value.month0()),
        Unit::Quarter => year * 4 + i64::from(value.month0() / 3),
        Unit::Year => year,
    }
}

impl Pattern {
    pub fn parse(text: &str) -> Outcome<Self> {
        Self::number(text).or_else(|_| Self::date(text))
    }

    fn number(text: &str) -> Outcome<Self> {
        let (body, percent) = match text.strip_suffix('%') {
            Some(body) => (body, true),
            None => (text, false),
        };
        let (integer, fraction) = match body.split_once('.') {
            Some((_, "")) => return Err(Unsupported),
            Some(parts) => parts,
            None => (body, ""),
        };
        if integer.starts_with(',')
            || integer.ends_with(',')
            || fraction.len() > FORMAT_SCALE
            || !fraction.bytes().all(|byte| byte == b'0')
        {
            return Err(Unsupported);
        }
        let places = integer.replace(',', "");
        let zeros = places.trim_start_matches('#');
        if places.is_empty() || !zeros.bytes().all(|byte| byte == b'0') {
            return Err(Unsupported);
        }
        Ok(Pattern::Number {
            whole: zeros.len(),
            scale: fraction.len(),
            grouped: integer.contains(','),
            percent,
        })
    }

    fn date(text: &str) -> Outcome<Self> {
        let mut compiled = String::new();
        let mut fields = 0;
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                ' ' | '-' | '/' | '.' | ',' => compiled.push(character),
                '\\' => literal(&mut compiled, characters.next().ok_or(Unsupported)?),
                '"' => loop {
                    match characters.next().ok_or(Unsupported)? {
                        '"' => break,
                        quoted => literal(&mut compiled, quoted),
                    }
                },
                _ => {
                    let mut count = 1;
                    while characters
                        .next_if(|next| next.eq_ignore_ascii_case(&character))
                        .is_some()
                    {
                        count += 1;
                    }
                    compiled.push_str(match (character.to_ascii_lowercase(), count) {
                        ('d', 1) => "%-d",
                        ('d', 2) => "%d",
                        ('d', 3) => "%a",
                        ('d', 4) => "%A",
                        ('m', 1) => "%-m",
                        ('m', 2) => "%m",
                        ('m', 3) => "%b",
                        ('m', 4) => "%B",
                        ('y', 2) => "%y",
                        ('y', 4) => "%Y",
                        ('q', 1) => "%q",
                        _ => return Err(Unsupported),
                    });
                    fields += 1;
                }
            }
        }
        if fields == 0 {
            return Err(Unsupported);
        }
        Ok(Pattern::Date(compiled))
    }

    pub fn render(&self, value: &Scalar) -> Outcome<Scalar> {
        let text = match (self, value) {
            (_, Scalar::Blank) => String::new(),
            (Pattern::Date(pattern), Scalar::Date(value)) => value.format(pattern).to_string(),
            (
                Pattern::Number {
                    whole,
                    scale,
                    grouped,
                    percent,
                },
                Scalar::Integer(_) | Scalar::Real(_),
            ) => {
                let plain = match value {
                    Scalar::Integer(value) => value.to_string(),
                    other => other.approximate()?.to_string(),
                };
                fixed(&plain, *whole, *scale, *grouped, *percent)
            }
            _ => return Err(Unsupported),
        };
        Ok(Scalar::Text(text))
    }
}

fn literal(compiled: &mut String, character: char) {
    if character == '%' {
        compiled.push('%');
    }
    compiled.push(character);
}

fn fixed(plain: &str, whole: usize, scale: usize, grouped: bool, percent: bool) -> String {
    let (negative, unsigned) = match plain.strip_prefix('-') {
        Some(unsigned) => (true, unsigned),
        None => (false, plain),
    };
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let mut digits = vec![b'0'];
    digits.extend(integer.bytes().chain(fraction.bytes()));
    let point = 1 + integer.len() + if percent { 2 } else { 0 };
    let keep = point + scale;
    let round = digits.get(keep).is_some_and(|digit| *digit >= b'5');
    digits.resize(keep, b'0');
    if round {
        for digit in digits.iter_mut().rev() {
            if *digit == b'9' {
                *digit = b'0';
            } else {
                *digit += 1;
                break;
            }
        }
    }
    let nonzero = digits.iter().any(|digit| *digit != b'0');
    let rendered: String = digits.into_iter().map(char::from).collect();
    let (integer, fraction) = rendered.split_at(point);
    let integer = format!("{:0>whole$}", integer.trim_start_matches('0'));
    let mut output = String::new();
    if negative && nonzero {
        output.push('-');
    }
    for (index, digit) in integer.chars().enumerate() {
        if grouped && index > 0 && (integer.len() - index).is_multiple_of(3) {
            output.push(',');
        }
        output.push(digit);
    }
    if scale > 0 {
        output.push('.');
        output.push_str(fraction);
    }
    if percent {
        output.push('%');
    }
    output
}
