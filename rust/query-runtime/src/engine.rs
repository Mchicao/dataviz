use crate::protocol::{
    ErrorKind, ExecuteRequest, ExprNode, RuntimeError, SelectItemPayload, SortDirection,
};
use crate::scalar::{
    CanonicalKey, DEFAULT_DECIMAL_PREC, DateTimeKind, DecimalValue, MAX_BIGINT_DIGITS, Scalar,
    add_timedelta_to_date, add_timedelta_to_datetime, bigint_to_f64, bigint_true_div_f64,
    cmp_scalars, eq_scalars, format_python_float, parse_date_diff_operand, parse_iso_datetime,
    parse_wire_date, python_date_fromisoformat,
};
use crate::text::{python_casefold, python_lower, python_strip, python_upper};
use chrono::{Datelike, NaiveDate, Timelike};
use num_bigint::{BigInt, BigUint, Sign};
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ffi::c_long;
use std::time::{Duration, Instant};

struct Budget {
    work_units: usize,
    max_work_units: usize,
    calls: u32,
    deadline: Instant,
}

impl Budget {
    fn new(max_work_units: usize, timeout_ms: u64) -> Self {
        Self {
            work_units: 0,
            max_work_units,
            calls: 0,
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
        }
    }

    fn tick(&mut self, cost: usize) -> Result<(), RuntimeError> {
        self.work_units = self.work_units.saturating_add(cost);
        if self.work_units > self.max_work_units {
            return Err(RuntimeError::resource_limit(
                "query execution exceeded work unit budget",
            ));
        }
        self.calls = self.calls.wrapping_add(1);
        if self.calls.is_multiple_of(1024) && Instant::now() > self.deadline {
            return Err(RuntimeError::resource_limit(
                "query execution exceeded wall-time budget",
            ));
        }
        Ok(())
    }
}

const MAX_EVAL_DEPTH: usize = 128;
const MAX_FLOAT_EXPONENT: i32 = 308;
const WHOLE_FLOATS: f64 = 4_503_599_627_370_496.0;
const MAP_ENTRY_SLACK: usize = 2;

fn depth_error() -> RuntimeError {
    RuntimeError::resource_limit("expression nesting exceeds the evaluation depth budget")
}

fn scalar_heap_bytes(value: &Scalar) -> usize {
    value
        .memory_bytes()
        .saturating_sub(std::mem::size_of::<Scalar>())
}

fn key_heap_bytes(key: &CanonicalKey) -> usize {
    match key {
        CanonicalKey::Int(value) | CanonicalKey::Rational { num: value, .. } => {
            (value.bits() as usize).div_ceil(8)
        }
        CanonicalKey::String(value) => value.len(),
        CanonicalKey::List(items) | CanonicalKey::Tuple(items) => {
            items.iter().map(key_heap_bytes).fold(
                items
                    .len()
                    .saturating_mul(std::mem::size_of::<CanonicalKey>()),
                usize::saturating_add,
            )
        }
        _ => 0,
    }
}

struct Memory {
    used: usize,
    pinned: usize,
    max: usize,
}

impl Memory {
    fn reserve(&mut self, bytes: usize) -> Result<(), RuntimeError> {
        let next = self.used.saturating_add(bytes);
        if next.saturating_add(self.pinned) > self.max {
            return Err(RuntimeError::resource_limit(
                "query execution exceeded memory budget",
            ));
        }
        self.used = next;
        Ok(())
    }

    fn restore(&mut self, mark: usize) {
        self.used = mark;
    }

    fn pin(&mut self, mark: usize) {
        self.pinned = self.pinned.saturating_add(self.used.saturating_sub(mark));
        self.used = mark;
    }

    fn vec<T>(&mut self, capacity: usize) -> Result<Vec<T>, RuntimeError> {
        self.reserve(capacity.saturating_mul(std::mem::size_of::<T>()))?;
        Ok(Vec::with_capacity(capacity))
    }

    fn push<T>(&mut self, items: &mut Vec<T>, item: T) -> Result<(), RuntimeError> {
        if items.len() == items.capacity() {
            let extra = items.capacity().max(4);
            self.reserve(extra.saturating_mul(std::mem::size_of::<T>()))?;
            items.reserve_exact(extra);
        }
        items.push(item);
        Ok(())
    }

    fn hold(&mut self, value: &Scalar) -> Result<(), RuntimeError> {
        self.reserve(scalar_heap_bytes(value))
    }

    fn map_entry<K, V>(&mut self, key_heap: usize) -> Result<(), RuntimeError> {
        self.reserve(
            (std::mem::size_of::<(K, V)>() + std::mem::size_of::<u64>())
                .saturating_mul(MAP_ENTRY_SLACK)
                .saturating_add(key_heap),
        )
    }
}

#[derive(Default)]
struct Buckets<'r> {
    index: HashMap<Vec<CanonicalKey>, usize>,
    rows: Vec<Vec<&'r [Scalar]>>,
}

impl<'r> Buckets<'r> {
    fn insert(
        &mut self,
        mem: &mut Memory,
        key: Vec<CanonicalKey>,
        mark: usize,
        row: &'r [Scalar],
    ) -> Result<(), RuntimeError> {
        match self.index.entry(key) {
            Entry::Occupied(existing) => {
                let index = *existing.get();
                mem.restore(mark);
                mem.push(&mut self.rows[index], row)
            }
            Entry::Vacant(slot) => {
                mem.map_entry::<Vec<CanonicalKey>, usize>(0)?;
                let mut bucket = Vec::new();
                mem.push(&mut bucket, row)?;
                let index = self.rows.len();
                mem.push(&mut self.rows, bucket)?;
                slot.insert(index);
                Ok(())
            }
        }
    }
}

type DimensionKey<'e> = (bool, &'e str, &'e str);

fn lod_dimension_key<'e>(req: &'e ExecuteRequest, expr: &'e ExprNode) -> Option<DimensionKey<'e>> {
    match expr.kind.as_str() {
        "field_ref" => match req.calculated_fields.get(&expr.name) {
            Some(calc) if calc.kind == "set_membership" => {
                Some((true, calc.name.as_str(), calc.entity.as_str()))
            }
            _ => Some((false, expr.name.as_str(), "")),
        },
        "set_membership" => Some((true, expr.name.as_str(), expr.entity.as_str())),
        _ => None,
    }
}

fn unsupported_kind(expr: &ExprNode) -> RuntimeError {
    RuntimeError::unsupported(format!("unsupported expression kind {:?}", expr.kind))
}

fn unknown_metric(expr: &ExprNode) -> RuntimeError {
    RuntimeError::unknown_field(format!("medida desconocida: {:?}", expr.name))
}

enum AggInput {
    Count(usize),
    Values(Vec<Scalar>),
}

fn extreme<'v>(
    values: &'v [Scalar],
    want_less: bool,
    message: &str,
) -> Result<&'v Scalar, RuntimeError> {
    let mut best = &values[0];
    for value in &values[1..] {
        let ord = cmp_scalars(value, best).map_err(|_| RuntimeError::evaluation(message))?;
        if (want_less && ord == Ordering::Less) || (!want_less && ord == Ordering::Greater) {
            best = value;
        }
    }
    Ok(best)
}

fn finish_aggregate(name: &str, input: AggInput) -> Result<Scalar, RuntimeError> {
    let values = match input {
        AggInput::Count(count) => return Ok(Scalar::Int(BigInt::from(count))),
        AggInput::Values(values) => values,
    };
    if values.is_empty() {
        return Ok(Scalar::Null);
    }
    match name {
        "sum" => sum_values(&values),
        "avg" => {
            let total = sum_values(&values)?;
            aggregate_arith("div", &total, &Scalar::Int(BigInt::from(values.len())))
        }
        "min" => extreme(&values, true, "incomparable values in min").cloned(),
        "max" => extreme(&values, false, "incomparable values in max").cloned(),
        "median" => {
            let mut sorted = values;
            let mut sort_err: Option<RuntimeError> = None;
            sorted.sort_by(|a, b| match cmp_scalars(a, b) {
                Ok(ord) => ord,
                Err(_) => {
                    if sort_err.is_none() {
                        sort_err = Some(RuntimeError::evaluation("incomparable values in median"));
                    }
                    Ordering::Equal
                }
            });
            if let Some(err) = sort_err {
                return Err(err);
            }
            let len = sorted.len();
            if len % 2 == 1 {
                Ok(sorted[len / 2].clone())
            } else {
                let mid = len / 2;
                let total = aggregate_arith("add", &sorted[mid - 1], &sorted[mid])?;
                aggregate_arith("div", &total, &Scalar::Int(BigInt::from(2)))
            }
        }
        other => Err(RuntimeError::unsupported(format!(
            "unsupported aggregate {other:?}"
        ))),
    }
}

fn finish_window(name: &str, values: &[Scalar]) -> Result<Scalar, RuntimeError> {
    if values.is_empty() {
        return Ok(Scalar::Null);
    }
    if name == "sum" {
        return sum_values(values);
    }
    extreme(values, name == "min", "incomparable values in window").cloned()
}

fn decimal_error(code: &str) -> RuntimeError {
    match code {
        "unsupported" => {
            RuntimeError::unsupported("decimal operation outside the native exact range")
        }
        "bounds" => RuntimeError::resource_limit("decimal operation exceeds bounds"),
        _ => RuntimeError::evaluation("decimal operation raised"),
    }
}

fn float_result(value: f64) -> Result<Scalar, RuntimeError> {
    if value.is_finite() {
        Ok(Scalar::Float(value))
    } else {
        Err(RuntimeError::unsupported(
            "non-finite float results are not supported natively",
        ))
    }
}

fn integer_operand(s: &Scalar) -> Option<BigInt> {
    match s {
        Scalar::Bool(b) => Some(BigInt::from(u8::from(*b))),
        Scalar::Int(i) => Some(i.clone()),
        _ => None,
    }
}

fn int_to_f64(i: &BigInt) -> Result<f64, RuntimeError> {
    bigint_to_f64(i).map_err(|_| RuntimeError::evaluation("int too large to convert to float"))
}

fn python_numeric_add(left: &Scalar, right: &Scalar) -> Result<Scalar, RuntimeError> {
    match (left, right) {
        (Scalar::Float(a), Scalar::Float(b)) => Ok(Scalar::Float(a + b)),
        (Scalar::Float(a), other) | (other, Scalar::Float(a)) => match integer_operand(other) {
            Some(i) => Ok(Scalar::Float(a + int_to_f64(&i)?)),
            None => Err(RuntimeError::evaluation("unsupported operand types for +")),
        },
        _ => match (integer_operand(left), integer_operand(right)) {
            (Some(a), Some(b)) => {
                let res = a + b;
                check_bigint_len(&res)?;
                Ok(Scalar::Int(res))
            }
            _ => Err(RuntimeError::evaluation("unsupported operand types for +")),
        },
    }
}

fn compensated(hi: f64, lo: f64) -> f64 {
    if lo != 0.0 && lo.is_finite() {
        hi + lo
    } else {
        hi
    }
}

fn python_builtin_sum(values: &[Scalar]) -> Result<Scalar, RuntimeError> {
    let c_long_shift = i64::BITS - c_long::BITS;
    let item_range = (i64::MIN >> c_long_shift)..=(i64::MAX >> c_long_shift);
    let mut items = values.iter();
    let mut small: isize = 0;
    let mut result = loop {
        let Some(item) = items.next() else {
            return Ok(Scalar::Int(BigInt::from(small)));
        };
        let small_item = match item {
            Scalar::Bool(b) => Some(i64::from(*b)),
            Scalar::Int(i) => i.to_i64(),
            _ => None,
        };
        if let Some(b) = small_item
            && item_range.contains(&b)
            && let Some(next) = isize::try_from(b).ok().and_then(|b| small.checked_add(b))
        {
            small = next;
            continue;
        }
        break python_numeric_add(&Scalar::Int(BigInt::from(small)), item)?;
    };
    if let Scalar::Float(start) = result {
        let (mut hi, mut lo) = (start, 0.0f64);
        result = loop {
            let Some(item) = items.next() else {
                return float_result(compensated(hi, lo));
            };
            let x = match item {
                Scalar::Float(x) => *x,
                Scalar::Bool(b) => f64::from(u8::from(*b)),
                Scalar::Int(i) => int_to_f64(i)?,
                other => {
                    break python_numeric_add(&Scalar::Float(compensated(hi, lo)), other)?;
                }
            };
            let t = hi + x;
            if hi.abs() >= x.abs() {
                lo += (hi - t) + x;
            } else {
                lo += (x - t) + hi;
            }
            hi = t;
        };
    }
    for item in items {
        result = python_numeric_add(&result, item)?;
    }
    match result {
        Scalar::Float(f) => float_result(f),
        other => Ok(other),
    }
}

struct Engine<'a> {
    req: &'a ExecuteRequest,
    col_index: HashMap<&'a str, usize>,
    budget: Budget,
    mem: Memory,
    depth: usize,
    active_refs: HashSet<(u8, String)>,
    query_relation: (usize, usize),
    lod_partitions: HashMap<Vec<usize>, LodPartitions>,
    lod_results: HashMap<(usize, Vec<usize>), LodResults>,
    window_results: HashMap<(usize, Vec<usize>), Scalar>,
}

type LodPartitions = HashMap<Vec<CanonicalKey>, Vec<usize>>;
type LodResults = HashMap<Vec<CanonicalKey>, Scalar>;

struct Ctx<'r> {
    rows: &'r [&'r [Scalar]],
    row: Option<&'r [Scalar]>,
    all_rows: &'r [&'r [Scalar]],
    group_by: &'r [&'r ExprNode],
}

fn expression_key(expr: &ExprNode, group_by: &[&ExprNode]) -> (usize, Vec<usize>) {
    let address = |item: &ExprNode| std::ptr::from_ref(item).addr();
    (
        address(expr),
        group_by.iter().map(|item| address(item)).collect(),
    )
}

fn scalar_opt_eq(a: Option<&Scalar>, b: Option<&Scalar>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => eq_scalars(x, y),
        _ => false,
    }
}

fn expr_eq(a: &ExprNode, b: &ExprNode) -> bool {
    a.kind == b.kind
        && a.name == b.name
        && a.entity == b.entity
        && a.op == b.op
        && a.distinct == b.distinct
        && scalar_opt_eq(a.value.as_ref(), b.value.as_ref())
        && a.children.len() == b.children.len()
        && a.children
            .iter()
            .zip(&b.children)
            .all(|(x, y)| expr_eq(x, y))
        && match (&a.lookup_entries, &b.lookup_entries) {
            (None, None) => true,
            (Some(la), Some(lb)) => {
                la.len() == lb.len()
                    && la
                        .iter()
                        .zip(lb)
                        .all(|((k1, v1), (k2, v2))| eq_scalars(k1, k2) && eq_scalars(v1, v2))
            }
            _ => false,
        }
        && match (&a.set_values, &b.set_values) {
            (None, None) => true,
            (Some(sa), Some(sb)) => {
                sa.len() == sb.len() && sa.iter().zip(sb).all(|(x, y)| eq_scalars(x, y))
            }
            _ => false,
        }
}

fn expression_name(expr: &ExprNode) -> String {
    if expr.kind == "field_ref" || expr.kind == "measure_ref" {
        expr.name.clone()
    } else {
        String::new()
    }
}

fn output_name(item: &SelectItemPayload) -> Result<String, RuntimeError> {
    let name = if !item.alias.is_empty() {
        item.alias.clone()
    } else {
        expression_name(&item.expression)
    };
    if name.is_empty() {
        return Err(RuntimeError::unknown_field(
            "cada proyección calculada requiere alias",
        ));
    }
    Ok(name)
}

fn output_names(select: &[SelectItemPayload]) -> Result<Vec<String>, RuntimeError> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(select.len());
    for item in select {
        let base = output_name(item)?;
        let idx = *counts.get(&base).unwrap_or(&0);
        if idx == 0 {
            out.push(base.clone());
        } else {
            out.push(format!("{base}_{idx}"));
        }
        counts.insert(base, idx + 1);
    }
    Ok(out)
}

fn is_supported_func(name: &str) -> bool {
    matches!(
        name,
        "abs"
            | "round"
            | "floor"
            | "ceil"
            | "coalesce"
            | "is_blank"
            | "lower"
            | "upper"
            | "substring"
            | "length"
            | "trim"
            | "year"
            | "month"
            | "day"
            | "quarter"
            | "hour"
            | "minute"
            | "second"
            | "date_add"
            | "date_diff"
            | "parse_date"
            | "parse_datetime"
            | "date_trunc"
            | "cast"
            | "contains"
            | "split"
            | "to_string"
            | "to_integer"
    )
}

fn truncate_date(date: NaiveDate, unit: &str) -> Option<NaiveDate> {
    let since = |days: u32| date.checked_sub_signed(chrono::TimeDelta::days(i64::from(days)));
    match unit {
        "year" => date.with_day(1)?.with_month(1),
        "quarter" => date.with_day(1)?.with_month((date.month() - 1) / 3 * 3 + 1),
        "month" => date.with_day(1),
        "week_sunday" => since(date.weekday().num_days_from_sunday()),
        "week_monday" => since(date.weekday().num_days_from_monday()),
        "day" => Some(date),
        _ => None,
    }
}

fn is_supported_agg(name: &str) -> bool {
    matches!(
        name,
        "sum" | "avg" | "count" | "count_distinct" | "min" | "max" | "median"
    )
}

fn is_supported_unary(op: &str) -> bool {
    matches!(op, "neg" | "not")
}

fn is_supported_binary(op: &str) -> bool {
    matches!(
        op,
        "add"
            | "sub"
            | "mul"
            | "div"
            | "mod"
            | "concat"
            | "eq"
            | "ne"
            | "lt"
            | "le"
            | "gt"
            | "ge"
            | "and"
            | "or"
    )
}

fn is_supported_predicate_op(op: &str) -> bool {
    matches!(
        op,
        "eq" | "ne"
            | "gt"
            | "gte"
            | "lt"
            | "lte"
            | "in"
            | "not_in"
            | "between"
            | "contains"
            | "not_contains"
            | "starts_with"
            | "not_starts_with"
            | "ends_with"
            | "not_ends_with"
            | "is_null"
            | "is_not_null"
    )
}

fn is_text_filter_op(op: &str) -> bool {
    matches!(
        op,
        "contains"
            | "not_contains"
            | "starts_with"
            | "not_starts_with"
            | "ends_with"
            | "not_ends_with"
    )
}

fn casefold_python(raw: &str) -> Result<String, RuntimeError> {
    python_casefold(raw).ok_or_else(|| {
        RuntimeError::unsupported("text casing outside U+0000..U+052F is not supported natively")
    })
}

fn check_bigint_len(v: &BigInt) -> Result<(), RuntimeError> {
    let bits = v.bits();
    let approx_digits = ((bits as usize) * 30103) / 100_000 + 1;
    if approx_digits > MAX_BIGINT_DIGITS && v.magnitude().to_str_radix(10).len() > MAX_BIGINT_DIGITS
    {
        return Err(RuntimeError::resource_limit(
            "integer result exceeds digit limit",
        ));
    }
    Ok(())
}

fn scalar_to_decimal_strict(s: &Scalar) -> Result<DecimalValue, ()> {
    match s {
        Scalar::Decimal(d) => Ok(d.clone()),
        Scalar::Int(i) => DecimalValue::from_bigint(i).map_err(|_| ()),
        Scalar::Bool(b) => {
            DecimalValue::from_bigint(&BigInt::from(if *b { 1 } else { 0 })).map_err(|_| ())
        }
        _ => Err(()),
    }
}

fn python_int_argument(s: &Scalar) -> Result<i64, RuntimeError> {
    let out_of_range =
        || RuntimeError::unsupported("integer argument outside the native i64 range");
    match s {
        Scalar::Bool(b) => Ok(i64::from(*b)),
        Scalar::Int(i) => i.to_i64().ok_or_else(out_of_range),
        Scalar::Float(f) => {
            let truncated = f.trunc();
            if truncated >= -(2f64.powi(63)) && truncated < 2f64.powi(63) {
                Ok(truncated as i64)
            } else {
                Err(out_of_range())
            }
        }
        Scalar::Decimal(d) => {
            if d.exp > 19 && !d.is_zero() {
                return Err(out_of_range());
            }
            let truncated = if d.exp >= 0 {
                let mag = &d.coeff * BigUint::from(10u32).pow(d.exp as u32);
                BigInt::from_biguint(if d.sign { Sign::Minus } else { Sign::Plus }, mag)
            } else {
                let factor = BigUint::from(10u32).pow((-d.exp) as u32);
                let q = &d.coeff / &factor;
                BigInt::from_biguint(if d.sign { Sign::Minus } else { Sign::Plus }, q)
            };
            truncated.to_i64().ok_or_else(out_of_range)
        }
        Scalar::String(raw) => {
            let trimmed = raw.trim_matches([' ', '\t', '\n', '\u{0B}', '\u{0C}', '\r']);
            let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                let magnitude =
                    BigInt::parse_bytes(digits.as_bytes(), 10).ok_or_else(out_of_range)?;
                let value = if trimmed.starts_with('-') {
                    -magnitude
                } else {
                    magnitude
                };
                return value.to_i64().ok_or_else(out_of_range);
            }
            if raw.contains('_') || !raw.is_ascii() {
                Err(RuntimeError::unsupported(
                    "Python integer string syntax is not supported natively",
                ))
            } else {
                Err(RuntimeError::evaluation("invalid literal for int()"))
            }
        }
        _ => Err(RuntimeError::evaluation(
            "int() argument has an unsupported type",
        )),
    }
}

fn pow10_biguint(n: usize) -> BigUint {
    BigUint::from(10u32).pow(n as u32)
}

fn round_bigint_half_even(n: &BigInt, ndigits: i32) -> Result<BigInt, RuntimeError> {
    if ndigits >= 0 {
        return Ok(n.clone());
    }
    let shift = (-ndigits) as usize;
    if shift > MAX_BIGINT_DIGITS {
        return Ok(BigInt::zero());
    }
    let factor = pow10_biguint(shift);
    let mag = n.magnitude();
    let (mut q, rem) = mag.div_rem(&factor);
    let half = BigUint::from(5u32) * pow10_biguint(shift - 1);
    let round_up = match rem.cmp(&half) {
        Ordering::Greater => true,
        Ordering::Equal => q.is_odd(),
        Ordering::Less => false,
    };
    if round_up {
        q += 1u32;
    }
    let scaled = q * &factor;
    Ok(BigInt::from_biguint(
        if n.is_negative() {
            Sign::Minus
        } else {
            Sign::Plus
        },
        scaled,
    ))
}

fn round_f64_half_even(f: f64, ndigits: i32) -> Result<f64, RuntimeError> {
    if !f.is_finite() {
        return Err(RuntimeError::invalid_request("non-finite float"));
    }
    if ndigits < -MAX_FLOAT_EXPONENT {
        return Ok(0.0_f64.copysign(f));
    }
    if ndigits > MAX_FLOAT_EXPONENT {
        return Ok(f);
    }
    let unit: f64 = format!("1e{}", ndigits.unsigned_abs())
        .parse()
        .map_err(|_| RuntimeError::evaluation("rounding unit out of range"))?;
    let scaled = if ndigits < 0 { f / unit } else { f * unit };
    if scaled.abs() >= WHOLE_FLOATS {
        return Ok(f);
    }
    let whole = scaled.round_ties_even();
    let rounded = if ndigits < 0 {
        whole * unit
    } else {
        whole / unit
    };
    if rounded.is_finite() {
        Ok(rounded)
    } else {
        Err(RuntimeError::evaluation(
            "rounded value too large to represent",
        ))
    }
}

fn float_to_floor_ceil_bigint(f: f64, is_ceil: bool) -> Result<BigInt, RuntimeError> {
    if !f.is_finite() {
        return Err(RuntimeError::invalid_request("non-finite float"));
    }
    let bits = f.to_bits();
    let sign = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if exp_bits == 0 && frac == 0 {
        return Ok(BigInt::zero());
    }
    let (mant, e2) = if exp_bits == 0 {
        (frac, -1074i32)
    } else {
        ((1u64 << 52) | frac, exp_bits - 1075)
    };
    let mag = if e2 >= 0 {
        BigUint::from(mant) << (e2 as usize)
    } else {
        let shift = (-e2) as usize;
        let m = BigUint::from(mant);
        let q = &m >> shift;
        let has_frac = !((&q << shift) == m);
        if has_frac && ((is_ceil && !sign) || (!is_ceil && sign)) {
            q + 1u32
        } else {
            q
        }
    };
    if mag.is_zero() {
        return Ok(BigInt::zero());
    }
    let out = BigInt::from_biguint(if sign { Sign::Minus } else { Sign::Plus }, mag);
    check_bigint_len(&out)?;
    Ok(out)
}

fn sum_values(values: &[Scalar]) -> Result<Scalar, RuntimeError> {
    let has_decimal = values.iter().any(|v| matches!(v, Scalar::Decimal(_)));
    let all_dec_or_int = values
        .iter()
        .all(|v| matches!(v, Scalar::Decimal(_) | Scalar::Int(_) | Scalar::Bool(_)));
    if !(has_decimal && all_dec_or_int) {
        return python_builtin_sum(values);
    }
    let to_decimal = |value: &Scalar| {
        scalar_to_decimal_strict(value)
            .map_err(|_| RuntimeError::resource_limit("Decimal integer exceeds the digit budget"))
    };
    let mut bounds: Option<(i32, i32)> = None;
    for value in values {
        let (adjusted, exponent) = match value {
            Scalar::Decimal(decimal) => (decimal.adjusted(), decimal.exp),
            _ => {
                let decimal = to_decimal(value)?;
                (decimal.adjusted(), decimal.exp)
            }
        };
        bounds = Some(match bounds {
            Some((max_adj, min_exp)) => (max_adj.max(adjusted), min_exp.min(exponent)),
            None => (adjusted, exponent),
        });
    }
    let (max_adj, min_exp) = bounds.unwrap_or((0, 0));
    let len_digits = values.len().to_string().len() as i32;
    let precision = max_adj - min_exp + 1 + len_digits;
    if precision > 128 {
        return Err(RuntimeError::unknown_field(
            "Decimal sum exceeds the 128-digit precision budget.",
        ));
    }
    let prec = precision.max(DEFAULT_DECIMAL_PREC as i32) as usize;
    let mut acc = DecimalValue::zero_with_exp(false, 0);
    for value in values {
        acc = match value {
            Scalar::Decimal(decimal) => acc.add_with_prec(decimal, prec),
            _ => acc.add_with_prec(&to_decimal(value)?, prec),
        }
        .map_err(decimal_error)?;
    }
    Ok(Scalar::Decimal(acc))
}

fn float_operand(s: &Scalar) -> Result<Option<f64>, RuntimeError> {
    match s {
        Scalar::Float(f) => Ok(Some(*f)),
        Scalar::Bool(b) => Ok(Some(f64::from(u8::from(*b)))),
        Scalar::Int(i) => int_to_f64(i).map(Some),
        _ => Ok(None),
    }
}

fn bounded_string(value: String, max_cell_bytes: usize) -> Result<Scalar, RuntimeError> {
    if value.len() > max_cell_bytes {
        return Err(RuntimeError::resource_limit(
            "string result exceeds max_cell_bytes",
        ));
    }
    Ok(Scalar::String(value))
}

fn bounded_concat(left: &str, right: &str, max_cell_bytes: usize) -> Result<Scalar, RuntimeError> {
    if left.len().saturating_add(right.len()) > max_cell_bytes {
        return Err(RuntimeError::resource_limit(
            "string result exceeds max_cell_bytes",
        ));
    }
    Ok(Scalar::String(format!("{left}{right}")))
}

fn repeat_string(s: &str, times: &BigInt, max_cell_bytes: usize) -> Result<Scalar, RuntimeError> {
    if !times.is_positive() || s.is_empty() {
        return Ok(Scalar::String(String::new()));
    }
    let count = times
        .to_usize()
        .filter(|n| s.len().saturating_mul(*n) <= max_cell_bytes)
        .ok_or_else(|| RuntimeError::resource_limit("string result exceeds max_cell_bytes"))?;
    Ok(Scalar::String(s.repeat(count)))
}

fn python_arith(
    op: &str,
    left: &Scalar,
    right: &Scalar,
    max_cell_bytes: usize,
) -> Result<Option<Scalar>, RuntimeError> {
    if matches!(left, Scalar::Decimal(_)) || matches!(right, Scalar::Decimal(_)) {
        let (Ok(a), Ok(b)) = (
            scalar_to_decimal_strict(left),
            scalar_to_decimal_strict(right),
        ) else {
            return Ok(None);
        };
        let result = match op {
            "add" => a.add_with_prec(&b, DEFAULT_DECIMAL_PREC),
            "sub" => a.sub_with_prec(&b, DEFAULT_DECIMAL_PREC),
            "mul" => a.mul_with_prec(&b, DEFAULT_DECIMAL_PREC),
            "mod" => a.remainder(&b),
            "div" => a.div_with_prec(&b, DEFAULT_DECIMAL_PREC),
            _ => return Err(RuntimeError::unsupported("unsupported binary op")),
        };
        return result
            .map(|d| Some(Scalar::Decimal(d)))
            .map_err(decimal_error);
    }
    if matches!(left, Scalar::Float(_)) || matches!(right, Scalar::Float(_)) {
        let (Some(a), Some(b)) = (float_operand(left)?, float_operand(right)?) else {
            return Ok(None);
        };
        let out = match op {
            "add" => a + b,
            "sub" => a - b,
            "mul" => a * b,
            "mod" => a % b,
            "div" if b == 0.0 => return Err(RuntimeError::evaluation("float division by zero")),
            "div" => a / b,
            _ => return Err(RuntimeError::unsupported("unsupported binary op")),
        };
        return float_result(out).map(Some);
    }
    if let (Some(a), Some(b)) = (integer_operand(left), integer_operand(right)) {
        let out = match op {
            "add" => a + b,
            "sub" => a - b,
            "mul" => a * b,
            "mod" => a % b,
            "div" => {
                return bigint_true_div_f64(&a, &b)
                    .map(|f| Some(Scalar::Float(f)))
                    .map_err(|_| RuntimeError::evaluation("integer division raised"));
            }
            _ => return Err(RuntimeError::unsupported("unsupported binary op")),
        };
        check_bigint_len(&out)?;
        return Ok(Some(Scalar::Int(out)));
    }
    match (op, left, right) {
        ("add", Scalar::String(a), Scalar::String(b)) => {
            bounded_concat(a, b, max_cell_bytes).map(Some)
        }
        ("mul", Scalar::String(s), other) | ("mul", other, Scalar::String(s)) => {
            match integer_operand(other) {
                Some(times) => repeat_string(s, &times, max_cell_bytes).map(Some),
                None => Ok(None),
            }
        }
        ("sub", Scalar::Date(_), Scalar::Date(_))
        | (
            "sub",
            Scalar::DateTime(DateTimeKind::Naive(_)),
            Scalar::DateTime(DateTimeKind::Naive(_)),
        )
        | (
            "sub",
            Scalar::DateTime(DateTimeKind::Fixed(_)),
            Scalar::DateTime(DateTimeKind::Fixed(_)),
        ) => Err(RuntimeError::unsupported(
            "timedelta results are not supported natively",
        )),
        _ => Ok(None),
    }
}

fn aggregate_arith(op: &str, left: &Scalar, right: &Scalar) -> Result<Scalar, RuntimeError> {
    python_arith(op, left, right, usize::MAX)?
        .ok_or_else(|| RuntimeError::evaluation("unsupported operand types in aggregate"))
}

fn is_numeric_zero(s: &Scalar) -> bool {
    match s {
        Scalar::Bool(b) => !*b,
        Scalar::Int(i) => i.is_zero(),
        Scalar::Float(f) => *f == 0.0,
        Scalar::Decimal(d) => d.is_zero(),
        _ => false,
    }
}

impl<'a> Engine<'a> {
    fn validate_static(&self) -> Result<(), RuntimeError> {
        let output_set: HashSet<String> = if self.req.query.select.is_empty() {
            self.req.columns.iter().cloned().collect()
        } else {
            let mut s = HashSet::new();
            for item in &self.req.query.select {
                s.insert(output_name(item)?);
            }
            s
        };

        let mut seen = HashSet::new();
        for item in &self.req.query.select {
            self.validate_expr(&item.expression, &mut seen, 1)?;
        }
        for pred in &self.req.query.filters {
            if !is_supported_predicate_op(&pred.op) {
                return Err(RuntimeError::unknown_field(format!(
                    "operador no implementado: {:?}",
                    pred.op
                )));
            }
            self.validate_expr(&pred.expression, &mut seen, 1)?;
        }
        for expr in &self.req.query.group_by {
            self.validate_expr(expr, &mut seen, 1)?;
        }
        for key in &self.req.query.sort_by {
            if !(key.expression.kind == "field_ref"
                && key.expression.entity.is_empty()
                && output_set.contains(&key.expression.name))
            {
                self.validate_expr(&key.expression, &mut seen, 1)?;
            }
        }
        Ok(())
    }

    fn validate_expr(
        &self,
        expr: &ExprNode,
        seen: &mut HashSet<(u8, String)>,
        depth: usize,
    ) -> Result<(), RuntimeError> {
        if depth > MAX_EVAL_DEPTH {
            return Err(depth_error());
        }
        if let Some(target) = self.validate_node(expr, seen)? {
            self.validate_expr(target, seen, depth + 1)?;
        }
        for child in &expr.children {
            self.validate_expr(child, seen, depth + 1)?;
        }
        Ok(())
    }

    fn validate_node(
        &self,
        expr: &ExprNode,
        seen: &mut HashSet<(u8, String)>,
    ) -> Result<Option<&'a ExprNode>, RuntimeError> {
        let req: &'a ExecuteRequest = self.req;
        let mut target = None;
        match expr.kind.as_str() {
            "literal" => {}
            "field_ref" => {
                if !expr.entity.is_empty()
                    && expr.entity != self.req.dataset_name
                    && expr.entity != self.req.query.from_datasource
                {
                    return Err(RuntimeError::unknown_field(
                        "Qualified field requires a resolved relationship input.",
                    ));
                }
                if !self.col_index.contains_key(expr.name.as_str())
                    && !self.req.calculated_fields.contains_key(&expr.name)
                {
                    return Err(RuntimeError::unknown_field(format!(
                        "campo {:?} no existe en dataset {:?}",
                        expr.name, self.req.dataset_name
                    )));
                }
                if let Some(calc) = req.calculated_fields.get(&expr.name)
                    && seen.insert((1u8, expr.name.clone()))
                {
                    target = Some(calc);
                }
            }
            "measure_ref" => {
                let Some(metric) = req.metrics.get(&expr.name) else {
                    return Err(RuntimeError::unknown_field(format!(
                        "medida desconocida: {:?}",
                        expr.name
                    )));
                };
                if seen.insert((0u8, expr.name.clone())) {
                    target = Some(&metric.expression);
                }
            }
            "parameter_ref" => {
                if !self.req.parameters.contains_key(&expr.name) {
                    return Err(RuntimeError::unknown_field(format!(
                        "parámetro desconocido: {:?}",
                        expr.name
                    )));
                }
            }
            "lookup_map" => {
                if !self.col_index.contains_key(expr.name.as_str())
                    && !self.req.calculated_fields.contains_key(&expr.name)
                {
                    return Err(RuntimeError::unknown_field(format!(
                        "campo {:?} no existe en dataset {:?}",
                        expr.name, self.req.dataset_name
                    )));
                }
                if expr.lookup_entries.is_none() {
                    return Err(RuntimeError::invalid_request(
                        "lookup_map requires lookup_entries",
                    ));
                }
                if let Some(calc) = req.calculated_fields.get(&expr.name)
                    && seen.insert((1u8, expr.name.clone()))
                {
                    target = Some(calc);
                }
            }
            "set_membership" => {
                if !self.col_index.contains_key(expr.entity.as_str())
                    && !self.req.calculated_fields.contains_key(&expr.entity)
                {
                    return Err(RuntimeError::unknown_field(format!(
                        "campo {:?} no existe en dataset {:?}",
                        expr.entity, self.req.dataset_name
                    )));
                }
                if let Some(calc) = req.calculated_fields.get(&expr.entity)
                    && seen.insert((1u8, expr.entity.clone()))
                {
                    target = Some(calc);
                }
            }
            "unary" => {
                if !is_supported_unary(&expr.op) {
                    return Err(RuntimeError::unsupported(format!(
                        "unsupported unary op {:?}",
                        expr.op
                    )));
                }
                if expr.children.len() != 1 {
                    return Err(RuntimeError::invalid_request(
                        "unary requires exactly one child",
                    ));
                }
            }
            "binary" => {
                if !is_supported_binary(&expr.op) {
                    return Err(RuntimeError::unsupported(format!(
                        "unsupported binary op {:?}",
                        expr.op
                    )));
                }
                if expr.children.len() != 2 {
                    return Err(RuntimeError::invalid_request(
                        "binary requires exactly two children",
                    ));
                }
            }
            "func" => {
                if !is_supported_func(&expr.name) || (expr.name == "round" && expr.op == "away") {
                    return Err(RuntimeError::unsupported(format!(
                        "unsupported scalar function {:?}",
                        expr.name
                    )));
                }
            }
            "agg" => {
                if !is_supported_agg(&expr.name) {
                    return Err(RuntimeError::unsupported(format!(
                        "unsupported aggregate {:?}",
                        expr.name
                    )));
                }
                if !(1..=2).contains(&expr.children.len()) {
                    return Err(RuntimeError::invalid_request(
                        "agg requires one or two children",
                    ));
                }
            }
            "conditional" => {
                if expr.children.len() != 3 {
                    return Err(RuntimeError::invalid_request(
                        "conditional requires three children",
                    ));
                }
            }
            "modify" if !expr.name.is_empty() => return Err(unsupported_kind(expr)),
            "lod" | "modify" => {
                if expr.children.is_empty() {
                    return Err(RuntimeError::invalid_request(format!(
                        "{} requires a body expression",
                        expr.kind
                    )));
                }
            }
            "window" if !expr.op.is_empty() => return Err(unsupported_kind(expr)),
            "window" => {}
            "opaque" | "principal" => {
                return Err(RuntimeError::unsupported(format!(
                    "expression kind {:?} is not supported natively",
                    expr.kind
                )));
            }
            other => {
                return Err(RuntimeError::unsupported(format!(
                    "unknown expression kind {other:?}"
                )));
            }
        }
        Ok(target)
    }

    fn contains_aggregate(
        &self,
        expr: &ExprNode,
        seen_metrics: &mut HashSet<String>,
        depth: usize,
    ) -> Result<bool, RuntimeError> {
        if depth > MAX_EVAL_DEPTH {
            return Err(depth_error());
        }
        if expr.kind == "agg" {
            return Ok(true);
        }
        if expr.kind == "measure_ref"
            && !seen_metrics.contains(&expr.name)
            && let Some(metric) = self.req.metrics.get(&expr.name)
        {
            seen_metrics.insert(expr.name.clone());
            if self.contains_aggregate(&metric.expression, seen_metrics, depth + 1)? {
                return Ok(true);
            }
        }
        for child in &expr.children {
            if self.contains_aggregate(child, seen_metrics, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn contains_row_reference(
        &self,
        expr: &ExprNode,
        seen: &mut HashSet<(u8, String)>,
        depth: usize,
    ) -> Result<bool, RuntimeError> {
        if depth > MAX_EVAL_DEPTH {
            return Err(depth_error());
        }
        if expr.kind == "field_ref" || expr.kind == "lookup_map" {
            return Ok(true);
        }
        if expr.kind == "measure_ref"
            && seen.insert((0u8, expr.name.clone()))
            && let Some(metric) = self.req.metrics.get(&expr.name)
            && self.contains_row_reference(&metric.expression, seen, depth + 1)?
        {
            return Ok(true);
        }
        for child in &expr.children {
            if self.contains_row_reference(child, seen, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn row_key(
        &mut self,
        items: &[&ExprNode],
        row: &[Scalar],
        universe: Option<(&[&[Scalar]], &[&ExprNode])>,
    ) -> Result<Vec<CanonicalKey>, RuntimeError> {
        let single = [row];
        let (all_rows, group_by) = universe.unwrap_or((&single, &[]));
        let ctx = Ctx {
            rows: &single,
            row: Some(row),
            all_rows,
            group_by,
        };
        let mut key = self.mem.vec(items.len())?;
        for item in items {
            let part = self.evaluate(item, &ctx)?.canonical_key();
            self.mem.reserve(key_heap_bytes(&part))?;
            key.push(part);
        }
        Ok(key)
    }

    fn filter_operand<'b>(value: &Scalar, operand: &'b Scalar) -> Option<Cow<'b, Scalar>> {
        if value.is_null() || operand.is_null() {
            return Some(Cow::Borrowed(operand));
        }
        if value.is_bool() != operand.is_bool() {
            return None;
        }
        if matches!(value, Scalar::Decimal(_))
            && let Scalar::Float(f) = operand
        {
            if !f.is_finite() {
                return None;
            }
            let formatted = format_python_float(*f);
            return DecimalValue::parse(&formatted)
                .ok()
                .map(|d| Cow::Owned(Scalar::Decimal(d)));
        }
        if matches!(value, Scalar::Date(_))
            && let Scalar::String(s) = operand
        {
            return python_date_fromisoformat(s).map(|d| Cow::Owned(Scalar::Date(d)));
        }
        if matches!(value, Scalar::DateTime(DateTimeKind::Naive(_)))
            && let Scalar::String(s) = operand
        {
            return python_date_fromisoformat(s)
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(DateTimeKind::Naive)
                .or_else(|| {
                    parse_iso_datetime(s).filter(|moment| matches!(moment, DateTimeKind::Naive(_)))
                })
                .map(|moment| Cow::Owned(Scalar::DateTime(moment)));
        }
        Some(Cow::Borrowed(operand))
    }

    fn zoned_operand(op: &str, operand: &Scalar) -> Result<Scalar, RuntimeError> {
        let moment = match operand {
            Scalar::Null | Scalar::DateTime(DateTimeKind::Fixed(_)) => return Ok(operand.clone()),
            Scalar::String(raw) => parse_iso_datetime(raw)
                .filter(|moment| matches!(moment, DateTimeKind::Fixed(_)))
                .or_else(|| {
                    parse_wire_date(raw)
                        .filter(|_| matches!(op, "gte" | "lt"))
                        .and_then(|day| day.and_hms_opt(0, 0, 0))
                        .map(|start| DateTimeKind::Fixed(start.and_utc().fixed_offset()))
                }),
            _ => None,
        };
        moment.map(Scalar::DateTime).ok_or_else(|| {
            RuntimeError::unsupported("filter value does not fit a timestamp with a time zone")
        })
    }

    fn predicate_ok(
        &mut self,
        pred: &crate::protocol::PredicatePayload,
        row: &[Scalar],
    ) -> Result<bool, RuntimeError> {
        self.budget.tick(1)?;
        let value = self.eval_row_scoped(&pred.expression, row)?;
        let op = pred.op.as_str();
        if op == "is_null" {
            return Ok(value.is_null());
        }
        if op == "is_not_null" {
            return Ok(!value.is_null());
        }
        if is_text_filter_op(op) {
            if value.is_null() {
                return Ok(false);
            }
            let Some(op0) = pred.values.first() else {
                return Err(RuntimeError::invalid_request(
                    "text predicate requires operand",
                ));
            };
            let source = casefold_python(&value.to_python_string().map_err(|_| {
                RuntimeError::unsupported("sequence values are not supported natively")
            })?)?;
            let pattern = casefold_python(&op0.to_python_string().map_err(|_| {
                RuntimeError::unsupported("sequence values are not supported natively")
            })?)?;
            let matches = match op {
                "contains" | "not_contains" => source.contains(&pattern),
                "starts_with" | "not_starts_with" => source.starts_with(&pattern),
                _ => source.ends_with(&pattern),
            };
            return Ok(if op.starts_with("not_") {
                !matches
            } else {
                matches
            });
        }
        let zoned: Vec<Scalar>;
        let operands = if matches!(value, Scalar::DateTime(DateTimeKind::Fixed(_))) {
            zoned = pred
                .values
                .iter()
                .map(|raw| Self::zoned_operand(op, raw))
                .collect::<Result<_, _>>()?;
            &zoned
        } else {
            &pred.values
        };
        match op {
            "eq" => Ok(match operands.first() {
                Some(raw) => matches!(
                    Self::filter_operand(&value, raw),
                    Some(op0) if eq_scalars(&value, op0.as_ref())
                ),
                None => false,
            }),
            "ne" => Ok(match operands.first() {
                Some(raw) => match Self::filter_operand(&value, raw) {
                    Some(op0) => !eq_scalars(&value, op0.as_ref()),
                    None => true,
                },
                None => false,
            }),
            "in" => Ok(operands.iter().any(|raw| {
                matches!(
                    Self::filter_operand(&value, raw),
                    Some(op0) if eq_scalars(&value, op0.as_ref())
                )
            })),
            "not_in" => Ok(!operands.iter().any(|raw| {
                matches!(
                    Self::filter_operand(&value, raw),
                    Some(op0) if eq_scalars(&value, op0.as_ref())
                )
            })),
            _ => {
                if value.is_null() {
                    return Ok(false);
                }
                if op == "between" {
                    let Some(Some(lo)) = operands
                        .first()
                        .map(|raw| Self::filter_operand(&value, raw))
                    else {
                        return Ok(false);
                    };
                    let Some(Some(hi)) =
                        operands.get(1).map(|raw| Self::filter_operand(&value, raw))
                    else {
                        return Ok(false);
                    };
                    if lo.as_ref().is_null() || hi.as_ref().is_null() {
                        return Ok(false);
                    }
                    let c1 = cmp_scalars(lo.as_ref(), &value);
                    let c2 = cmp_scalars(&value, hi.as_ref());
                    return Ok(matches!(
                        (c1, c2),
                        (
                            Ok(Ordering::Less | Ordering::Equal),
                            Ok(Ordering::Less | Ordering::Equal)
                        )
                    ));
                }
                let Some(Some(op0)) = operands
                    .first()
                    .map(|raw| Self::filter_operand(&value, raw))
                else {
                    return Ok(false);
                };
                if op0.as_ref().is_null() {
                    return Ok(false);
                }
                let Ok(ord) = cmp_scalars(&value, op0.as_ref()) else {
                    return Ok(false);
                };
                Ok(match op {
                    "gt" => ord == Ordering::Greater,
                    "gte" => matches!(ord, Ordering::Greater | Ordering::Equal),
                    "lt" => ord == Ordering::Less,
                    "lte" => matches!(ord, Ordering::Less | Ordering::Equal),
                    _ => {
                        return Err(RuntimeError::unknown_field(format!(
                            "operador no implementado: {op:?}"
                        )));
                    }
                })
            }
        }
    }

    fn eval_row_scoped(&mut self, expr: &ExprNode, row: &[Scalar]) -> Result<Scalar, RuntimeError> {
        let rows = [row];
        let ctx = Ctx {
            rows: &rows,
            row: Some(row),
            all_rows: &rows,
            group_by: &[],
        };
        self.evaluate(expr, &ctx)
    }

    fn evaluate(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        self.budget.tick(1)?;
        if self.depth >= MAX_EVAL_DEPTH {
            return Err(depth_error());
        }
        self.depth += 1;
        let mark = self.mem.used;
        let result = self.evaluate_node(expr, ctx);
        self.mem.restore(mark);
        self.depth -= 1;
        result
    }

    fn evaluate_node(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        match expr.kind.as_str() {
            "literal" => Ok(expr.value.clone().unwrap_or(Scalar::Null)),
            "field_ref" => self.field_value(&expr.name, ctx),
            "parameter_ref" => self.parameter_value(expr),
            "measure_ref" => self.measure_value(expr, ctx),
            "agg" => self.evaluate_agg(expr, ctx),
            "conditional" => self.evaluate_conditional(expr, ctx),
            "lod" => self.evaluate_lod(expr, ctx),
            "window" => self.window_value(expr, ctx),
            "lookup_map" => self.evaluate_lookup_map(expr, ctx),
            "set_membership" => self.evaluate_set_membership(expr, ctx),
            "modify" => self.evaluate_modify(expr, ctx),
            "unary" => self.evaluate_unary(expr, ctx),
            "binary" => self.evaluate_binary(expr, ctx),
            "func" => self.evaluate_func(expr, ctx),
            _ => Err(unsupported_kind(expr)),
        }
    }

    fn parameter_value(&self, expr: &ExprNode) -> Result<Scalar, RuntimeError> {
        match self.req.parameters.get(&expr.name) {
            Some(Scalar::List(_) | Scalar::Tuple(_)) => Err(RuntimeError::unsupported(
                "sequence parameters are only supported through set membership",
            )),
            Some(value) => Ok(value.clone()),
            None => Err(RuntimeError::unknown_field("unknown parameter")),
        }
    }

    fn measure_value(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let req = self.req;
        match req.metrics.get(&expr.name) {
            Some(metric) => self.evaluate_reference(0, &expr.name, &metric.expression, ctx),
            None => Err(unknown_metric(expr)),
        }
    }

    fn evaluate_conditional(
        &mut self,
        expr: &ExprNode,
        ctx: &Ctx<'_>,
    ) -> Result<Scalar, RuntimeError> {
        let branch = if self.evaluate(&expr.children[0], ctx)?.to_bool() {
            &expr.children[1]
        } else {
            &expr.children[2]
        };
        self.evaluate(branch, ctx)
    }

    fn evaluate_lookup_map(
        &mut self,
        expr: &ExprNode,
        ctx: &Ctx<'_>,
    ) -> Result<Scalar, RuntimeError> {
        let source = self.field_value(&expr.name, ctx)?;
        let key_str = source
            .to_python_string()
            .map_err(|_| RuntimeError::invalid_request("lookup_map source must be scalar"))?;
        if let Some(entries) = &expr.lookup_entries
            && let Some((_, val)) = entries
                .iter()
                .rev()
                .find(|(k, _)| matches!(k, Scalar::String(s) if s == &key_str))
        {
            return Ok(val.clone());
        }
        Ok(source)
    }

    fn evaluate_set_membership(
        &mut self,
        expr: &ExprNode,
        ctx: &Ctx<'_>,
    ) -> Result<Scalar, RuntimeError> {
        let source = self.field_value(&expr.entity, ctx)?;
        let members = match self.req.parameters.get(&expr.name) {
            Some(Scalar::List(items) | Scalar::Tuple(items)) => items.as_slice(),
            None => &[],
            _ => {
                return Err(RuntimeError::unsupported(
                    "non-sequence set parameters are not supported natively",
                ));
            }
        };
        Ok(Scalar::Bool(
            members.iter().any(|member| eq_scalars(&source, member)),
        ))
    }

    fn evaluate_unary(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let val = self.evaluate(&expr.children[0], ctx)?;
        self.eval_unary(&expr.op, val)
    }

    fn evaluate_binary(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let left = self.evaluate(&expr.children[0], ctx)?;
        self.mem.hold(&left)?;
        let right = self.evaluate(&expr.children[1], ctx)?;
        self.eval_binary(&expr.op, left, right)
    }

    fn evaluate_func(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let mut vals = self.mem.vec(expr.children.len())?;
        for child in &expr.children {
            let value = self.evaluate(child, ctx)?;
            self.mem.hold(&value)?;
            vals.push(value);
        }
        self.eval_func(&expr.name, &expr.op, &vals)
    }

    fn field_value(&mut self, name: &str, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        if let Some(calc) = self.req.calculated_fields.get(name) {
            return self.evaluate_reference(1, name, calc, ctx);
        }
        if let (Some(r), Some(&idx)) = (ctx.row, self.col_index.get(name)) {
            Ok(r.get(idx).cloned().unwrap_or(Scalar::Null))
        } else {
            Ok(Scalar::Null)
        }
    }

    fn evaluate_reference(
        &mut self,
        kind_tag: u8,
        name: &str,
        expr: &ExprNode,
        ctx: &Ctx<'_>,
    ) -> Result<Scalar, RuntimeError> {
        self.mem.map_entry::<(u8, String), ()>(name.len())?;
        let key = (kind_tag, name.to_owned());
        if self.active_refs.contains(&key) {
            let label = if kind_tag == 0 { "metric" } else { "field" };
            return Err(RuntimeError::unknown_field(format!(
                "Cyclic expression reference: {label} {name:?}."
            )));
        }
        self.active_refs.insert(key.clone());
        let res = self.evaluate(expr, ctx);
        self.active_refs.remove(&key);
        res
    }

    fn evaluate_agg(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let filtered = match expr.children.get(1) {
            Some(condition) => Some(self.agg_selection(condition, ctx.rows)?),
            None => None,
        };
        let selected = filtered.as_deref().unwrap_or(ctx.rows);
        let operand = &expr.children[0];
        if operand.kind == "lod" && operand.name == "include" {
            let mark = self.mem.used;
            let retained = self.lod_retained(operand, ctx.group_by)?;
            let values = self.lod_include_values(operand, &retained, selected, ctx.all_rows)?;
            let input = match expr.name.as_str() {
                "count" => AggInput::Count(values.len()),
                "count_distinct" => {
                    let mut distinct: HashSet<CanonicalKey> = HashSet::new();
                    for value in &values {
                        let key = value.canonical_key();
                        if !distinct.contains(&key) {
                            self.mem
                                .map_entry::<CanonicalKey, ()>(key_heap_bytes(&key))?;
                            distinct.insert(key);
                        }
                    }
                    AggInput::Count(distinct.len())
                }
                _ => AggInput::Values(values),
            };
            let result = finish_aggregate(&expr.name, input);
            self.mem.restore(mark);
            return result;
        }
        let input = self.agg_collect(expr, selected)?;
        finish_aggregate(&expr.name, input)
    }

    fn agg_selection<'r>(
        &mut self,
        condition: &ExprNode,
        rows: &[&'r [Scalar]],
    ) -> Result<Vec<&'r [Scalar]>, RuntimeError> {
        let mut kept = Vec::new();
        for &row in rows {
            if self.eval_row_scoped(condition, row)?.to_bool() {
                self.mem.push(&mut kept, row)?;
            }
        }
        Ok(kept)
    }

    fn agg_collect(
        &mut self,
        expr: &ExprNode,
        rows: &[&[Scalar]],
    ) -> Result<AggInput, RuntimeError> {
        let mut count = 0usize;
        let mut distinct: HashMap<CanonicalKey, ()> = HashMap::new();
        let mut values = Vec::new();
        for &row in rows {
            let value = self.eval_row_scoped(&expr.children[0], row)?;
            if value.is_null() {
                continue;
            }
            count += 1;
            match expr.name.as_str() {
                "count" => {}
                "count_distinct" => {
                    let key = value.canonical_key();
                    if let Entry::Vacant(slot) = distinct.entry(key) {
                        self.mem
                            .map_entry::<CanonicalKey, ()>(key_heap_bytes(slot.key()))?;
                        slot.insert(());
                    }
                }
                _ => {
                    self.mem.hold(&value)?;
                    self.mem.push(&mut values, value)?;
                }
            }
        }
        Ok(match expr.name.as_str() {
            "count" => AggInput::Count(count),
            "count_distinct" => AggInput::Count(distinct.len()),
            _ => AggInput::Values(values),
        })
    }

    fn lod_dimension_value(
        &mut self,
        expr: &ExprNode,
        candidate: Option<&[Scalar]>,
        all_rows: &[&[Scalar]],
    ) -> Result<Scalar, RuntimeError> {
        let single;
        let rows: &[&[Scalar]] = match candidate {
            Some(row) => {
                single = [row];
                &single
            }
            None => &[],
        };
        let ctx = Ctx {
            rows,
            row: candidate,
            all_rows,
            group_by: &[],
        };
        self.evaluate(expr, &ctx)
    }

    fn evaluate_lod(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        if expr.children.is_empty() {
            return Err(RuntimeError::invalid_request(
                "lod requires a body expression",
            ));
        }
        let lod_mark = self.mem.used;
        let retained = self.lod_retained(expr, ctx.group_by)?;
        let value = if expr.name == "include" {
            let values = self.lod_include_values(expr, &retained, ctx.rows, ctx.all_rows)?;
            if values.is_empty() {
                Scalar::Null
            } else {
                sum_values(&values)?
            }
        } else {
            self.lod_partition_value(expr, &retained, ctx.row, ctx.all_rows)?
        };
        self.mem.restore(lod_mark);
        Ok(value)
    }

    fn is_query_relation(&self, rows: &[&[Scalar]]) -> bool {
        rows.len() > 1 && self.query_relation == (rows.as_ptr().addr(), rows.len())
    }

    fn lod_partition_value(
        &mut self,
        expr: &ExprNode,
        retained: &[&ExprNode],
        row: Option<&[Scalar]>,
        all_rows: &[&[Scalar]],
    ) -> Result<Scalar, RuntimeError> {
        let body = &expr.children[0];
        let lod_mark = self.mem.used;
        if self.is_query_relation(all_rows) {
            let result_key = expression_key(expr, retained);
            let current = self.lod_partition_key(retained, row, all_rows)?;
            if let Some(cached) = self
                .lod_results
                .get(&result_key)
                .and_then(|entries| entries.get(&current))
                .cloned()
            {
                self.budget.tick(1)?;
                self.mem.restore(lod_mark);
                return Ok(cached);
            }
            let retained_key = result_key.1.clone();
            let selected = self.lod_select_for_key(retained, &retained_key, &current, all_rows)?;
            let lod_ctx = Ctx {
                rows: &selected,
                row: selected.first().copied(),
                all_rows,
                group_by: retained,
            };
            let value = self.evaluate(body, &lod_ctx)?;
            self.mem.restore(lod_mark);
            let entry_mark = self.mem.used;
            self.mem
                .map_entry::<Vec<CanonicalKey>, Scalar>(value.memory_bytes())?;
            for part in &current {
                self.mem.reserve(key_heap_bytes(part))?;
            }
            self.mem.pin(entry_mark);
            self.lod_results
                .entry(result_key)
                .or_default()
                .insert(current, value.clone());
            return Ok(value);
        }
        let selected = self.lod_select(retained, row, all_rows)?;
        let lod_ctx = Ctx {
            rows: &selected,
            row: selected.first().copied(),
            all_rows,
            group_by: retained,
        };
        let value = self.evaluate(body, &lod_ctx)?;
        self.mem.restore(lod_mark);
        Ok(value)
    }

    fn lod_retained<'e>(
        &mut self,
        expr: &'e ExprNode,
        group_by: &[&'e ExprNode],
    ) -> Result<Vec<&'e ExprNode>, RuntimeError> {
        let req = self.req;
        let dimensions = &expr.children[1..];
        let mut dimension_keys = self.mem.vec(dimensions.len())?;
        for dim in dimensions {
            let Some(key) = lod_dimension_key(req, dim) else {
                return Err(RuntimeError::unknown_field(
                    "LOD dimension kind is not supported by the neutral runtime",
                ));
            };
            dimension_keys.push(key);
        }
        self.budget
            .tick(group_by.len().saturating_mul(dimensions.len().max(1)))?;
        let mut retained: Vec<&ExprNode> = self
            .mem
            .vec(group_by.len().saturating_add(dimensions.len()))?;
        match expr.name.as_str() {
            "fixed" => retained.extend(dimensions.iter()),
            "exclude" => retained.extend(group_by.iter().copied().filter(|item| {
                lod_dimension_key(req, item).is_some_and(|key| !dimension_keys.contains(&key))
            })),
            _ => {
                retained.extend(
                    group_by
                        .iter()
                        .copied()
                        .filter(|item| lod_dimension_key(req, item).is_some()),
                );
                let known = retained.len();
                for (dim, key) in dimensions.iter().zip(&dimension_keys) {
                    if !retained[..known]
                        .iter()
                        .any(|item| lod_dimension_key(req, item).as_ref() == Some(key))
                    {
                        retained.push(dim);
                    }
                }
            }
        }
        Ok(retained)
    }

    fn lod_partition_key(
        &mut self,
        retained: &[&ExprNode],
        row: Option<&[Scalar]>,
        all_rows: &[&[Scalar]],
    ) -> Result<Vec<CanonicalKey>, RuntimeError> {
        let mut key = self.mem.vec(retained.len())?;
        for item in retained {
            let part = self
                .lod_dimension_value(item, row, all_rows)?
                .canonical_key();
            self.mem.reserve(key_heap_bytes(&part))?;
            key.push(part);
        }
        Ok(key)
    }

    fn lod_select_for_key<'r>(
        &mut self,
        retained: &[&ExprNode],
        cache_key: &[usize],
        current: &[CanonicalKey],
        all_rows: &[&'r [Scalar]],
    ) -> Result<Vec<&'r [Scalar]>, RuntimeError> {
        if !self.lod_partitions.contains_key(cache_key) {
            let mark = self.mem.used;
            let mut index = LodPartitions::new();
            for (position, &candidate) in all_rows.iter().enumerate() {
                self.budget.tick(1)?;
                let row_mark = self.mem.used;
                let key = self.lod_partition_key(retained, Some(candidate), all_rows)?;
                if let Some(bucket) = index.get_mut(&key) {
                    self.mem.restore(row_mark);
                    self.mem.push(bucket, position)?;
                } else {
                    self.mem.map_entry::<Vec<CanonicalKey>, Vec<usize>>(0)?;
                    let mut bucket = Vec::new();
                    self.mem.push(&mut bucket, position)?;
                    index.insert(key, bucket);
                }
            }
            self.mem.pin(mark);
            self.lod_partitions.insert(cache_key.to_vec(), index);
        }
        let mut selected = Vec::new();
        if let Some(positions) = self
            .lod_partitions
            .get(cache_key)
            .and_then(|index| index.get(current))
        {
            for &position in positions {
                self.mem.push(&mut selected, all_rows[position])?;
            }
        }
        Ok(selected)
    }

    fn lod_select<'r>(
        &mut self,
        retained: &[&ExprNode],
        row: Option<&[Scalar]>,
        all_rows: &[&'r [Scalar]],
    ) -> Result<Vec<&'r [Scalar]>, RuntimeError> {
        let mut current_key = self.mem.vec(retained.len())?;
        for item in retained {
            let value = self.lod_dimension_value(item, row, all_rows)?;
            self.mem.hold(&value)?;
            current_key.push(value);
        }
        let mut selected = Vec::new();
        for &candidate in all_rows {
            self.budget.tick(1)?;
            let mut matched = true;
            for (item, expected) in retained.iter().zip(&current_key) {
                let value = self.lod_dimension_value(item, Some(candidate), all_rows)?;
                matched = matched && eq_scalars(&value, expected);
            }
            if matched {
                self.mem.push(&mut selected, candidate)?;
            }
        }
        Ok(selected)
    }

    fn lod_include_values(
        &mut self,
        expr: &ExprNode,
        retained: &[&ExprNode],
        rows: &[&[Scalar]],
        all_rows: &[&[Scalar]],
    ) -> Result<Vec<Scalar>, RuntimeError> {
        let buckets = self.bucketize(retained, rows, Some(all_rows))?;
        let mut values = Vec::new();
        for bucket in &buckets.rows {
            let value =
                self.lod_partition_value(expr, retained, bucket.first().copied(), all_rows)?;
            if !value.is_null() {
                self.mem.hold(&value)?;
                self.mem.push(&mut values, value)?;
            }
        }
        Ok(values)
    }

    fn bucketize<'r>(
        &mut self,
        items: &[&ExprNode],
        rows: &[&'r [Scalar]],
        universe: Option<&[&[Scalar]]>,
    ) -> Result<Buckets<'r>, RuntimeError> {
        let mut buckets = Buckets::default();
        for &row in rows {
            self.budget.tick(1)?;
            let mark = self.mem.used;
            let key = self.row_key(items, row, universe.map(|all_rows| (all_rows, &[][..])))?;
            buckets.insert(&mut self.mem, key, mark, row)?;
        }
        Ok(buckets)
    }

    fn window_value(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let shared = match expr.name.as_str() {
            "min" | "max" | "sum" => true,
            "size" => !ctx.group_by.is_empty(),
            _ => false,
        };
        if !shared || !self.is_query_relation(ctx.all_rows) {
            return self.evaluate_window(expr, ctx);
        }
        let key = expression_key(expr, ctx.group_by);
        if let Some(value) = self.window_results.get(&key) {
            return Ok(value.clone());
        }
        let mark = self.mem.used;
        let value = self.evaluate_window(expr, ctx)?;
        self.mem.restore(mark);
        self.mem.map_entry::<(usize, Vec<usize>), Scalar>(
            value
                .memory_bytes()
                .saturating_add(std::mem::size_of_val(key.1.as_slice())),
        )?;
        self.mem.pin(mark);
        self.window_results.insert(key, value.clone());
        Ok(value)
    }

    fn evaluate_window(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        match expr.name.as_str() {
            "size" => self.window_size(ctx),
            "lookup" => self.window_lookup(expr, ctx),
            "min" | "max" | "sum" => {
                let Some(window_expression) = expr.children.first() else {
                    return Err(RuntimeError::unknown_field("window requiere una expresión"));
                };
                let values = self.window_values(window_expression, ctx)?;
                finish_window(&expr.name, &values)
            }
            other => Err(RuntimeError::unsupported(format!(
                "unsupported window function {other:?}"
            ))),
        }
    }

    fn window_size(&mut self, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        if ctx.group_by.is_empty() {
            return Ok(Scalar::Int(BigInt::from(ctx.rows.len())));
        }
        let mut seen: HashSet<Vec<CanonicalKey>> = HashSet::new();
        for &candidate in ctx.all_rows {
            self.budget.tick(1)?;
            let mark = self.mem.used;
            let key = self.row_key(ctx.group_by, candidate, None)?;
            if seen.contains(&key) {
                self.mem.restore(mark);
            } else {
                self.mem.map_entry::<Vec<CanonicalKey>, ()>(0)?;
                seen.insert(key);
            }
        }
        Ok(Scalar::Int(BigInt::from(seen.len())))
    }

    fn window_lookup(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let Some(lookup_expression) = expr.children.first() else {
            return Err(RuntimeError::unknown_field("lookup requiere una expresión"));
        };
        if let Some(offset_expr) = expr.children.get(1) {
            let offset_ctx = Ctx {
                rows: ctx.rows,
                row: ctx.row,
                all_rows: ctx.rows,
                group_by: &[],
            };
            let offset = self.evaluate(offset_expr, &offset_ctx)?;
            if !eq_scalars(&offset, &Scalar::Int(BigInt::zero())) {
                return Err(RuntimeError::unknown_field(
                    "lookup sólo admite offset cero en el runtime actual",
                ));
            }
        }
        self.evaluate(lookup_expression, ctx)
    }

    fn window_values(
        &mut self,
        window_expression: &ExprNode,
        ctx: &Ctx<'_>,
    ) -> Result<Vec<Scalar>, RuntimeError> {
        let mut values = Vec::new();
        if ctx.group_by.is_empty() {
            self.push_window_value(window_expression, ctx.all_rows, ctx.all_rows, &mut values)?;
        } else {
            let buckets = self.bucketize(ctx.group_by, ctx.all_rows, None)?;
            for rows in &buckets.rows {
                self.push_window_value(window_expression, rows, ctx.all_rows, &mut values)?;
            }
        }
        Ok(values)
    }

    fn push_window_value(
        &mut self,
        window_expression: &ExprNode,
        rows: &[&[Scalar]],
        all_rows: &[&[Scalar]],
        values: &mut Vec<Scalar>,
    ) -> Result<(), RuntimeError> {
        let win_ctx = Ctx {
            rows,
            row: rows.first().copied(),
            all_rows,
            group_by: &[],
        };
        let value = self.evaluate(window_expression, &win_ctx)?;
        if !value.is_null() {
            self.mem.hold(&value)?;
            self.mem.push(values, value)?;
        }
        Ok(())
    }

    fn evaluate_modify(&mut self, expr: &ExprNode, ctx: &Ctx<'_>) -> Result<Scalar, RuntimeError> {
        let Some(body) = expr.children.first() else {
            return Err(RuntimeError::invalid_request(
                "modify requires a body expression",
            ));
        };
        let filtered = if expr.children.len() > 1 {
            Some(self.modify_selection(&expr.children[1..], ctx.rows)?)
        } else {
            None
        };
        let rows = filtered.as_deref().unwrap_or(ctx.rows);
        let modify_ctx = Ctx {
            rows,
            row: rows.first().copied(),
            all_rows: rows,
            group_by: &[],
        };
        self.evaluate(body, &modify_ctx)
    }

    fn modify_selection<'r>(
        &mut self,
        conditions: &[ExprNode],
        rows: &[&'r [Scalar]],
    ) -> Result<Vec<&'r [Scalar]>, RuntimeError> {
        self.budget.tick(rows.len())?;
        let mut selected = self.mem.vec(rows.len())?;
        selected.extend_from_slice(rows);
        for condition in conditions {
            let mut kept = 0;
            for index in 0..selected.len() {
                self.budget.tick(1)?;
                let row = selected[index];
                if self.eval_row_scoped(condition, row)?.to_bool() {
                    selected[kept] = row;
                    kept += 1;
                }
            }
            selected.truncate(kept);
        }
        Ok(selected)
    }

    fn eval_unary(&self, op: &str, val: Scalar) -> Result<Scalar, RuntimeError> {
        match op {
            "not" => Ok(Scalar::Bool(!val.to_bool())),
            "neg" => match val {
                Scalar::Null => Ok(Scalar::Null),
                Scalar::Bool(b) => Ok(Scalar::Int(-BigInt::from(u8::from(b)))),
                Scalar::Int(i) => Ok(Scalar::Int(-i)),
                Scalar::Float(f) => Ok(Scalar::Float(-f)),
                Scalar::Decimal(d) => d
                    .context_rounded(!d.sign)
                    .map(Scalar::Decimal)
                    .map_err(decimal_error),
                _ => Err(RuntimeError::evaluation("bad operand type for unary -")),
            },
            _ => Err(RuntimeError::unsupported("unsupported unary op")),
        }
    }

    fn eval_binary(&self, op: &str, left: Scalar, right: Scalar) -> Result<Scalar, RuntimeError> {
        match op {
            "and" => return Ok(Scalar::Bool(left.to_bool() && right.to_bool())),
            "or" => return Ok(Scalar::Bool(left.to_bool() || right.to_bool())),
            "eq" => return Ok(Scalar::Bool(eq_scalars(&left, &right))),
            "ne" => return Ok(Scalar::Bool(!eq_scalars(&left, &right))),
            _ => {}
        }
        if left.is_null() || right.is_null() {
            return Ok(Scalar::Null);
        }
        let max_cell_bytes = self.req.limits.max_cell_bytes;
        match op {
            "concat" => {
                let as_text = |s: &Scalar| {
                    s.to_python_string().map_err(|_| {
                        RuntimeError::unsupported("sequence values are not supported natively")
                    })
                };
                bounded_concat(&as_text(&left)?, &as_text(&right)?, max_cell_bytes)
            }
            "gt" | "ge" | "lt" | "le" => {
                let Ok(ord) = cmp_scalars(&left, &right) else {
                    return Ok(Scalar::Null);
                };
                Ok(Scalar::Bool(match op {
                    "gt" => ord == Ordering::Greater,
                    "ge" => matches!(ord, Ordering::Greater | Ordering::Equal),
                    "lt" => ord == Ordering::Less,
                    _ => matches!(ord, Ordering::Less | Ordering::Equal),
                }))
            }
            "div" | "mod" if is_numeric_zero(&right) => Ok(Scalar::Null),
            "add" | "sub" | "mul" | "div" | "mod" => {
                Ok(python_arith(op, &left, &right, max_cell_bytes)?.unwrap_or(Scalar::Null))
            }
            _ => Err(RuntimeError::unsupported("unsupported binary op")),
        }
    }

    fn eval_func(&self, name: &str, op: &str, values: &[Scalar]) -> Result<Scalar, RuntimeError> {
        let first = values.first().unwrap_or(&Scalar::Null);
        match name {
            "abs" => match first {
                Scalar::Null => Ok(Scalar::Null),
                Scalar::Bool(b) => Ok(Scalar::Int(BigInt::from(u8::from(*b)))),
                Scalar::Int(i) => Ok(Scalar::Int(i.abs())),
                Scalar::Float(f) => Ok(Scalar::Float(f.abs())),
                Scalar::Decimal(d) => d
                    .context_rounded(false)
                    .map(Scalar::Decimal)
                    .map_err(decimal_error),
                _ => Err(RuntimeError::evaluation("bad operand type for abs()")),
            },
            "round" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                let ndigits_i64 = if values.len() > 1 {
                    python_int_argument(&values[1])?
                } else {
                    0
                };
                let ndigits = i32::try_from(ndigits_i64).map_err(|_| {
                    RuntimeError::unsupported("round ndigits outside the native i32 range")
                })?;
                match first {
                    Scalar::Bool(_) | Scalar::Int(_) => {
                        let value = integer_operand(first).unwrap_or_default();
                        Ok(Scalar::Int(round_bigint_half_even(&value, ndigits)?))
                    }
                    Scalar::Float(f) => Ok(Scalar::Float(round_f64_half_even(*f, ndigits)?)),
                    Scalar::Decimal(d) => d
                        .round_ndigits(ndigits)
                        .map(Scalar::Decimal)
                        .map_err(decimal_error),
                    _ => Err(RuntimeError::evaluation("type does not define __round__")),
                }
            }
            "floor" | "ceil" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                let is_ceil = name == "ceil";
                match first {
                    Scalar::Bool(b) => Ok(Scalar::Int(BigInt::from(if *b { 1 } else { 0 }))),
                    Scalar::Int(i) => Ok(Scalar::Int(i.clone())),
                    Scalar::Float(f) => Ok(Scalar::Int(float_to_floor_ceil_bigint(*f, is_ceil)?)),
                    Scalar::Decimal(d) => Ok(Scalar::Int(if is_ceil {
                        d.ceil_bigint()
                    } else {
                        d.floor_bigint()
                    })),
                    _ => Err(RuntimeError::evaluation("floor/ceil requires a number")),
                }
            }
            "coalesce" => Ok(values
                .iter()
                .find(|v| !v.is_null())
                .cloned()
                .unwrap_or(Scalar::Null)),
            "is_blank" => Ok(Scalar::Bool(
                first.is_null() || matches!(first, Scalar::String(s) if s.is_empty()),
            )),
            "lower" | "upper" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                let source = first.to_python_string().map_err(|_| {
                    RuntimeError::unsupported("sequence values are not supported natively")
                })?;
                let cased = if name == "lower" {
                    python_lower(&source)
                } else {
                    python_upper(&source)
                };
                let cased = cased.ok_or_else(|| {
                    RuntimeError::unsupported(
                        "text casing outside U+0000..U+052F is not supported natively",
                    )
                })?;
                bounded_string(cased, self.req.limits.max_cell_bytes)
            }
            "trim" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                let source = first.to_python_string().map_err(|_| {
                    RuntimeError::unsupported("sequence values are not supported natively")
                })?;
                Ok(Scalar::String(python_strip(&source).to_owned()))
            }
            "substring" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                if values.len() < 3 {
                    return Err(RuntimeError::invalid_request(
                        "substring requires 3 arguments",
                    ));
                }
                let s = first.to_python_string().map_err(|_| {
                    RuntimeError::unsupported("sequence values are not supported natively")
                })?;
                let raw_start = i128::from(python_int_argument(&values[1])?);
                let raw_len = i128::from(python_int_argument(&values[2])?);
                let raw_end = raw_start + raw_len;
                let char_len = s.chars().count() as i128;
                let norm = |idx: i128| -> usize {
                    let clamped = if idx < 0 {
                        (char_len + idx).max(0)
                    } else {
                        idx.min(char_len)
                    };
                    clamped as usize
                };
                let start = norm(raw_start);
                let end = norm(raw_end);
                if start >= end {
                    return Ok(Scalar::String(String::new()));
                }
                let sub: String = s.chars().skip(start).take(end - start).collect();
                Ok(Scalar::String(sub))
            }
            "length" => match first {
                Scalar::Null => Ok(Scalar::Null),
                Scalar::String(s) => Ok(Scalar::Int(BigInt::from(s.chars().count()))),
                _ => Err(RuntimeError::evaluation("object has no len()")),
            },
            "year" | "month" | "day" | "quarter" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                let (y, m, d) = match first {
                    Scalar::Date(dt) => (dt.year(), dt.month(), dt.day()),
                    Scalar::DateTime(crate::scalar::DateTimeKind::Naive(dt)) => {
                        (dt.year(), dt.month(), dt.day())
                    }
                    Scalar::DateTime(crate::scalar::DateTimeKind::Fixed(dt)) => {
                        (dt.year(), dt.month(), dt.day())
                    }
                    _ => {
                        return Err(RuntimeError::evaluation(
                            "date part requires a date or datetime",
                        ));
                    }
                };
                let val = match name {
                    "year" => y as i64,
                    "month" => m as i64,
                    "day" => d as i64,
                    _ => ((m - 1) / 3 + 1) as i64,
                };
                Ok(Scalar::Int(BigInt::from(val)))
            }
            "hour" | "minute" | "second" => {
                let time = match first {
                    Scalar::Null => return Ok(Scalar::Null),
                    Scalar::DateTime(crate::scalar::DateTimeKind::Naive(dt)) => dt.time(),
                    Scalar::DateTime(crate::scalar::DateTimeKind::Fixed(dt)) => dt.time(),
                    _ => return Err(RuntimeError::evaluation("time part requires a datetime")),
                };
                Ok(Scalar::Int(BigInt::from(match name {
                    "hour" => time.hour(),
                    "minute" => time.minute(),
                    _ => time.second(),
                })))
            }
            "date_add" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                if values.len() < 3 {
                    return Err(RuntimeError::invalid_request(
                        "date_add requires 3 arguments",
                    ));
                }
                let unit = values[1].to_python_string().map_err(|_| {
                    RuntimeError::unsupported("sequence values are not supported natively")
                })?;
                let count = python_int_argument(&values[2])?;
                let date_error = |code: &str| {
                    if code == "invalid" {
                        RuntimeError::evaluation("invalid timedelta unit")
                    } else {
                        RuntimeError::evaluation("date value out of range")
                    }
                };
                match first {
                    Scalar::Date(d) => add_timedelta_to_date(*d, &unit, count)
                        .map(Scalar::Date)
                        .map_err(date_error),
                    Scalar::DateTime(dt) => add_timedelta_to_datetime(dt, &unit, count)
                        .map(Scalar::DateTime)
                        .map_err(date_error),
                    _ => Err(RuntimeError::evaluation(
                        "date_add requires a date or datetime",
                    )),
                }
            }
            "date_diff" => {
                if values.len() < 2 {
                    return Err(RuntimeError::invalid_request(
                        "date_diff requires 2 arguments",
                    ));
                }
                if first.is_null() || values[1].is_null() {
                    return Ok(Scalar::Null);
                }
                let days = match (first, &values[1]) {
                    (Scalar::Date(s), Scalar::Date(e)) => Some((*e - *s).num_days()),
                    (Scalar::DateTime(s), Scalar::DateTime(e)) => s.days_until(e),
                    (Scalar::String(s), Scalar::String(e)) if values.len() == 2 => {
                        parse_date_diff_operand(s)
                            .zip(parse_date_diff_operand(e))
                            .and_then(|(start, end)| start.days_until(&end))
                    }
                    _ => None,
                }
                .ok_or_else(|| {
                    RuntimeError::evaluation("date_diff requires matching date or datetime types")
                })?;
                Ok(Scalar::Int(BigInt::from(days)))
            }
            "parse_date" | "parse_datetime" => {
                let [_, Scalar::String(mode)] = values else {
                    return Err(RuntimeError::invalid_request("date format required"));
                };
                let patterns = dataviz_relative_date::written::patterns(mode);
                if patterns.is_empty() {
                    return Err(RuntimeError::invalid_request("unsupported date format"));
                }
                let parsed = match first {
                    Scalar::String(raw) => {
                        let raw = if mode.starts_with("auto") {
                            raw.trim_matches(' ')
                        } else {
                            raw.as_str()
                        };
                        patterns.iter().find_map(|p| {
                            let input = p.format.replace("%-", "%");
                            let t = if input.contains("%H") {
                                chrono::NaiveDateTime::parse_from_str(raw, &input).ok()?
                            } else {
                                NaiveDate::parse_from_str(raw, &input)
                                    .ok()?
                                    .and_hms_opt(0, 0, 0)?
                            };
                            (((t.year(), t.month()) >= (1900, 3) && t.year() <= 9999)
                                && (mode != "auto"
                                    || p.separator != "/"
                                    || t.day() > 12
                                    || t.day() == t.month())
                                && t.nanosecond() < 1_000_000_000
                                && t.format(p.format).to_string().eq_ignore_ascii_case(raw))
                            .then_some(t)
                        })
                    }
                    Scalar::Date(d) if mode.starts_with("auto") => d.and_hms_opt(0, 0, 0),
                    Scalar::DateTime(DateTimeKind::Naive(t)) if mode.starts_with("auto") => {
                        Some(*t)
                    }
                    Scalar::DateTime(DateTimeKind::Fixed(t)) if mode.starts_with("auto") => {
                        Some(t.naive_local())
                    }
                    _ => None,
                };
                Ok(match parsed {
                    None => Scalar::Null,
                    Some(t) if name == "parse_date" => Scalar::Date(t.date()),
                    Some(t) => Scalar::DateTime(DateTimeKind::Naive(t)),
                })
            }
            "date_trunc" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                let date = match first {
                    Scalar::Date(date) => *date,
                    Scalar::DateTime(DateTimeKind::Naive(moment)) => moment.date(),
                    Scalar::DateTime(DateTimeKind::Fixed(moment)) => moment.naive_local().date(),
                    _ => {
                        return Err(RuntimeError::evaluation(
                            "date_trunc requires a date or datetime",
                        ));
                    }
                };
                let Some(Scalar::String(unit)) = values.get(1) else {
                    return Err(RuntimeError::invalid_request("date_trunc requires a unit"));
                };
                truncate_date(date, unit).map(Scalar::Date).ok_or_else(|| {
                    RuntimeError::invalid_request("date_trunc unit is not supported")
                })
            }
            "cast" => Ok(first.clone()),
            "contains" => {
                if values.len() < 2 {
                    return Err(RuntimeError::invalid_request(
                        "contains requires 2 arguments",
                    ));
                }
                if first.is_null() || values[1].is_null() {
                    return Ok(Scalar::Bool(false));
                }
                let as_text = |s: &Scalar| {
                    s.to_python_string().map_err(|_| {
                        RuntimeError::unsupported("sequence values are not supported natively")
                    })
                };
                let hay = as_text(first)?;
                let needle = as_text(&values[1])?;
                Ok(Scalar::Bool(hay.contains(&needle)))
            }
            "split" => {
                if first.is_null() {
                    return Ok(Scalar::Null);
                }
                if values.len() < 3 {
                    return Err(RuntimeError::invalid_request("split requires 3 arguments"));
                }
                let as_text = |s: &Scalar| {
                    s.to_python_string().map_err(|_| {
                        RuntimeError::unsupported("sequence values are not supported natively")
                    })
                };
                let s = as_text(first)?;
                let sep = as_text(&values[1])?;
                if sep.is_empty() {
                    return Err(RuntimeError::evaluation("empty separator"));
                }
                let idx = python_int_argument(&values[2])?;
                let parts: Vec<&str> = s.split(&sep).collect();
                if idx > 0 && (idx as usize) <= parts.len() {
                    Ok(Scalar::String(parts[(idx as usize) - 1].to_owned()))
                } else {
                    Ok(Scalar::Null)
                }
            }
            "to_integer" => {
                if values.len() != 1 {
                    return Err(RuntimeError::invalid_request(
                        "to_integer requires one argument",
                    ));
                }
                let integer = match first {
                    Scalar::String(raw) => {
                        let number = DecimalValue::parse(raw.trim()).ok();
                        if op == "exact"
                            && number
                                .as_ref()
                                .is_some_and(|n| n.floor_bigint() != n.ceil_bigint())
                        {
                            return Err(RuntimeError::unsupported("text has a fractional part"));
                        }
                        number.and_then(|n| n.round_half_away().to_i64())
                    }
                    _ => python_int_argument(first).ok(),
                };
                Ok(integer.map_or(Scalar::Null, |n| Scalar::Int(n.into())))
            }
            "to_string" => {
                if first.is_null() {
                    Ok(Scalar::Null)
                } else {
                    Ok(Scalar::String(first.to_python_string().map_err(|_| {
                        RuntimeError::unsupported("sequence values are not supported natively")
                    })?))
                }
            }
            other => Err(RuntimeError::unsupported(format!(
                "unsupported scalar function {other:?}"
            ))),
        }
    }
}

pub fn execute_request(
    req: &ExecuteRequest,
) -> Result<(Vec<String>, Vec<Vec<Scalar>>), RuntimeError> {
    let mut col_index = HashMap::with_capacity(req.columns.len());
    for (idx, name) in req.columns.iter().enumerate() {
        col_index.insert(name.as_str(), idx);
    }
    let mut engine = Engine {
        req,
        col_index,
        budget: Budget::new(req.limits.max_work_units, req.limits.timeout_ms),
        mem: Memory {
            used: 0,
            pinned: 0,
            max: req.limits.max_memory_bytes,
        },
        depth: 0,
        active_refs: HashSet::new(),
        query_relation: (0, 0),
        lod_partitions: HashMap::new(),
        lod_results: HashMap::new(),
        window_results: HashMap::new(),
    };
    let input_bytes = req.rows.iter().fold(0usize, |total, row| {
        row.iter().map(Scalar::memory_bytes).fold(
            total.saturating_add(std::mem::size_of::<Vec<Scalar>>()),
            usize::saturating_add,
        )
    });
    engine.mem.reserve(input_bytes)?;
    engine.validate_static()?;

    let mut secured_rows: Vec<&[Scalar]> = Vec::new();
    for row in &req.rows {
        let mut ok = true;
        for pred in &req.query.filters {
            if !engine.predicate_ok(pred, row)? {
                ok = false;
                break;
            }
        }
        if ok {
            engine.mem.push(&mut secured_rows, row.as_slice())?;
        }
    }
    engine.query_relation = (secured_rows.as_ptr().addr(), secured_rows.len());

    let synthesized_select: Vec<SelectItemPayload>;
    let select: &[SelectItemPayload] = if req.query.select.is_empty() {
        synthesized_select = req
            .columns
            .iter()
            .map(|c| SelectItemPayload {
                expression: ExprNode {
                    kind: "field_ref".to_owned(),
                    value: None,
                    lookup_entries: None,
                    set_values: None,
                    name: c.clone(),
                    entity: String::new(),
                    op: String::new(),
                    distinct: false,
                    children: Vec::new(),
                },
                alias: c.clone(),
            })
            .collect();
        &synthesized_select
    } else {
        &req.query.select
    };

    let out_names = output_names(select)?;
    let mut grouped = false;
    for item in select {
        if engine.contains_aggregate(&item.expression, &mut HashSet::new(), 1)? {
            grouped = true;
            break;
        }
    }
    if grouped {
        for item in select {
            if !engine.contains_aggregate(&item.expression, &mut HashSet::new(), 1)?
                && engine.contains_row_reference(&item.expression, &mut HashSet::new(), 1)?
                && !req
                    .query
                    .group_by
                    .iter()
                    .any(|g| expr_eq(&item.expression, g))
            {
                return Err(RuntimeError::unknown_field(
                    "cada proyección no agregada debe pertenecer a group_by",
                ));
            }
        }
    }

    let mut output_rows: Vec<Vec<Scalar>> = Vec::new();
    if grouped || !req.query.group_by.is_empty() {
        let group_by_refs: Vec<&ExprNode> = req.query.group_by.iter().collect();
        let mut buckets = Buckets::default();
        for &row in &secured_rows {
            let mark = engine.mem.used;
            let key = engine.row_key(&group_by_refs, row, Some((&secured_rows, &group_by_refs)))?;
            buckets.insert(&mut engine.mem, key, mark, row)?;
        }
        let groups: Box<dyn Iterator<Item = &[&[Scalar]]>> = if group_by_refs.is_empty() {
            Box::new(std::iter::once(secured_rows.as_slice()))
        } else {
            Box::new(buckets.rows.iter().map(Vec::as_slice))
        };
        for bucket in groups {
            let mut out_row = engine.mem.vec(select.len())?;
            let group_ctx = Ctx {
                rows: bucket,
                row: bucket.first().copied(),
                all_rows: &secured_rows,
                group_by: &group_by_refs,
            };
            for item in select {
                let val = engine.evaluate(&item.expression, &group_ctx)?;
                engine.mem.hold(&val)?;
                out_row.push(val);
            }
            engine.mem.push(&mut output_rows, out_row)?;
        }
    } else {
        for &row in &secured_rows {
            let current = [row];
            let row_ctx = Ctx {
                rows: &current,
                row: Some(row),
                all_rows: &secured_rows,
                group_by: &[],
            };
            let mut out_row = engine.mem.vec(select.len())?;
            for item in select {
                let val = engine.evaluate(&item.expression, &row_ctx)?;
                engine.mem.hold(&val)?;
                out_row.push(val);
            }
            engine.mem.push(&mut output_rows, out_row)?;
        }
    }

    if !req.query.sort_by.is_empty() {
        let col_to_idx: HashMap<&str, usize> = out_names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i))
            .collect();
        for key in req.query.sort_by.iter().rev() {
            let expr_name = expression_name(&key.expression);
            let target_idx = if let Some(alias_idx) = select
                .iter()
                .position(|item| item.expression == key.expression)
            {
                Some(alias_idx)
            } else {
                if expr_name.is_empty() {
                    return Err(RuntimeError::unknown_field(
                        "ordenación fuera de columnas de salida: ''",
                    ));
                }
                let found = col_to_idx.get(expr_name.as_str()).copied();
                if found.is_none() && !output_rows.is_empty() {
                    return Err(RuntimeError::unknown_field(format!(
                        "ordenación fuera de columnas de salida: {expr_name:?}"
                    )));
                }
                found
            };
            if let Some(col_idx) = target_idx {
                let mut sort_err: Option<RuntimeError> = None;
                let desc = key.direction == SortDirection::Desc;
                output_rows.sort_by(|ra, rb| {
                    let va = &ra[col_idx];
                    let vb = &rb[col_idx];
                    let base = match (va.is_null(), vb.is_null()) {
                        (true, true) => Ordering::Equal,
                        (true, false) => Ordering::Greater,
                        (false, true) => Ordering::Less,
                        (false, false) => match cmp_scalars(va, vb) {
                            Ok(ord) => ord,
                            Err(_) => {
                                if sort_err.is_none() {
                                    sort_err = Some(RuntimeError::evaluation(
                                        "incomparable values during sort",
                                    ));
                                }
                                Ordering::Equal
                            }
                        },
                    };
                    if desc { base.reverse() } else { base }
                });
                if let Some(err) = sort_err {
                    return Err(err);
                }
            }
        }
    }

    if let Some(limit) = req.query.limit {
        output_rows.truncate(limit);
    }

    if !output_rows.is_empty() && out_names.is_empty() {
        return Err(RuntimeError {
            kind: ErrorKind::InvalidRequest,
            message: "empty output schema for non-empty rows".to_owned(),
        });
    }

    Ok((out_names, output_rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_round_on_the_decimal_digits_the_reader_sees() {
        for (value, digits, expected) in [
            (2.675, 2, "2.68"),
            (-2.675, 2, "-2.68"),
            (1.15, 1, "1.2"),
            (-1.15, 1, "-1.2"),
            (2.665, 2, "2.66"),
            (0.125, 2, "0.12"),
            (2.5, 0, "2.0"),
            (-3.5, 0, "-4.0"),
            (-0.125, 0, "-0.0"),
            (25.0, -1, "20.0"),
            (-35.0, -1, "-40.0"),
            (1250.5, -2, "1300.0"),
            (4.0e15, 3, "4000000000000000.0"),
            (0.1, 400, "0.1"),
            (-7.0, -400, "-0.0"),
        ] {
            let rounded = round_f64_half_even(value, digits).unwrap();
            assert_eq!(format_python_float(rounded), expected, "{value} {digits}");
        }
        assert!(round_f64_half_even(1.7e308, -308).is_err());
        for (value, digits, expected) in [(250, -2, 200), (-350, -2, -400), (7, 3, 7)] {
            let rounded = round_bigint_half_even(&BigInt::from(value), digits).unwrap();
            assert_eq!(rounded, BigInt::from(expected));
        }
    }
}

#[cfg(test)]
mod remainder_tests {
    use super::*;

    #[test]
    fn remainder_preserves_integer_precision_and_dividend_sign() {
        for (x, y, expected) in [(9007199254740995_i64, -2, 1), (-7, 5, -2), (-7, -5, -2)] {
            let actual = python_arith("mod", &Scalar::Int(x.into()), &Scalar::Int(y.into()), 32);
            assert_eq!(actual.unwrap(), Some(Scalar::Int(expected.into())));
        }
    }
}
