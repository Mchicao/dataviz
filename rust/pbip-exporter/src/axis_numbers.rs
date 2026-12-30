#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AxisNumber {
    pub units: Option<f64>,
    pub decimals: Option<usize>,
    pub format: Option<String>,
    pub is_lost: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Shape {
    body: String,
    commas: usize,
    decimals: usize,
    unit: String,
}

fn number_run(run: &str) -> Option<(&str, usize, usize)> {
    let (whole, fraction) = run.split_once('.').unwrap_or((run, ""));
    let body = whole.trim_end_matches(',');
    let digits = fraction.trim_end_matches(',');
    if digits.contains(|digit| digit != '0') {
        return None;
    }
    let commas = whole.len() - body.len() + fraction.len() - digits.len();
    Some((body, commas, digits.len()))
}

fn shape(format: &str) -> Option<Shape> {
    let mut found: Option<Shape> = None;
    let mut body = String::new();
    let mut rest = format;
    while let Some(letter) = rest.chars().next() {
        let end = match letter {
            '"' => rest[1..].find('"')? + 2,
            '\\' => rest.chars().take(2).map(char::len_utf8).sum(),
            '#' | '0' => rest
                .find(|other| !matches!(other, '#' | '0' | ',' | '.'))
                .unwrap_or(rest.len()),
            _ => letter.len_utf8(),
        };
        if !matches!(letter, '#' | '0') {
            body.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        let (whole, commas, decimals) = number_run(&rest[..end])?;
        body.push_str(whole);
        rest = &rest[end..];
        let unit = ["\"K\"", "\"M\"", "\"B\""]
            .into_iter()
            .find(|unit| commas > 0 && rest.starts_with(unit))
            .unwrap_or("");
        rest = &rest[unit.len()..];
        let run = Shape {
            body: String::new(),
            commas,
            decimals,
            unit: unit.to_owned(),
        };
        match &found {
            Some(known) if *known != run => return None,
            _ => found = Some(run),
        }
    }
    Some(Shape { body, ..found? })
}

fn spread(shape: &Shape) -> Option<usize> {
    (shape.commas > 1 && shape.decimals == 0).then_some(1)
}

pub(crate) fn axis_number(own: &str, declared: Option<&str>, has_labels: bool) -> AxisNumber {
    let lost = AxisNumber {
        is_lost: true,
        ..AxisNumber::default()
    };
    let Some(declared) = declared else {
        return shape(own)
            .filter(|shape| shape.commas > 0)
            .map(|shape| AxisNumber {
                units: Some(1.0),
                decimals: spread(&shape),
                ..AxisNumber::default()
            })
            .unwrap_or_default();
    };
    let Some(wanted) = shape(declared) else {
        return lost;
    };
    let exact = AxisNumber {
        units: Some(1.0),
        decimals: spread(&wanted).or(Some(wanted.decimals)),
        ..AxisNumber::default()
    };
    if own.is_empty() {
        return if has_labels {
            lost
        } else {
            AxisNumber {
                format: Some(declared.to_owned()),
                ..exact
            }
        };
    }
    let Some(known) = shape(own).filter(|known| known.body == wanted.body) else {
        return lost;
    };
    if known.commas == wanted.commas && known.unit == wanted.unit {
        return exact;
    }
    let units = match (wanted.commas, wanted.unit.as_str()) {
        (1, "\"K\"") => 1e3,
        (2, "\"M\"") => 1e6,
        _ => return lost,
    };
    if known.commas > 0 {
        return lost;
    }
    AxisNumber {
        units: Some(units),
        decimals: (wanted.decimals > 0).then_some(wanted.decimals),
        ..AxisNumber::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(own: &str, declared: Option<&str>) -> (Option<f64>, Option<usize>, bool) {
        let found = axis_number(own, declared, false);
        (found.units, found.decimals, found.is_lost)
    }

    #[test]
    fn a_format_in_millions_keeps_the_marks_below_one_million_apart() {
        assert_eq!(read("\"$\"#,##0,,\"M\"", None), (Some(1.0), Some(1), false));
        assert_eq!(read("\"$\"#,##0.00,,\"M\"", None), (Some(1.0), None, false));
        assert_eq!(read("#,##0,\"K\"", None), (Some(1.0), None, false));
        assert_eq!(read("\"$\"#,##0", None), (None, None, false));
        assert_eq!(read("", None), (None, None, false));
    }

    #[test]
    fn the_format_of_an_axis_is_kept_when_power_bi_can_show_it() {
        for (own, declared, expected) in [
            (
                "\"$\"#,##0",
                "\"$\"#,##0.00,,\"M\"",
                (Some(1e6), Some(2), false),
            ),
            ("\"$\"#,##0", "\"$\"#,##0,\"K\"", (Some(1e3), None, false)),
            ("0.00%", "0%", (Some(1.0), Some(0), false)),
            ("#,##0,\"K\"", "#,##0.0,\"K\"", (Some(1.0), Some(1), false)),
            ("\"$\"#,##0", "#,##0", (None, None, true)),
            ("#,##0,\"K\"", "#,##0", (None, None, true)),
            ("#,##0", "#,##0,", (None, None, true)),
            ("#,##0", "#,##0,,,\"B\"", (None, None, true)),
            ("#,##0", "", (None, None, true)),
            ("#,##0", "0.##", (None, None, true)),
        ] {
            assert_eq!(read(own, Some(declared)), expected, "{own} {declared}");
        }
    }

    #[test]
    fn a_measure_without_a_format_takes_the_one_of_its_axis() {
        let found = axis_number("", Some("0.0%"), false);
        assert_eq!(found.format.as_deref(), Some("0.0%"));
        assert_eq!((found.units, found.decimals), (Some(1.0), Some(1)));
        assert!(axis_number("", Some("0.0%"), true).is_lost);
    }
}
