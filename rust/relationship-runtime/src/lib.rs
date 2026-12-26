mod planner;

use dataviz_query_runtime::scalar::{CanonicalKey, Scalar, parse_tagged_scalar};
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::mem::{Discriminant, discriminant};
use std::time::Instant;

pub const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ROWS: usize = 50_000;
const MAX_CELLS: usize = 250_000;
const MAX_WIDTH: usize = 256;
const MAX_TABLES: usize = 33;
const MAX_WORK: usize = 2_000_000;
const MAX_MEMORY: usize = 256 * 1024 * 1024;
const MAX_CELL: usize = 16_384;

#[derive(Debug, Serialize)]
struct Bounded<T, const N: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Bounded<T, N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BoundVisitor<T, const N: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for BoundVisitor<T, N> {
            type Value = Bounded<T, N>;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("bounded sequence")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = access.next_element()? {
                    if values.len() == N {
                        return Err(de::Error::custom("bounds"));
                    }
                    values.push(value);
                }
                Ok(Bounded(values))
            }
        }
        deserializer.deserialize_seq(BoundVisitor::<T, N>(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "lowercase",
    deny_unknown_fields
)]
enum Cell {
    Null,
    Bool(bool),
    Int(String),
    Float(String),
    Decimal(String),
    String(String),
    Date(String),
    Datetime(String),
    Time(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    width: usize,
    rows: Bounded<Bounded<Cell, MAX_WIDTH>, MAX_ROWS>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Join {
    table: usize,
    #[serde(default)]
    parent: usize,
    from: Bounded<usize, MAX_WIDTH>,
    to: Bounded<usize, MAX_WIDTH>,
    one_to_one: bool,
    secured: bool,
    #[serde(default)]
    semijoin: bool,
    #[serde(default = "default_true")]
    child_unique: bool,
    #[serde(default)]
    date_part: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Projection {
    table: usize,
    column: usize,
    alias: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: u32,
    op: String,
    tables: Bounded<Table, MAX_TABLES>,
    joins: Bounded<Join, 32>,
    projections: Bounded<Projection, MAX_WIDTH>,
}

type Key = Vec<(Discriminant<Scalar>, CanonicalKey)>;

fn digits(bytes: &[u8], range: std::ops::Range<usize>) -> bool {
    bytes
        .get(range)
        .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
}

fn bounded(bytes: &[u8], start: usize, max: u8) -> bool {
    digits(bytes, start..start + 2) && (bytes[start] - b'0') * 10 + (bytes[start + 1] - b'0') <= max
}

fn calendar_day(text: &str, allow_date: bool, allow_time: bool) -> Option<&str> {
    let bytes = text.as_bytes();
    let day = digits(bytes, 0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(bytes, 5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(bytes, 8..10);
    if !day {
        return None;
    }
    if bytes.len() == 10 {
        return allow_date.then(|| &text[..10]);
    }
    let time = allow_time
        && bytes.get(10) == Some(&b'T')
        && bounded(bytes, 11, 23)
        && bytes.get(13) == Some(&b':')
        && bounded(bytes, 14, 59)
        && bytes.get(16) == Some(&b':')
        && bounded(bytes, 17, 59);
    let fraction = match bytes.get(19..) {
        Some([]) => true,
        Some([b'.', rest @ ..]) => {
            (1..=9).contains(&rest.len()) && rest.iter().all(u8::is_ascii_digit)
        }
        _ => false,
    };
    (time && fraction).then(|| &text[..10])
}

fn date_part_scalar(cell: &Cell) -> Result<Scalar, ()> {
    let day = match cell {
        Cell::Date(text) => calendar_day(text, true, false),
        Cell::Datetime(text) => calendar_day(text, false, true),
        Cell::String(text) => calendar_day(text, true, true),
        _ => None,
    }
    .ok_or(())?;
    let scalar = parse_tagged_scalar(
        &serde_json::json!({"type": "date", "value": day}),
        MAX_CELL,
        false,
    )
    .map_err(|_| ())?;
    matches!(scalar, Scalar::Date(_))
        .then_some(scalar)
        .ok_or(())
}

fn key(row: &[Cell], fields: &[usize], date_part: bool) -> Result<Option<Key>, ()> {
    let mut output = Vec::with_capacity(fields.len());
    for field in fields {
        let cell = row.get(*field).ok_or(())?;
        if matches!(cell, Cell::Null) {
            return Ok(None);
        }
        let scalar = if date_part {
            date_part_scalar(cell)?
        } else {
            let wire = serde_json::to_value(cell).map_err(|_| ())?;
            parse_tagged_scalar(&wire, MAX_CELL, false).map_err(|_| ())?
        };
        output.push((discriminant(&scalar), scalar.canonical_key()));
    }
    Ok(Some(output))
}

fn unique_keys(
    rows: &[Bounded<Cell, MAX_WIDTH>],
    fields: &[usize],
    date_part: bool,
    start: Instant,
) -> Result<(), ()> {
    let mut seen = HashSet::new();
    for row in rows {
        if start.elapsed().as_secs() >= 5 {
            return Err(());
        }
        match key(&row.0, fields, date_part)? {
            Some(identity) => {
                if !seen.insert(identity) {
                    return Err(());
                }
            }
            None if date_part => return Err(()),
            None => {}
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct OutputRow<'a> {
    fact: usize,
    sources: Vec<Option<usize>>,
    values: Vec<&'a Cell>,
}

#[derive(Serialize)]
struct Response<'a> {
    protocol: u32,
    status: &'static str,
    columns: Vec<&'a str>,
    rows: Vec<OutputRow<'a>>,
}

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len().saturating_add(bytes.len()) > MAX_BYTES {
            return Err(io::Error::other("bounds"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn execute(raw: &[u8]) -> Result<Vec<u8>, ()> {
    if raw.len() > MAX_BYTES || raw.len().saturating_mul(64) > MAX_MEMORY {
        return Err(());
    }
    let start = Instant::now();
    let request: Request = match serde_json::from_slice(raw) {
        Ok(request) => request,
        Err(_) => return planner::execute(raw),
    };
    let tables = &request.tables.0;
    if request.protocol != 1 || request.op != "materialize_lookups" || tables.is_empty() {
        return Err(());
    }
    let joins = &request.joins.0;
    if joins.len() + 1 != tables.len() {
        return Err(());
    }
    if tables.iter().any(|table| table.width > MAX_WIDTH) {
        return Err(());
    }
    let total_rows: usize = tables.iter().map(|t| t.rows.0.len()).sum();
    let total_cells: usize = tables.iter().map(|t| t.rows.0.len() * t.width).sum();
    let output_cells = tables[0].rows.0.len() * request.projections.0.len();
    let mut depths = vec![None; tables.len()];
    let mut semijoin_table = vec![false; tables.len()];
    depths[0] = Some(0);
    let mut key_work = 0;
    for join in joins {
        let depth = depths.get(join.parent).copied().flatten().ok_or(())? + 1;
        let target = depths.get_mut(join.table).ok_or(())?;
        if depth > 4 || target.is_some() {
            return Err(());
        }
        if join.semijoin && !join.secured {
            return Err(());
        }
        if !join.semijoin && (semijoin_table[join.parent] || !join.child_unique) {
            return Err(());
        }
        *target = Some(depth);
        semijoin_table[join.table] = join.semijoin;
        key_work += (tables[0].rows.0.len() + tables[join.table].rows.0.len()) * join.from.0.len();
        if (join.one_to_one || join.secured) && join.parent != 0 {
            key_work += tables[join.parent].rows.0.len() * join.from.0.len();
        }
    }
    if total_rows > MAX_ROWS
        || total_cells > MAX_CELLS
        || output_cells > MAX_CELLS
        || key_work + output_cells > MAX_WORK
        || raw
            .len()
            .saturating_mul(64)
            .saturating_add(total_cells * 512)
            > MAX_MEMORY
    {
        return Err(());
    }
    for table in tables {
        if table.width > MAX_WIDTH || table.rows.0.iter().any(|r| r.0.len() != table.width) {
            return Err(());
        }
        for row in &table.rows.0 {
            if start.elapsed().as_secs() >= 5 {
                return Err(());
            }
            for cell in &row.0 {
                parse_tagged_scalar(
                    &serde_json::to_value(cell).map_err(|_| ())?,
                    MAX_CELL,
                    false,
                )
                .map_err(|_| ())?;
            }
        }
    }
    for join in joins {
        if join.from.0.is_empty() || join.from.0.len() != join.to.0.len() {
            return Err(());
        }
        let table = tables.get(join.table).ok_or(())?;
        if join.from.0.iter().any(|f| *f >= tables[join.parent].width)
            || join.to.0.iter().any(|f| *f >= table.width)
        {
            return Err(());
        }
        if join.date_part {
            if join.from.0.len() != 1 {
                return Err(());
            }
            for (rows, fields) in [
                (&tables[join.parent].rows.0, &join.from.0),
                (&table.rows.0, &join.to.0),
            ] {
                for row in rows {
                    key(&row.0, fields, true)?;
                }
            }
        }
        if join.child_unique {
            unique_keys(&table.rows.0, &join.to.0, join.date_part, start)?;
        }
        if join.one_to_one {
            unique_keys(
                &tables[join.parent].rows.0,
                &join.from.0,
                join.date_part,
                start,
            )?;
        }
    }
    let mut aliases = HashSet::new();
    for projection in &request.projections.0 {
        if projection.alias.len() > MAX_CELL
            || !aliases.insert(&projection.alias)
            || projection.column >= tables.get(projection.table).ok_or(())?.width
            || semijoin_table[projection.table]
        {
            return Err(());
        }
    }
    let mut alive: Vec<Vec<bool>> = tables
        .iter()
        .map(|table| vec![true; table.rows.0.len()])
        .collect();
    for join in joins.iter().rev() {
        if !join.secured {
            continue;
        }
        let mut allowed = HashSet::new();
        for (ordinal, row) in tables[join.table].rows.0.iter().enumerate() {
            if start.elapsed().as_secs() >= 5 {
                return Err(());
            }
            if !alive[join.table][ordinal] {
                continue;
            }
            if let Some(identity) = key(&row.0, &join.to.0, join.date_part)? {
                allowed.insert(identity);
            }
        }
        for (ordinal, row) in tables[join.parent].rows.0.iter().enumerate() {
            if start.elapsed().as_secs() >= 5 {
                return Err(());
            }
            if !alive[join.parent][ordinal] {
                continue;
            }
            let matched = key(&row.0, &join.from.0, join.date_part)?
                .is_some_and(|identity| allowed.contains(&identity));
            if !matched {
                alive[join.parent][ordinal] = false;
            }
        }
    }
    let mut indexes: Vec<Option<HashMap<Key, usize>>> = Vec::with_capacity(joins.len());
    for join in joins {
        if join.semijoin {
            indexes.push(None);
            continue;
        }
        let mut index = HashMap::new();
        for (ordinal, row) in tables[join.table].rows.0.iter().enumerate() {
            if start.elapsed().as_secs() >= 5 {
                return Err(());
            }
            if !alive[join.table][ordinal] {
                continue;
            }
            if let Some(identity) = key(&row.0, &join.to.0, join.date_part)? {
                index.insert(identity, ordinal);
            }
        }
        indexes.push(Some(index));
    }
    let null = Cell::Null;
    let mut rows = Vec::new();
    for (fact, &survives) in alive[0].iter().enumerate() {
        if start.elapsed().as_secs() >= 5 {
            return Err(());
        }
        if !survives {
            continue;
        }
        let mut sources = vec![None; tables.len()];
        sources[0] = Some(fact);
        let mut visible = true;
        for (join, index) in joins.iter().zip(&indexes) {
            let Some(index) = index else {
                continue;
            };
            let source = match sources[join.parent] {
                Some(parent) => key(
                    &tables[join.parent].rows.0[parent].0,
                    &join.from.0,
                    join.date_part,
                )?
                .and_then(|k| index.get(&k).copied()),
                None => None,
            };
            if join.secured && source.is_none() {
                visible = false;
                break;
            }
            sources[join.table] = source;
        }
        if !visible {
            continue;
        }
        let values = request
            .projections
            .0
            .iter()
            .map(|projection| {
                sources[projection.table].map_or(&null, |source| {
                    &tables[projection.table].rows.0[source].0[projection.column]
                })
            })
            .collect();
        rows.push(OutputRow {
            fact,
            sources,
            values,
        });
    }
    let response = Response {
        protocol: 1,
        status: "ok",
        columns: request
            .projections
            .0
            .iter()
            .map(|p| p.alias.as_str())
            .collect(),
        rows,
    };
    let mut output = Output(Vec::new());
    serde_json::to_writer(&mut output, &response).map_err(|_| ())?;
    Ok(output.0)
}

pub fn execute_bytes(raw: &[u8]) -> Vec<u8> {
    execute(raw).unwrap_or_else(|()| br#"{"protocol":1,"status":"error"}"#.to_vec())
}

#[cfg(test)]
mod tests {
    use super::execute_bytes;
    use serde_json::{Value, json};

    fn run(request: Value) -> Value {
        let raw = serde_json::to_vec(&request).unwrap();
        serde_json::from_slice(&execute_bytes(&raw)).unwrap()
    }

    fn int_cell(value: i64) -> Value {
        json!({"type": "int", "value": value.to_string()})
    }

    fn str_cell(value: &str) -> Value {
        json!({"type": "string", "value": value})
    }

    #[test]
    fn many_to_many_semijoin_avoids_fanout_and_drops_unmatched() {
        let reply = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 2, "rows": [
                    [int_cell(1), int_cell(10)],
                    [int_cell(1), int_cell(20)],
                    [int_cell(2), int_cell(30)],
                    [{"type": "null"}, int_cell(40)]
                ]},
                {"width": 1, "rows": [[int_cell(1)], [int_cell(1)], [{"type": "null"}]]}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": false,
                "secured": true,
                "semijoin": true,
                "child_unique": false
            }],
            "projections": [{"table": 0, "column": 1, "alias": "__lookup_0"}]
        }));
        assert_eq!(reply["status"], "ok");
        assert_eq!(
            reply["rows"],
            json!([
                {"fact": 0, "sources": [0, null], "values": [int_cell(10)]},
                {"fact": 1, "sources": [1, null], "values": [int_cell(20)]}
            ])
        );
    }

    #[test]
    fn bidirectional_one_to_many_semijoin_enforces_parent_uniqueness() {
        let ok = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 2, "rows": [[int_cell(1), str_cell("North")], [int_cell(2), str_cell("South")]]},
                {"width": 1, "rows": [[int_cell(1)], [int_cell(1)]]}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": true,
                "secured": true,
                "semijoin": true,
                "child_unique": false
            }],
            "projections": [{"table": 0, "column": 1, "alias": "__lookup_0"}]
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(
            ok["rows"],
            json!([{"fact": 0, "sources": [0, null], "values": [str_cell("North")]}])
        );
        let duplicate_parent = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 2, "rows": [[int_cell(1), str_cell("North")], [int_cell(1), str_cell("Dup")]]},
                {"width": 1, "rows": [[int_cell(1)]]}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": true,
                "secured": true,
                "semijoin": true,
                "child_unique": false
            }],
            "projections": [{"table": 0, "column": 1, "alias": "__lookup_0"}]
        }));
        assert_eq!(duplicate_parent["status"], "error");
    }

    #[test]
    fn multi_hop_lookup_then_semijoin_propagates_bottom_up() {
        let reply = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 2, "rows": [
                    [int_cell(1), int_cell(10)],
                    [int_cell(2), int_cell(20)],
                    [int_cell(99), int_cell(30)]
                ]},
                {"width": 2, "rows": [
                    [int_cell(1), str_cell("North")],
                    [int_cell(2), str_cell("South")]
                ]},
                {"width": 1, "rows": [[int_cell(1)], [int_cell(1)]]}
            ],
            "joins": [
                {"table": 1, "from": [0], "to": [0], "one_to_one": false, "secured": true},
                {
                    "table": 2,
                    "parent": 1,
                    "from": [0],
                    "to": [0],
                    "one_to_one": false,
                    "secured": true,
                    "semijoin": true,
                    "child_unique": false
                }
            ],
            "projections": [
                {"table": 1, "column": 1, "alias": "__lookup_0"},
                {"table": 0, "column": 1, "alias": "__lookup_1"}
            ]
        }));
        assert_eq!(reply["status"], "ok");
        assert_eq!(
            reply["rows"],
            json!([{"fact": 0, "sources": [0, 0, null], "values": [str_cell("North"), int_cell(10)]}])
        );
    }

    #[test]
    fn rejects_semijoin_projection_and_invalid_join_flags() {
        let project_semijoin = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 1, "rows": [[int_cell(1)]]},
                {"width": 1, "rows": [[int_cell(1)]]}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": false,
                "secured": true,
                "semijoin": true,
                "child_unique": false
            }],
            "projections": [{"table": 1, "column": 0, "alias": "__lookup_0"}]
        }));
        assert_eq!(project_semijoin["status"], "error");
        let unsecured_semijoin = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 1, "rows": [[int_cell(1)]]},
                {"width": 1, "rows": [[int_cell(1)]]}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": false,
                "secured": false,
                "semijoin": true,
                "child_unique": false
            }],
            "projections": [{"table": 0, "column": 0, "alias": "__lookup_0"}]
        }));
        assert_eq!(unsecured_semijoin["status"], "error");
        let non_unique_lookup = run(json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 1, "rows": [[int_cell(1)]]},
                {"width": 1, "rows": [[int_cell(1)]]}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": false,
                "secured": false,
                "semijoin": false,
                "child_unique": false
            }],
            "projections": [{"table": 0, "column": 0, "alias": "__lookup_0"}]
        }));
        assert_eq!(non_unique_lookup["status"], "error");
    }

    fn day_request(
        facts: Vec<Value>,
        calendar: Vec<Value>,
        date_part: bool,
        secured: bool,
    ) -> Value {
        json!({
            "protocol": 1,
            "op": "materialize_lookups",
            "tables": [
                {"width": 2, "rows": facts},
                {"width": 2, "rows": calendar}
            ],
            "joins": [{
                "table": 1,
                "from": [0],
                "to": [0],
                "one_to_one": false,
                "secured": secured,
                "date_part": date_part
            }],
            "projections": [
                {"table": 1, "column": 1, "alias": "__lookup_0"},
                {"table": 0, "column": 1, "alias": "__lookup_1"}
            ]
        })
    }

    #[test]
    fn date_part_join_table() {
        let blank_cell = json!({"type": "null"});
        let facts = vec![
            json!([str_cell("2024-02-28T12:00:00"), int_cell(2)]),
            json!([{"type": "datetime", "value": "2024-02-29T23:59:59.999999"}, int_cell(3)]),
            json!([str_cell("2024-03-01T12:00:00"), int_cell(5)]),
            json!([str_cell("2024-03-02T00:00:00"), int_cell(7)]),
            json!([blank_cell.clone(), int_cell(11)]),
            json!([str_cell("2024-03-03T00:00:00"), int_cell(13)]),
        ];
        let calendar = vec![
            json!([str_cell("2024-02-28T00:00:00"), str_cell("Feb")]),
            json!([{"type": "date", "value": "2024-02-29"}, str_cell("Feb")]),
            json!([str_cell("2024-03-01T00:00:00"), str_cell("Mar")]),
            json!([str_cell("2024-03-02T00:00:00"), str_cell("Mar")]),
        ];
        let sources = |reply: &Value| -> Vec<Value> {
            reply["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| json!([row["fact"], row["sources"][1]]))
                .collect()
        };

        let same_day = run(day_request(facts.clone(), calendar.clone(), true, false));
        assert_eq!(same_day["status"], "ok");
        assert_eq!(
            sources(&same_day),
            vec![
                json!([0, 0]),
                json!([1, 1]),
                json!([2, 2]),
                json!([3, 3]),
                json!([4, null]),
                json!([5, null])
            ]
        );
        assert_eq!(
            same_day["rows"][2]["values"],
            json!([str_cell("Mar"), int_cell(5)])
        );

        let exact = run(day_request(facts.clone(), calendar.clone(), false, false));
        assert_eq!(exact["status"], "ok");
        assert_eq!(
            sources(&exact),
            vec![
                json!([0, null]),
                json!([1, null]),
                json!([2, null]),
                json!([3, 3]),
                json!([4, null]),
                json!([5, null])
            ]
        );

        let secured = run(day_request(
            facts.clone(),
            calendar[..2].to_vec(),
            true,
            true,
        ));
        assert_eq!(secured["status"], "ok");
        assert_eq!(sources(&secured), vec![json!([0, 0]), json!([1, 1])]);

        let mut duplicated = calendar.clone();
        duplicated.push(json!([str_cell("2024-03-01T08:00:00"), str_cell("Dup")]));
        assert_eq!(
            run(day_request(facts.clone(), duplicated.clone(), true, false))["status"],
            "error"
        );
        assert_eq!(
            run(day_request(facts.clone(), duplicated, false, false))["status"],
            "ok"
        );

        let mut blank = calendar.clone();
        blank.push(json!([blank_cell, str_cell("Blank")]));
        assert_eq!(
            run(day_request(facts.clone(), blank, true, false))["status"],
            "error"
        );

        for invalid in [
            str_cell("2023-02-29T00:00:00"),
            str_cell("2024-03-01T00:00:00+00:00"),
            str_cell("2024-03-01 00:00:00"),
            json!({"type": "datetime", "value": "2024-03-01T00:00:00+00:00"}),
            int_cell(20_240_301),
        ] {
            let mut bad = facts.clone();
            bad.push(json!([invalid, int_cell(1)]));
            assert_eq!(
                run(day_request(bad, calendar.clone(), true, false))["status"],
                "error"
            );
        }
    }
}
