use crate::scalar::{
    MAX_SCALAR_BYTES, Scalar, ScalarTag, TaggedScalar, parse_tagged_scalar, parse_tagged_scalar_cow,
};
use num_bigint::BigInt;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Number, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 1;

pub const HARD_MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const HARD_MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const HARD_MAX_ROWS: usize = 250_000;
pub const HARD_MAX_COLUMNS: usize = 1024;
pub const HARD_MAX_CELLS: usize = 5_000_000;
pub const HARD_MAX_CELL_BYTES: usize = MAX_SCALAR_BYTES;
pub const HARD_MAX_MEMORY_BYTES: usize = 256 * 1024 * 1024;
pub const HARD_MAX_AST_DEPTH: usize = 64;
pub const HARD_MAX_AST_NODES: usize = 4096;
pub const HARD_MAX_WORK_UNITS: usize = 20_000_000;
pub const HARD_MAX_WALL_MS: u64 = 30_000;

pub const DEFAULT_MAX_ROWS: usize = 100_000;
pub const DEFAULT_MAX_COLUMNS: usize = 256;
pub const DEFAULT_MAX_CELLS: usize = 2_000_000;
pub const DEFAULT_MAX_CELL_BYTES: usize = 262_144;
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 128 * 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const DEFAULT_MAX_AST_DEPTH: usize = 64;
pub const DEFAULT_MAX_AST_NODES: usize = 4096;
pub const DEFAULT_MAX_WORK_UNITS: usize = 5_000_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Unsupported,
    UnknownField,
    ResourceLimit,
    InvalidRequest,
    Evaluation,
}

impl ErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::UnknownField => "unknown_field",
            ErrorKind::ResourceLimit => "resource_limit",
            ErrorKind::InvalidRequest => "invalid_request",
            ErrorKind::Evaluation => "evaluation_error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeError {
    pub kind: ErrorKind,
    pub message: String,
}

impl RuntimeError {
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Unsupported,
            message: msg.into(),
        }
    }

    pub fn unknown_field(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::UnknownField,
            message: msg.into(),
        }
    }

    pub fn resource_limit(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::ResourceLimit,
            message: msg.into(),
        }
    }

    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::InvalidRequest,
            message: msg.into(),
        }
    }

    pub fn evaluation(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Evaluation,
            message: msg.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeLimits {
    pub max_rows: usize,
    pub max_columns: usize,
    pub max_cells: usize,
    pub max_cell_bytes: usize,
    pub max_memory_bytes: usize,
    pub max_output_bytes: usize,
    pub max_ast_depth: usize,
    pub max_ast_nodes: usize,
    pub max_work_units: usize,
    pub timeout_ms: u64,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_ROWS,
            max_columns: DEFAULT_MAX_COLUMNS,
            max_cells: DEFAULT_MAX_CELLS,
            max_cell_bytes: DEFAULT_MAX_CELL_BYTES,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_ast_depth: DEFAULT_MAX_AST_DEPTH,
            max_ast_nodes: DEFAULT_MAX_AST_NODES,
            max_work_units: DEFAULT_MAX_WORK_UNITS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExprNode {
    pub kind: String,
    pub value: Option<Scalar>,
    pub lookup_entries: Option<Vec<(Scalar, Scalar)>>,
    pub set_values: Option<Vec<Scalar>>,
    pub name: String,
    pub entity: String,
    pub op: String,
    pub distinct: bool,
    pub children: Vec<ExprNode>,
}

#[derive(Clone, Debug)]
pub struct SelectItemPayload {
    pub expression: ExprNode,
    pub alias: String,
}

#[derive(Clone, Debug)]
pub struct PredicatePayload {
    pub op: String,
    pub expression: ExprNode,
    pub values: Vec<Scalar>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Clone, Debug)]
pub struct SortKeyPayload {
    pub expression: ExprNode,
    pub direction: SortDirection,
}

#[derive(Clone, Debug)]
pub struct QueryPayload {
    pub from_datasource: String,
    pub select: Vec<SelectItemPayload>,
    pub filters: Vec<PredicatePayload>,
    pub group_by: Vec<ExprNode>,
    pub sort_by: Vec<SortKeyPayload>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct MetricDef {
    pub expression: ExprNode,
    pub entity: String,
}

#[derive(Clone, Debug)]
pub struct ExecuteRequest {
    pub dataset_name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Scalar>>,
    pub query: QueryPayload,
    pub calculated_fields: HashMap<String, ExprNode>,
    pub metrics: HashMap<String, MetricDef>,
    pub parameters: HashMap<String, Scalar>,
    pub limits: RuntimeLimits,
}

fn require_object<'a>(val: &'a Value, ctx: &str) -> Result<&'a Map<String, Value>, RuntimeError> {
    val.as_object()
        .ok_or_else(|| RuntimeError::invalid_request(format!("{ctx} must be an object")))
}

fn require_array<'a>(val: &'a Value, ctx: &str) -> Result<&'a Vec<Value>, RuntimeError> {
    val.as_array()
        .ok_or_else(|| RuntimeError::invalid_request(format!("{ctx} must be an array")))
}

fn require_str<'a>(val: &'a Value, ctx: &str) -> Result<&'a str, RuntimeError> {
    val.as_str()
        .ok_or_else(|| RuntimeError::invalid_request(format!("{ctx} must be a string")))
}

fn check_allowed_keys(
    obj: &Map<String, Value>,
    allowed: &[&str],
    ctx: &str,
) -> Result<(), RuntimeError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(RuntimeError::invalid_request(format!(
                "unexpected field {key:?} in {ctx}"
            )));
        }
    }
    Ok(())
}

fn parse_positive_usize(
    obj: &Map<String, Value>,
    key: &str,
    default: usize,
    hard_max: usize,
) -> Result<usize, RuntimeError> {
    let Some(val) = obj.get(key) else {
        return Ok(default);
    };
    let n = val
        .as_u64()
        .ok_or_else(|| RuntimeError::invalid_request(format!("limit {key} must be an integer")))?;
    let n_usize =
        usize::try_from(n).map_err(|_| RuntimeError::resource_limit(format!("{key} overflow")))?;
    if n_usize == 0 || n_usize > hard_max {
        return Err(RuntimeError::resource_limit(format!(
            "limit {key} out of bounds (1..={hard_max})"
        )));
    }
    Ok(n_usize)
}

fn parse_positive_u64(
    obj: &Map<String, Value>,
    key: &str,
    default: u64,
    hard_max: u64,
) -> Result<u64, RuntimeError> {
    let Some(val) = obj.get(key) else {
        return Ok(default);
    };
    let n = val
        .as_u64()
        .ok_or_else(|| RuntimeError::invalid_request(format!("limit {key} must be an integer")))?;
    if n == 0 || n > hard_max {
        return Err(RuntimeError::resource_limit(format!(
            "limit {key} out of bounds (1..={hard_max})"
        )));
    }
    Ok(n)
}

fn parse_limits(val: Option<&Value>) -> Result<RuntimeLimits, RuntimeError> {
    let Some(v) = val else {
        return Ok(RuntimeLimits::default());
    };
    let obj = require_object(v, "limits")?;
    check_allowed_keys(
        obj,
        &[
            "max_rows",
            "max_columns",
            "max_cells",
            "max_cell_bytes",
            "max_memory_bytes",
            "max_output_bytes",
            "max_ast_depth",
            "max_ast_nodes",
            "max_work_units",
            "timeout_ms",
        ],
        "limits",
    )?;
    Ok(RuntimeLimits {
        max_rows: parse_positive_usize(obj, "max_rows", DEFAULT_MAX_ROWS, HARD_MAX_ROWS)?,
        max_columns: parse_positive_usize(
            obj,
            "max_columns",
            DEFAULT_MAX_COLUMNS,
            HARD_MAX_COLUMNS,
        )?,
        max_cells: parse_positive_usize(obj, "max_cells", DEFAULT_MAX_CELLS, HARD_MAX_CELLS)?,
        max_cell_bytes: parse_positive_usize(
            obj,
            "max_cell_bytes",
            DEFAULT_MAX_CELL_BYTES,
            HARD_MAX_CELL_BYTES,
        )?,
        max_memory_bytes: parse_positive_usize(
            obj,
            "max_memory_bytes",
            DEFAULT_MAX_MEMORY_BYTES,
            HARD_MAX_MEMORY_BYTES,
        )?,
        max_output_bytes: parse_positive_usize(
            obj,
            "max_output_bytes",
            DEFAULT_MAX_OUTPUT_BYTES,
            HARD_MAX_OUTPUT_BYTES,
        )?,
        max_ast_depth: parse_positive_usize(
            obj,
            "max_ast_depth",
            DEFAULT_MAX_AST_DEPTH,
            HARD_MAX_AST_DEPTH,
        )?,
        max_ast_nodes: parse_positive_usize(
            obj,
            "max_ast_nodes",
            DEFAULT_MAX_AST_NODES,
            HARD_MAX_AST_NODES,
        )?,
        max_work_units: parse_positive_usize(
            obj,
            "max_work_units",
            DEFAULT_MAX_WORK_UNITS,
            HARD_MAX_WORK_UNITS,
        )?,
        timeout_ms: parse_positive_u64(obj, "timeout_ms", DEFAULT_TIMEOUT_MS, HARD_MAX_WALL_MS)?,
    })
}

struct AstBudget {
    max_depth: usize,
    max_nodes: usize,
    seen_nodes: usize,
}

fn parse_expr_node(
    val: &Value,
    depth: usize,
    budget: &mut AstBudget,
    max_cell_bytes: usize,
) -> Result<ExprNode, RuntimeError> {
    if depth > budget.max_depth {
        return Err(RuntimeError::resource_limit("AST depth exceeds budget"));
    }
    budget.seen_nodes += 1;
    if budget.seen_nodes > budget.max_nodes {
        return Err(RuntimeError::resource_limit(
            "AST node count exceeds budget",
        ));
    }
    let obj = require_object(val, "expression")?;
    check_allowed_keys(
        obj,
        &[
            "kind",
            "value",
            "lookup_entries",
            "set_values",
            "name",
            "entity",
            "op",
            "distinct",
            "children",
        ],
        "expression",
    )?;
    let kind = require_str(
        obj.get("kind")
            .ok_or_else(|| RuntimeError::invalid_request("expression.kind is required"))?,
        "expression.kind",
    )?
    .to_owned();
    let name = match obj.get("name") {
        Some(v) => require_str(v, "expression.name")?.to_owned(),
        None => String::new(),
    };
    let entity = match obj.get("entity") {
        Some(v) => require_str(v, "expression.entity")?.to_owned(),
        None => String::new(),
    };
    let op = match obj.get("op") {
        Some(v) => require_str(v, "expression.op")?.to_owned(),
        None => String::new(),
    };
    let distinct = match obj.get("distinct") {
        Some(v) => v
            .as_bool()
            .ok_or_else(|| RuntimeError::invalid_request("expression.distinct must be bool"))?,
        None => false,
    };
    let value = match obj.get("value") {
        Some(v) if !v.is_null() => Some(parse_tagged_scalar(v, max_cell_bytes, false).map_err(
            |code| {
                if code == "bounds" {
                    RuntimeError::resource_limit("literal value exceeds bounds")
                } else {
                    RuntimeError::invalid_request("invalid literal value")
                }
            },
        )?),
        _ => None,
    };
    let lookup_entries = match obj.get("lookup_entries") {
        Some(v) if !v.is_null() => {
            let arr = require_array(v, "expression.lookup_entries")?;
            if arr.len() > budget.max_nodes {
                return Err(RuntimeError::resource_limit(
                    "lookup_entries exceeds budget",
                ));
            }
            let mut entries = Vec::with_capacity(arr.len());
            for item in arr {
                let pair = require_array(item, "lookup_entry")?;
                if pair.len() != 2 {
                    return Err(RuntimeError::invalid_request(
                        "lookup_entry must be a 2-element array",
                    ));
                }
                let k = parse_tagged_scalar(&pair[0], max_cell_bytes, false)
                    .map_err(|_| RuntimeError::invalid_request("invalid lookup key"))?;
                let val_s = parse_tagged_scalar(&pair[1], max_cell_bytes, false)
                    .map_err(|_| RuntimeError::invalid_request("invalid lookup value"))?;
                entries.push((k, val_s));
            }
            Some(entries)
        }
        _ => None,
    };
    let set_values = match obj.get("set_values") {
        Some(v) if !v.is_null() => {
            let arr = require_array(v, "expression.set_values")?;
            if arr.len() > 4096 {
                return Err(RuntimeError::resource_limit("set_values exceeds budget"));
            }
            let mut vals = Vec::with_capacity(arr.len());
            for item in arr {
                vals.push(
                    parse_tagged_scalar(item, max_cell_bytes, false)
                        .map_err(|_| RuntimeError::invalid_request("invalid set_values item"))?,
                );
            }
            Some(vals)
        }
        _ => None,
    };
    let children_val = match obj.get("children") {
        Some(v) => require_array(v, "expression.children")?,
        None => &Vec::new(),
    };
    let mut children = Vec::with_capacity(children_val.len());
    for child in children_val {
        children.push(parse_expr_node(child, depth + 1, budget, max_cell_bytes)?);
    }
    Ok(ExprNode {
        kind,
        value,
        lookup_entries,
        set_values,
        name,
        entity,
        op,
        distinct,
        children,
    })
}

struct StrictJsonSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for StrictJsonSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        if self.depth > 160 {
            return Err(de::Error::custom("JSON nesting depth exceeds limit"));
        }
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StrictJsonSeed {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("non-finite float in JSON"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictJsonSeed {
            depth: self.depth + 1,
        })? {
            out.push(elem);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A>(self, mut access: A) -> Result<Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut map = Map::new();
        while let Some(key) = access.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate JSON key {key:?}")));
            }
            let val = access.next_value_seed(StrictJsonSeed {
                depth: self.depth + 1,
            })?;
            map.insert(key, val);
        }
        Ok(Value::Object(map))
    }
}

type Failure = RefCell<Option<RuntimeError>>;
type ParsedRoot = (Map<String, Value>, Option<Vec<Vec<Scalar>>>);

fn reject<E: de::Error>(failure: &Failure, err: RuntimeError) -> E {
    *failure.borrow_mut() = Some(err);
    E::custom("request rejected")
}

fn cell_error(code: &str) -> RuntimeError {
    if code == "bounds" {
        RuntimeError::resource_limit("cell scalar exceeds bounds")
    } else {
        RuntimeError::invalid_request("invalid cell scalar")
    }
}

const ROW_OVERHEAD_BYTES: usize = std::mem::size_of::<Vec<Scalar>>();

struct RowSeed<'a> {
    columns: usize,
    limits: &'a RuntimeLimits,
    compact: bool,
    memory: &'a mut usize,
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for RowSeed<'_> {
    type Value = Vec<Scalar>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

enum ScalarFieldKey {
    Type,
    Value,
}

struct ScalarKeySeed<'a> {
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for ScalarKeySeed<'_> {
    type Value = ScalarFieldKey;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for ScalarKeySeed<'_> {
    type Value = ScalarFieldKey;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a tagged scalar field name")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        match v {
            "type" => Ok(ScalarFieldKey::Type),
            "value" => Ok(ScalarFieldKey::Value),
            _ => Err(reject(self.failure, cell_error("invalid"))),
        }
    }
}

struct ScalarTagSeed<'a> {
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for ScalarTagSeed<'_> {
    type Value = ScalarTag;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for ScalarTagSeed<'_> {
    type Value = ScalarTag;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a scalar type tag")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(ScalarTag::from_tag(v))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Err(reject(self.failure, cell_error("invalid")))
    }
}

enum RawCellValue<'de> {
    Bool(bool),
    Str(Cow<'de, str>),
}

struct RawCellValueSeed<'a> {
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for RawCellValueSeed<'_> {
    type Value = RawCellValue<'de>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for RawCellValueSeed<'_> {
    type Value = RawCellValue<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bool or string scalar value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(RawCellValue::Bool(v))
    }

    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(RawCellValue::Str(Cow::Borrowed(v)))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(RawCellValue::Str(Cow::Owned(v.to_owned())))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(RawCellValue::Str(Cow::Owned(v)))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Err(reject(self.failure, cell_error("invalid")))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Err(reject(self.failure, cell_error("invalid")))
    }
}

struct ScalarCellSeed<'a> {
    max_cell_bytes: usize,
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for ScalarCellSeed<'_> {
    type Value = Scalar;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ScalarCellSeed<'_> {
    type Value = Scalar;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a tagged scalar object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut kind: Option<ScalarTag> = None;
        let mut raw_value: Option<RawCellValue<'de>> = None;
        while let Some(key) = access.next_key_seed(ScalarKeySeed {
            failure: self.failure,
        })? {
            match key {
                ScalarFieldKey::Type => {
                    if kind.is_some() {
                        return Err(reject(
                            self.failure,
                            RuntimeError::invalid_request("duplicate JSON key"),
                        ));
                    }
                    kind = Some(access.next_value_seed(ScalarTagSeed {
                        failure: self.failure,
                    })?);
                }
                ScalarFieldKey::Value => {
                    if raw_value.is_some() {
                        return Err(reject(
                            self.failure,
                            RuntimeError::invalid_request("duplicate JSON key"),
                        ));
                    }
                    raw_value = Some(access.next_value_seed(RawCellValueSeed {
                        failure: self.failure,
                    })?);
                }
            }
        }
        let Some(tag) = kind else {
            return Err(reject(self.failure, cell_error("invalid")));
        };
        match (tag, raw_value) {
            (ScalarTag::Null, None) => Ok(Scalar::Null),
            (ScalarTag::Bool, Some(RawCellValue::Bool(b))) => Ok(Scalar::Bool(b)),
            (ScalarTag::Null | ScalarTag::Bool, _) => {
                Err(reject(self.failure, cell_error("invalid")))
            }
            (other, Some(RawCellValue::Str(raw))) => {
                parse_tagged_scalar_cow(other, raw, self.max_cell_bytes)
                    .map_err(|code| reject(self.failure, cell_error(code)))
            }
            _ => Err(reject(self.failure, cell_error("invalid"))),
        }
    }
}

struct CompactCellSeed<'a> {
    max_cell_bytes: usize,
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for CompactCellSeed<'_> {
    type Value = Scalar;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for CompactCellSeed<'_> {
    type Value = Scalar;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a compact scalar or tagged scalar object")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Scalar::Null)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Scalar::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Scalar::Int(BigInt::from(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Scalar::Int(BigInt::from(v)))
    }

    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        if v.len() > self.max_cell_bytes {
            return Err(reject(self.failure, cell_error("bounds")));
        }
        Ok(Scalar::String(v.to_owned()))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        if v.len() > self.max_cell_bytes {
            return Err(reject(self.failure, cell_error("bounds")));
        }
        Ok(Scalar::String(v.to_owned()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        if v.len() > self.max_cell_bytes {
            return Err(reject(self.failure, cell_error("bounds")));
        }
        Ok(Scalar::String(v))
    }

    fn visit_map<A: MapAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
        ScalarCellSeed {
            max_cell_bytes: self.max_cell_bytes,
            failure: self.failure,
        }
        .visit_map(access)
    }
}

impl<'de> Visitor<'de> for RowSeed<'_> {
    type Value = Vec<Scalar>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a row array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut row = Vec::with_capacity(self.columns);
        loop {
            let next = if self.compact {
                seq.next_element_seed(CompactCellSeed {
                    max_cell_bytes: self.limits.max_cell_bytes,
                    failure: self.failure,
                })?
            } else {
                seq.next_element_seed(ScalarCellSeed {
                    max_cell_bytes: self.limits.max_cell_bytes,
                    failure: self.failure,
                })?
            };
            let Some(scalar) = next else {
                break;
            };
            if row.len() == self.columns {
                return Err(reject(
                    self.failure,
                    RuntimeError::invalid_request("row length does not match column count"),
                ));
            }
            *self.memory = self.memory.saturating_add(scalar.memory_bytes());
            if *self.memory > self.limits.max_memory_bytes {
                return Err(reject(
                    self.failure,
                    RuntimeError::resource_limit("input rows exceed memory budget"),
                ));
            }
            row.push(scalar);
        }
        if row.len() != self.columns {
            return Err(reject(
                self.failure,
                RuntimeError::invalid_request("row length does not match column count"),
            ));
        }
        Ok(row)
    }
}

struct RowsSeed<'a> {
    columns: usize,
    limits: &'a RuntimeLimits,
    compact: bool,
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for RowsSeed<'_> {
    type Value = Vec<Vec<Scalar>>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for RowsSeed<'_> {
    type Value = Vec<Vec<Scalar>>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of rows")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut rows = Vec::new();
        let mut memory = 0usize;
        loop {
            if rows.len() == self.limits.max_rows {
                if seq.next_element::<de::IgnoredAny>()?.is_some() {
                    return Err(reject(
                        self.failure,
                        RuntimeError::resource_limit("row count exceeds max_rows"),
                    ));
                }
                return Ok(rows);
            }
            if (rows.len() + 1).saturating_mul(self.columns) > self.limits.max_cells {
                if seq.next_element::<de::IgnoredAny>()?.is_some() {
                    return Err(reject(
                        self.failure,
                        RuntimeError::resource_limit("cell count exceeds max_cells"),
                    ));
                }
                return Ok(rows);
            }
            memory = memory.saturating_add(ROW_OVERHEAD_BYTES);
            let seed = RowSeed {
                columns: self.columns,
                limits: self.limits,
                compact: self.compact,
                memory: &mut memory,
                failure: self.failure,
            };
            match seq.next_element_seed(seed)? {
                Some(row) => rows.push(row),
                None => return Ok(rows),
            }
        }
    }
}

struct RootSeed<'a> {
    failure: &'a Failure,
}

impl<'de> DeserializeSeed<'de> for RootSeed<'_> {
    type Value = ParsedRoot;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for RootSeed<'_> {
    type Value = ParsedRoot;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a request object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut map = Map::new();
        let mut rows = None;
        while let Some(key) = access.next_key::<String>()? {
            if map.contains_key(&key) || (key == "rows" && rows.is_some()) {
                return Err(reject(
                    self.failure,
                    RuntimeError::invalid_request("duplicate JSON key"),
                ));
            }
            if rows.is_some() && (key == "limits" || key == "columns" || key == "row_format") {
                return Err(reject(
                    self.failure,
                    RuntimeError::invalid_request(
                        "columns, limits and row_format must precede rows",
                    ),
                ));
            }
            if key != "rows" {
                let value = access.next_value_seed(StrictJsonSeed { depth: 1 })?;
                map.insert(key, value);
                continue;
            }
            let limits =
                parse_limits(map.get("limits")).map_err(|err| reject(self.failure, err))?;
            let columns = match map.get("columns").and_then(Value::as_array) {
                Some(columns) if columns.len() <= limits.max_columns => columns.len(),
                Some(_) => {
                    return Err(reject(
                        self.failure,
                        RuntimeError::resource_limit("column count exceeds max_columns"),
                    ));
                }
                None => {
                    return Err(reject(
                        self.failure,
                        RuntimeError::invalid_request("columns must precede rows"),
                    ));
                }
            };
            let compact = match map.get("row_format") {
                None => false,
                Some(Value::String(s)) if s == "tagged" => false,
                Some(Value::String(s)) if s == "compact" => true,
                Some(_) => {
                    return Err(reject(
                        self.failure,
                        RuntimeError::invalid_request("invalid row_format"),
                    ));
                }
            };
            rows = Some(access.next_value_seed(RowsSeed {
                columns,
                limits: &limits,
                compact,
                failure: self.failure,
            })?);
        }
        Ok((map, rows))
    }
}

fn parse_root(raw: &[u8]) -> Result<ParsedRoot, RuntimeError> {
    let failure = Failure::default();
    let mut de = serde_json::Deserializer::from_slice(raw);
    let parsed = RootSeed { failure: &failure }
        .deserialize(&mut de)
        .and_then(|root| {
            de.end()?;
            Ok(root)
        });
    match (parsed, failure.into_inner()) {
        (_, Some(err)) => Err(err),
        (Ok(root), None) => Ok(root),
        (Err(_), None) => Err(RuntimeError::invalid_request("malformed JSON request")),
    }
}

pub fn parse_request(raw: &[u8]) -> Result<ExecuteRequest, RuntimeError> {
    if raw.len() > HARD_MAX_INPUT_BYTES {
        return Err(RuntimeError::resource_limit(
            "request exceeds hard input byte limit",
        ));
    }
    let (root_map, parsed_rows) = parse_root(raw)?;
    let root = &root_map;
    check_allowed_keys(
        root,
        &[
            "protocol",
            "op",
            "dataset_name",
            "columns",
            "row_format",
            "rows",
            "query",
            "calculated_fields",
            "metrics",
            "parameters",
            "limits",
        ],
        "request",
    )?;
    let proto = root
        .get("protocol")
        .and_then(Value::as_u64)
        .ok_or_else(|| RuntimeError::invalid_request("protocol version is required"))?;
    if proto != u64::from(PROTOCOL_VERSION) {
        return Err(RuntimeError::invalid_request(format!(
            "unsupported protocol version {proto}"
        )));
    }
    let op = require_str(
        root.get("op")
            .ok_or_else(|| RuntimeError::invalid_request("op is required"))?,
        "op",
    )?;
    if op != "execute_query" {
        return Err(RuntimeError::unsupported(format!("unsupported op {op:?}")));
    }
    let limits = parse_limits(root.get("limits"))?;
    let dataset_name = require_str(
        root.get("dataset_name")
            .ok_or_else(|| RuntimeError::invalid_request("dataset_name is required"))?,
        "dataset_name",
    )?;
    if dataset_name.is_empty() || dataset_name.len() > 1024 {
        return Err(RuntimeError::invalid_request("invalid dataset_name"));
    }

    let cols_arr = require_array(
        root.get("columns")
            .ok_or_else(|| RuntimeError::invalid_request("columns is required"))?,
        "columns",
    )?;
    if cols_arr.len() > limits.max_columns {
        return Err(RuntimeError::resource_limit(
            "column count exceeds max_columns",
        ));
    }
    let mut columns = Vec::with_capacity(cols_arr.len());
    let mut col_set = HashSet::with_capacity(cols_arr.len());
    for col_val in cols_arr {
        let name = require_str(col_val, "column name")?;
        if name.len() > 1024 {
            return Err(RuntimeError::resource_limit(
                "column name exceeds max length",
            ));
        }
        if !col_set.insert(name) {
            return Err(RuntimeError::invalid_request(format!(
                "duplicate column {name:?}"
            )));
        }
        columns.push(name.to_owned());
    }

    let rows = parsed_rows.ok_or_else(|| RuntimeError::invalid_request("rows is required"))?;

    let mut ast_budget = AstBudget {
        max_depth: limits.max_ast_depth,
        max_nodes: limits.max_ast_nodes,
        seen_nodes: 0,
    };

    let query_obj = require_object(
        root.get("query")
            .ok_or_else(|| RuntimeError::invalid_request("query is required"))?,
        "query",
    )?;
    check_allowed_keys(
        query_obj,
        &[
            "from_datasource",
            "select",
            "filters",
            "group_by",
            "sort_by",
            "limit",
        ],
        "query",
    )?;
    let from_datasource = require_str(
        query_obj
            .get("from_datasource")
            .ok_or_else(|| RuntimeError::invalid_request("query.from_datasource is required"))?,
        "query.from_datasource",
    )?;
    if from_datasource.is_empty() || from_datasource.len() > 1024 {
        return Err(RuntimeError::invalid_request(
            "invalid query.from_datasource",
        ));
    }

    let select_arr = match query_obj.get("select") {
        Some(v) => require_array(v, "query.select")?,
        None => &Vec::new(),
    };
    if select_arr.len() > limits.max_columns {
        return Err(RuntimeError::resource_limit(
            "select count exceeds max_columns",
        ));
    }
    let mut select = Vec::with_capacity(select_arr.len());
    for item_val in select_arr {
        let item_obj = require_object(item_val, "select_item")?;
        check_allowed_keys(item_obj, &["expression", "alias"], "select_item")?;
        let expr_val = item_obj
            .get("expression")
            .ok_or_else(|| RuntimeError::invalid_request("select_item.expression is required"))?;
        let expression = parse_expr_node(expr_val, 1, &mut ast_budget, limits.max_cell_bytes)?;
        let alias = match item_obj.get("alias") {
            Some(v) => require_str(v, "select_item.alias")?.to_owned(),
            None => String::new(),
        };
        select.push(SelectItemPayload { expression, alias });
    }

    let filters_arr = match query_obj.get("filters") {
        Some(v) => require_array(v, "query.filters")?,
        None => &Vec::new(),
    };
    if filters_arr.len() > 512 {
        return Err(RuntimeError::resource_limit("too many filters"));
    }
    let mut filters = Vec::with_capacity(filters_arr.len());
    for pred_val in filters_arr {
        let pred_obj = require_object(pred_val, "predicate")?;
        check_allowed_keys(pred_obj, &["op", "expression", "values"], "predicate")?;
        let pop = require_str(
            pred_obj
                .get("op")
                .ok_or_else(|| RuntimeError::invalid_request("predicate.op is required"))?,
            "predicate.op",
        )?
        .to_owned();
        let expr_val = pred_obj
            .get("expression")
            .ok_or_else(|| RuntimeError::invalid_request("predicate.expression is required"))?;
        let expression = parse_expr_node(expr_val, 1, &mut ast_budget, limits.max_cell_bytes)?;
        let vals_arr = match pred_obj.get("values") {
            Some(v) => require_array(v, "predicate.values")?,
            None => &Vec::new(),
        };
        if vals_arr.len() > 4096 {
            return Err(RuntimeError::resource_limit(
                "predicate.values exceeds budget",
            ));
        }
        let mut values = Vec::with_capacity(vals_arr.len());
        for v in vals_arr {
            values.push(
                parse_tagged_scalar(v, limits.max_cell_bytes, false)
                    .map_err(|_| RuntimeError::invalid_request("invalid predicate value"))?,
            );
        }
        filters.push(PredicatePayload {
            op: pop,
            expression,
            values,
        });
    }

    let group_arr = match query_obj.get("group_by") {
        Some(v) => require_array(v, "query.group_by")?,
        None => &Vec::new(),
    };
    if group_arr.len() > limits.max_columns {
        return Err(RuntimeError::resource_limit("group_by exceeds max_columns"));
    }
    let mut group_by = Vec::with_capacity(group_arr.len());
    for expr_val in group_arr {
        group_by.push(parse_expr_node(
            expr_val,
            1,
            &mut ast_budget,
            limits.max_cell_bytes,
        )?);
    }

    let sort_arr = match query_obj.get("sort_by") {
        Some(v) => require_array(v, "query.sort_by")?,
        None => &Vec::new(),
    };
    if sort_arr.len() > limits.max_columns {
        return Err(RuntimeError::resource_limit("sort_by exceeds max_columns"));
    }
    let mut sort_by = Vec::with_capacity(sort_arr.len());
    for sk_val in sort_arr {
        let sk_obj = require_object(sk_val, "sort_key")?;
        check_allowed_keys(sk_obj, &["expression", "direction"], "sort_key")?;
        let expr_val = sk_obj
            .get("expression")
            .ok_or_else(|| RuntimeError::invalid_request("sort_key.expression is required"))?;
        let expression = parse_expr_node(expr_val, 1, &mut ast_budget, limits.max_cell_bytes)?;
        let dir_str = match sk_obj.get("direction") {
            Some(v) => require_str(v, "sort_key.direction")?,
            None => "asc",
        };
        let direction = match dir_str {
            "asc" => SortDirection::Asc,
            "desc" => SortDirection::Desc,
            _ => {
                return Err(RuntimeError::invalid_request(format!(
                    "invalid sort direction {dir_str:?}"
                )));
            }
        };
        sort_by.push(SortKeyPayload {
            expression,
            direction,
        });
    }

    let limit = match query_obj.get("limit") {
        Some(v) if !v.is_null() => {
            let n = v.as_u64().ok_or_else(|| {
                RuntimeError::invalid_request("query.limit must be a non-negative integer")
            })?;
            Some(
                usize::try_from(n)
                    .map_err(|_| RuntimeError::resource_limit("query.limit overflow"))?,
            )
        }
        _ => None,
    };

    let mut calculated_fields = HashMap::new();
    if let Some(cf_val) = root.get("calculated_fields") {
        let cf_obj = require_object(cf_val, "calculated_fields")?;
        if cf_obj.len() > 1024 {
            return Err(RuntimeError::resource_limit("too many calculated_fields"));
        }
        for (k, v) in cf_obj {
            calculated_fields.insert(
                k.clone(),
                parse_expr_node(v, 1, &mut ast_budget, limits.max_cell_bytes)?,
            );
        }
    }

    let mut metrics = HashMap::new();
    if let Some(m_val) = root.get("metrics") {
        let m_obj = require_object(m_val, "metrics")?;
        if m_obj.len() > 1024 {
            return Err(RuntimeError::resource_limit("too many metrics"));
        }
        for (k, v) in m_obj {
            let def_obj = require_object(v, "metric")?;
            check_allowed_keys(def_obj, &["expression", "entity"], "metric")?;
            let expr_val = def_obj
                .get("expression")
                .ok_or_else(|| RuntimeError::invalid_request("metric.expression is required"))?;
            let expression = parse_expr_node(expr_val, 1, &mut ast_budget, limits.max_cell_bytes)?;
            let entity = match def_obj.get("entity") {
                Some(ev) => require_str(ev, "metric.entity")?.to_owned(),
                None => String::new(),
            };
            metrics.insert(k.clone(), MetricDef { expression, entity });
        }
    }

    let mut parameters = HashMap::new();
    if let Some(p_val) = root.get("parameters") {
        let p_obj = require_object(p_val, "parameters")?;
        if p_obj.len() > 1024 {
            return Err(RuntimeError::resource_limit("too many parameters"));
        }
        for (k, v) in p_obj {
            let scalar = parse_tagged_scalar(v, limits.max_cell_bytes, true).map_err(|c| {
                if c == "bounds" {
                    RuntimeError::resource_limit("parameter exceeds bounds")
                } else {
                    RuntimeError::invalid_request("invalid parameter value")
                }
            })?;
            parameters.insert(k.clone(), scalar);
        }
    }

    Ok(ExecuteRequest {
        dataset_name: dataset_name.to_owned(),
        columns,
        rows,
        query: QueryPayload {
            from_datasource: from_datasource.to_owned(),
            select,
            filters,
            group_by,
            sort_by,
            limit,
        },
        calculated_fields,
        metrics,
        parameters,
        limits,
    })
}

struct EncodedRow<'a> {
    cells: &'a [Scalar],
    failure: &'a Cell<Option<&'static str>>,
}

impl Serialize for EncodedRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.cells.len()))?;
        for cell in self.cells {
            seq.serialize_element(&TaggedScalar::new(cell, self.failure))?;
        }
        seq.end()
    }
}

struct EncodedRows<'a> {
    rows: &'a [Vec<Scalar>],
    failure: &'a Cell<Option<&'static str>>,
}

impl Serialize for EncodedRows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.rows.len()))?;
        for row in self.rows {
            seq.serialize_element(&EncodedRow {
                cells: row,
                failure: self.failure,
            })?;
        }
        seq.end()
    }
}

struct SuccessResponse<'a> {
    columns: &'a [String],
    rows: &'a [Vec<Scalar>],
    failure: &'a Cell<Option<&'static str>>,
}

impl Serialize for SuccessResponse<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(4))?;
        map.serialize_entry("protocol", &PROTOCOL_VERSION)?;
        map.serialize_entry("status", "ok")?;
        map.serialize_entry("columns", self.columns)?;
        map.serialize_entry(
            "rows",
            &EncodedRows {
                rows: self.rows,
                failure: self.failure,
            },
        )?;
        map.end()
    }
}

pub fn encode_success_response(
    columns: &[String],
    rows: &[Vec<Scalar>],
    max_output_bytes: usize,
) -> Result<Vec<u8>, RuntimeError> {
    let failure = Cell::new(None);
    let payload = SuccessResponse {
        columns,
        rows,
        failure: &failure,
    };
    let bytes = serde_json::to_vec(&payload).map_err(|e| match failure.get() {
        Some("bounds") => RuntimeError::resource_limit("output scalar exceeds bounds"),
        Some(_) => RuntimeError::invalid_request("cannot encode output scalar"),
        None => RuntimeError::invalid_request(format!("serialization error: {e}")),
    })?;
    if bytes.len() > max_output_bytes {
        return Err(RuntimeError::resource_limit(
            "serialized output exceeds max_output_bytes",
        ));
    }
    Ok(bytes)
}

pub fn encode_error_response(err: &RuntimeError) -> Vec<u8> {
    let payload = json!({
        "protocol": PROTOCOL_VERSION,
        "status": "error",
        "error_kind": err.kind.as_str(),
        "message": err.message,
    });
    serde_json::to_vec(&payload).unwrap_or_else(|_| {
        br#"{"protocol":1,"status":"error","error_kind":"invalid_request","message":"error"}"#
            .to_vec()
    })
}
