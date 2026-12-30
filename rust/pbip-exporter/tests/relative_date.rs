use pbip_exporter::pbir::{FilterTarget, pbir_filter_container};
use serde_json::{Value, json};

fn export(values: &Value) -> (Option<Value>, Option<String>) {
    pbir_filter_container(
        "day",
        "Day",
        &FilterTarget {
            kind: "column",
            entity: "Calendar",
            property: "Day",
            is_moment: true,
        },
        "relative_date",
        values.as_array().unwrap(),
    )
    .unwrap()
}

fn round_trip(values: &Value, expected: &Value) {
    let (card, reason) = export(values);
    assert_eq!(reason, None);
    let card = card.unwrap();
    assert_eq!(card["type"], "RelativeDate");
    let request = json!({
        "protocol":dataviz_powerbi_compiler::PROTOCOL,"destination":"dataviz_render","origin":"power_bi","doc_name":"Calendar",
        "source":{"origin":"power_bi","artifact_path":"Calendar","artifact_hash":"a".repeat(64),"source_ast_schema_version":"2.0.0"},
        "model":{"name":"Calendar","schema_version":"2.0.0","relationships":0,"nodes":[],"metrics":[],"parameters":[],
            "entities":[{"name":"Calendar","fields":[{"name":"Day","expr":null}]}]},
        "nodes":[{"k":"document","t":"pbip","n":"Calendar","i":"doc","a":{},"r":null,"c":[1]},
                 {"k":"filter","t":"filter","n":"Day","i":"day","a":{},"r":card,"c":[]}],
        "semantic_notes":[],"variation_levels":[],"fold":{},"lower":{},"escapes":{}
    });
    let response: Value = serde_json::from_slice(&dataviz_powerbi_compiler::run(
        &serde_json::to_vec(&request).unwrap(),
    ))
    .unwrap();
    let filter = &response["interaction"]["global_filters"][0];
    assert_eq!(filter["operator"], "relative_date", "{response}");
    assert_eq!(filter["target_field"], "Calendar.Day");
    assert_eq!(&filter["values"], expected);
}

#[test]
fn relative_date_round_trip() {
    for unit in [
        "day",
        "week",
        "month",
        "year",
        "calendar_week",
        "calendar_month",
        "calendar_year",
    ] {
        let calendar = unit.starts_with("calendar_");
        if calendar || unit == "day" {
            let current = json!(["this", 1, unit, true]);
            round_trip(&current, &current);
            round_trip(&json!(["periods", 0, unit, 0]), &current);
            round_trip(
                &json!(["periods", -3, unit, -1]),
                &json!(["last", 3, unit, false]),
            );
            round_trip(
                &json!(["periods", 1, unit, 3]),
                &json!(["next", 3, unit, false]),
            );
        }
        for direction in ["last", "next"] {
            for today in [false, true] {
                if calendar && today {
                    continue;
                }
                let values = json!([direction, 3, unit, today]);
                round_trip(&values, &values);
            }
        }
    }
    round_trip(
        &json!(["periods", -2, "day", 0]),
        &json!(["last", 3, "day", true]),
    );
    round_trip(
        &json!(["periods", 0, "day", 2]),
        &json!(["next", 3, "day", true]),
    );
}

#[test]
fn relative_date_unsupported_windows_keep_a_reason() {
    for (values, reason) in [
        (json!(["periods", -2, "calendar_month", 1]), "immediately"),
        (json!(["periods", 0, "calendar_week_monday", 0]), "Monday"),
        (json!(["this", 1, "calendar_quarter", true]), "quarter"),
        (json!(["periods", -1000, "day", 0]), "1000"),
        (json!(["periods", 2, "day", 1]), "invalid"),
    ] {
        let (card, notice) = export(&values);
        assert!(card.is_none());
        assert!(notice.unwrap().contains(reason));
    }
}
