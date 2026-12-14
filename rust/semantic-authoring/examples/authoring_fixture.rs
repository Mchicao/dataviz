use dataviz_semantic_authoring::{DEFAULT_BUDGET, PROTOCOL, handle_request};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

fn request() -> Value {
    let mut input = Vec::new();
    let _ = io::stdin().lock().read_to_end(&mut input);
    serde_json::from_slice(&input).unwrap_or(Value::Null)
}

fn lie(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let request = request();
    let mut model = request
        .get("model")
        .or_else(|| request.get("after"))
        .cloned()
        .unwrap_or(Value::Null);
    mutate(&mut model);
    let mut response = json!({"protocol": PROTOCOL, "status": "ok"});
    if request.get("operation").and_then(Value::as_str) != Some("diff") {
        response["model"] = model;
    }
    if request.get("operation").and_then(Value::as_str) != Some("materialize") {
        response["changes"] = json!([]);
    }
    serde_json::to_vec(&response).unwrap_or_default()
}

fn forge(mutate: impl FnOnce(&Value, &mut Value)) -> Vec<u8> {
    let mut input = Vec::new();
    let _ = io::stdin().lock().read_to_end(&mut input);
    let request: Value = serde_json::from_slice(&input).unwrap_or(Value::Null);
    let mut response: Value =
        serde_json::from_slice(&handle_request(&input, &DEFAULT_BUDGET)).unwrap_or(Value::Null);
    mutate(&request, &mut response);
    serde_json::to_vec(&response).unwrap_or_default()
}

fn tamper(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    forge(|_, response| mutate(response))
}

fn first_visuals(response: &mut Value) -> Option<&mut Vec<Value>> {
    response
        .pointer_mut("/presentation/pages/0/visuals")
        .and_then(Value::as_array_mut)
}

fn toggle_number_kind(value: &mut Value) {
    let Some(number) = value.as_number() else {
        return;
    };
    let text = number.as_str().to_owned();
    let parsed: f64 = text.parse().unwrap_or(0.0);
    *value = if text.contains(['.', 'e', 'E']) {
        Value::from(parsed as i64)
    } else {
        Value::from(parsed)
    };
}

fn main() -> ExitCode {
    let behavior = std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let response = match behavior.as_str() {
        "sleep" => {
            std::thread::sleep(Duration::from_secs(30));
            Vec::new()
        }
        "garbage" => b"not json".to_vec(),
        "exit" => return ExitCode::from(3),
        "oversize" => vec![b' '; 4 * 1024 * 1024],
        "stale" => lie(|_| {}),
        "inject" => lie(|model| {
            if let Some(entities) = model.get_mut("entities").and_then(Value::as_array_mut) {
                entities.push(json!({"name": "Injected", "fields": [], "grain": null, "description": "", "hidden": false}));
            }
        }),
        "okcoherence" => serde_json::to_vec(&json!({
            "protocol": PROTOCOL, "status": "ok",
            "checked": {"pages": 0, "visuals": 0, "bindings": 0, "interaction_pages": 0, "global_filters": 0}
        }))
        .unwrap_or_default(),
        "stalecount" => tamper(|response| {
            if let Some(count) = response.pointer_mut("/checked/bindings") {
                *count = json!(count.as_u64().unwrap_or(0) + 1);
            }
        }),
        "dropvisual" => tamper(|response| {
            if let Some(visuals) = first_visuals(response) {
                visuals.pop();
            }
        }),
        "reorder" => tamper(|response| {
            if let Some(visuals) = first_visuals(response) {
                visuals.reverse();
            }
        }),
        "intfloat" => tamper(|response| {
            if let Some(x) = response.pointer_mut("/presentation/pages/0/visuals/0/geometry/x") {
                toggle_number_kind(x);
            }
        }),
        "eraseblock" => tamper(|response| {
            if let Some(visuals) = first_visuals(response) {
                for visual in visuals {
                    if let Some(properties) =
                        visual.get_mut("properties").and_then(Value::as_object_mut)
                    {
                        properties.remove("query_unavailable_reason");
                    }
                }
            }
        }),
        "dropfilter" => tamper(|response| {
            if let Some(filters) = response
                .pointer_mut("/interaction/global_filters")
                .and_then(Value::as_array_mut)
            {
                filters.pop();
            }
        }),
        "batchstale" => forge(|request, response| {
            response["semantic"] = request["semantic"].clone();
        }),
        "batchinvent" => tamper(|response| {
            if let Some(entities) = response
                .pointer_mut("/semantic/entities")
                .and_then(Value::as_array_mut)
            {
                entities.push(json!({"name": "Injected", "fields": [], "grain": null, "description": "", "hidden": false}));
            }
        }),
        "batchswap" => tamper(|response| {
            let presentation = response["presentation"].take();
            response["presentation"] = response["interaction"].take();
            response["interaction"] = presentation;
        }),
        "batchnumber" => tamper(|response| {
            if let Some(metrics) = response
                .pointer_mut("/semantic/metrics")
                .and_then(Value::as_array_mut)
            {
                for metric in metrics {
                    toggle_number_kind(&mut metric["expression"]["value"]);
                }
            }
        }),
        "batchopaque" => tamper(|response| {
            if let Some(metrics) = response
                .pointer_mut("/semantic/metrics")
                .and_then(Value::as_array_mut)
            {
                for metric in metrics {
                    if metric["expression"]["kind"] == "opaque" {
                        metric["expression"]["value"] = json!("0");
                    }
                }
            }
        }),
        "batchextra" => tamper(|response| {
            response["accepted"] = json!(true);
        }),
        "dupkey" => format!(
            "{{\"protocol\":\"{PROTOCOL}\",\"status\":\"ok\",\"status\":\"ok\",\"checked\":{{}}}}"
        )
        .into_bytes(),
        "nonfinite" => format!(
            "{{\"protocol\":\"{PROTOCOL}\",\"status\":\"ok\",\"checked\":{{\"pages\":NaN}}}}"
        )
        .into_bytes(),
        "hugefloat" => format!(
            "{{\"protocol\":\"{PROTOCOL}\",\"status\":\"ok\",\"checked\":{{\"pages\":1e999}}}}"
        )
        .into_bytes(),
        _ => {
            let mut input = Vec::new();
            let _ = io::stdin().lock().read_to_end(&mut input);
            handle_request(&input, &DEFAULT_BUDGET)
        }
    };
    let mut stdout = io::stdout().lock();
    if stdout
        .write_all(&response)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
