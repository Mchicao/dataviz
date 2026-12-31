use crate::tests::{Reads, engine, principal, query, storage};
use crate::{Cell, Dataset, QueryService, QuerySpec, Scalar, decode_dataset};
use dataviz_dax_lowering::dax_lowering::respond;
use serde_json::{Value, json};
use std::sync::Arc;

const FORMULAS: [(&str, &str); 4] = [
    (
        "mom",
        "VAR _LastYear = MAX('Date'[Year]) VAR _LastMonth = MAXX(FILTER('Date', 'Date'[Year] = _LastYear), 'Date'[Month Number]) VAR _PrevYear = IF(_LastMonth = 1, _LastYear - 1, _LastYear) VAR _PrevMonth = IF(_LastMonth = 1, 12, _LastMonth - 1) VAR _Exists = CALCULATE([Total], REMOVEFILTERS(), 'Date'[Year] = _PrevYear, 'Date'[Month Number] = _PrevMonth) VAR _Curr = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _LastYear, 'Date'[Month Number] = _LastMonth) + 0 VAR _Prev = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _PrevYear, 'Date'[Month Number] = _PrevMonth) + 0 RETURN IF(ISBLANK(_Exists), BLANK(), _Curr - _Prev)",
    ),
    (
        "mom_share",
        "VAR _LastYear = MAX('Date'[Year]) VAR _LastMonth = MAXX(FILTER('Date', 'Date'[Year] = _LastYear), 'Date'[Month Number]) VAR _PrevYear = IF(_LastMonth = 1, _LastYear - 1, _LastYear) VAR _PrevMonth = IF(_LastMonth = 1, 12, _LastMonth - 1) VAR _Exists = CALCULATE([Total], REMOVEFILTERS(), 'Date'[Year] = _PrevYear, 'Date'[Month Number] = _PrevMonth) VAR _Curr = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _LastYear, 'Date'[Month Number] = _LastMonth) + 0 VAR _Prev = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _PrevYear, 'Date'[Month Number] = _PrevMonth) + 0 RETURN IF(ISBLANK(_Exists), BLANK(), DIVIDE(_Curr - _Prev, _Prev))",
    ),
    (
        "yoy",
        "VAR _Shown = [Total] VAR _Months = SUMMARIZE('Date', 'Date'[Year], 'Date'[Month Number]) VAR _Result = SUMX(_Months, VAR _Year = 'Date'[Year] VAR _Month = 'Date'[Month Number] VAR _Curr = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _Year, 'Date'[Month Number] = _Month) VAR _Prior = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _Year - 1, 'Date'[Month Number] = _Month) RETURN IF(NOT ISBLANK(_Curr) && NOT ISBLANK(_Prior), _Curr - _Prior, BLANK())) RETURN IF(ISBLANK(_Shown), BLANK(), _Result)",
    ),
    (
        "yoy_share",
        "VAR _Shown = [Total] VAR _Months = SUMMARIZE('Date', 'Date'[Year], 'Date'[Month Number]) VAR _Now = SUMX(_Months, VAR _Year = 'Date'[Year] VAR _Month = 'Date'[Month Number] VAR _Curr = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _Year, 'Date'[Month Number] = _Month) VAR _Prior = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _Year - 1, 'Date'[Month Number] = _Month) RETURN IF(NOT ISBLANK(_Curr) && NOT ISBLANK(_Prior), _Curr, BLANK())) VAR _Before = SUMX(_Months, VAR _Year = 'Date'[Year] VAR _Month = 'Date'[Month Number] VAR _Curr = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _Year, 'Date'[Month Number] = _Month) VAR _Prior = CALCULATE([Total], REMOVEFILTERS('Date'), 'Date'[Year] = _Year - 1, 'Date'[Month Number] = _Month) RETURN IF(NOT ISBLANK(_Curr) && NOT ISBLANK(_Prior), _Prior, BLANK())) RETURN IF(ISBLANK(_Shown), BLANK(), DIVIDE(_Now - _Before, _Before))",
    ),
];
const YTD: (&str, &str) = ("ytd", "TOTALYTD([Total], 'Date'[Day])");

fn date(name: &str) -> Value {
    json!({"kind":"field_ref","entity":"Date","name":name})
}

fn accumulated() -> Vec<(&'static str, &'static str)> {
    FORMULAS.iter().copied().chain([YTD]).collect()
}

fn formulas(list: &[(&str, &str)]) -> Vec<Value> {
    let texts: Vec<_> = list
        .iter()
        .map(|(name, text)| json!({"entity":"Sales","name":name,"text":text}))
        .collect();
    let request = json!({"protocol":"dataviz.dax_context.v1","expressions":texts,"measures":["Total"],
        "fields":[["Sales","Item","integer"],["Sales","Amount","integer"],["Date","Day","date"],
            ["Date","Year","integer"],["Date","Month Number","integer"]]});
    let answer: Value =
        serde_json::from_slice(&respond(&serde_json::to_vec(&request).unwrap())).unwrap();
    let found = answer["results"].as_array().unwrap().clone();
    assert!(found.iter().all(Value::is_object), "{answer}");
    found
}

fn request(groups: Value, filters: Value, list: &[(&str, &str)]) -> QuerySpec {
    let mut select: Vec<_> = groups
        .as_array()
        .unwrap()
        .iter()
        .map(|group| json!({"alias":group["name"],"expression":group}))
        .collect();
    select.extend(
        list.iter()
            .map(|(name, _)| *name)
            .zip(formulas(list))
            .map(|(alias, found)| json!({"alias":alias,"expression":found})),
    );
    query(
        json!({"from_datasource":"Sales","group_by":groups,"filters":filters,"select":select,
            "omit_blank_rows":true}),
    )
}

fn rounded_rows(found: &Dataset) -> Vec<Value> {
    let mut rows: Vec<Vec<Value>> = found.encode().unwrap()["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_object().unwrap().values().map(rounded).collect())
        .collect();
    rows.sort_by_key(|row| {
        row.iter()
            .map(|cell| format!("{:>8}", cell.to_string()))
            .collect::<String>()
    });
    rows.into_iter().map(Value::from).collect()
}

async fn compared(groups: Value, filters: Value, policies: Value) -> Vec<Value> {
    answered(groups, filters, policies, &FORMULAS, false).await
}

async fn answered(
    groups: Value,
    filters: Value,
    policies: Value,
    list: &[(&str, &str)],
    correlated: bool,
) -> Vec<Value> {
    answered_with("date", groups, filters, policies, list, correlated).await
}

async fn answered_with(
    stored: &str,
    groups: Value,
    filters: Value,
    policies: Value,
    list: &[(&str, &str)],
    correlated: bool,
) -> Vec<Value> {
    let total = json!({"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]});
    let model = json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"Day","data_type":"date"},{"name":"Item"},{"name":"Amount"}]},
            {"name":"Date","fields":[{"name":"Day","data_type":"date"},{"name":"Year","data_type":"integer"},
                {"name":"Month Number","data_type":"integer"}]}],
        "metrics":[{"name":"Total","entity":"Sales","expression":total}],
        "relationships":[{"from_entity":"Sales","to_entity":"Date","from_fields":["Day"],"to_fields":["Day"]}],
        "rls_intents":policies});
    let typed = |rows: Vec<Value>, columns: Value| {
        let types: serde_json::Map<String, Value> = (0..rows.len())
            .filter(|_| stored == "date")
            .map(|row| (row.to_string(), json!({"Day":"date"})))
            .collect();
        json!({"columns":columns,"rows":rows,"scalar_encoding_version":1,"scalar_types":types})
    };
    let sales = [
        ("2022-11", 1, 10),
        ("2022-11", 2, 5),
        ("2022-12", 1, 20),
        ("2023-01", 1, 30),
        ("2023-01", 2, 7),
        ("2023-03", 1, 8),
        ("2023-11", 1, 16),
    ];
    let sales = sales.map(
        |(month, item, amount)| json!({"Day":format!("{month}-01"),"Item":item,"Amount":amount}),
    );
    let days = (2022..2024)
        .flat_map(|year| (1..13).map(move |month| (year, month)))
        .map(|(year, month)| json!({"Day":format!("{year}-{month:02}-01"),"Year":year,"Month Number":month}))
        .collect();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, data) in [
        (
            "Sales",
            typed(sales.to_vec(), json!(["Day", "Item", "Amount"])),
        ),
        ("Date", typed(days, json!(["Day", "Year", "Month Number"]))),
    ] {
        let data = decode_dataset(&data, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 200), 200).unwrap();
    let mut spec = request(groups, filters, list);
    spec.force_correlated = correlated;
    let found = service
        .execute_query("tenant", "v1", spec, Some(&principal("u")), None)
        .await
        .unwrap();
    rounded_rows(&found)
}

fn rounded(cell: &Value) -> Value {
    cell.as_f64().map_or_else(
        || cell.clone(),
        |number| json!((number * 1e6).round() / 1e6),
    )
}

fn months() -> Value {
    json!([date("Year"), date("Month Number")])
}

fn chosen(year: i64, month: i64) -> Value {
    json!([{"op":"eq","expression":date("Year"),"values":[year]},
        {"op":"eq","expression":date("Month Number"),"values":[month]}])
}

fn january() -> Value {
    chosen(2023, 1)
}

fn item() -> Value {
    json!([{"kind":"field_ref","entity":"Sales","name":"Item"}])
}

fn setting<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name)
        .ok()
        .and_then(|given| given.parse().ok())
}

fn only(item: i64) -> Value {
    json!([{"entity":"Sales","roles":["owners"],"expression":{"kind":"binary","op":"eq","children":[
        {"kind":"field_ref","entity":"Sales","name":"Item"},
        {"kind":"literal","value":item,"data_type":"integer"}]}}])
}

#[tokio::test]
async fn months_without_a_previous_one_stay_blank() {
    assert_eq!(
        compared(months(), json!([]), json!([])).await,
        [
            json!([2022.0, 12.0, 5.0, 0.333333, null, null]),
            json!([2023.0, 1.0, 17.0, 0.85, null, null]),
            json!([2023.0, 11.0, null, null, 1.0, 0.066667]),
        ]
    );
}

#[tokio::test]
async fn an_unfinished_year_is_compared_on_the_months_both_years_have() {
    assert_eq!(
        compared(json!([date("Year")]), json!([]), json!([])).await,
        [
            json!([2022.0, 5.0, 0.333333, null, null]),
            json!([2023.0, -16.0, -1.0, 1.0, 0.066667]),
        ]
    );
    assert_eq!(
        compared(json!([]), json!([]), json!([])).await,
        [json!([-16.0, -1.0, 1.0, 0.066667])]
    );
}

#[tokio::test]
async fn a_member_without_rows_in_the_previous_month_counts_as_zero() {
    assert_eq!(
        compared(item(), january(), json!([])).await,
        [
            json!([1.0, 10.0, 0.5, null, null]),
            json!([2.0, 7.0, null, null, null]),
        ]
    );
}

#[tokio::test]
async fn months_without_rows_are_compared_when_they_are_chosen() {
    assert_eq!(
        compared(json!([]), chosen(2023, 2), json!([])).await,
        [json!([-37.0, -1.0, null, null])]
    );
    assert_eq!(
        compared(json!([]), chosen(2023, 3), json!([])).await,
        [json!([null, null, null, null])]
    );
}

#[tokio::test]
async fn clearing_every_filter_never_reads_rows_a_policy_hides() {
    assert_eq!(
        compared(months(), json!([]), only(1)).await,
        [
            json!([2022.0, 12.0, 10.0, 1.0, null, null]),
            json!([2023.0, 1.0, 10.0, 0.5, null, null]),
            json!([2023.0, 11.0, null, null, 6.0, 0.6]),
        ]
    );
    assert_eq!(
        compared(json!([]), january(), only(2)).await,
        [json!([null, null, null, null])]
    );
}

#[tokio::test]
async fn members_use_the_same_calendar_but_only_their_own_sales() {
    assert_eq!(
        compared(item(), json!([]), json!([])).await,
        [
            json!([1.0, -16.0, -1.0, 6.0, 0.6]),
            json!([2.0, 0.0, null, null, null]),
        ]
    );
    assert_eq!(
        compared(item(), chosen(2023, 11), json!([])).await,
        [json!([1.0, null, null, 6.0, 0.6])]
    );
    assert_eq!(
        compared(item(), json!([]), only(1)).await,
        [json!([1.0, -16.0, -1.0, 6.0, 0.6])]
    );
}

#[tokio::test]
async fn a_year_to_date_measure_accumulates_from_january() {
    let none = json!([]);
    assert_eq!(
        answered(months(), none.clone(), none.clone(), &accumulated(), false).await,
        [
            json!([2022.0, 11.0, null, null, null, null, 15.0]),
            json!([2022.0, 12.0, 5.0, 0.333333, null, null, 35.0]),
            json!([2023.0, 1.0, 17.0, 0.85, null, null, 37.0]),
            json!([2023.0, 3.0, null, null, null, null, 45.0]),
            json!([2023.0, 11.0, null, null, 1.0, 0.066667, 61.0]),
        ]
    );
    assert_eq!(
        answered(item(), none.clone(), none.clone(), &accumulated(), false).await,
        [
            json!([1.0, -16.0, -1.0, 6.0, 0.6, 54.0]),
            json!([2.0, 0.0, null, null, null, 7.0]),
        ]
    );
    assert_eq!(
        answered(json!([]), none.clone(), none, &accumulated(), false).await,
        [json!([-16.0, -1.0, 1.0, 0.066667, 61.0])]
    );
}

#[tokio::test]
async fn gathered_aggregates_answer_what_the_correlated_subqueries_did() {
    let shapes = [
        (months(), json!([]), json!([])),
        (json!([date("Year")]), json!([]), json!([])),
        (json!([]), json!([]), json!([])),
        (item(), json!([]), json!([])),
        (item(), january(), json!([])),
        (item(), chosen(2023, 11), json!([])),
        (json!([date("Year"), item()[0]]), json!([]), json!([])),
        (months(), json!([]), only(1)),
        (json!([]), january(), only(2)),
        (item(), json!([]), only(1)),
    ];
    let year_to_date = accumulated();
    let lists = [&FORMULAS[..], year_to_date.as_slice()];
    for list in lists {
        for (groups, filters, policies) in &shapes {
            let run = |correlated| {
                answered(
                    groups.clone(),
                    filters.clone(),
                    policies.clone(),
                    list,
                    correlated,
                )
            };
            assert_eq!(
                run(false).await,
                run(true).await,
                "{groups} {filters} {policies}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "measures the memory each plan needs; size the fact with DATAVIZ_PERIOD_ROWS"]
async fn period_measures_report_the_memory_they_need() {
    let rows: usize = setting("DATAVIZ_PERIOD_ROWS").unwrap_or(1_000_000);
    let items: usize = setting("DATAVIZ_PERIOD_ITEMS").unwrap_or(1_000);
    let threads: usize = setting("DATAVIZ_PERIOD_THREADS").unwrap_or(1);
    let floats: bool = setting("DATAVIZ_PERIOD_FLOAT").unwrap_or(false);
    let seconds: u64 = setting("DATAVIZ_PERIOD_SECONDS").unwrap_or(120);
    let spill: u64 = setting("DATAVIZ_PERIOD_SPILL_MIB").unwrap_or(0) << 20;
    let within: Option<u64> = setting("DATAVIZ_PERIOD_WITHIN_MIB");
    let ladder: Vec<u64> = std::env::var("DATAVIZ_PERIOD_LIMITS")
        .ok()
        .map(|given| {
            given
                .split(',')
                .filter_map(|mib| mib.trim().parse().ok())
                .collect()
        })
        .unwrap_or_else(|| vec![1024, 512, 256, 128, 64, 32, 16]);
    let month = |i: usize| {
        chrono::NaiveDate::from_ymd_opt(2022 + (i / 12) as i32, (i % 12 + 1) as u32, 1).unwrap()
    };
    let whole = |n: i64| Cell::Scalar(Scalar::Int(n.into()));
    let fact: Vec<Vec<Cell>> = (0..rows)
        .map(|i| {
            let amount = i % 997 + 1;
            vec![
                Cell::Scalar(Scalar::Date(month(i % 24))),
                whole((i % items) as i64 + 1),
                if floats {
                    Cell::Scalar(Scalar::Float(amount as f64 + 0.5))
                } else {
                    whole(amount as i64)
                },
            ]
        })
        .collect();
    let calendar: Vec<Vec<Cell>> = (0..24)
        .map(|i| {
            vec![
                Cell::Scalar(Scalar::Date(month(i))),
                whole(2022 + (i / 12) as i64),
                whole((i % 12 + 1) as i64),
            ]
        })
        .collect();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, columns, data) in [
        ("Sales", &["Day", "Item", "Amount"][..], fact),
        ("Date", &["Day", "Year", "Month Number"][..], calendar),
    ] {
        let data = Dataset {
            name: name.to_owned(),
            columns: columns.iter().map(|column| column.to_string()).collect(),
            rows: data,
            window: None,
        };
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let total = json!({"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]});
    let model = json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"Day","data_type":"date"},{"name":"Item","data_type":"integer"},
                {"name":"Amount","data_type":(if floats {"float"} else {"integer"})}]},
            {"name":"Date","fields":[{"name":"Day","data_type":"date"},{"name":"Year","data_type":"integer"},
                {"name":"Month Number","data_type":"integer"}]}],
        "metrics":[{"name":"Total","entity":"Sales","expression":total}],
        "relationships":[{"from_entity":"Sales","to_entity":"Date","from_fields":["Day"],"to_fields":["Day"]}],
        "rls_intents":[]});
    let reads = Arc::new(Reads::new(snapshots, model, false));
    for (shape, groups) in [("months", months()), ("items", item())] {
        let mut asked = request(groups, json!([]), &accumulated());
        let mut answers: Vec<Option<(u64, Vec<Value>)>> = Vec::new();
        for correlated in [true, false] {
            asked.force_correlated = correlated;
            let mut passed = None;
            for mib in &ladder {
                let limits = crate::DuckDBLimits {
                    memory_limit: format!("{mib}MiB"),
                    threads,
                    deadline: std::time::Duration::from_secs(seconds),
                    max_result_rows: 100_000,
                    max_concurrent_queries: 1,
                    max_tenant_queries: 1,
                    max_spill_bytes: spill,
                    ..Default::default()
                };
                let engine = Arc::new(
                    crate::DuckDBQueryExecutor::new(limits, root.path().join("work")).unwrap(),
                );
                let service =
                    QueryService::new(reads.clone(), Some(store.clone()), engine, 100_000).unwrap();
                let started = std::time::Instant::now();
                let found = service
                    .execute_query("tenant", "v1", asked.clone(), Some(&principal("u")), None)
                    .await;
                let ms = started.elapsed().as_millis();
                let outcome = match &found {
                    Ok(_) => "ok".to_owned(),
                    Err(e) => format!("{} {}", e.code, e.message),
                };
                println!(
                    "period shape={shape} rows={rows} items={items} threads={threads} floats={floats} correlated={correlated} limit_mib={mib} outcome={outcome} ms={ms}"
                );
                if passed.as_ref().is_none_or(|(limit, _)| mib < limit)
                    && let Ok(found) = &found
                {
                    passed = Some((*mib, rounded_rows(found)));
                }
            }
            answers.push(passed);
        }
        let fresh = answers[1]
            .as_ref()
            .unwrap_or_else(|| panic!("the gathered plan of {shape} ran at no limit"));
        if let Some((mib, legacy)) = &answers[0] {
            assert_eq!(fresh.1, *legacy);
            println!(
                "period shape={shape} rows={rows} items={items} threads={threads} floats={floats} smallest_mib={mib} plan=correlated"
            );
        }
        println!(
            "period shape={shape} rows={rows} items={items} threads={threads} floats={floats} smallest_mib={} plan=gathered",
            fresh.0
        );
        if let Some(within) = within {
            assert!(fresh.0 <= within, "{shape} needed {} MiB", fresh.0);
        }
    }
}

const POPULAR: [(&str, &str); 9] = [
    (
        "Running",
        "CALCULATE([Total], 'Date'[Day] <= MAX('Date'[Day]))",
    ),
    (
        "Best",
        "CALCULATE([Total], TOPN(1, ALL('Date'[Year]), [Total]))",
    ),
    ("Good", "COUNTROWS(FILTER('Date', [Total] > 10))"),
    ("Span", "MAX('Date'[Day]) - MIN('Date'[Day])"),
    ("Fiscal", "TOTALYTD([Total], 'Date'[Day], \"6/30\")"),
    ("Middle", "PERCENTILE.INC(Sales[Amount], 0.5)"),
    ("Spread", "VAR.P(Sales[Amount])"),
    ("Square", "POWER([Total], 2)"),
    ("Next", "YEAR(EDATE(MAX('Date'[Day]), 1))"),
];

#[tokio::test]
async fn popular_formulas_answer_the_same_for_dates_kept_as_text() {
    for stored in ["date", "text"] {
        let years = json!([date("Year")]);
        assert_eq!(
            answered_with(stored, years.clone(), json!([]), json!([]), &POPULAR, false).await,
            [
                json!([
                    2022.0, 35.0, 61.0, 2.0, 334.0, 35.0, 10.0, 38.888889, 1225.0, 2023.0
                ]),
                json!([
                    2023.0, 96.0, 61.0, 2.0, 334.0, 16.0, 12.0, 84.6875, 3721.0, 2024.0
                ]),
            ],
            "{stored}"
        );
        assert_eq!(
            answered_with(stored, years, json!([]), only(1), &POPULAR, false).await,
            [
                json!([
                    2022.0, 30.0, 54.0, 1.0, 334.0, 30.0, 15.0, 25.0, 900.0, 2023.0
                ]),
                json!([
                    2023.0, 84.0, 54.0, 2.0, 334.0, 16.0, 16.0, 82.666667, 2916.0, 2024.0
                ]),
            ],
            "{stored}"
        );
    }
}

async fn shipped(policies: Value, list: &[(&str, &str)]) -> Result<Vec<Value>, String> {
    let fields = json!([
        ["Sales", "Ordered", "integer"],
        ["Sales", "Shipped", "integer"],
        ["Sales", "Amount", "integer"],
        ["Date", "Key", "integer"],
        ["Date", "Year", "integer"],
        ["Date", "Name", "string"]
    ]);
    let texts: Vec<_> = list
        .iter()
        .map(|(name, text)| json!({"entity":"Sales","name":name,"text":text}))
        .collect();
    let asked = json!({"protocol":"dataviz.dax_context.v1","expressions":texts,"measures":["Total"],"fields":fields});
    let answer: Value =
        serde_json::from_slice(&respond(&serde_json::to_vec(&asked).unwrap())).unwrap();
    let link = |field: &str, active: bool| json!({"from_entity":"Sales","to_entity":"Date","from_fields":[field],"to_fields":["Key"],"active":active});
    let total = json!({"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]});
    let model = json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"Ordered"},{"name":"Shipped"},{"name":"Amount"}]},
            {"name":"Date","fields":[{"name":"Key"},{"name":"Year"},{"name":"Name"}]}],
        "metrics":[{"name":"Total","entity":"Sales","expression":total}],
        "relationships":[link("Ordered", true), link("Shipped", false)],
        "rls_intents":policies});
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, data) in [
        (
            "Sales",
            json!({"columns":["Ordered","Shipped","Amount"],"rows":[
                {"Ordered":1,"Shipped":2,"Amount":10},{"Ordered":1,"Shipped":3,"Amount":5},
                {"Ordered":2,"Shipped":3,"Amount":20}]}),
        ),
        (
            "Date",
            json!({"columns":["Key","Year","Name"],"rows":[
                {"Key":1,"Year":2022,"Name":"a"},{"Key":2,"Year":2022,"Name":"b"},
                {"Key":3,"Year":2023,"Name":"a"}]}),
        ),
    ] {
        let data = decode_dataset(&data, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 200), 200).unwrap();
    let mut select = vec![json!({"alias":"Year","expression":date("Year")})];
    for ((name, _), found) in list.iter().zip(answer["results"].as_array().unwrap()) {
        assert!(found.is_object(), "{name}");
        select.push(json!({"alias":name,"expression":found}));
    }
    let spec = query(
        json!({"from_datasource":"Sales","group_by":[date("Year")],"filters":[],"select":select,
        "omit_blank_rows":true}),
    );
    let found = service
        .execute_query("tenant", "v1", spec, Some(&principal("u")), None)
        .await;
    found
        .map(|found| rounded_rows(&found))
        .map_err(|error| error.message)
}

#[tokio::test]
async fn formulas_follow_the_relationship_they_name() {
    let list = [
        ("Ordered", "[Total]"),
        (
            "Shipped",
            "CALCULATE([Total], USERELATIONSHIP(Sales[Shipped], 'Date'[Key]))",
        ),
        (
            "Kept",
            "CALCULATE([Total], ALLEXCEPT('Date', 'Date'[Year]))",
        ),
        ("Mean", "AVERAGEX(Sales, RELATED('Date'[Key]))"),
        (
            "Named",
            "COUNTROWS(FILTER(Sales, RELATED('Date'[Name]) = \"a\"))",
        ),
    ];
    let found = shipped(json!([]), &list).await;
    assert_eq!(
        found.unwrap(),
        [
            json!([2022.0, 35.0, 10.0, 35.0, 1.333333, 2.0]),
            json!([2023.0, null, 25.0, null, null, null]),
        ]
    );
    let hidden = json!([{"entity":"Sales","roles":["owners"],"expression":{"kind":"binary","op":"eq","children":[
        {"kind":"field_ref","entity":"Sales","name":"Ordered"},{"kind":"literal","value":1,"data_type":"integer"}]}}]);
    let refused = shipped(hidden, &list).await.unwrap_err();
    assert!(refused.contains("row-level security"), "{refused}");
}

#[tokio::test]
async fn frames_and_computed_dates_give_the_rows_they_describe() {
    let list = [
        (
            "Cut",
            "VAR d = MAX('Date'[Day]) RETURN CALCULATE([Total], DATESBETWEEN('Date'[Day], DATE(2022, 12, 1), d), Sales[Amount] <= 2 * 10)",
        ),
        (
            "Open",
            "VAR d = MAX('Date'[Day]) RETURN CALCULATE([Total], DATESBETWEEN('Date'[Day], DATE(2022, 11, 1), d), Sales[Amount] <= MIN(Sales[Amount]) * 3)",
        ),
        (
            "Kept",
            "VAR d = MAX('Date'[Day]) RETURN CALCULATE([Total], ALLEXCEPT('Date', 'Date'[Year]), 'Date'[Day] <= d)",
        ),
        (
            "Before",
            "VAR d = EDATE(MAX('Date'[Day]), -1) RETURN CALCULATE([Total], REMOVEFILTERS('Date'), TREATAS({d}, 'Date'[Day]))",
        ),
        (
            "Best",
            "SUMX(TOPN(1, Sales, Sales[Amount], DESC), Sales[Amount])",
        ),
        (
            "Year",
            "CALCULATE([Total], CALCULATETABLE(DATESYTD('Date'[Day]), 'Date'[Month Number] = 12))",
        ),
        ("Listed", "CONCATENATEX(Sales, Sales[Item], \"-\")"),
        ("Low", "MIN([Total], 10)"),
        (
            "Rate",
            "VAR rate = [Total] RETURN SUMX(Sales, Sales[Item] * rate)",
        ),
    ];
    for correlated in [false, true] {
        assert_eq!(
            answered(json!([]), january(), json!([]), &list, correlated).await,
            [json!([
                27.0, 42.0, 37.0, 20.0, 30.0, 61.0, "1-2", 10.0, 111.0
            ])]
        );
    }
}

#[tokio::test]
async fn calculated_columns_keep_their_own_filters() {
    let column =
        |entity: &str, name: &str, text: &str| json!({"entity":entity,"name":name,"text":text});
    let list = [
        ("Total", "[Total]"),
        ("Fixed", "CALCULATE([Total], 'Date'[Half] = 2)"),
        ("Free", "CALCULATE([Total], REMOVEFILTERS('Date'[Half]))"),
        ("Large", "CALCULATE([Total], Sales[Size] = \"large\")"),
        ("Halves", "COUNTROWS(VALUES('Date'[Half]))"),
    ];
    let texts: Vec<_> = list
        .iter()
        .map(|(name, text)| column("Sales", name, text))
        .collect();
    let asked = json!({"protocol":"dataviz.dax_context.v1","expressions":texts,"measures":["Total"],
        "fields":[["Sales","Day","date"],["Sales","Amount","integer"],["Date","Day","date"]],
        "columns":[column("Date", "Half", "IF([Month] > 6, 2, 1)"),
            column("Date", "Month", "MONTH('Date'[Day])"),
            column("Sales", "Size", "IF(Sales[Amount] > 9, \"Large\", \"Small\")")]});
    let answer: Value =
        serde_json::from_slice(&respond(&serde_json::to_vec(&asked).unwrap())).unwrap();
    let made = |place: usize| answer["columns"][place][0].clone();
    let total = json!({"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]});
    let model = json!({
        "entities":[
            {"name":"Sales","fields":[{"name":"Day","data_type":"date"},{"name":"Amount"},
                {"name":"Size","expression":made(2)}]},
            {"name":"Date","fields":[{"name":"Day","data_type":"date"},
                {"name":"Month","expression":made(1)},{"name":"Half","expression":made(0)}]}],
        "metrics":[{"name":"Total","entity":"Sales","expression":total}],
        "relationships":[{"from_entity":"Sales","to_entity":"Date","from_fields":["Day"],"to_fields":["Day"]}]});
    let typed = |rows: Vec<Value>, columns: Value| {
        let types: serde_json::Map<String, Value> = (0..rows.len())
            .map(|row| (row.to_string(), json!({"Day":"date"})))
            .collect();
        json!({"columns":columns,"rows":rows,"scalar_encoding_version":1,"scalar_types":types})
    };
    let sales = [("02", 10), ("02", 5), ("05", 20), ("08", 7), ("11", 30)];
    let sales =
        sales.map(|(month, amount)| json!({"Day":format!("2023-{month}-01"),"Amount":amount}));
    let days = (1..13)
        .map(|month| json!({"Day":format!("2023-{month:02}-01")}))
        .collect();
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root);
    let mut snapshots = Vec::new();
    for (name, data) in [
        ("Sales", typed(sales.to_vec(), json!(["Day", "Amount"]))),
        ("Date", typed(days, json!(["Day"]))),
    ] {
        let data = decode_dataset(&data, name).unwrap();
        snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
    }
    let reads = Arc::new(Reads::new(snapshots, model, false));
    let service = QueryService::new(reads, Some(store), engine(&root, 200), 200).unwrap();
    let months = json!([{"op":"in","expression":date("Month"),"values":[2, 8, 11]}]);
    let mut select = vec![json!({"alias":"Half","expression":date("Half")})];
    for ((name, _), found) in list.iter().zip(answer["results"].as_array().unwrap()) {
        assert!(found.is_object(), "{name}");
        select.push(json!({"alias":name,"expression":found}));
    }
    let spec = query(
        json!({"from_datasource":"Sales","group_by":[date("Half")],"filters":months,
        "select":select,"sort_by":[{"expression":date("Half")}]}),
    );
    let found = service
        .execute_query("tenant", "v1", spec, Some(&principal("u")), None)
        .await
        .unwrap();
    assert_eq!(
        rounded_rows(&found),
        [
            json!([1.0, 15.0, 37.0, 52.0, 10.0, 1.0]),
            json!([2.0, 37.0, 37.0, 52.0, 30.0, 1.0]),
        ]
    );
}
