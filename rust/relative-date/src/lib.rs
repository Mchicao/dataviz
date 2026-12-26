use chrono::{Datelike, NaiveDate};

pub const MAX_COUNT: i64 = 1000;
pub const MAX_BATCH: usize = 4096;
pub const MAX_CLAUSES: usize = 4096;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    ModelRequired,
    UnknownField,
    AnchorType,
    TooMany,
    Invalid,
    OutOfRange,
    Clauses,
}

impl Rejection {
    pub fn code(self) -> &'static str {
        match self {
            Self::ModelRequired => "model_required",
            Self::UnknownField => "unknown_field",
            Self::AnchorType => "anchor_type",
            Self::TooMany => "too_many",
            Self::Invalid => "invalid_values",
            Self::OutOfRange => "out_of_range",
            Self::Clauses => "clauses",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field<'a> {
    pub entity: &'a str,
    pub name: &'a str,
    pub data_type: &'a str,
    pub physical: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model<'a> {
    pub fields: Vec<Field<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target<'a> {
    pub entity: &'a str,
    pub name: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending<'a> {
    pub target: Option<Target<'a>>,
    pub direction: &'a str,
    pub count: i64,
    pub unit: &'a str,
    pub include_today: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query<'a> {
    pub source: &'a str,
    pub clauses: [usize; 5],
    pub pending: Vec<Pending<'a>>,
}

fn accepted(model: &Model, source: &str, target: Target) -> bool {
    let owner = if target.entity.is_empty() {
        source
    } else {
        target.entity
    };
    model.fields.iter().any(|field| {
        field.entity == owner
            && field.name == target.name
            && field.physical
            && matches!(field.data_type, "date" | "datetime")
    })
}

fn parse_all(queries: &[Query]) -> Result<Vec<Vec<RelativeDate>>, Rejection> {
    let mut parsed = Vec::with_capacity(queries.len());
    for query in queries {
        let mut specs = Vec::with_capacity(query.pending.len());
        for pending in &query.pending {
            let spec = parse(
                pending.direction,
                pending.count,
                pending.unit,
                pending.include_today,
            );
            specs.push(spec.map_err(|_| Rejection::Invalid)?);
        }
        parsed.push(specs);
    }
    Ok(parsed)
}

pub fn expand(
    model: Option<&Model>,
    anchor: Option<NaiveDate>,
    queries: &[Query],
) -> Result<Vec<Vec<(NaiveDate, NaiveDate)>>, Rejection> {
    let total = queries.iter().fold(0_usize, |sum, query| {
        sum.saturating_add(query.pending.len())
    });
    if total == 0 {
        return Ok(queries.iter().map(|_| Vec::new()).collect());
    }
    let model = model.ok_or(Rejection::ModelRequired)?;
    for query in queries {
        for pending in &query.pending {
            if pending
                .target
                .is_none_or(|target| !accepted(model, query.source, target))
            {
                return Err(Rejection::UnknownField);
            }
        }
    }
    let anchor = anchor.ok_or(Rejection::AnchorType)?;
    if total > MAX_BATCH {
        return Err(Rejection::TooMany);
    }
    let specs = parse_all(queries)?;
    let mut windows = Vec::with_capacity(specs.len());
    for query_specs in &specs {
        let mut resolved = Vec::with_capacity(query_specs.len());
        for spec in query_specs {
            resolved.push(resolve(spec, anchor).map_err(|_| Rejection::OutOfRange)?);
        }
        windows.push(resolved);
    }
    for (query, query_specs) in queries.iter().zip(&specs) {
        let clauses = query
            .clauses
            .iter()
            .fold(query_specs.len(), |sum, count| sum.saturating_add(*count));
        if !query_specs.is_empty() && clauses > MAX_CLAUSES {
            return Err(Rejection::Clauses);
        }
    }
    Ok(windows)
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

    fn field<'a>(entity: &'a str, name: &'a str, data_type: &'a str, physical: bool) -> Field<'a> {
        Field {
            entity,
            name,
            data_type,
            physical,
        }
    }

    fn calendar() -> Model<'static> {
        Model {
            fields: vec![
                field("Calendar", "Day", "date", true),
                field("Calendar", "Stamp", "datetime", true),
                field("Sales", "Day", "string", true),
                field("Sales", "Made", "date", false),
            ],
        }
    }

    fn pending<'a>(entity: &'a str, spec: (&'a str, i64, &'a str, bool)) -> Pending<'a> {
        Pending {
            target: Some(Target {
                entity,
                name: "Day",
            }),
            direction: spec.0,
            count: spec.1,
            unit: spec.2,
            include_today: spec.3,
        }
    }

    fn query<'a>(source: &'a str, clauses: [usize; 5], pending: Vec<Pending<'a>>) -> Query<'a> {
        Query {
            source,
            clauses,
            pending,
        }
    }

    fn text(windows: &[Vec<(NaiveDate, NaiveDate)>]) -> Vec<Vec<(String, String)>> {
        let mut text = Vec::new();
        for bounds in windows {
            let mut query = Vec::new();
            for (start, end) in bounds {
                query.push((start.to_string(), end.to_string()));
            }
            text.push(query);
        }
        text
    }

    #[test]
    fn expansion_resolves_every_pending_window_in_order() {
        let model = calendar();
        let queries = [
            query(
                "Calendar",
                [2, 3, 1, 1, 2],
                vec![
                    pending("", ("last", 2, "day", true)),
                    pending("Calendar", ("next", 1, "month", true)),
                ],
            ),
            query("Sales", [1, 0, 0, 0, 0], vec![]),
            query(
                "Sales",
                [0, 1, 0, 0, 1],
                vec![pending("Calendar", ("last", 1, "calendar_month", false))],
            ),
        ];
        let windows = expand(Some(&model), Some(day("2024-03-01")), &queries).unwrap();
        assert_eq!(
            text(&windows),
            vec![
                vec![
                    ("2024-02-29".to_string(), "2024-03-02".to_string()),
                    ("2024-03-01".to_string(), "2024-04-01".to_string()),
                ],
                vec![],
                vec![("2024-02-01".to_string(), "2024-03-01".to_string())],
            ]
        );
    }

    #[test]
    fn expansion_rejects_targets_before_resolving_windows() {
        let model = calendar();
        let ok = pending("Calendar", ("last", 1, "day", true));
        let invalid = pending("Calendar", ("this", 2, "day", true));
        let missing = Pending {
            target: None,
            ..invalid
        };
        let computed = Pending {
            target: Some(Target {
                entity: "Sales",
                name: "Made",
            }),
            ..invalid
        };
        let unqualified = Pending {
            target: Some(Target {
                entity: "",
                name: "Day",
            }),
            ..invalid
        };
        assert_eq!(
            expand(None, None, &[query("Calendar", [0; 5], vec![])]).unwrap(),
            vec![vec![]]
        );
        assert_eq!(
            expand(None, None, &[query("Calendar", [0; 5], vec![ok])]),
            Err(Rejection::ModelRequired)
        );
        for broken in [
            missing,
            computed,
            unqualified,
            pending("Nope", ("last", 1, "day", true)),
            pending("Sales", ("last", 1, "day", true)),
            pending("", ("next", 1, "week", false)),
        ] {
            assert_eq!(
                expand(Some(&model), None, &[query("Sales", [0; 5], vec![broken])]),
                Err(Rejection::UnknownField)
            );
        }
        let unqualified = query(
            "Calendar",
            [0; 5],
            vec![pending("", ("last", 1, "day", true))],
        );
        assert_eq!(
            expand(Some(&model), Some(day("2024-03-01")), &[unqualified])
                .unwrap()
                .len(),
            1
        );
        let many = vec![invalid; MAX_BATCH + 1];
        assert_eq!(
            expand(
                Some(&model),
                None,
                &[query("Calendar", [0; 5], many.clone())]
            ),
            Err(Rejection::AnchorType)
        );
        assert_eq!(
            expand(
                Some(&model),
                Some(day("2024-03-01")),
                &[query("Calendar", [0; 5], many)]
            ),
            Err(Rejection::TooMany)
        );
    }

    #[test]
    fn expansion_keeps_the_range_and_clause_limits() {
        let model = calendar();
        let anchor = Some(day("9000-01-01"));
        let ok = pending("Calendar", ("last", 1, "day", true));
        let invalid = pending("Calendar", ("this", 2, "day", true));
        let far = pending("Calendar", ("next", 1000, "year", false));
        assert_eq!(
            expand(
                Some(&model),
                anchor,
                &[query("Calendar", [0; 5], vec![ok; MAX_BATCH])]
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            expand(
                Some(&model),
                anchor,
                &[query("Calendar", [0; 5], vec![far, invalid])]
            ),
            Err(Rejection::Invalid)
        );
        assert_eq!(
            expand(
                Some(&model),
                anchor,
                &[query("Calendar", [usize::MAX; 5], vec![far])]
            ),
            Err(Rejection::OutOfRange)
        );
        let fitting = query("Calendar", [MAX_CLAUSES - 1, 0, 0, 0, 0], vec![ok]);
        let untouched = query("Calendar", [usize::MAX; 5], vec![]);
        assert_eq!(
            expand(Some(&model), anchor, &[fitting, untouched])
                .unwrap()
                .len(),
            2
        );
        for clauses in [[MAX_CLAUSES, 0, 0, 0, 0], [0, 0, 2048, 2048, 1]] {
            assert_eq!(
                expand(
                    Some(&model),
                    anchor,
                    &[query("Calendar", clauses, vec![ok])]
                ),
                Err(Rejection::Clauses)
            );
        }
    }
}
