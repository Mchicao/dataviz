use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROTOCOL: &str = "dataviz.fidelity_gate.v1";
pub const MAX_BYTES: usize = 1024 * 1024;
pub const MAX_NODES: usize = 20_000;
pub const MAX_DEPTH: usize = 32;
pub const MAX_STRING: usize = 16_384;
pub const MAX_ITEMS: usize = 4_096;

const REQUIRED_HASHES: [&str; 4] = ["source", "dataset", "ir", "render_plan"];
const POLICIES: [&str; 3] = ["requires_marks", "allows_empty_state", "decorative"];
const SEVERITIES: [&str; 3] = ["info", "warning", "blocking"];
const COMPARISON_STATUSES: [&str; 4] = ["passed", "warning", "failed", "pending"];

#[derive(Debug)]
pub enum GateError {
    InvalidInput(String),
    Budget(String),
    Internal(String),
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) | Self::Budget(msg) | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for GateError {}

pub type Result<T> = std::result::Result<T, GateError>;

struct Pairs<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Pairs<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = Pairs<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("bounded JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                let mut keys = HashSet::new();
                while let Some((key, value)) = access.next_entry::<String, &RawValue>()? {
                    if pairs.len() >= MAX_NODES
                        || key.len() > MAX_STRING
                        || !keys.insert(key.clone())
                    {
                        return Err(serde::de::Error::custom("invalid object"));
                    }
                    pairs.push((key, value));
                }
                Ok(Pairs(pairs))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

pub fn preflight(input: &[u8]) -> Result<()> {
    if input.is_empty() || input.len() > MAX_BYTES {
        return Err(GateError::Budget("byte bound".into()));
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut nodes = 1_usize;
    for byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    nodes += 1;
                }
                b'}' | b']' => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| GateError::Budget("invalid nesting".into()))?;
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
            if depth > MAX_DEPTH || nodes > MAX_NODES {
                return Err(GateError::Budget("structural bound".into()));
            }
        }
    }
    if quoted || depth != 0 {
        return Err(GateError::Internal("invalid JSON".into()));
    }
    Ok(())
}

fn strict(raw: &RawValue, depth: usize, nodes: &mut usize) -> Result<Value> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err(GateError::Budget("structural bound".into()));
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            let pairs: Pairs<'_> = serde_json::from_str(raw.get())
                .map_err(|_| GateError::Internal("invalid object".into()))?;
            let mut result = Map::new();
            for (key, value) in pairs.0 {
                result.insert(key, strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Object(result))
        }
        Some(b'[') => {
            let values: Vec<&RawValue> = serde_json::from_str(raw.get())
                .map_err(|_| GateError::Internal("invalid array".into()))?;
            if values.len() > MAX_ITEMS {
                return Err(GateError::Budget("collection bound".into()));
            }
            let mut result = Vec::with_capacity(values.len());
            for value in values {
                result.push(strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Array(result))
        }
        _ => {
            let value: Value = serde_json::from_str(raw.get())
                .map_err(|_| GateError::Internal("invalid scalar".into()))?;
            match &value {
                Value::String(text) if text.len() > MAX_STRING => {
                    return Err(GateError::Budget("string bound".into()));
                }
                Value::Number(number) if number.to_string().len() > 1024 => {
                    return Err(GateError::Budget("number bound".into()));
                }
                Value::Number(number) if number.as_f64().is_some_and(|f| !f.is_finite()) => {
                    return Err(GateError::InvalidInput("nonfinite".into()));
                }
                _ => {}
            }
            Ok(value)
        }
    }
}

pub fn parse(input: &[u8]) -> Result<Value> {
    preflight(input)?;
    let raw: &RawValue =
        serde_json::from_slice(input).map_err(|_| GateError::Internal("invalid JSON".into()))?;
    strict(raw, 0, &mut 0)
}

fn keys<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>> {
    let object = value
        .as_object()
        .ok_or_else(|| GateError::Internal("object required".into()))?;
    if required.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(GateError::Internal("closed shape".into()));
    }
    Ok(object)
}

fn items<'a>(value: &'a Value, key: &str, cap: usize) -> Result<&'a [Value]> {
    let values = value[key]
        .as_array()
        .ok_or_else(|| GateError::Internal("array required".into()))?;
    if values.len() > cap {
        return Err(GateError::Budget("collection bound".into()));
    }
    Ok(values)
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    let s = value[key]
        .as_str()
        .ok_or_else(|| GateError::Internal("string required".into()))?;
    if s.len() > MAX_STRING {
        return Err(GateError::Budget("string bound".into()));
    }
    Ok(s)
}

fn boolean(value: &Value, key: &str) -> Result<bool> {
    value[key]
        .as_bool()
        .ok_or_else(|| GateError::Internal("boolean required".into()))
}

fn int_u64(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .ok_or_else(|| GateError::Internal("unsigned integer required".into()))
}

fn int_i64(value: &Value, key: &str) -> Result<i64> {
    value[key]
        .as_i64()
        .ok_or_else(|| GateError::Internal("integer required".into()))
}

fn is_lower_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn system_now_micros() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i128 * 1_000_000 + i128::from(d.subsec_micros()))
        .unwrap_or(0)
}

pub struct Timestamp {
    pub utc_micros: i128,
    pub aware: bool,
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn two_digits(bytes: &[u8], at: usize) -> Option<u32> {
    let left = bytes.get(at)?;
    let right = bytes.get(at + 1)?;
    if left.is_ascii_digit() && right.is_ascii_digit() {
        Some(u32::from((left - b'0') * 10 + (right - b'0')))
    } else {
        None
    }
}

pub fn parse_timestamp(value: &str) -> Option<Timestamp> {
    let bytes = value.as_bytes();
    if bytes.len() < 8 {
        return None;
    }
    let year: i64 = bytes.iter().take(4).try_fold(0i64, |acc, b| {
        b.is_ascii_digit().then(|| acc * 10 + i64::from(b - b'0'))
    })?;
    if year == 0 {
        return None;
    }
    let (month, day, mut index) = if bytes.get(4) == Some(&b'-') {
        let month = two_digits(bytes, 5)?;
        if bytes.get(7) != Some(&b'-') {
            return None;
        }
        (month, two_digits(bytes, 8)?, 10usize)
    } else {
        (two_digits(bytes, 4)?, two_digits(bytes, 6)?, 8usize)
    };
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let mut hour = 0u32;
    let mut minute = 0u32;
    let mut second = 0u32;
    let mut frac_micros = 0u32;
    if index < bytes.len() {
        if !matches!(bytes[index], b'T' | b't' | b' ') {
            return None;
        }
        index += 1;
        hour = two_digits(bytes, index)?;
        index += 2;
        if bytes.get(index) == Some(&b':') {
            minute = two_digits(bytes, index + 1)?;
            index += 3;
            if bytes.get(index) == Some(&b':') {
                second = two_digits(bytes, index + 1)?;
                index += 3;
            }
        } else if two_digits(bytes, index).is_some() {
            minute = two_digits(bytes, index)?;
            index += 2;
            if two_digits(bytes, index).is_some() {
                second = two_digits(bytes, index)?;
                index += 2;
            }
        }
        if bytes.get(index) == Some(&b'.') || bytes.get(index) == Some(&b',') {
            index += 1;
            let start = index;
            let mut scale = 100_000u32;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                if scale > 0 {
                    frac_micros += u32::from(bytes[index] - b'0') * scale;
                    scale /= 10;
                }
                index += 1;
            }
            if index == start {
                return None;
            }
        }
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut aware = false;
    let mut offset_micros: i128 = 0;
    if index < bytes.len() {
        aware = true;
        match bytes[index] {
            b'Z' | b'z' => index += 1,
            sign @ (b'+' | b'-') => {
                index += 1;
                let off_hour = two_digits(bytes, index)?;
                index += 2;
                let mut off_minute = 0u32;
                let mut off_second = 0u32;
                let mut off_frac = 0u32;
                if bytes.get(index) == Some(&b':') {
                    off_minute = two_digits(bytes, index + 1)?;
                    index += 3;
                    if bytes.get(index) == Some(&b':') {
                        off_second = two_digits(bytes, index + 1)?;
                        index += 3;
                    }
                } else if two_digits(bytes, index).is_some() {
                    off_minute = two_digits(bytes, index)?;
                    index += 2;
                    if two_digits(bytes, index).is_some() {
                        off_second = two_digits(bytes, index)?;
                        index += 2;
                    }
                }
                if off_hour > 23 || off_minute > 59 || off_second > 59 {
                    return None;
                }
                if bytes.get(index) == Some(&b'.') {
                    index += 1;
                    let start = index;
                    let mut scale = 100_000u32;
                    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                        if scale > 0 {
                            off_frac += u32::from(bytes[index] - b'0') * scale;
                            scale /= 10;
                        }
                        index += 1;
                    }
                    if index == start {
                        return None;
                    }
                }
                offset_micros = i128::from(off_hour) * 3_600_000_000
                    + i128::from(off_minute) * 60_000_000
                    + i128::from(off_second) * 1_000_000
                    + i128::from(off_frac);
                if sign == b'-' {
                    offset_micros = -offset_micros;
                }
            }
            _ => return None,
        }
        if index != bytes.len() {
            return None;
        }
    }
    let days = days_from_civil(year, month, day);
    let days_micros = i128::from(days) * 86_400 * 1_000_000;
    let time_micros = (i128::from(hour) * 3_600 + i128::from(minute) * 60 + i128::from(second))
        * 1_000_000
        + i128::from(frac_micros);
    Some(Timestamp {
        utc_micros: days_micros + time_micros - offset_micros,
        aware,
    })
}

struct Liveness<'a> {
    visual_id: &'a str,
    policy: &'a str,
    mark_count: u64,
    error: &'a str,
}

struct Degradation {
    category: String,
    element_id: String,
    reason: String,
    source_ref: String,
    severity: String,
    waiver_id: String,
}

impl Degradation {
    fn priority(&self) -> u8 {
        match self.severity.as_str() {
            "blocking" if self.waiver_id.is_empty() => 3,
            "blocking" => 2,
            "warning" => 1,
            _ => 0,
        }
    }
}

struct Comparison<'a> {
    page_id: &'a str,
    status: &'a str,
}

fn hash_map<'a>(owner: &'a Value, key: &str) -> Result<&'a Map<String, Value>> {
    let map = owner[key]
        .as_object()
        .ok_or_else(|| GateError::Internal("hash object required".into()))?;
    if map.len() > MAX_ITEMS {
        return Err(GateError::Budget("hash bound".into()));
    }
    for (name, value) in map {
        if name.len() > MAX_STRING
            || !value.is_string()
            || value.as_str().is_some_and(|s| s.len() > MAX_STRING)
        {
            return Err(GateError::Budget("hash bound".into()));
        }
    }
    Ok(map)
}

fn evidence_problems(
    hashes: &Map<String, Value>,
    expected: &Map<String, Value>,
    captured_at: &str,
    now: &Value,
    max_age_micros: i64,
) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    if expected.is_empty() {
        problems.push("expected hashes are missing".into());
    } else {
        let mut missing_expected: Vec<&str> = REQUIRED_HASHES
            .iter()
            .copied()
            .filter(|key| !expected.contains_key(*key))
            .collect();
        missing_expected.sort_unstable();
        for key in missing_expected {
            problems.push(format!("missing expected hash: {key}"));
        }
        for (key, want) in expected {
            let want_lower = want.as_str().map(|s| s.to_ascii_lowercase());
            if hashes.get(key).and_then(Value::as_str).map(str::to_owned) != want_lower {
                problems.push(format!("hash mismatch: {key}"));
            }
        }
    }
    let now_micros = match now {
        Value::Null => system_now_micros(),
        value => {
            let stamp = value.as_str().and_then(parse_timestamp).ok_or_else(|| {
                GateError::InvalidInput("now must be an ISO-8601 timestamp".into())
            })?;
            if !stamp.aware {
                return Err(GateError::InvalidInput(
                    "now must include a timezone".into(),
                ));
            }
            stamp.utc_micros
        }
    };
    let captured = parse_timestamp(captured_at).ok_or_else(|| {
        GateError::InvalidInput("captured_at must be an ISO-8601 timestamp".into())
    })?;
    if !captured.aware {
        return Err(GateError::InvalidInput(
            "captured_at must include a timezone".into(),
        ));
    }
    let age = now_micros - captured.utc_micros;
    if age < 0 {
        problems.push("evidence timestamp is in the future".into());
    } else if age > i128::from(max_age_micros) {
        problems.push("evidence is stale".into());
    }
    Ok(problems)
}

fn dedup(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for value in values {
        if seen.insert(value.clone()) {
            result.push(value);
        }
    }
    result
}

fn decision(
    status: &str,
    blockers: Vec<String>,
    pending: Vec<String>,
    warnings: Vec<String>,
    degradation_count: usize,
    source_report_accepted: bool,
) -> Value {
    json!({
        "status": status,
        "accepted": status == "accepted",
        "blockers": dedup(blockers),
        "pending": dedup(pending),
        "warnings": dedup(warnings),
        "degradation_count": degradation_count,
        "metadata": {"source_report_accepted": source_report_accepted},
    })
}

pub fn assess_request(request: &Value) -> Result<Value> {
    keys(
        request,
        &[
            "protocol",
            "report",
            "evidence",
            "liveness",
            "degradations",
            "comparisons",
            "now",
            "max_evidence_age_micros",
        ],
        &["expected_visual_ids", "expected_page_ids"],
    )?;
    if text(request, "protocol")? != PROTOCOL {
        return Err(GateError::Internal("protocol".into()));
    }
    let report = &request["report"];
    keys(
        report,
        &["total", "unsupported", "manual_review", "accepted"],
        &[],
    )?;
    let total = int_u64(report, "total")?;
    let unsupported = int_u64(report, "unsupported")?;
    let manual_review = int_u64(report, "manual_review")?;
    let source_report_accepted = boolean(report, "accepted")?;

    type EvidenceInput<'a> = (&'a Map<String, Value>, &'a Map<String, Value>, &'a str);
    let evidence_value = &request["evidence"];
    let mut evidence: Option<EvidenceInput<'_>> = None;
    if !evidence_value.is_null() {
        keys(
            evidence_value,
            &["hashes", "expected_hashes", "captured_at"],
            &[],
        )?;
        let hashes = hash_map(evidence_value, "hashes")?;
        for name in REQUIRED_HASHES {
            let value = hashes
                .get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| GateError::InvalidInput("missing evidence hashes".into()))?;
            if !is_lower_hex64(value) {
                return Err(GateError::InvalidInput(
                    "invalid SHA-256 evidence hash".into(),
                ));
            }
        }
        for value in hashes.values() {
            let value = value.as_str().unwrap_or_default();
            if !is_lower_hex64(value) {
                return Err(GateError::InvalidInput(
                    "invalid SHA-256 evidence hash".into(),
                ));
            }
        }
        let expected = hash_map(evidence_value, "expected_hashes")?;
        let captured_at = text(evidence_value, "captured_at")?;
        evidence = Some((hashes, expected, captured_at));
    }

    let mut liveness = Vec::new();
    for item in items(request, "liveness", MAX_ITEMS)? {
        keys(
            item,
            &["visual_id", "policy", "row_count", "mark_count", "error"],
            &[],
        )?;
        let visual_id = text(item, "visual_id")?;
        if dataviz_pycompat::strip(visual_id).is_empty() {
            return Err(GateError::InvalidInput("visual_id is required".into()));
        }
        let policy = text(item, "policy")?;
        if !POLICIES.contains(&policy) {
            return Err(GateError::InvalidInput("policy".into()));
        }
        let _row_count = int_u64(item, "row_count")?;
        let mark_count = int_u64(item, "mark_count")?;
        liveness.push(Liveness {
            visual_id,
            policy,
            mark_count,
            error: text(item, "error")?,
        });
    }

    let mut degradations = Vec::new();
    for item in items(request, "degradations", MAX_ITEMS)? {
        keys(
            item,
            &[
                "category",
                "element_id",
                "reason",
                "source_ref",
                "severity",
                "waiver_id",
            ],
            &[],
        )?;
        let category = text(item, "category")?;
        let element_id = text(item, "element_id")?;
        let reason = text(item, "reason")?;
        if [category, element_id, reason]
            .into_iter()
            .any(|value| dataviz_pycompat::strip(value).is_empty())
        {
            return Err(GateError::InvalidInput(
                "category, element_id and reason are required".into(),
            ));
        }
        let severity = text(item, "severity")?;
        if !SEVERITIES.contains(&severity) {
            return Err(GateError::InvalidInput("severity".into()));
        }
        degradations.push(Degradation {
            category: category.to_owned(),
            element_id: element_id.to_owned(),
            reason: reason.to_owned(),
            source_ref: text(item, "source_ref")?.to_owned(),
            severity: severity.to_owned(),
            waiver_id: dataviz_pycompat::strip(text(item, "waiver_id")?).to_owned(),
        });
    }

    let mut comparisons = Vec::new();
    for item in items(request, "comparisons", MAX_ITEMS)? {
        keys(item, &["page_id", "status"], &[])?;
        let status = text(item, "status")?;
        if !COMPARISON_STATUSES.contains(&status) {
            return Err(GateError::InvalidInput("comparison status".into()));
        }
        comparisons.push(Comparison {
            page_id: text(item, "page_id")?,
            status,
        });
    }

    let mut expected_visual_ids: Vec<&str> = Vec::new();
    if let Some(raw_ids) = request.get("expected_visual_ids")
        && !raw_ids.is_null()
    {
        for item in items(request, "expected_visual_ids", MAX_ITEMS)? {
            let id = item
                .as_str()
                .ok_or_else(|| GateError::Internal("string required".into()))?;
            if id.len() > MAX_STRING {
                return Err(GateError::Budget("string bound".into()));
            }
            let trimmed = dataviz_pycompat::strip(id);
            if !trimmed.is_empty() && !expected_visual_ids.contains(&trimmed) {
                expected_visual_ids.push(trimmed);
            }
        }
    }

    let mut expected_page_ids: Vec<&str> = Vec::new();
    if let Some(raw_ids) = request.get("expected_page_ids")
        && !raw_ids.is_null()
    {
        for item in items(request, "expected_page_ids", MAX_ITEMS)? {
            let id = item
                .as_str()
                .ok_or_else(|| GateError::Internal("string required".into()))?;
            if id.len() > MAX_STRING {
                return Err(GateError::Budget("string bound".into()));
            }
            let trimmed = dataviz_pycompat::strip(id);
            if !trimmed.is_empty() && !expected_page_ids.contains(&trimmed) {
                expected_page_ids.push(trimmed);
            }
        }
    }

    let now_value = &request["now"];
    if !now_value.is_null() && !now_value.is_string() {
        return Err(GateError::Internal("now shape".into()));
    }
    let max_age_micros = int_i64(request, "max_evidence_age_micros")?;

    if total == 0 {
        return Ok(decision(
            "planned",
            Vec::new(),
            vec!["no assessed capability verdicts".into()],
            Vec::new(),
            0,
            source_report_accepted,
        ));
    }

    let mut blockers: Vec<String> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    match evidence {
        None => blockers.push("evidence envelope is missing".into()),
        Some((hashes, expected, captured_at)) => blockers.extend(evidence_problems(
            hashes,
            expected,
            captured_at,
            now_value,
            max_age_micros,
        )?),
    }

    if unsupported > 0 {
        blockers.push(format!("{unsupported} unsupported capability verdict(s)"));
    }
    if manual_review > 0 {
        blockers.push(format!("{manual_review} verdict(s) require manual review"));
    }

    if liveness.is_empty() {
        pending.push("visual liveness capture pending".into());
    }
    let present_visuals: HashSet<&str> = liveness.iter().map(|record| record.visual_id).collect();
    for visual_id in &expected_visual_ids {
        if !present_visuals.contains(visual_id) {
            pending.push(format!("{visual_id}: visual liveness capture pending"));
        }
    }
    for record in &liveness {
        let error = dataviz_pycompat::strip(record.error);
        let blocker = if !error.is_empty() {
            format!("{}: {}", record.visual_id, error)
        } else if record.policy == "requires_marks" && record.mark_count == 0 {
            format!("{}: displayed visual has no marks", record.visual_id)
        } else {
            continue;
        };
        blockers.push(blocker);
    }

    let mut ordered = Vec::<&Degradation>::new();
    let mut positions = HashMap::new();
    for item in &degradations {
        let key = (
            &item.category,
            &item.element_id,
            &item.reason,
            &item.source_ref,
        );
        match positions.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                let position: usize = *entry.get();
                if item.priority() > ordered[position].priority() {
                    ordered[position] = item;
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(ordered.len());
                ordered.push(item);
            }
        }
    }
    for item in &ordered {
        let message = format!("{}: {}", item.element_id, item.reason);
        if item.severity == "blocking" && item.waiver_id.is_empty() {
            blockers.push(message);
        } else if item.severity != "info" {
            warnings.push(message);
        }
    }
    let degradation_count = ordered.len();

    if comparisons.is_empty() {
        pending.push("visual comparison pending".into());
    }
    let present_pages: HashSet<&str> = comparisons.iter().map(|c| c.page_id).collect();
    for page_id in &expected_page_ids {
        if !present_pages.contains(page_id) {
            pending.push(format!("{page_id}: visual comparison pending"));
        }
    }
    for comparison in &comparisons {
        let page = if comparison.page_id.is_empty() {
            "<page>"
        } else {
            comparison.page_id
        };
        match comparison.status {
            "failed" => blockers.push(format!("{page}: visual comparison failed")),
            "pending" => pending.push(format!("{page}: visual comparison pending")),
            "warning" => warnings.push(format!("{page}: visual comparison warning")),
            _ => {}
        }
    }

    if source_report_accepted && (!blockers.is_empty() || !pending.is_empty()) {
        warnings.push("self-reported accepted flag was not trusted".into());
    }

    let status = if !blockers.is_empty() {
        "blocked"
    } else if !pending.is_empty() {
        "ready"
    } else {
        "accepted"
    };
    Ok(decision(
        status,
        blockers,
        pending,
        warnings,
        degradation_count,
        source_report_accepted,
    ))
}

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.len() + buf.len() > MAX_BYTES {
            return Err(io::Error::other("output bound"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    match parse(input).and_then(|request| assess_request(&request)) {
        Ok(decision_value) => {
            let mut output = Output(Vec::new());
            if serde_json::to_writer(
                &mut output,
                &json!({"protocol": PROTOCOL, "status": "ok", "decision": decision_value}),
            )
            .is_ok()
            {
                return output.0;
            }
            br#"{"protocol":"dataviz.fidelity_gate.v1","status":"error","code":"output_limit","message":"output exceeded budget"}"#.to_vec()
        }
        Err(GateError::InvalidInput(message)) => {
            let mut output = Output(Vec::new());
            if serde_json::to_writer(
                &mut output,
                &json!({"protocol": PROTOCOL, "status": "error", "code": "invalid_input", "message": message}),
            )
            .is_ok()
            {
                return output.0;
            }
            br#"{"protocol":"dataviz.fidelity_gate.v1","status":"error","code":"invalid_input","message":"invalid input"}"#.to_vec()
        }
        Err(GateError::Budget(_)) => {
            br#"{"protocol":"dataviz.fidelity_gate.v1","status":"error","code":"bounds","message":"request exceeded resource budget"}"#.to_vec()
        }
        Err(GateError::Internal(_)) => {
            br#"{"protocol":"dataviz.fidelity_gate.v1","status":"error","code":"error","message":"fidelity gate failed"}"#.to_vec()
        }
    }
}
