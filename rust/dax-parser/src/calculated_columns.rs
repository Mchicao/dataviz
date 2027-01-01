use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(crate) mod formula;
pub(crate) mod value;

use formula::{Catalog, Formula};
use value::{Outcome, Scalar, Unsupported, load, moment, unify};

pub const INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const ROWS: usize = 1 << 20;
const COLUMNS: usize = 1024;
const CALCULATED: usize = 256;
const WORK: usize = 1 << 27;
const POLL_ROWS: usize = 1024;
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub calculated: Vec<Calculated>,
    pub today: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calculated {
    pub name: String,
    pub expression: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Response {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

pub(crate) fn today(raw: Option<&str>) -> Outcome<Option<chrono::NaiveDateTime>> {
    match raw {
        None => Ok(None),
        Some(text) if text.len() == 10 => moment(text).map(Some).ok_or(Unsupported),
        Some(_) => Err(Unsupported),
    }
}

fn dependency_order(formulas: &[Formula], inputs: usize) -> Outcome<Vec<usize>> {
    let mut order = Vec::with_capacity(formulas.len());
    let mut ready = vec![false; formulas.len()];
    while order.len() < formulas.len() {
        let before = order.len();
        for (index, formula) in formulas.iter().enumerate() {
            let satisfied = formula
                .references
                .iter()
                .all(|reference| *reference < inputs || ready[*reference - inputs]);
            if satisfied && !ready[index] {
                ready[index] = true;
                order.push(index);
            }
        }
        if order.len() == before {
            return Err(Unsupported);
        }
    }
    Ok(order)
}

fn input_column(rows: &[Vec<Value>], index: usize) -> Outcome<Vec<Scalar>> {
    let values = rows
        .iter()
        .map(|row| Scalar::from_json(&row[index]))
        .collect::<Outcome<Vec<_>>>()?;
    load(values)
}

pub(crate) struct RowBudget {
    started: Instant,
    remaining: usize,
}

impl RowBudget {
    pub(crate) fn new(started: Instant, cost: usize, count: usize) -> Outcome<Self> {
        if cost.saturating_mul(count) > WORK {
            return Err(Unsupported);
        }
        Ok(Self {
            started,
            remaining: OUTPUT_BYTES,
        })
    }

    pub(crate) fn evaluate(
        &mut self,
        formula: &Formula,
        columns: &[Vec<Scalar>],
        count: usize,
    ) -> Outcome<Vec<Scalar>> {
        let mut values = Vec::with_capacity(count);
        for row in 0..count {
            if row % POLL_ROWS == 0 && self.started.elapsed() >= DEADLINE {
                return Err(Unsupported);
            }
            let value = formula.evaluate(columns, row)?;
            if let Scalar::Text(text) = &value {
                self.remaining = self.remaining.checked_sub(text.len()).ok_or(Unsupported)?;
            }
            values.push(value);
        }
        unify(&mut values)?;
        Ok(values)
    }
}

fn compute_response(request: &Request, started: Instant) -> Outcome<Response> {
    let inputs = request.columns.len();
    let count = request.rows.len();
    if request.table.is_empty()
        || inputs > COLUMNS
        || count > ROWS
        || request.calculated.len() > CALCULATED
        || request.rows.iter().any(|row| row.len() != inputs)
    {
        return Err(Unsupported);
    }
    let names = request
        .columns
        .iter()
        .chain(request.calculated.iter().map(|column| &column.name))
        .map(String::as_str);
    let catalog = Catalog::new(&request.table, names, today(request.today.as_deref())?)?;
    let formulas = request
        .calculated
        .iter()
        .map(|column| Formula::parse(&column.expression, &catalog))
        .collect::<Outcome<Vec<_>>>()?;
    let cost: usize = formulas.iter().map(|formula| formula.cost).sum();
    let mut budget = RowBudget::new(started, cost, count)?;
    let order = dependency_order(&formulas, inputs)?;
    let mut columns = vec![Vec::new(); inputs + formulas.len()];
    for (index, column) in columns.iter_mut().enumerate().take(inputs) {
        if formulas
            .iter()
            .any(|formula| formula.references.contains(&index))
        {
            *column = input_column(&request.rows, index)?;
        }
    }
    for index in order {
        columns[inputs + index] = budget.evaluate(&formulas[index], &columns, count)?;
    }
    let rows = (0..count)
        .map(|row| {
            columns[inputs..]
                .iter()
                .map(|column| column[row].to_json())
                .collect::<Outcome<Vec<_>>>()
        })
        .collect::<Outcome<Vec<_>>>()?;
    let names: Vec<String> = request
        .calculated
        .iter()
        .map(|column| column.name.clone())
        .collect();
    Ok(Response {
        columns: names,
        rows,
    })
}

pub fn compute_typed(request: &Request) -> Option<Response> {
    compute_response(request, Instant::now()).ok()
}

pub fn compute_typed_with_deadline(request: &Request, deadline: Instant) -> Option<Response> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let started = Instant::now()
        .checked_sub(DEADLINE.saturating_sub(remaining))
        .unwrap_or_else(Instant::now);
    compute_response(request, started).ok()
}

fn compute(input: &[u8], started: Instant) -> Outcome<Vec<u8>> {
    if input.len() > INPUT_BYTES {
        return Err(Unsupported);
    }
    let request: Request = serde_json::from_slice(input).map_err(|_| Unsupported)?;
    let response = compute_response(&request, started)?;
    let output = serde_json::to_vec(&response).map_err(|_| Unsupported)?;
    if output.len() > OUTPUT_BYTES {
        return Err(Unsupported);
    }
    Ok(output)
}

pub fn respond(input: &[u8]) -> Vec<u8> {
    compute(input, Instant::now()).unwrap_or_else(|_| br#"{"error":"unsupported"}"#.to_vec())
}

#[cfg(test)]
fn handle(input: &[u8]) -> Vec<u8> {
    respond(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(request: &Value) -> Value {
        serde_json::from_slice(&handle(&serde_json::to_vec(request).unwrap())).unwrap()
    }

    fn refused() -> Value {
        json!({"error": "unsupported"})
    }

    fn table(columns: Value, rows: Value, calculated: &[(&str, &str)]) -> Value {
        let calculated: Vec<Value> = calculated
            .iter()
            .map(|(name, expression)| json!({"name": name, "expression": expression}))
            .collect();
        run(&json!({
            "table": "Fact", "columns": columns, "rows": rows,
            "calculated": calculated, "today": "2026-08-15"
        }))
    }

    fn single(value: Value, expression: &str) -> Value {
        let response = table(json!(["X"]), json!([[value]]), &[("Out", expression)]);
        if response == refused() {
            return response;
        }
        response["rows"][0][0].clone()
    }

    fn constant(expression: &str) -> Value {
        single(Value::Null, expression)
    }

    #[test]
    fn pipeline_columns_match_persisted_engine_values() {
        let age = "\nABS (\n    DATEDIFF (\n        Fact[Opened],\n        IF (\n            \
                   ISBLANK ( Fact[Closed] ) = TRUE (),\n            TODAY (),\n            \
                   Fact[Closed]\n        ),\n        WEEK\n    )\n)";
        let remaining = "IF(Fact[State]=\"Open\", DATEDIFF(TODAY(),Fact[Closed],DAY),0)";
        let bucket = "IF(\n  ISBLANK('Fact'[Left]),\n  BLANK(),\n  INT('Fact'[Left] / 5) * 5\n)";
        let response = table(
            json!(["State", "Opened", "Closed"]),
            json!([
                ["Lost", "2021-08-17T00:00:00", "2021-11-01T00:00:00"],
                ["Lost", "2021-07-20T00:00:00", "2021-09-28T00:00:00"],
                ["open", "2021-11-09T00:00:00", "2021-11-09T00:00:00"],
                ["Open", "2021-11-09T00:00:00", "2022-05-01T00:00:00"],
                ["Lost", "2026-08-08T00:00:00", null],
                ["Lost", "2026-08-09T00:00:00", null]
            ]),
            &[
                ("Bucket", bucket),
                ("Age", age),
                ("Left", remaining),
                ("Empty", "BLANK()"),
                ("One", "1"),
            ],
        );
        assert_eq!(
            response,
            json!({
                "columns": ["Bucket", "Age", "Left", "Empty", "One"],
                "rows": [
                    [0, 11, 0, null, 1],
                    [0, 10, 0, null, 1],
                    [-1740, 0, -1740, null, 1],
                    [-1570, 25, -1567, null, 1],
                    [0, 1, 0, null, 1],
                    [0, 0, 0, null, 1]
                ]
            })
        );
    }

    #[test]
    fn literal_column_needs_no_inputs_or_date() {
        let request = |rows: Value| {
            run(&json!({
                "table": "T", "columns": [], "rows": rows,
                "calculated": [{"name": "One", "expression": "1"}], "today": null
            }))
        };
        assert_eq!(
            request(json!([[], []])),
            json!({"columns": ["One"], "rows": [[1], [1]]})
        );
        assert_eq!(request(json!([])), json!({"columns": ["One"], "rows": []}));
    }

    #[test]
    fn correction_and_trim_follow_text_rules() {
        let expression = "if('Fact'[X]=\"New Zeland\", \"New Zealand\", TRIM([X]))";
        for (source, expected) in [
            ("New Zeland", "New Zealand"),
            ("new zeland ", "New Zealand"),
            ("  South   Korea ", "South Korea"),
            ("", ""),
        ] {
            assert_eq!(single(json!(source), expression), expected);
        }
        assert_eq!(single(Value::Null, expression), refused());
    }

    #[test]
    fn text_choice_rounding_and_date_functions_refuse_what_they_cannot_match() {
        for (source, expression, expected) in [
            ("abcdef", "LEFT([X], 3)", json!("abc")),
            ("abcdef", "RIGHT([X], 2)", json!("ef")),
            ("ab", "RIGHT([X], 5)", json!("ab")),
            ("abcdef", "MID([X], 2, 3)", json!("bcd")),
            ("abcdef", "LEN([X])", json!(6)),
            ("straße", "UPPER([X])", json!("STRAßE")),
            ("ÁB", "LOWER([X])", json!("áb")),
            ("abab", "SUBSTITUTE([X], \"b\", \"-\")", json!("a-a-")),
            ("b", "SWITCH([X], \"a\", 1, \"B\", 2, 3)", json!(2)),
            ("c", "SWITCH(TRUE(), [X] = \"a\", 1, 3)", json!(3)),
            ("", "TRUNC(-2.5)", json!(-2)),
            ("", "ROUND(2.5, 0)", json!(3.0)),
            ("", "ROUND(7, 2)", json!(7)),
            ("", "DATE(2023, 14, 1)", json!("2024-02-01T00:00:00")),
            (
                "",
                "EOMONTH(DATE(2024, 1, 15), 1)",
                json!("2024-02-29T00:00:00"),
            ),
            (
                "",
                "EDATE(DATE(2024, 1, 31), 1)",
                json!("2024-02-29T00:00:00"),
            ),
        ] {
            assert_eq!(single(json!(source), expression), expected, "{expression}");
        }
        for (source, expression) in [
            ("", "LEFT(BLANK(), 1)"),
            ("a", "MID([X], 0, 1)"),
            ("ı", "UPPER([X])"),
            ("", "ROUND(2.55, 1)"),
            ("a", "SUBSTITUTE([X], \"\", \"b\")"),
        ] {
            assert_eq!(single(json!(source), expression), refused(), "{expression}");
        }
    }

    #[test]
    fn date_formats_use_supported_patterns_only() {
        for (pattern, expected) in [
            ("MMM", "Feb"),
            ("MMMM", "February"),
            ("yyyy-MM-dd", "2024-02-05"),
            ("d/m/yy", "5/2/24"),
            ("dddd, ddd", "Monday, Mon"),
            ("\\Qq", "Q1"),
        ] {
            let expression = format!("Format([X],\"{pattern}\")");
            assert_eq!(single(json!("2024-02-05T13:45:00"), &expression), expected);
        }
        assert_eq!(single(Value::Null, "FORMAT([X], \"MMM\")"), "");
        for pattern in ["", "-", "Short Date", "Medium Date", "hh", "yyy", "MMMMM"] {
            let expression = format!("FORMAT([X], \"{pattern}\")");
            assert_eq!(single(json!("2024-02-05"), &expression), refused());
        }
        assert_eq!(single(json!("text"), "FORMAT([X], \"MMM\")"), refused());
        assert_eq!(single(json!(3), "FORMAT([X], \"MMM\")"), refused());
    }

    #[test]
    fn number_formats_round_group_and_pad() {
        for (value, pattern, expected) in [
            (json!(7), "000", "007"),
            (json!(1234567), "#,0", "1,234,567"),
            (json!(-1234.5), "#,0.00", "-1,234.50"),
            (json!(999.995), "0.00", "1000.00"),
            (json!(1.005), "0.00", "1.01"),
            (json!(0.125), "0.0%", "12.5%"),
            (json!(-0.001), "0.00", "0.00"),
            (json!(0), "#,0", "0"),
        ] {
            let expression = format!("FORMAT([X], \"{pattern}\")");
            assert_eq!(single(value, &expression), expected, "{pattern}");
        }
    }

    #[test]
    fn date_differences_count_crossed_boundaries() {
        let rows = json!([["2023-12-30T23:59:59", "2024-01-01T00:00:01"]]);
        for (unit, expected) in [
            ("SECOND", 86402),
            ("MINUTE", 1441),
            ("HOUR", 25),
            ("DAY", 2),
            ("WEEK", 1),
            ("MONTH", 1),
            ("QUARTER", 1),
            ("YEAR", 1),
        ] {
            let forward = format!("DATEDIFF([A], [B], {unit})");
            let backward = format!("DATEDIFF([B], [A], {unit})");
            let response = table(
                json!(["A", "B"]),
                rows.clone(),
                &[("F", &forward), ("R", &backward)],
            );
            assert_eq!(response["rows"], json!([[expected, -expected]]), "{unit}");
        }
        assert_eq!(constant("DATEDIFF(TODAY(), [X], DAY)"), refused());
        assert_eq!(constant("DATEDIFF(TODAY(), TODAY(), \"DAY\")"), refused());
    }

    #[test]
    fn time_dependence_requires_a_valid_refresh_date() {
        let request = |today: Value, expression: &str| {
            run(&json!({
                "table": "T", "columns": [], "rows": [],
                "calculated": [{"name": "C", "expression": expression}], "today": today
            }))
        };
        let accepted = json!({"columns": ["C"], "rows": []});
        assert_eq!(request(json!("2026-08-15"), "TODAY()"), accepted);
        assert_eq!(request(json!("2026-08-15"), "NOW()"), refused());
        assert_eq!(
            request(Value::Null, "IF(FALSE(), TODAY(), BLANK())"),
            refused()
        );
        for today in ["2026-02-30", "2026-08-15T00:00:00", "15/08/2026"] {
            assert_eq!(request(json!(today), "1"), refused());
        }
        assert_eq!(constant("TODAY()"), "2026-08-15T00:00:00");
    }

    #[test]
    fn blanks_follow_operator_rules() {
        for (expression, expected) in [
            ("[X] = 0", json!(true)),
            ("[X] = \"\"", json!(true)),
            ("[X] = FALSE()", json!(true)),
            ("[X] == 0", json!(false)),
            ("[X] == BLANK()", json!(true)),
            ("[X] < 1", json!(true)),
            ("1 > [X]", json!(true)),
            ("[X] < TODAY()", json!(true)),
            ("[X] + 3", json!(3)),
            ("[X] - 3", json!(-3)),
            ("[X] + [X]", Value::Null),
            ("[X] * 3", Value::Null),
            ("[X] / 3", Value::Null),
            ("[X] & \"a\"", json!("a")),
            ("IF([X], 1)", Value::Null),
            ("COALESCE([X], BLANK(), 4)", json!(4)),
            ("DIVIDE(1, [X])", Value::Null),
            ("DIVIDE(1, [X], 9)", json!(9)),
        ] {
            assert_eq!(constant(expression), expected, "{expression}");
        }
        for expression in ["3 / [X]", "ABS([X])", "INT([X])", "YEAR([X])", "[X] & [X]"] {
            assert_eq!(constant(expression), refused(), "{expression}");
        }
    }

    #[test]
    fn precedence_comments_and_numbers_parse() {
        for (expression, expected) in [
            ("1 + 2 * 3", json!(7)),
            ("(1 + 2) * -3", json!(-9)),
            ("10 - 4 - 3", json!(3)),
            ("7 / 2", json!(3.5)),
            ("INT(-7 / 5) * 5", json!(-10)),
            ("\"Q\" & 1 + 2", json!("Q3")),
            ("NOT 1 = 2 && TRUE()", json!(true)),
            ("FALSE() && FALSE() || TRUE()", json!(true)),
            ("1 /* a */ + 1 // b\n -- c\n", json!(2)),
            ("\"a\"\"b\"", json!("a\"b")),
            (".5 + 1", json!(1.5)),
        ] {
            assert_eq!(constant(expression), expected, "{expression}");
        }
        for expression in [
            "",
            "1 +",
            "1 2",
            "(1",
            "1e3",
            "1.2.3",
            "\"open",
            "/* open",
            "SUM([X])",
            "Other[X]",
            "[Missing]",
            "IF(1)",
            "9223372036854775807 + 1",
            "1 / 0",
            "\"a\" = 1",
            "TRUE() = 1",
            "\"a\" < \"b\"",
            "IF(\"a\", 1, 2)",
        ] {
            assert_eq!(constant(expression), refused(), "{expression}");
        }
    }

    #[test]
    fn names_resolve_case_insensitively_with_escapes() {
        let request = json!({
            "table": "It's", "columns": ["a]b"], "rows": [[2]],
            "calculated": [{"name": "C", "expression": "'IT''S'[A]]B] * 2"}], "today": null
        });
        assert_eq!(run(&request)["rows"], json!([[4]]));
    }

    #[test]
    fn dependencies_reject_cycles_and_duplicate_names() {
        let rows = json!([[1]]);
        let chained = [("C", "[B] + 1"), ("B", "[A] + 1"), ("A", "[X] + 1")];
        assert_eq!(
            table(json!(["X"]), rows.clone(), &chained),
            json!({"columns": ["C", "B", "A"], "rows": [[4, 3, 2]]})
        );
        for calculated in [
            &[("A", "[A]")][..],
            &[("A", "[B]"), ("B", "[A]")],
            &[("x", "1")],
            &[("A", "1"), ("a", "2")],
            &[("", "1")],
        ] {
            assert_eq!(table(json!(["X"]), rows.clone(), calculated), refused());
        }
    }

    #[test]
    fn iso_columns_are_dates_only_when_every_value_is() {
        let expression = [("Y", "YEAR([X])")];
        let dates = json!([["2024-01-31"], [null], ["2023-12-31T10:00:00.5Z"]]);
        assert_eq!(table(json!(["X"]), dates, &expression), refused());
        let guarded = [("Y", "IF(ISBLANK([X]), BLANK(), YEAR([X]))"), ("D", "[X]")];
        let dates = json!([["2024-01-31"], [null], ["2023-12-31T10:00:00.5Z"]]);
        assert_eq!(
            table(json!(["X"]), dates, &guarded)["rows"],
            json!([
                [2024, "2024-01-31T00:00:00"],
                [null, null],
                [2023, "2023-12-31T10:00:00.500"]
            ])
        );
        let mixed = json!([["2024-01-31"], ["n/a"]]);
        assert_eq!(
            table(json!(["X"]), mixed.clone(), &[("T", "TRIM([X])")])["rows"],
            mixed
        );
        assert_eq!(table(json!(["X"]), mixed, &expression), refused());
        assert_eq!(single(json!("2024-01-31"), "[X] & \"\""), refused());
        for text in ["2024-1-31", "2024-01-31T10", "2024-01-31T10:00:00+02:00"] {
            assert_eq!(single(json!(text), "YEAR([X])"), refused());
            assert_eq!(single(json!(text), "TRIM([X])"), text);
        }
    }

    #[test]
    fn calculated_columns_keep_one_type() {
        let rows = json!([[1], [2]]);
        let columns = || json!(["X"]);
        assert_eq!(
            table(columns(), rows.clone(), &[("C", "IF([X]=1, 1, 2.5)")])["rows"],
            json!([[1.0], [2.5]])
        );
        assert_eq!(
            table(columns(), rows, &[("C", "IF([X]=1, 1, \"b\")")]),
            refused()
        );
        assert_eq!(
            table(columns(), json!([[1], ["b"]]), &[("C", "[X]")]),
            refused()
        );
    }

    #[test]
    fn limits_and_malformed_requests_are_refused() {
        assert_eq!(
            constant(&format!("{}1{}", "(".repeat(80), ")".repeat(80))),
            refused()
        );
        assert_eq!(constant(&["1"; 80].join("+")), refused());
        assert_eq!(constant(&format!("\"{}\"", "a".repeat(16384))), refused());
        let doubling: Vec<(String, String)> = (1..40)
            .map(|step| (format!("C{step}"), format!("[C{0}] & [C{0}]", step - 1)))
            .chain([("C0".to_owned(), "\"aaaaaaaaaaaaaaaa\"".to_owned())])
            .collect();
        let doubling: Vec<(&str, &str)> = doubling
            .iter()
            .map(|(name, expression)| (name.as_str(), expression.as_str()))
            .collect();
        assert_eq!(table(json!([]), json!([[]]), &doubling), refused());
        let huge = json!(18446744073709551615_u64);
        assert_eq!(single(huge, "[X]"), refused());
        assert_eq!(single(json!([1]), "[X]"), refused());
        assert_eq!(
            table(json!(["X"]), json!([[1, 2]]), &[("C", "1")]),
            refused()
        );
        for input in [
            &b""[..],
            b"[]",
            b"{\"table\":\"T\"}",
            b"{\"table\":\"T\",\"columns\":[],\"rows\":[],\"calculated\":[],\"today\":null,\"x\":1}",
        ] {
            assert_eq!(handle(input), br#"{"error":"unsupported"}"#);
        }
        assert_eq!(
            handle(&vec![b' '; INPUT_BYTES + 1]),
            br#"{"error":"unsupported"}"#
        );
    }
}
