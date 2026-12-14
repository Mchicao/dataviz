use chrono::{Datelike, NaiveDate};

pub const MAX_COUNT: i64 = 1000;
pub const INVALID: &str = "invalid relative_date values";
pub const OUT_OF_RANGE: &str = "relative_date window is out of range";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Last,
    This,
    Next,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Day,
    Week,
    Month,
    Year,
    CalendarWeek,
    CalendarMonth,
    CalendarYear,
}

impl Unit {
    fn is_calendar(self) -> bool {
        matches!(
            self,
            Self::CalendarWeek | Self::CalendarMonth | Self::CalendarYear
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelativeDate {
    direction: Direction,
    count: i64,
    unit: Unit,
    include_today: bool,
}

pub fn parse(
    direction: &str,
    count: i64,
    unit: &str,
    include_today: bool,
) -> Result<RelativeDate, &'static str> {
    let direction = match direction {
        "last" => Direction::Last,
        "this" => Direction::This,
        "next" => Direction::Next,
        _ => return Err(INVALID),
    };
    let unit = match unit {
        "day" => Unit::Day,
        "week" => Unit::Week,
        "month" => Unit::Month,
        "year" => Unit::Year,
        "calendar_week" => Unit::CalendarWeek,
        "calendar_month" => Unit::CalendarMonth,
        "calendar_year" => Unit::CalendarYear,
        _ => return Err(INVALID),
    };
    let valid = (1..=MAX_COUNT).contains(&count)
        && match direction {
            Direction::This => {
                count == 1 && include_today && (unit == Unit::Day || unit.is_calendar())
            }
            Direction::Last | Direction::Next => !(unit.is_calendar() && include_today),
        };
    if !valid {
        return Err(INVALID);
    }
    Ok(RelativeDate {
        direction,
        count,
        unit,
        include_today,
    })
}

fn in_range(date: &NaiveDate) -> bool {
    (1..=9999).contains(&date.year())
}

fn shift_days(date: NaiveDate, days: i64) -> Result<NaiveDate, &'static str> {
    i64::from(date.num_days_from_ce())
        .checked_add(days)
        .and_then(|ordinal| i32::try_from(ordinal).ok())
        .and_then(NaiveDate::from_num_days_from_ce_opt)
        .filter(in_range)
        .ok_or(OUT_OF_RANGE)
}

fn shift_months(date: NaiveDate, months: i64) -> Result<NaiveDate, &'static str> {
    let total = i64::from(date.year())
        .checked_mul(12)
        .and_then(|total| total.checked_add(i64::from(date.month0())))
        .and_then(|total| total.checked_add(months))
        .ok_or(OUT_OF_RANGE)?;
    let year = i32::try_from(total.div_euclid(12)).map_err(|_| OUT_OF_RANGE)?;
    let month = u32::try_from(total.rem_euclid(12)).map_err(|_| OUT_OF_RANGE)? + 1;
    if !(1..=9999).contains(&year) {
        return Err(OUT_OF_RANGE);
    }
    (1..=date.day())
        .rev()
        .find_map(|day| NaiveDate::from_ymd_opt(year, month, day))
        .ok_or(OUT_OF_RANGE)
}

fn shift(date: NaiveDate, unit: Unit, amount: i64) -> Result<NaiveDate, &'static str> {
    match unit {
        Unit::Day => shift_days(date, amount),
        Unit::Week | Unit::CalendarWeek => {
            shift_days(date, amount.checked_mul(7).ok_or(OUT_OF_RANGE)?)
        }
        Unit::Month | Unit::CalendarMonth => shift_months(date, amount),
        Unit::Year | Unit::CalendarYear => {
            shift_months(date, amount.checked_mul(12).ok_or(OUT_OF_RANGE)?)
        }
    }
}

fn period_start(date: NaiveDate, unit: Unit) -> Result<NaiveDate, &'static str> {
    match unit {
        Unit::CalendarWeek => shift_days(date, -i64::from(date.weekday().num_days_from_sunday())),
        Unit::CalendarMonth => date.with_day(1).ok_or(OUT_OF_RANGE),
        Unit::CalendarYear => NaiveDate::from_ymd_opt(date.year(), 1, 1).ok_or(OUT_OF_RANGE),
        Unit::Day | Unit::Week | Unit::Month | Unit::Year => Ok(date),
    }
}

pub fn resolve(
    spec: &RelativeDate,
    anchor: NaiveDate,
) -> Result<(NaiveDate, NaiveDate), &'static str> {
    if !in_range(&anchor) {
        return Err(OUT_OF_RANGE);
    }
    let RelativeDate {
        direction,
        count,
        unit,
        include_today,
    } = *spec;
    if direction == Direction::This || unit.is_calendar() {
        let current = period_start(anchor, unit)?;
        return match direction {
            Direction::Last => Ok((shift(current, unit, -count)?, current)),
            Direction::This => Ok((current, shift(current, unit, 1)?)),
            Direction::Next => {
                let start = shift(current, unit, 1)?;
                Ok((start, shift(start, unit, count)?))
            }
        };
    }
    match direction {
        Direction::Last => {
            let end = if include_today {
                shift_days(anchor, 1)?
            } else {
                anchor
            };
            Ok((shift(end, unit, -count)?, end))
        }
        Direction::Next => {
            let start = if include_today {
                anchor
            } else {
                shift_days(anchor, 1)?
            };
            Ok((start, shift(start, unit, count)?))
        }
        Direction::This => Err(INVALID),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        let part = |range: std::ops::Range<usize>| text[range].parse::<u32>().unwrap();
        NaiveDate::from_ymd_opt(part(0..4).try_into().unwrap(), part(5..7), part(8..10)).unwrap()
    }

    fn window(
        anchor: &str,
        direction: &str,
        count: i64,
        unit: &str,
        today: bool,
    ) -> Result<(NaiveDate, NaiveDate), &'static str> {
        resolve(&parse(direction, count, unit, today)?, day(anchor))
    }

    #[test]
    fn rolling_and_calendar_windows() {
        for row in [
            "2024-07-20 last 2 month true 2024-05-21 2024-07-21",
            "2024-07-20 last 2 calendar_month false 2024-05-01 2024-07-01",
            "2024-07-20 next 2 month false 2024-07-21 2024-09-21",
            "2024-07-20 next 1 week true 2024-07-20 2024-07-27",
            "2024-07-20 this 1 calendar_week true 2024-07-14 2024-07-21",
            "2024-07-21 this 1 calendar_week true 2024-07-21 2024-07-28",
            "2024-07-20 this 1 calendar_year true 2024-01-01 2025-01-01",
            "2024-07-20 this 1 day true 2024-07-20 2024-07-21",
            "2024-03-01 last 2 day true 2024-02-29 2024-03-02",
            "2024-03-01 last 2 day false 2024-02-28 2024-03-01",
            "2024-03-01 last 1 calendar_month false 2024-02-01 2024-03-01",
            "2024-03-01 next 1 calendar_month false 2024-04-01 2024-05-01",
            "2024-02-29 last 1 year false 2023-02-28 2024-02-29",
            "2024-03-31 next 1 month true 2024-03-31 2024-04-30",
        ] {
            let parts: Vec<&str> = row.split_whitespace().collect();
            let [anchor, direction, count, unit, today, start, end] = parts[..] else {
                panic!("{row}");
            };
            assert_eq!(
                window(
                    anchor,
                    direction,
                    count.parse().unwrap(),
                    unit,
                    today == "true"
                ),
                Ok((day(start), day(end))),
                "{row}"
            );
        }
    }

    #[test]
    fn invalid_tuples_and_overflow() {
        for (direction, count, unit, today) in [
            ("this", 2, "day", true),
            ("this", 1, "month", true),
            ("this", 1, "calendar_month", false),
            ("last", 1, "calendar_week", true),
            ("last", 0, "day", true),
            ("next", 1001, "day", false),
            ("previous", 1, "day", true),
            ("last", 1, "quarter", true),
        ] {
            assert_eq!(parse(direction, count, unit, today), Err(INVALID));
        }
        for (anchor, direction, count, unit, today) in [
            ("9999-12-31", "last", 1, "day", true),
            ("9999-06-01", "this", 1, "calendar_year", true),
            ("0001-01-03", "last", 1, "week", false),
            ("9000-01-01", "next", 1000, "year", false),
        ] {
            assert_eq!(
                window(anchor, direction, count, unit, today),
                Err(OUT_OF_RANGE)
            );
        }
    }
}
