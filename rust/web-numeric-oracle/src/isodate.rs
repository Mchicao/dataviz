use crate::py::{Exc, R};

const UNKNOWN: Exc = Exc::Unsupported("iso_datetime");

fn number(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0, |total, byte| total * 10 + u32::from(byte - b'0')),
    )
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn bounded(bytes: &[u8], max: u32) -> bool {
    bytes.len() == 2 && number(bytes).is_some_and(|value| value <= max)
}

fn is_time(rest: &[u8]) -> bool {
    if !rest.get(..2).is_some_and(|hour| bounded(hour, 23)) {
        return false;
    }
    let mut index = 2;
    let mut full = false;
    if rest.get(index) == Some(&b':') {
        if !rest
            .get(index + 1..index + 3)
            .is_some_and(|minute| bounded(minute, 59))
        {
            return false;
        }
        index += 3;
        if rest.get(index) == Some(&b':') {
            if !rest
                .get(index + 1..index + 3)
                .is_some_and(|second| bounded(second, 59))
            {
                return false;
            }
            index += 3;
            full = true;
            if rest.get(index) == Some(&b'.') {
                let digits = rest[index + 1..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                if !(1..=6).contains(&digits) {
                    return false;
                }
                index += 1 + digits;
            }
        }
    }
    let tail = &rest[index..];
    if tail.is_empty() {
        return true;
    }
    if !full {
        return false;
    }
    if tail == b"Z" {
        return true;
    }
    tail.len() == 6
        && matches!(tail[0], b'+' | b'-')
        && bounded(&tail[1..3], 23)
        && tail[3] == b':'
        && bounded(&tail[4..6], 59)
}

pub fn iso_year_month(text: &str) -> R<Option<(u32, u32)>> {
    let bytes = text.as_bytes();
    if bytes.len() < 4 || !bytes[..4].iter().all(u8::is_ascii_digit) {
        return Ok(None);
    }
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(UNKNOWN);
    }
    let (Some(year), Some(month), Some(day)) = (
        number(&bytes[..4]),
        number(&bytes[5..7]),
        number(&bytes[8..10]),
    ) else {
        return Err(UNKNOWN);
    };
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Ok(None);
    }
    if bytes.len() == 10 {
        return Ok(Some((year, month)));
    }
    if matches!(bytes[10], b'T' | b' ') && is_time(&bytes[11..]) {
        return Ok(Some((year, month)));
    }
    Err(UNKNOWN)
}
