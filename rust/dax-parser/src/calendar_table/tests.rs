use super::*;
use serde_json::json;

const CALENDAR: &str = r#"
VAR StartDate =
    DATE ( YEAR ( MIN ( Orders[Closed] ) ), 1, 1 )
VAR EndDate =
    DATE ( YEAR (
        IF (
            ISBLANK ( MAX (  Orders[Closed] ) ),
            TODAY (),
            MAX (  'Orders'[closed] )
        )
    ), 12, 31 )
VAR BASECALENDAR =
    CALENDAR ( StartDate, EndDate )
RETURN
    GENERATE (
        BASECALENDAR,
        VAR DateSequence = DATEDIFF ( StartDate, [DATE], DAY ) + 1
        VAR BASEDATE = [DATE]
        VAR YEARDATE = YEAR ( BASEDATE )
        VAR MONTHNUMBER = MONTH ( BASEDATE )
        VAR YEARWEEK = YEARDATE & "-W" & RIGHT ( "0" & WEEKNUM ( BASEDATE ), 2 )
        VAR DayNumberOfWeek = WEEKDAY ( [Date] )
        VAR StartOfWeek = [Date] - ( 1 * DayNumberOfWeek ) // previous Saturday
        VAR StartOfRelativeWeek = [Date] - WEEKDAY ( [Date] ) + 1
        VAR StartOfCurrentWeek = TODAY () - WEEKDAY ( TODAY () ) + 1
        var RelativeWeek = ( StartOfRelativeWeek - StartOfCurrentWeek ) / 7
        var Relative7 = ROUNDDOWN(([Date] - TODAY())/7,0) + IF([Date]<TODAY(),+1,+2)
        var Relative30 = ROUNDDOWN(([Date] - TODAY())/30,0) + IF([Date]>TODAY(),1,0)
        RETURN
            ROW (
                "DAY", BASEDATE,
                "Seq", DateSequence,
                "YEAR", YEARDATE,
                "MONTH NUMBER", MONTHNUMBER,
                "MONTH", FORMAT ( BASEDATE, "MMMM" ),
                "YEAR MONTH NUMBER", YEARDATE * 12 + ( MONTHNUMBER - 1 ),
                "YEAR MONTH", FORMAT ( BASEDATE, "MMM YYYY" ),
                "YEAR WEEK", YEARWEEK,
                "WEEK", StartOfWeek,
                "RELATIVE MONTH", DATEDIFF(TODAY(),[Date],MONTH),
                "RELATIVE WEEK", RelativeWeek,
                "RELATIVE DAY", BASEDATE - TODAY(),
                "RELATIVE 07", Relative7,
                "RELATIVE 30", Relative30
            )
    )"#;

fn request(expression: &str) -> Value {
    json!({
        "expression": expression,
        "today": "2026-12-19",
        "source": {
            "table": "Orders",
            "columns": ["Key", "Closed", "Stamp", "Empty", "Note"],
            "rows": [
                [7, "2026-06-01T13:30:00", "2025-01-02T06:00:00", null, "a"],
                [9, null, null, null, "b"],
                [8, "2025-03-04", "2025-01-03", null, "c"]
            ]
        },
        "max_rows": 1000
    })
}

fn send(request: &Value) -> Value {
    serde_json::from_slice(&run(&serde_json::to_vec(request).unwrap())).unwrap()
}

fn single(expression: &str) -> Value {
    let table =
        format!("ADDCOLUMNS(CALENDAR(DATE(2024,12,29),DATE(2024,12,29)),\"Result\",{expression})");
    let response = send(&request(&table));
    assert_eq!(
        response["columns"],
        json!(["Date", "Result"]),
        "{expression}"
    );
    response["rows"][0][1].clone()
}

fn assert_unsupported(request: &Value) {
    assert_eq!(send(request), json!({"error": "unsupported"}), "{request}");
}

#[test]
fn calendar_partition_matches_reference_rows() {
    let response = send(&request(CALENDAR));
    assert_eq!(
        response["columns"],
        json!([
            "Date",
            "DAY",
            "Seq",
            "YEAR",
            "MONTH NUMBER",
            "MONTH",
            "YEAR MONTH NUMBER",
            "YEAR MONTH",
            "YEAR WEEK",
            "WEEK",
            "RELATIVE MONTH",
            "RELATIVE WEEK",
            "RELATIVE DAY",
            "RELATIVE 07",
            "RELATIVE 30"
        ])
    );
    let rows = response["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 730);
    assert_eq!(
        rows[0],
        json!([
            "2025-01-01T00:00:00",
            "2025-01-01T00:00:00",
            1,
            2025,
            1,
            "January",
            24300,
            "Jan 2025",
            "2025-W01",
            "2024-12-28T00:00:00",
            -23,
            -102.0,
            "1898-01-12T00:00:00",
            -101.0,
            -23.0
        ])
    );
    for (index, week, relative_week, relative_day, seven, thirty) in [
        (716, "2026-W51", 0.0, "1899-12-29T00:00:00", 1.0, 0.0),
        (717, "2026-W51", 0.0, "1899-12-30T00:00:00", 2.0, 0.0),
        (718, "2026-W52", 1.0, "1899-12-31T00:00:00", 2.0, 1.0),
        (729, "2026-W53", 2.0, "1900-01-11T00:00:00", 3.0, 1.0),
    ] {
        let row = rows[index].as_array().unwrap();
        assert_eq!(row[2], json!(index + 1));
        assert_eq!(row[8], json!(week));
        assert_eq!(
            row[11..],
            [
                json!(relative_week),
                json!(relative_day),
                json!(seven),
                json!(thirty)
            ]
        );
    }
}

#[test]
fn table_forms_and_source_bounds() {
    let plain = send(&request(
        "CALENDAR(DATE(2024, 2, 28), DATE(2024, 3, 1)) -- leap year",
    ));
    assert_eq!(
        plain,
        json!({"columns": ["Date"], "rows": [
            ["2024-02-28T00:00:00"], ["2024-02-29T00:00:00"], ["2024-03-01T00:00:00"]
        ]})
    );
    let variable = send(&request(
        "VAR Days = ADDCOLUMNS(CALENDAR(MIN(Orders[Closed]), DATE(2025, 3, 4)), \"Year\", YEAR([Date])) RETURN Days",
    ));
    assert_eq!(variable["rows"], json!([["2025-03-04T00:00:00", 2025]]));
    let mut quoted = request("CALENDAR(MIN('Sales ''A'''[Key]]]), MAX('Sales ''A'''[Key]]]))");
    quoted["source"] = json!({"table": "Sales 'A'", "columns": ["Key]"], "rows": [["2025-01-01"]]});
    assert_eq!(send(&quoted)["rows"], json!([["2025-01-01T00:00:00"]]));
}

#[test]
fn scalar_semantics() {
    for (expression, expected) in [
        ("WEEKDAY([Date])", json!(1)),
        ("WEEKDAY([Date], 2)", json!(7)),
        ("WEEKDAY([Date], 3)", json!(6)),
        ("WEEKNUM([Date])", json!(53)),
        ("WEEKNUM([Date], 2)", json!(52)),
        ("WEEKNUM([Date], 21)", json!(52)),
        ("QUARTER([Date]) * 10 + DAY([Date])", json!(69)),
        ("DATEDIFF(DATE(2025, 3, 1), [Date], QUARTER)", json!(-1)),
        ("DATEDIFF([Date], DATE(2025, 1, 1), YEAR)", json!(1)),
        ("DATE(2024, 14, 0)", json!("2025-01-31T00:00:00")),
        ("[Date] + 0.5", json!("2024-12-29T12:00:00")),
        ("MAX(Orders[Closed])", json!("2026-06-01T13:30:00")),
        ("MAX(Orders[Key]) - MIN(Orders[Key])", json!(2)),
        ("INT([Date])", json!(45655)),
        ("INT(-7 / 2)", json!(-4)),
        ("ROUNDDOWN(-7 / 2, 0)", json!(-3.0)),
        ("ROUNDDOWN(-1 / 2, 0)", json!(0.0)),
        ("1 + 2 * 3 - 4", json!(3)),
        ("1 + 1 & \"x\"\"y\"", json!("2x\"y")),
        ("FORMAT([Date], \"ddd dd/mm/yy\")", json!("Sun 29/12/24")),
        ("FORMAT(MONTH([Date]) - 5, \"00\")", json!("07")),
        ("LEFT(FORMAT([Date], \"dddd\"), 3)", json!("Sun")),
        (
            "IF(ISBLANK(MIN(Orders[Empty])) = TRUE() && 1 <> 2, \"y\", \"n\")",
            json!("y"),
        ),
        ("IF(1 > 2 || 2 <= 1, 1)", json!(null)),
    ] {
        assert_eq!(single(expression), expected, "{expression}");
    }
}

#[test]
fn unsupported_expressions_fail_closed() {
    for expression in [
        "",
        "1",
        "CALENDARAUTO()",
        "CALENDAR(DATE(2025,1,2),DATE(2025,1,1))",
        "CALENDAR(DATE(2025,1,1),DATE(2025,1,2)) + 1",
        "CALENDAR(MIN(Orders[Stamp]),DATE(2025,1,9))",
        "CALENDAR(MIN(Orders[Empty]),DATE(2025,1,9))",
        "CALENDAR(MIN(Orders[Missing]),DATE(2025,1,9))",
        "CALENDAR(MIN(Other[Closed]),DATE(2025,1,9))",
        "CALENDAR(DATE(1899,1,1),DATE(2025,1,9))",
        "CALENDAR(DATE(2025,1,1),DATE(2025,1,2)) /* open",
        "VAR a = 1 CALENDAR(DATE(2025,1,1),DATE(2025,1,2))",
        "VAR a = 1 VAR A = 2 RETURN CALENDAR(DATE(2025,1,1),DATE(2025,1,2))",
        "VAR a = [Date] RETURN CALENDAR(DATE(2025,1,1),DATE(2025,1,2))",
        "ADDCOLUMNS(CALENDAR(DATE(2025,1,1),DATE(2025,1,2)),\"A\",1,\"a\",2)",
        "ADDCOLUMNS(CALENDAR(DATE(2025,1,1),DATE(2025,1,2)),\"date\",1)",
        "ADDCOLUMNS(CALENDAR(DATE(2025,1,1),DATE(2025,1,2)),\"A\",IF(DAY([Date])=1,1,\"x\"))",
        "GENERATE(CALENDAR(DATE(2025,1,1),DATE(2025,1,2)),VAR x = 1 ROW(\"A\",x))",
        "GENERATE(CALENDAR(DATE(2025,1,1),DATE(2025,1,2)),ROW(\"A\",x))",
    ] {
        assert_unsupported(&request(expression));
    }
    for expression in [
        "1 / 0",
        "[Other]",
        "Orders[Closed]",
        "MIN(Orders[Note])",
        "SUM(Orders[Key])",
        "1 < 2 < 3",
        "BLANK() + 1",
        "+\"1\"",
        "2 ^ 2",
        "1 == 1",
        "9223372036854775807 + 1",
        "ROUNDDOWN(1.25, 1)",
        "DATEDIFF([Date], TODAY(), WEEK)",
        "WEEKDAY([Date], 4)",
        "FORMAT([Date], \"d\")",
        "FORMAT([Date], \"hh:mm\")",
        "FORMAT([Date], \"General Date\")",
        "IF(1, 2, 3)",
    ] {
        assert_unsupported(&request(&format!(
            "ADDCOLUMNS(CALENDAR(DATE(2025,1,1),DATE(2025,1,1)),\"A\",{expression})"
        )));
    }
}

#[test]
fn request_validation_and_limits() {
    let mut short = request(CALENDAR);
    short["max_rows"] = json!(729);
    assert_unsupported(&short);
    short["max_rows"] = json!(730);
    assert_eq!(send(&short)["rows"].as_array().unwrap().len(), 730);

    let mut undated = request(CALENDAR);
    undated["today"] = json!(null);
    assert_unsupported(&undated);
    undated["expression"] = json!("CALENDAR(DATE(2025,1,1),IF(FALSE(),TODAY(),DATE(2025,1,1)))");
    assert_eq!(send(&undated)["rows"], json!([["2025-01-01T00:00:00"]]));

    let valid = "CALENDAR(DATE(2025,1,1),DATE(2025,1,1))";
    for (pointer, value) in [
        ("/today", json!("2026-02-30")),
        ("/today", json!("2026-12-19T00:00:00")),
        ("/max_rows", json!(-1)),
        ("/source/rows/0", json!([1])),
        ("/source/rows/0/0", json!([1])),
        ("/source/columns/1", json!("KEY")),
        ("/source/table", json!("")),
    ] {
        let mut invalid = request(valid);
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert_unsupported(&invalid);
    }
    let mut extra = request(valid);
    extra["extra"] = json!(1);
    assert_unsupported(&extra);

    let mut zoned = request("CALENDAR(MIN(Orders[Closed]),DATE(2026,1,1))");
    zoned["source"]["rows"][0][1] = json!("2025-01-01T00:00:00Z");
    assert_unsupported(&zoned);

    for nested in [
        format!("{}1{}", "(".repeat(500), ")".repeat(500)),
        ["1"; 500].join("+"),
        "+".repeat(3000) + "1",
    ] {
        assert_unsupported(&request(&format!("ADDCOLUMNS({valid},\"A\",{nested})")));
    }
}
