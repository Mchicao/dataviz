use crate::json::JVal;
use crate::model::{
    CanonDecimal, Fail, PyDict, PyKey, PyScalar, Request, Res, Work, exact_int_string_of_f64,
    parse_canon_decimal, py_jval_eq, python_repr_f64, python_repr_scalar_list,
    python_repr_str_list, reject,
};
use std::collections::{HashMap, HashSet};

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn is_valid_date(year: u32, month: u32, day: u32) -> bool {
    if year == 0 || year > 9999 || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    day <= max_day
}

fn parse_day_field(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let b0 = *bytes.get(*pos)?;
    if b0 == b' ' {
        let b1 = *bytes.get(*pos + 1)?;
        if (b'1'..=b'9').contains(&b1) {
            *pos += 2;
            return Some((b1 - b'0') as u32);
        }
        return None;
    }
    if !b0.is_ascii_digit() {
        return None;
    }
    if let Some(&b1) = bytes.get(*pos + 1)
        && b1.is_ascii_digit()
    {
        let val = (b0 - b'0') as u32 * 10 + (b1 - b'0') as u32;
        if (1..=31).contains(&val) {
            *pos += 2;
            return Some(val);
        }
    }
    if (b'1'..=b'9').contains(&b0) {
        *pos += 1;
        return Some((b0 - b'0') as u32);
    }
    None
}

fn parse_month_field(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let b0 = *bytes.get(*pos)?;
    if !b0.is_ascii_digit() {
        return None;
    }
    if let Some(&b1) = bytes.get(*pos + 1)
        && b1.is_ascii_digit()
    {
        let val = (b0 - b'0') as u32 * 10 + (b1 - b'0') as u32;
        if (1..=12).contains(&val) {
            *pos += 2;
            return Some(val);
        }
    }
    if (b'1'..=b'9').contains(&b0) {
        *pos += 1;
        return Some((b0 - b'0') as u32);
    }
    None
}

fn parse_year_field(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let slice = bytes.get(*pos..*pos + 4)?;
    if !slice.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val = (slice[0] - b'0') as u32 * 1000
        + (slice[1] - b'0') as u32 * 100
        + (slice[2] - b'0') as u32 * 10
        + (slice[3] - b'0') as u32;
    *pos += 4;
    Some(val)
}

fn parse_hour_field(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let b0 = *bytes.get(*pos)?;
    if b0 == b' ' {
        let b1 = *bytes.get(*pos + 1)?;
        if b1.is_ascii_digit() {
            *pos += 2;
            return Some((b1 - b'0') as u32);
        }
        return None;
    }
    if !b0.is_ascii_digit() {
        return None;
    }
    if let Some(&b1) = bytes.get(*pos + 1)
        && b1.is_ascii_digit()
    {
        let val = (b0 - b'0') as u32 * 10 + (b1 - b'0') as u32;
        if val <= 23 {
            *pos += 2;
            return Some(val);
        }
    }
    *pos += 1;
    Some((b0 - b'0') as u32)
}

fn parse_min_or_sec_field(bytes: &[u8], pos: &mut usize, max_val: u32) -> Option<u32> {
    let b0 = *bytes.get(*pos)?;
    if !b0.is_ascii_digit() {
        return None;
    }
    if let Some(&b1) = bytes.get(*pos + 1)
        && b1.is_ascii_digit()
    {
        let val = (b0 - b'0') as u32 * 10 + (b1 - b'0') as u32;
        if val <= max_val {
            *pos += 2;
            return Some(val);
        }
    }
    *pos += 1;
    Some((b0 - b'0') as u32)
}

fn try_parse_dmy_midnight(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let day = parse_day_field(bytes, &mut pos)?;
    if bytes.get(pos) != Some(&b'-') {
        return None;
    }
    pos += 1;
    let month = parse_month_field(bytes, &mut pos)?;
    if bytes.get(pos) != Some(&b'-') {
        return None;
    }
    pos += 1;
    let year = parse_year_field(bytes, &mut pos)?;
    if !is_valid_date(year, month, day) {
        return None;
    }
    let rest = text.get(pos..)?;
    let time = rest.trim_start_matches(dataviz_pycompat::is_space);
    if time.len() == rest.len() {
        return None;
    }
    pos += rest.len() - time.len();
    let hour = parse_hour_field(bytes, &mut pos)?;
    if bytes.get(pos) != Some(&b':') {
        return None;
    }
    pos += 1;
    let minute = parse_min_or_sec_field(bytes, &mut pos, 59)?;
    if bytes.get(pos) != Some(&b':') {
        return None;
    }
    pos += 1;
    let second = parse_min_or_sec_field(bytes, &mut pos, 59)?;
    let mut micro_zero = true;
    if pos < bytes.len() {
        if bytes[pos] != b'.' {
            return None;
        }
        pos += 1;
        let frac = &bytes[pos..];
        if frac.is_empty() || frac.len() > 6 || !frac.iter().all(|b| b.is_ascii_digit()) {
            return None;
        }
        micro_zero = frac.iter().all(|&b| b == b'0');
        pos = bytes.len();
    }
    if pos != bytes.len() {
        return None;
    }
    if hour == 0 && minute == 0 && second == 0 && micro_zero {
        Some(format!("{year:04}-{month:02}-{day:02}"))
    } else {
        None
    }
}

pub fn normalize_str(text: &str) -> String {
    if let Some(stripped) = text.strip_suffix("T00:00:00") {
        return stripped.to_owned();
    }
    if let Some(stripped) = text.strip_suffix(" 00:00:00") {
        return stripped.to_owned();
    }
    if text.contains('-')
        && text.contains(':')
        && let Some(iso) = try_parse_dmy_midnight(text)
    {
        return iso;
    }
    text.to_owned()
}

pub fn normalize_scalar(scalar: &PyScalar) -> PyScalar {
    match scalar {
        PyScalar::Str(s) => PyScalar::Str(normalize_str(s)),
        other => other.clone(),
    }
}

fn is_canonical_number_str(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    if bytes.get(pos) == Some(&b'-') {
        pos += 1;
    }
    match bytes.get(pos) {
        Some(b'0') => pos += 1,
        Some(b'1'..=b'9') => {
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
        }
        _ => return false,
    }
    if pos < bytes.len() {
        if bytes[pos] != b'.' {
            return false;
        }
        pos += 1;
        if pos >= bytes.len() || !bytes[pos..].iter().all(|b| b.is_ascii_digit()) {
            return false;
        }
        pos = bytes.len();
    }
    pos == bytes.len()
}

pub fn numeric_group_value(scalar: &PyScalar) -> Res<Option<CanonDecimal>> {
    match scalar {
        PyScalar::Null | PyScalar::Bool(_) => Ok(None),
        PyScalar::Int(raw) => parse_canon_decimal(raw),
        PyScalar::Float(num) => parse_canon_decimal(&python_repr_f64(*num)),
        PyScalar::Str(text) => {
            if is_canonical_number_str(text) {
                parse_canon_decimal(text)
            } else {
                Ok(None)
            }
        }
    }
}

fn group_equivalent(
    expected: &PyScalar,
    actual: &PyScalar,
    allow_blank_false: bool,
    allow_blank_empty_string: bool,
) -> Res<bool> {
    let exp_norm = normalize_scalar(expected);
    let act_norm = normalize_scalar(actual);
    if exp_norm.py_eq(&act_norm) {
        return Ok(true);
    }
    if allow_blank_false
        && matches!(exp_norm, PyScalar::Null)
        && matches!(act_norm, PyScalar::Bool(false))
    {
        return Ok(true);
    }
    if allow_blank_empty_string
        && matches!(&exp_norm, PyScalar::Str(s) if s.is_empty())
        && matches!(act_norm, PyScalar::Null)
    {
        return Ok(true);
    }
    let Some(exp_num) = numeric_group_value(&exp_norm)? else {
        return Ok(false);
    };
    let Some(act_num) = numeric_group_value(&act_norm)? else {
        return Ok(false);
    };
    Ok(exp_num == act_num)
}

fn field_suffix(key: &str) -> Option<&str> {
    let trimmed = key.strip_suffix('\n').unwrap_or(key);
    let without_close = trimmed.strip_suffix(']')?;
    let open_idx = without_close.rfind('[')?;
    let name = &without_close[open_idx + 1..];
    if name.is_empty() {
        return None;
    }
    Some(name)
}

fn field_value(
    row: &[(String, JVal)],
    name: &str,
    surrogate: Option<&str>,
) -> Result<Result<(PyScalar, bool), String>, Fail> {
    let candidates: [&str; 2] = if let Some(s) = surrogate {
        [s, name]
    } else {
        [name, ""]
    };
    let count = if surrogate.is_some() { 2 } else { 1 };
    for &candidate in &candidates[..count] {
        for (key, val) in row {
            let Some(suffix) = field_suffix(key) else {
                continue;
            };
            if suffix != candidate {
                continue;
            }
            let scalar = PyScalar::from_jval(val)?;
            let normalized = normalize_scalar(&scalar);
            if let Some(surr) = surrogate
                && candidate == surr
                && let PyScalar::Str(ref text) = normalized
            {
                let stripped = text.replace('\u{200b}', "");
                let changed = stripped != *text;
                return Ok(Ok((PyScalar::Str(stripped), changed)));
            }
            return Ok(Ok((normalized, false)));
        }
    }
    Ok(Err(surrogate.unwrap_or(name).to_owned()))
}

fn value_from_row(row: &[(String, JVal)]) -> Result<JVal, String> {
    if let Some((_, val)) = row.iter().find(|(k, _)| k == "[value]") {
        return Ok(val.clone());
    }
    if let Some((_, val)) = row.iter().find(|(k, _)| k == "value") {
        return Ok(val.clone());
    }
    Err("value".to_owned())
}

fn jval_to_f64(val: &JVal) -> Res<f64> {
    match val {
        JVal::Float(f) => Ok(*f),
        JVal::Int(s) => {
            let parsed = s.parse::<f64>().unwrap_or(f64::INFINITY);
            if !parsed.is_finite() {
                return reject("float_overflow");
            }
            Ok(parsed)
        }
        _ => reject("invalid_numeric"),
    }
}

fn math_isclose(a: f64, b: f64, rel_tol: f64, abs_tol: f64) -> bool {
    if a == b {
        return true;
    }
    if a.is_infinite() || b.is_infinite() {
        return false;
    }
    let diff = (a - b).abs();
    let rel_bound = (rel_tol * a.abs()).max(rel_tol * b.abs());
    diff <= rel_bound || diff <= abs_tol
}

fn normalize_jval(val: &JVal) -> JVal {
    match val {
        JVal::Str(s) => JVal::Str(normalize_str(s)),
        other => other.clone(),
    }
}

fn strip_sign(raw: &str) -> (bool, &str) {
    if let Some(rest) = raw.strip_prefix('-') {
        (rest != "0", rest)
    } else {
        (false, raw)
    }
}

fn cmp_uint_str(a: &str, b: &str) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn add_uint_str(a: &str, b: &str) -> String {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = ab.len();
    let mut j = bb.len();
    let mut carry = 0u8;
    let mut out = Vec::with_capacity(ab.len().max(bb.len()) + 1);
    while i > 0 || j > 0 || carry > 0 {
        let da = if i > 0 {
            i -= 1;
            ab[i] - b'0'
        } else {
            0
        };
        let db = if j > 0 {
            j -= 1;
            bb[j] - b'0'
        } else {
            0
        };
        let sum = da + db + carry;
        out.push(b'0' + (sum % 10));
        carry = sum / 10;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn sub_uint_str(larger: &str, smaller: &str) -> String {
    let ab = larger.as_bytes();
    let bb = smaller.as_bytes();
    let mut i = ab.len();
    let mut j = bb.len();
    let mut borrow = 0i16;
    let mut out = Vec::with_capacity(ab.len());
    while i > 0 {
        i -= 1;
        let da = (ab[i] - b'0') as i16 - borrow;
        let db = if j > 0 {
            j -= 1;
            (bb[j] - b'0') as i16
        } else {
            0
        };
        let diff = if da < db {
            borrow = 1;
            da + 10 - db
        } else {
            borrow = 0;
            da - db
        };
        out.push(b'0' + diff as u8);
    }
    while out.len() > 1 && out.last() == Some(&b'0') {
        out.pop();
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn abs_diff_int_str(a: &str, b: &str) -> String {
    let (neg_a, mag_a) = strip_sign(a);
    let (neg_b, mag_b) = strip_sign(b);
    if neg_a != neg_b {
        add_uint_str(mag_a, mag_b)
    } else {
        match cmp_uint_str(mag_a, mag_b) {
            std::cmp::Ordering::Equal => "0".to_owned(),
            std::cmp::Ordering::Greater => sub_uint_str(mag_a, mag_b),
            std::cmp::Ordering::Less => sub_uint_str(mag_b, mag_a),
        }
    }
}

fn exact_int_str(val: &JVal) -> Option<String> {
    match val {
        JVal::Int(s) => Some(s.clone()),
        JVal::Float(f) if f.is_finite() && f.fract() == 0.0 => Some(exact_int_string_of_f64(*f)),
        _ => None,
    }
}

fn uint_le_f64_bound(abs_diff: &str, bound: f64) -> bool {
    if abs_diff == "0" {
        return true;
    }
    if !bound.is_finite() {
        return bound.is_sign_positive();
    }
    let floored = bound.floor();
    if floored < 1.0 {
        return false;
    }
    let bound_int = exact_int_string_of_f64(floored);
    cmp_uint_str(abs_diff, &bound_int) != std::cmp::Ordering::Greater
}

fn same_value(expected: &JVal, actual: &JVal, relative: f64, absolute: f64) -> Res<bool> {
    if matches!(expected, JVal::Null) {
        return Ok(matches!(actual, JVal::Null));
    }
    if matches!(expected, JVal::Bool(_)) || matches!(actual, JVal::Bool(_)) {
        return Ok(py_jval_eq(expected, actual));
    }
    if matches!(expected, JVal::Int(_) | JVal::Float(_))
        && matches!(actual, JVal::Int(_) | JVal::Float(_))
    {
        let a = jval_to_f64(expected)?;
        let b = jval_to_f64(actual)?;
        if let (Some(ia), Some(ib)) = (exact_int_str(expected), exact_int_str(actual)) {
            let diff = abs_diff_int_str(&ia, &ib);
            let bound = (relative * a.abs()).max(relative * b.abs()).max(absolute);
            return Ok(uint_le_f64_bound(&diff, bound));
        }
        return Ok(math_isclose(a, b, relative, absolute));
    }
    Ok(py_jval_eq(
        &normalize_jval(expected),
        &normalize_jval(actual),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Token {
    Equal(PyKey),
    Number(CanonDecimal),
}

fn candidate_tokens(scalar: &PyScalar) -> Res<Vec<Token>> {
    let norm = normalize_scalar(scalar);
    let mut tokens = vec![Token::Equal(PyKey::from_scalar(&norm))];
    if let Some(num) = numeric_group_value(&norm)? {
        tokens.push(Token::Number(num));
    }
    Ok(tokens)
}

struct ExpectedKeyIndex {
    columns: Vec<HashMap<Token, Vec<usize>>>,
    keys: Vec<Vec<PyScalar>>,
}

impl ExpectedKeyIndex {
    fn new(keys: Vec<Vec<PyScalar>>, width: usize, work: &mut Work) -> Res<Self> {
        let mut columns = vec![HashMap::<Token, Vec<usize>>::new(); width];
        for (idx, key) in keys.iter().enumerate() {
            work.tick()?;
            for (column, value) in columns.iter_mut().zip(key.iter()) {
                for token in candidate_tokens(value)? {
                    let list = column.entry(token).or_default();
                    if list.last() != Some(&idx) {
                        list.push(idx);
                    }
                }
            }
        }
        Ok(Self { columns, keys })
    }

    fn candidates(
        &self,
        actual_key: &[PyScalar],
        group_names: &[String],
        blank_false_group_fields: &HashSet<String>,
        blank_empty_string_group_fields: &HashSet<String>,
        work: &mut Work,
    ) -> Res<Vec<usize>> {
        let mut smallest: Option<Vec<usize>> = None;
        for ((column, field), value) in self
            .columns
            .iter()
            .zip(group_names.iter())
            .zip(actual_key.iter())
        {
            work.tick()?;
            let mut tokens = candidate_tokens(value)?;
            if matches!(value, PyScalar::Bool(false)) && blank_false_group_fields.contains(field) {
                tokens.push(Token::Equal(PyKey::Null));
            }
            if matches!(value, PyScalar::Null) && blank_empty_string_group_fields.contains(field) {
                tokens.push(Token::Equal(PyKey::Str(String::new())));
            }
            let mut indices = Vec::new();
            let mut seen = HashSet::new();
            for token in tokens {
                if let Some(list) = column.get(&token) {
                    for &idx in list {
                        if seen.insert(idx) {
                            indices.push(idx);
                        }
                    }
                }
            }
            indices.sort_unstable();
            if smallest
                .as_ref()
                .is_none_or(|best| indices.len() < best.len())
            {
                smallest = Some(indices);
            }
        }
        Ok(smallest.unwrap_or_else(|| (0..self.keys.len()).collect()))
    }
}

fn matching_expected_key<'a>(
    actual_key: &[PyScalar],
    candidate_indices: &[usize],
    all_keys: &'a [Vec<PyScalar>],
    group_names: &[String],
    blank_false_group_fields: &HashSet<String>,
    blank_empty_string_group_fields: &HashSet<String>,
    work: &mut Work,
) -> Res<Option<&'a Vec<PyScalar>>> {
    let mut matched: Option<&Vec<PyScalar>> = None;
    for &idx in candidate_indices {
        work.tick()?;
        let key = &all_keys[idx];
        if key.len() != actual_key.len() {
            continue;
        }
        let mut all_ok = true;
        for ((field, expected), actual) in group_names.iter().zip(key.iter()).zip(actual_key.iter())
        {
            if !group_equivalent(
                expected,
                actual,
                blank_false_group_fields.contains(field),
                blank_empty_string_group_fields.contains(field),
            )? {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            if matched.is_some() {
                return Ok(None);
            }
            matched = Some(key);
        }
    }
    Ok(matched)
}

fn py_truthy(val: &JVal) -> bool {
    match val {
        JVal::Null => false,
        JVal::Bool(b) => *b,
        JVal::Int(s) => s != "0",
        JVal::Float(f) => *f != 0.0,
        JVal::Str(s) => !s.is_empty(),
        JVal::Array(items) => !items.is_empty(),
        JVal::Object(pairs) => !pairs.is_empty(),
    }
}

fn py_str_jval(val: &JVal) -> Res<String> {
    match val {
        JVal::Null => Ok("None".to_owned()),
        JVal::Bool(true) => Ok("True".to_owned()),
        JVal::Bool(false) => Ok("False".to_owned()),
        JVal::Int(s) => Ok(s.clone()),
        JVal::Float(f) => Ok(python_repr_f64(*f)),
        JVal::Str(s) => Ok(s.clone()),
        JVal::Array(_) | JVal::Object(_) => reject("unsupported_str_value"),
    }
}

fn extract_group_names(visual: &JVal, work: &mut Work) -> Res<Vec<String>> {
    let Some(query_val) = visual.get("query") else {
        return Ok(Vec::new());
    };
    if matches!(query_val, JVal::Null) {
        return Ok(Vec::new());
    }
    if !py_truthy(query_val) {
        return Ok(Vec::new());
    }
    if !matches!(query_val, JVal::Object(_)) {
        return reject("invalid_visual_query");
    }
    let Some(group_by_val) = query_val.get("group_by") else {
        return Ok(Vec::new());
    };
    let JVal::Array(items) = group_by_val else {
        return reject("invalid_visual_group_by");
    };
    let mut names = Vec::new();
    for expr in items {
        work.tick()?;
        if !matches!(expr, JVal::Object(_)) {
            return reject("invalid_visual_group_by_item");
        }
        let is_field_ref = expr
            .get("kind")
            .and_then(|v| v.as_str())
            .is_some_and(|k| k == "field_ref");
        if !is_field_ref {
            continue;
        }
        if let Some(name_val) = expr.get("name")
            && py_truthy(name_val)
        {
            names.push(py_str_jval(name_val)?);
        }
    }
    Ok(names)
}

fn not_evaluable_result(visual_id: &str, measure: &str, cause: String, actual_rows: usize) -> JVal {
    JVal::Object(vec![
        ("visual_id".to_owned(), JVal::Str(visual_id.to_owned())),
        ("measure".to_owned(), JVal::Str(measure.to_owned())),
        ("status".to_owned(), JVal::Str("not_evaluable".to_owned())),
        ("cause".to_owned(), JVal::Str(cause)),
        ("expected_rows".to_owned(), JVal::Int("0".to_owned())),
        ("actual_rows".to_owned(), JVal::Int(actual_rows.to_string())),
        ("checked_values".to_owned(), JVal::Int("0".to_owned())),
        ("missing_groups".to_owned(), JVal::Array(Vec::new())),
        ("extra_groups".to_owned(), JVal::Array(Vec::new())),
        (
            "ignored_blank_extra_groups".to_owned(),
            JVal::Array(Vec::new()),
        ),
        ("key_type_coercions".to_owned(), JVal::Array(Vec::new())),
        (
            "case_surrogate_coercions".to_owned(),
            JVal::Array(Vec::new()),
        ),
        ("value_mismatches".to_owned(), JVal::Array(Vec::new())),
    ])
}

fn scalar_list_to_jval(items: &[PyScalar]) -> JVal {
    JVal::Array(items.iter().map(PyScalar::to_jval).collect())
}

pub fn compare_visual_rows(req: &Request, work: &mut Work) -> Res<JVal> {
    let group_names = extract_group_names(&req.visual, work)?;
    let field_columns: Vec<String> = group_names.iter().map(|n| format!("field:{n}")).collect();
    let measure_column = format!("measure:{}", req.measure);
    let mut required = field_columns.clone();
    required.push(measure_column.clone());

    let missing_columns: Vec<String> = required
        .iter()
        .filter(|col| !req.expected_result.contains_key(col.as_str()))
        .cloned()
        .collect();
    if !missing_columns.is_empty() {
        let cause = format!(
            "expected payload missing columns: {}",
            python_repr_str_list(&missing_columns)
        );
        return Ok(not_evaluable_result(
            &req.visual_id,
            &req.measure,
            cause,
            req.actual_rows.len(),
        ));
    }

    let mut expected_columns: HashMap<String, Vec<JVal>> = HashMap::with_capacity(required.len());
    let mut lengths = HashSet::new();
    for col in &required {
        work.tick()?;
        let val = &req.expected_result[col.as_str()];
        let col_vec = match val {
            JVal::Array(items) => items.clone(),
            scalar => vec![scalar.clone()],
        };
        lengths.insert(col_vec.len());
        expected_columns.insert(col.clone(), col_vec);
    }
    if lengths.len() != 1 {
        return Ok(not_evaluable_result(
            &req.visual_id,
            &req.measure,
            "expected payload columns have inconsistent lengths".to_owned(),
            req.actual_rows.len(),
        ));
    }

    let source_expected_rows = lengths.into_iter().next().unwrap_or(0);
    let mut expected_indices: Vec<usize> = (0..source_expected_rows).collect();
    let mut ignored_forecast_rows = 0usize;
    if matches!(req.visual.get("forecast"), Some(JVal::Object(_)))
        && let Some(JVal::Array(indicators)) = req.expected_result.get("field:Forecast Indicator")
        && indicators.len() == source_expected_rows
    {
        let mut kept = Vec::new();
        for (idx, indicator) in indicators.iter().enumerate() {
            work.tick()?;
            if py_str_jval(indicator)? == "Actual" {
                kept.push(idx);
            }
        }
        ignored_forecast_rows = source_expected_rows - kept.len();
        expected_indices = kept;
    }

    let expected_rows = expected_indices.len();
    let mut expected: PyDict<JVal> = PyDict::new();
    let mut duplicate_expected: Vec<Vec<PyScalar>> = Vec::new();
    let measure_col_vals = &expected_columns[measure_column.as_str()];
    for &idx in &expected_indices {
        work.tick()?;
        let mut key = Vec::with_capacity(field_columns.len());
        for col in &field_columns {
            let scalar = PyScalar::from_jval(&expected_columns[col.as_str()][idx])?;
            key.push(normalize_scalar(&scalar));
        }
        let m_val = measure_col_vals[idx].clone();
        if expected.insert_or_update(key.clone(), m_val) {
            duplicate_expected.push(key);
        }
    }

    let mut expected_index: Option<ExpectedKeyIndex> = None;
    let mut actual: PyDict<JVal> = PyDict::new();
    let mut duplicate_actual: Vec<Vec<PyScalar>> = Vec::new();
    let mut malformed_rows: Vec<String> = Vec::new();
    let mut key_type_coercions: Vec<(String, PyScalar, PyScalar)> = Vec::new();
    let mut coercion_seen: HashSet<(String, u8, u8)> = HashSet::new();
    let mut case_surrogate_coercions: Vec<(String, String)> = Vec::new();
    let mut surrogate_seen: HashSet<String> = HashSet::new();

    for (row_idx, row) in req.actual_rows.iter().enumerate() {
        work.tick()?;
        let JVal::Object(row_pairs) = row else {
            return reject("invalid_actual_row");
        };
        let mut raw_values = Vec::with_capacity(group_names.len());
        let mut missing_field: Option<String> = None;
        for name in &group_names {
            let surrogate = req
                .case_surrogate_group_fields
                .get(name.as_str())
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            match field_value(row_pairs, name, surrogate)? {
                Ok((fv, marker_stripped)) => {
                    raw_values.push(fv);
                    if let Some(surr) = surrogate
                        && marker_stripped
                        && surrogate_seen.insert(name.clone())
                    {
                        case_surrogate_coercions.push((name.clone(), surr.to_owned()));
                    }
                }
                Err(missing) => {
                    missing_field = Some(missing);
                    break;
                }
            }
        }
        if let Some(missing) = missing_field {
            malformed_rows.push(format!("row {row_idx}: missing {missing}"));
            continue;
        }
        let value = match value_from_row(row_pairs) {
            Ok(v) => v,
            Err(missing) => {
                malformed_rows.push(format!("row {row_idx}: missing {missing}"));
                continue;
            }
        };

        let raw_key = raw_values;
        let mut key = raw_key.clone();
        if !expected.contains_key(&raw_key) {
            if expected_index.is_none() {
                let keys: Vec<Vec<PyScalar>> =
                    expected.entries.iter().map(|(k, _, _)| k.clone()).collect();
                expected_index = Some(ExpectedKeyIndex::new(keys, group_names.len(), work)?);
            }
            if let Some(ref index) = expected_index {
                let cands = index.candidates(
                    &raw_key,
                    &group_names,
                    &req.blank_false_group_fields,
                    &req.blank_empty_string_group_fields,
                    work,
                )?;
                if let Some(matched) = matching_expected_key(
                    &raw_key,
                    &cands,
                    &index.keys,
                    &group_names,
                    &req.blank_false_group_fields,
                    &req.blank_empty_string_group_fields,
                    work,
                )? {
                    key = matched.clone();
                }
            }
        }
        if key.len() == raw_key.len()
            && !key.iter().zip(raw_key.iter()).all(|(a, b)| a.py_eq(b))
            && expected.contains_key(&key)
        {
            for ((field, expected_val), actual_val) in
                group_names.iter().zip(key.iter()).zip(raw_key.iter())
            {
                if expected_val.py_eq(actual_val)
                    || !group_equivalent(
                        expected_val,
                        actual_val,
                        req.blank_false_group_fields.contains(field),
                        req.blank_empty_string_group_fields.contains(field),
                    )?
                {
                    continue;
                }
                let sig = (
                    field.clone(),
                    expected_val.type_tag(),
                    actual_val.type_tag(),
                );
                if coercion_seen.insert(sig) {
                    key_type_coercions.push((
                        field.clone(),
                        expected_val.clone(),
                        actual_val.clone(),
                    ));
                }
            }
        }
        if actual.insert_or_update(key.clone(), value) {
            duplicate_actual.push(key);
        }
    }

    let mut missing: Vec<(String, Vec<PyScalar>)> = Vec::new();
    for (key, canon, _) in &expected.entries {
        work.tick()?;
        if !actual.contains_canon(canon) {
            missing.push((python_repr_scalar_list(key), key.clone()));
        }
    }
    missing.sort_by(|a, b| a.0.cmp(&b.0));

    let mut extra: Vec<(String, Vec<PyScalar>)> = Vec::new();
    for (key, canon, _) in &actual.entries {
        work.tick()?;
        if !expected.contains_canon(canon) {
            extra.push((python_repr_scalar_list(key), key.clone()));
        }
    }
    extra.sort_by(|a, b| a.0.cmp(&b.0));

    let mut mismatches: Vec<(String, Vec<PyScalar>, JVal, JVal)> = Vec::new();
    let mut checked = 0usize;
    let (primary, secondary, primary_is_expected) = if expected.len() < actual.len() {
        (&expected, &actual, true)
    } else {
        (&actual, &expected, false)
    };
    for (key, canon, primary_val) in &primary.entries {
        work.tick()?;
        if let Some((_, _, secondary_val)) = secondary.get_by_canon(canon) {
            checked += 1;
            let (exp_val, act_val) = if primary_is_expected {
                (primary_val, secondary_val)
            } else {
                (secondary_val, primary_val)
            };
            if !same_value(
                exp_val,
                act_val,
                req.relative_tolerance,
                req.absolute_tolerance,
            )? {
                mismatches.push((
                    python_repr_scalar_list(key),
                    key.clone(),
                    exp_val.clone(),
                    act_val.clone(),
                ));
            }
        }
    }
    mismatches.sort_by(|a, b| a.0.cmp(&b.0));

    let is_match = missing.is_empty()
        && extra.is_empty()
        && mismatches.is_empty()
        && duplicate_expected.is_empty()
        && duplicate_actual.is_empty()
        && malformed_rows.is_empty();
    let status = if is_match { "match" } else { "mismatch" };

    Ok(JVal::Object(vec![
        ("visual_id".to_owned(), JVal::Str(req.visual_id.clone())),
        ("measure".to_owned(), JVal::Str(req.measure.clone())),
        ("status".to_owned(), JVal::Str(status.to_owned())),
        ("cause".to_owned(), JVal::Null),
        (
            "expected_rows".to_owned(),
            JVal::Int(expected_rows.to_string()),
        ),
        (
            "actual_rows".to_owned(),
            JVal::Int(req.actual_rows.len().to_string()),
        ),
        ("checked_values".to_owned(), JVal::Int(checked.to_string())),
        (
            "missing_groups".to_owned(),
            JVal::Array(
                missing
                    .into_iter()
                    .map(|(_, k)| scalar_list_to_jval(&k))
                    .collect(),
            ),
        ),
        (
            "extra_groups".to_owned(),
            JVal::Array(
                extra
                    .into_iter()
                    .map(|(_, k)| scalar_list_to_jval(&k))
                    .collect(),
            ),
        ),
        (
            "ignored_blank_extra_groups".to_owned(),
            JVal::Array(Vec::new()),
        ),
        (
            "key_type_coercions".to_owned(),
            JVal::Array(
                key_type_coercions
                    .into_iter()
                    .map(|(field, exp_v, act_v)| {
                        JVal::Object(vec![
                            ("field".to_owned(), JVal::Str(field)),
                            ("expected".to_owned(), exp_v.to_jval()),
                            ("actual".to_owned(), act_v.to_jval()),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "case_surrogate_coercions".to_owned(),
            JVal::Array(
                case_surrogate_coercions
                    .into_iter()
                    .map(|(field, surrogate)| {
                        JVal::Object(vec![
                            ("field".to_owned(), JVal::Str(field)),
                            ("surrogate".to_owned(), JVal::Str(surrogate)),
                            ("marker_stripped".to_owned(), JVal::Bool(true)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "value_mismatches".to_owned(),
            JVal::Array(
                mismatches
                    .into_iter()
                    .map(|(_, group, exp_v, act_v)| {
                        JVal::Object(vec![
                            ("group".to_owned(), scalar_list_to_jval(&group)),
                            ("expected".to_owned(), exp_v),
                            ("actual".to_owned(), act_v),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "duplicate_expected_groups".to_owned(),
            JVal::Array(
                duplicate_expected
                    .into_iter()
                    .map(|k| scalar_list_to_jval(&k))
                    .collect(),
            ),
        ),
        (
            "duplicate_actual_groups".to_owned(),
            JVal::Array(
                duplicate_actual
                    .into_iter()
                    .map(|k| scalar_list_to_jval(&k))
                    .collect(),
            ),
        ),
        (
            "malformed_rows".to_owned(),
            JVal::Array(malformed_rows.into_iter().map(JVal::Str).collect()),
        ),
        (
            "ignored_forecast_rows".to_owned(),
            JVal::Int(ignored_forecast_rows.to_string()),
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::normalize_str;
    use crate::run;
    use serde_json::Value;

    fn compare_request(
        expected_val: &str,
        actual_val: &str,
        relative_tol: f64,
        absolute_tol: f64,
    ) -> Value {
        let payload = format!(
            concat!(
                r#"{{"protocol":"{}","visual_id":"v","measure":"Sales","#,
                r#""visual":{{"query":{{"group_by":[{{"kind":"field_ref","name":"Id"}}]}}}},"#,
                r#""expected_result":{{"field:Id":[1],"measure:Sales":[{}]}},"#,
                r#""actual_rows":[{{"[Id]":1,"[value]":{} }}],"#,
                r#""relative_tolerance":{},"absolute_tolerance":{},"#,
                r#""blank_false_group_fields":[],"blank_empty_string_group_fields":[],"case_surrogate_group_fields":{{}}}}"#,
            ),
            crate::PROTOCOL,
            expected_val,
            actual_val,
            relative_tol,
            absolute_tol
        );
        serde_json::from_slice(&run(payload.as_bytes())).unwrap()
    }

    #[test]
    fn malformed_date_prefixes_do_not_underflow_or_panic() {
        for raw in ["-1:2", "/1:2", "-0-01-2020 0:0:0", "00-01-2020 0:0:0"] {
            assert_eq!(normalize_str(raw), raw);
        }
        assert_eq!(normalize_str("1-2-2020 00:00:00"), "1-2-2020");
        assert_eq!(normalize_str("1-2-2020 00:00:00.000"), "2020-02-01");
    }

    #[test]
    fn large_integer_values_respect_exact_and_tolerant_boundaries() {
        let zero_tol_pos = compare_request("9007199254740992", "9007199254740993", 0.0, 0.0);
        assert_eq!(zero_tol_pos["result"]["status"], "mismatch");
        assert_eq!(zero_tol_pos["result"]["checked_values"], 1);

        let zero_tol_neg = compare_request("-9007199254740992", "-9007199254740993", 0.0, 0.0);
        assert_eq!(zero_tol_neg["result"]["status"], "mismatch");

        let zero_tol_int_float =
            compare_request("9007199254740993", "9007199254740992.0", 0.0, 0.0);
        assert_eq!(zero_tol_int_float["result"]["status"], "mismatch");

        let zero_tol_exact_float =
            compare_request("9007199254740992", "9007199254740992.0", 0.0, 0.0);
        assert_eq!(zero_tol_exact_float["result"]["status"], "match");

        let tight_abs = compare_request("9007199254740992", "9007199254740993", 0.0, 0.5);
        assert_eq!(tight_abs["result"]["status"], "mismatch");

        let tight_rel = compare_request("9007199254740992", "9007199254740993", 1e-17, 0.0);
        assert_eq!(tight_rel["result"]["status"], "mismatch");

        let exact_abs = compare_request("9007199254740992", "9007199254740993", 0.0, 1.0);
        assert_eq!(exact_abs["result"]["status"], "match");

        let standard_tol = compare_request("9007199254740992", "9007199254740993", 1e-9, 1e-8);
        assert_eq!(standard_tol["result"]["status"], "match");

        let signed_zero = compare_request("-0.0", "0", 0.0, 0.0);
        assert_eq!(signed_zero["result"]["status"], "match");

        let overflow = compare_request(&"9".repeat(400), "1", 0.0, 0.0);
        assert_eq!(overflow["status"], "rejected");
        assert_eq!(overflow["reason"], "float_overflow");
    }
}
