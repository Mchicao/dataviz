use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Instant;

use chrono::{DateTime, FixedOffset, TimeDelta};
use dataviz_dax_lowering::power_query_rows::{
    Key as RowKey, distinct_positions, index_values, sort_timestamps,
};
use regex::Regex;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use url::Url;

use crate::model::{MAX_EXACT_INTEGER, PowerQueryError};
use crate::scalar::{
    Scalar, convert_scalar, ensure_typed_value, format_naive_datetime, format_utc_datetime,
    invalid, scalar_order, scalars_equal, type_name_from_m, unsupported, validate_int,
    validate_number, validate_scalar,
};
use crate::syntax::{Expression, SyntaxKind, parse_power_query};
use crate::xlsx::{LoadedWorkbook, MAX_FILE_BYTES, cell_to_scalar, validate_table_meta};

const MAX_CELLS: usize = 2_000_000;
const MAX_WORK_CELLS: usize = 16_000_000;
const MAX_CONCAT_BYTES: usize = 131_072;
const MAX_SHARED_DEPTH: usize = 32;
const MAX_SHARED_CACHE: usize = 256;

static PARAM_QUERY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^"(?:[^"]|"")*"\s+meta\s+\[\s*IsParameterQuery\s*=\s*true\s*,\s*Type\s*=\s*"Text"\s*,\s*IsParameterQueryRequired\s*=\s*true\s*\]$"#,
    )
    .unwrap_or_else(|_| unreachable!())
});

#[derive(Debug, Clone, PartialEq)]
pub struct ExcelTable {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<Scalar>>,
}

impl ExcelTable {
    pub fn new(columns: Vec<String>, types: Vec<String>, rows: Vec<Vec<Scalar>>) -> Self {
        Self {
            columns,
            types,
            rows,
        }
    }
}

#[derive(Clone)]
struct EvalTable {
    columns: Vec<String>,
    types: Vec<String>,
    rows: Vec<Vec<MValue>>,
}

impl EvalTable {
    fn new(columns: Vec<String>, types: Vec<String>, rows: Vec<Vec<MValue>>) -> Self {
        Self {
            columns,
            types,
            rows,
        }
    }

    fn from_excel(table: ExcelTable) -> Self {
        let rows = table
            .rows
            .into_iter()
            .map(|row| row.into_iter().map(MValue::Scalar).collect())
            .collect();
        Self {
            columns: table.columns,
            types: table.types,
            rows,
        }
    }

    fn into_excel(self, deadline: Instant) -> Result<ExcelTable, PowerQueryError> {
        let mut rows = Vec::with_capacity(self.rows.len());
        for row in self.rows {
            if Instant::now() >= deadline {
                return Err(PowerQueryError::new("hydration_deadline"));
            }
            let mut scalars = Vec::with_capacity(row.len());
            for cell in row {
                scalars.push(cell.into_scalar()?);
            }
            rows.push(scalars);
        }
        Ok(ExcelTable::new(self.columns, self.types, rows))
    }
}

#[derive(Clone)]
enum MValue {
    Scalar(Scalar),
    List(Vec<MValue>),
    Record(BTreeMap<String, MValue>),
    Table(EvalTable),
    Workbook { index: usize, promote_headers: bool },
    LocalFile(String),
    Type(String),
    Each { expr: Expression, scope: ScopeRef },
    SplitByNothing,
    ExtraValuesError,
    OrderAscending,
}

impl MValue {
    fn as_scalar(&self) -> Result<&Scalar, PowerQueryError> {
        match self {
            Self::Scalar(s) => {
                validate_scalar(s)?;
                Ok(s)
            }
            _ => Err(invalid()),
        }
    }

    fn into_scalar(self) -> Result<Scalar, PowerQueryError> {
        match self {
            Self::Scalar(s) => {
                validate_scalar(&s)?;
                Ok(s)
            }
            _ => Err(invalid()),
        }
    }

    fn as_text(&self) -> Result<&str, PowerQueryError> {
        match self {
            Self::Scalar(Scalar::Text(s)) => Ok(s.as_str()),
            _ => Err(invalid()),
        }
    }

    fn into_text(self) -> Result<String, PowerQueryError> {
        match self {
            Self::Scalar(Scalar::Text(s)) => Ok(s),
            _ => Err(invalid()),
        }
    }

    fn as_logical(&self) -> Result<bool, PowerQueryError> {
        match self {
            Self::Scalar(Scalar::Bool(b)) => Ok(*b),
            _ => Err(invalid()),
        }
    }

    fn into_table(self) -> Result<EvalTable, PowerQueryError> {
        match self {
            Self::Table(t) => Ok(t),
            _ => Err(invalid()),
        }
    }

    fn into_list(self, expected_len: Option<usize>) -> Result<Vec<MValue>, PowerQueryError> {
        match self {
            Self::List(items) if expected_len.is_none_or(|len| items.len() == len) => Ok(items),
            _ => Err(invalid()),
        }
    }

    fn type_name(&self) -> Result<&'static str, PowerQueryError> {
        match self {
            Self::Type(name) => type_name_from_m(name),
            _ => Err(unsupported()),
        }
    }
}

struct Binding {
    expr: Expression,
    evaluating: bool,
    evaluated: bool,
    value: Option<MValue>,
}

struct Scope {
    parent: Option<ScopeRef>,
    values: BTreeMap<String, MValue>,
    bindings: BTreeMap<String, Binding>,
}

type ScopeRef = Rc<RefCell<Scope>>;

impl Scope {
    fn root() -> ScopeRef {
        Rc::new(RefCell::new(Scope {
            parent: None,
            values: BTreeMap::new(),
            bindings: BTreeMap::new(),
        }))
    }

    fn child_let(parent: ScopeRef, bindings: BTreeMap<String, Binding>) -> ScopeRef {
        Rc::new(RefCell::new(Scope {
            parent: Some(parent),
            values: BTreeMap::new(),
            bindings,
        }))
    }

    fn child_each(parent: ScopeRef, argument: MValue) -> ScopeRef {
        let mut values = BTreeMap::new();
        values.insert("_".to_owned(), argument);
        Rc::new(RefCell::new(Scope {
            parent: Some(parent),
            values,
            bindings: BTreeMap::new(),
        }))
    }

    fn contains(scope: &ScopeRef, name: &str) -> bool {
        let mut cursor = Some(Rc::clone(scope));
        while let Some(current) = cursor {
            let borrowed = current.borrow();
            if borrowed.values.contains_key(name) || borrowed.bindings.contains_key(name) {
                return true;
            }
            cursor = borrowed.parent.as_ref().map(Rc::clone);
        }
        false
    }
}

pub struct EvaluatorConfig {
    pub deadline: Instant,
    pub max_source_bytes: usize,
    pub max_rows: usize,
    pub max_cells: usize,
    pub evaluation_time: Option<DateTime<FixedOffset>>,
    pub shared_queries: BTreeMap<String, String>,
}

pub struct ExcelQueryEvaluator<'a> {
    inputs: &'a BTreeMap<String, Vec<u8>>,
    pub json_inputs: Option<&'a BTreeMap<String, Vec<u8>>>,
    shared_queries: BTreeMap<String, String>,
    shared_tables: BTreeMap<String, EvalTable>,
    evaluating: HashSet<String>,
    deadline: Instant,
    max_source_bytes: usize,
    max_rows: usize,
    max_cells: usize,
    pub evaluation_time: Option<DateTime<FixedOffset>>,
    work_cells: usize,
    source_bytes: usize,
    inflated_bytes: u64,
    workbook_indices: BTreeMap<String, usize>,
    workbooks: Vec<LoadedWorkbook>,
}

impl<'a> ExcelQueryEvaluator<'a> {
    pub fn new(
        inputs: &'a BTreeMap<String, Vec<u8>>,
        json_inputs: Option<&'a BTreeMap<String, Vec<u8>>>,
        config: EvaluatorConfig,
    ) -> Self {
        Self {
            inputs,
            json_inputs,
            shared_queries: config.shared_queries,
            shared_tables: BTreeMap::new(),
            evaluating: HashSet::new(),
            deadline: config.deadline,
            max_source_bytes: config.max_source_bytes,
            max_rows: config.max_rows,
            max_cells: config.max_cells.min(MAX_CELLS),
            evaluation_time: config.evaluation_time,
            work_cells: 0,
            source_bytes: 0,
            inflated_bytes: 0,
            workbook_indices: BTreeMap::new(),
            workbooks: Vec::new(),
        }
    }

    pub fn uses_shared_query(&self, source: &str) -> Result<bool, PowerQueryError> {
        if self.shared_queries.is_empty() {
            return Ok(false);
        }
        let parsed = match parse_power_query(source) {
            Ok(expr) => expr,
            Err(err) if err.reason == "m_parser_unavailable" => return Err(err),
            Err(_) => return Ok(false),
        };
        let mut stack = vec![&parsed];
        while let Some(node) = stack.pop() {
            if node.kind == SyntaxKind::Name && self.shared_queries.contains_key(&node.value) {
                return Ok(true);
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        Ok(false)
    }

    pub fn evaluate(&mut self, source: &str) -> Result<ExcelTable, PowerQueryError> {
        let ast = parse_power_query(source)?;
        let root = Scope::root();
        let table = self.eval(&ast, &root)?.into_table()?;
        table.into_excel(self.deadline)
    }

    fn check(&self) -> Result<(), PowerQueryError> {
        if Instant::now() >= self.deadline {
            Err(PowerQueryError::new("hydration_deadline"))
        } else {
            Ok(())
        }
    }

    fn reserve(&mut self, rows: usize, columns: usize) -> Result<(), PowerQueryError> {
        self.check()?;
        let cells = rows
            .checked_mul(columns)
            .ok_or_else(|| PowerQueryError::new("hydration_budget"))?;
        self.work_cells = self
            .work_cells
            .checked_add(cells.max(rows))
            .ok_or_else(|| PowerQueryError::new("hydration_budget"))?;
        if rows > self.max_rows || cells > self.max_cells || self.work_cells > MAX_WORK_CELLS {
            return Err(PowerQueryError::new("hydration_budget"));
        }
        Ok(())
    }

    fn lookup_scope(
        &mut self,
        scope: &ScopeRef,
        name: &str,
    ) -> Result<Option<MValue>, PowerQueryError> {
        let mut cursor = Some(Rc::clone(scope));
        while let Some(current) = cursor {
            enum Hit {
                Value(MValue),
                EvalBinding(Expression),
                Missing,
            }
            let hit = {
                let mut borrowed = current.borrow_mut();
                if let Some(value) = borrowed.values.get(name) {
                    Hit::Value(value.clone())
                } else if let Some(binding) = borrowed.bindings.get_mut(name) {
                    if binding.evaluating {
                        return Err(invalid());
                    }
                    if binding.evaluated {
                        Hit::Value(binding.value.clone().ok_or_else(invalid)?)
                    } else {
                        binding.evaluating = true;
                        Hit::EvalBinding(binding.expr.clone())
                    }
                } else {
                    Hit::Missing
                }
            };
            match hit {
                Hit::Value(v) => return Ok(Some(v)),
                Hit::EvalBinding(expr) => {
                    let result = self.eval(&expr, &current);
                    let mut borrowed = current.borrow_mut();
                    if let Some(binding) = borrowed.bindings.get_mut(name) {
                        binding.evaluating = false;
                        if let Ok(ref value) = result {
                            binding.evaluated = true;
                            binding.value = Some(value.clone());
                        }
                    }
                    return result.map(Some);
                }
                Hit::Missing => {
                    cursor = current.borrow().parent.as_ref().map(Rc::clone);
                }
            }
        }
        Ok(None)
    }

    fn shared_table(&mut self, name: &str) -> Result<EvalTable, PowerQueryError> {
        if self.evaluating.contains(name) {
            return Err(PowerQueryError::new("m_cyclic_query"));
        }
        if let Some(cached) = self.shared_tables.get(name) {
            return Ok(cached.clone());
        }
        if self.evaluating.len() >= MAX_SHARED_DEPTH || self.shared_tables.len() >= MAX_SHARED_CACHE
        {
            return Err(PowerQueryError::new("m_budget"));
        }
        let source = self
            .shared_queries
            .get(name)
            .cloned()
            .ok_or_else(unsupported)?;
        self.evaluating.insert(name.to_owned());
        let evaluated = self.evaluate(&source);
        self.evaluating.remove(name);
        let table = EvalTable::from_excel(evaluated?);
        self.shared_tables.insert(name.to_owned(), table.clone());
        Ok(table)
    }

    fn eval(&mut self, node: &Expression, scope: &ScopeRef) -> Result<MValue, PowerQueryError> {
        self.check()?;
        match node.kind {
            SyntaxKind::Name => {
                if let Some(value) = self.lookup_scope(scope, &node.value)? {
                    return Ok(value);
                }
                match node.value.as_str() {
                    "null" => Ok(MValue::Scalar(Scalar::Null)),
                    "true" => Ok(MValue::Scalar(Scalar::Bool(true))),
                    "false" => Ok(MValue::Scalar(Scalar::Bool(false))),
                    "Int64.Type" => Ok(MValue::Type("Int64.Type".to_owned())),
                    "ExtraValues.Error" => Ok(MValue::ExtraValuesError),
                    "Order.Ascending" => Ok(MValue::OrderAscending),
                    name if self.shared_queries.contains_key(name) => {
                        if let Some(json_map) = self.json_inputs
                            && json_map.contains_key(name)
                        {
                            let parameter = self.shared_queries[name].trim();
                            if PARAM_QUERY_RE.is_match(parameter) {
                                return Ok(MValue::Scalar(Scalar::Text(name.to_owned())));
                            }
                        }
                        self.shared_table(name).map(MValue::Table)
                    }
                    _ => Err(unsupported()),
                }
            }
            SyntaxKind::Let => {
                if node.children.is_empty() {
                    return Err(invalid());
                }
                let mut bindings = BTreeMap::new();
                for child in &node.children[..node.children.len() - 1] {
                    if child.children.len() != 1 {
                        return Err(invalid());
                    }
                    bindings.insert(
                        child.value.clone(),
                        Binding {
                            expr: child.children[0].clone(),
                            evaluating: false,
                            evaluated: false,
                            value: None,
                        },
                    );
                }
                let let_scope = Scope::child_let(Rc::clone(scope), bindings);
                let body = &node.children[node.children.len() - 1];
                self.eval(body, &let_scope)
            }
            SyntaxKind::Each => {
                if node.children.len() != 1 {
                    return Err(invalid());
                }
                Ok(MValue::Each {
                    expr: node.children[0].clone(),
                    scope: Rc::clone(scope),
                })
            }
            SyntaxKind::Type => Ok(MValue::Type(node.value.clone())),
            SyntaxKind::Text => Ok(MValue::Scalar(Scalar::Text(node.value.clone()))),
            SyntaxKind::Number => {
                if node.value.contains('.') {
                    let parsed = node.value.parse::<f64>().map_err(|_| invalid())?;
                    Ok(MValue::Scalar(Scalar::Float(validate_number(parsed)?)))
                } else {
                    let parsed = node.value.parse::<i64>().map_err(|_| invalid())?;
                    Ok(MValue::Scalar(Scalar::Int(validate_int(parsed)?)))
                }
            }
            SyntaxKind::List => {
                let mut items = Vec::with_capacity(node.children.len());
                for child in &node.children {
                    items.push(self.eval(child, scope)?);
                }
                Ok(MValue::List(items))
            }
            SyntaxKind::Record => {
                let mut record = BTreeMap::new();
                for child in &node.children {
                    if child.children.len() != 1 {
                        return Err(invalid());
                    }
                    let val = self.eval(&child.children[0], scope)?;
                    record.insert(child.value.clone(), val);
                }
                Ok(MValue::Record(record))
            }
            SyntaxKind::Not => {
                if node.children.len() != 1 {
                    return Err(invalid());
                }
                let flag = self.eval(&node.children[0], scope)?.as_logical()?;
                Ok(MValue::Scalar(Scalar::Bool(!flag)))
            }
            SyntaxKind::Operation => self.eval_operation(&node.value, &node.children, scope),
            SyntaxKind::Select => {
                if node.children.len() != 2 {
                    return Err(invalid());
                }
                let source = self.eval(&node.children[0], scope)?;
                let selector = self.eval(&node.children[1], scope)?;
                self.select(source, selector)
            }
            SyntaxKind::Field => {
                let record = if let Some(target) = node.children.first() {
                    self.eval(target, scope)?
                } else {
                    self.lookup_scope(scope, "_")?.ok_or_else(invalid)?
                };
                match record {
                    MValue::Record(map) => map.get(&node.value).cloned().ok_or_else(invalid),
                    _ => Err(invalid()),
                }
            }
            SyntaxKind::Call => {
                let Some((function, arguments)) = node.children.split_first() else {
                    return Err(unsupported());
                };
                if function.kind != SyntaxKind::Name || Scope::contains(scope, &function.value) {
                    return Err(unsupported());
                }
                if function.value == "Json.Document" {
                    return self.json_document(arguments, scope);
                }
                self.call_function(&function.value, arguments, scope)
            }
            SyntaxKind::Binding => Err(unsupported()),
        }
    }

    fn eval_operation(
        &mut self,
        op: &str,
        children: &[Expression],
        scope: &ScopeRef,
    ) -> Result<MValue, PowerQueryError> {
        if children.len() != 2 {
            return Err(invalid());
        }
        let left = self.eval(&children[0], scope)?;
        if op == "and" {
            let l = left.as_logical()?;
            let result = if l {
                self.eval(&children[1], scope)?.as_logical()?
            } else {
                false
            };
            return Ok(MValue::Scalar(Scalar::Bool(result)));
        }
        if op == "or" {
            let l = left.as_logical()?;
            let result = if l {
                true
            } else {
                self.eval(&children[1], scope)?.as_logical()?
            };
            return Ok(MValue::Scalar(Scalar::Bool(result)));
        }
        let right = self.eval(&children[1], scope)?.into_scalar()?;
        let left = left.into_scalar()?;
        if op == "&" {
            return match (left, right) {
                (Scalar::Null, Scalar::Null | Scalar::Text(_))
                | (Scalar::Text(_), Scalar::Null) => Ok(MValue::Scalar(Scalar::Null)),
                (Scalar::Text(l), Scalar::Text(r)) => {
                    if l.len() + r.len() > MAX_CONCAT_BYTES {
                        return Err(PowerQueryError::new("m_budget"));
                    }
                    Ok(MValue::Scalar(Scalar::Text(format!("{l}{r}"))))
                }
                _ => Err(unsupported()),
            };
        }
        if op == "=" || op == "<>" {
            let eq = scalars_equal(&left, &right);
            return Ok(MValue::Scalar(Scalar::Bool(eq == (op == "="))));
        }
        Ok(MValue::Scalar(Scalar::Bool(scalar_order(
            op, &left, &right,
        )?)))
    }

    fn eval_args(
        &mut self,
        arguments: &[Expression],
        scope: &ScopeRef,
    ) -> Result<Vec<MValue>, PowerQueryError> {
        let mut out = Vec::with_capacity(arguments.len());
        for arg in arguments {
            out.push(self.eval(arg, scope)?);
        }
        Ok(out)
    }

    fn call_function(
        &mut self,
        name: &str,
        arguments: &[Expression],
        scope: &ScopeRef,
    ) -> Result<MValue, PowerQueryError> {
        let allowed = matches!(
            (name, arguments.len()),
            ("File.Contents", 1)
                | ("Web.Contents", 1)
                | ("Excel.Workbook", 1..=3)
                | ("Splitter.SplitByNothing", 0)
                | ("Table.FromList", 5)
                | ("#table", 2)
                | ("Table.ExpandRecordColumn", 4)
                | ("Table.Sort", 2)
                | ("Table.Buffer", 1)
                | ("Table.AddIndexColumn", 2..=4)
                | ("Table.Distinct", 1..=2)
                | ("Table.RowCount", 1)
                | ("Table.PromoteHeaders", 1..=2)
                | ("Table.RenameColumns", 2)
                | ("Table.SelectColumns", 2)
                | ("Table.RemoveColumns", 2)
                | ("Table.TransformColumnTypes", 2..=3)
                | ("Table.SelectRows", 2)
                | ("Table.AddColumn", 3..=4)
                | ("Table.TransformColumns", 2)
                | ("Number.IntegerDivide", 2)
                | ("Date.AddDays", 2)
                | ("DateTimeZone.UtcNow", 0)
        );
        if !allowed {
            return Err(unsupported());
        }
        let mut args = self.eval_args(arguments, scope)?;
        match name {
            "File.Contents" => self.local_file(args.remove(0)),
            "Web.Contents" => self.web_file(args.remove(0)),
            "Excel.Workbook" => {
                let source = args.remove(0);
                let use_headers = args.first().cloned();
                let delay_types = args.get(1).cloned();
                self.workbook(source, use_headers, delay_types)
            }
            "Splitter.SplitByNothing" => Ok(MValue::SplitByNothing),
            "Table.FromList" => {
                let values = args.remove(0);
                let splitter = args.remove(0);
                let columns = args.remove(0);
                let default = args.remove(0);
                let extra = args.remove(0);
                self.table_from_list(values, splitter, columns, default, extra)
                    .map(MValue::Table)
            }
            "#table" => {
                let width = args.remove(0);
                let records = args.remove(0);
                self.literal_table(width, records).map(MValue::Table)
            }
            "Table.ExpandRecordColumn" => {
                let source = args.remove(0);
                let column = args.remove(0);
                let fields = args.remove(0);
                let names = args.remove(0);
                self.expand_record(source, column, fields, names)
                    .map(MValue::Table)
            }
            "Table.Sort" => {
                let source = args.remove(0);
                let criteria = args.remove(0);
                self.sort_table(source, criteria).map(MValue::Table)
            }
            "Table.Buffer" => args.remove(0).into_table().map(MValue::Table),
            "Table.AddIndexColumn" => {
                let source = args.remove(0);
                let column = args.remove(0);
                let initial = args.first().cloned();
                let step = args.get(1).cloned();
                self.add_index(source, column, initial, step)
                    .map(MValue::Table)
            }
            "Table.Distinct" => {
                let source = args.remove(0);
                let criteria = args.first().cloned();
                self.distinct_table(source, criteria).map(MValue::Table)
            }
            "Table.RowCount" => {
                let table = args.remove(0).into_table()?;
                Ok(MValue::Scalar(Scalar::Int(validate_int(
                    table.rows.len() as i64
                )?)))
            }
            "Table.PromoteHeaders" => {
                let source = args.remove(0);
                let options = args.first().cloned();
                self.promote_headers(source, options).map(MValue::Table)
            }
            "Table.RenameColumns" => {
                let source = args.remove(0);
                let changes = args.remove(0);
                self.rename_columns(source, changes).map(MValue::Table)
            }
            "Table.SelectColumns" => {
                let source = args.remove(0);
                let columns = args.remove(0);
                self.select_columns(source, columns).map(MValue::Table)
            }
            "Table.RemoveColumns" => {
                let source = args.remove(0);
                let columns = args.remove(0);
                self.remove_columns(source, columns).map(MValue::Table)
            }
            "Table.TransformColumnTypes" => {
                let source = args.remove(0);
                let changes = args.remove(0);
                let culture = args.first().cloned();
                self.transform_types(source, changes, culture)
                    .map(MValue::Table)
            }
            "Table.SelectRows" => {
                let source = args.remove(0);
                let predicate = args.remove(0);
                self.filter_rows(source, predicate).map(MValue::Table)
            }
            "Table.AddColumn" => {
                let source = args.remove(0);
                let column = args.remove(0);
                let function = args.remove(0);
                let target = args.first().cloned();
                self.add_column(source, column, function, target)
                    .map(MValue::Table)
            }
            "Table.TransformColumns" => {
                let source = args.remove(0);
                let changes = args.remove(0);
                self.transform_columns(source, changes).map(MValue::Table)
            }
            "Number.IntegerDivide" => {
                let left = args.remove(0).into_scalar()?;
                let right = args.remove(0).into_scalar()?;
                integer_divide(left, right).map(MValue::Scalar)
            }
            "Date.AddDays" => {
                let value = args.remove(0).into_scalar()?;
                let days = args.remove(0).into_scalar()?;
                add_days(value, days).map(MValue::Scalar)
            }
            "DateTimeZone.UtcNow" => {
                let stamp = self
                    .evaluation_time
                    .ok_or_else(|| PowerQueryError::new("excel_evaluation_time_required"))?;
                Ok(MValue::Scalar(Scalar::DateTimeZone(stamp.fixed_offset())))
            }
            _ => Err(unsupported()),
        }
    }

    fn local_file(&self, value: MValue) -> Result<MValue, PowerQueryError> {
        let key = value.into_text()?;
        let has_control = key.chars().any(|c| (c as u32) < 32);
        let is_xlsx = key.len() >= 5 && key[key.len() - 5..].eq_ignore_ascii_case(".xlsx");
        if has_control
            || key.starts_with("//")
            || key.starts_with("\\\\")
            || key.contains("://")
            || !is_xlsx
        {
            return Err(unsupported());
        }
        Ok(MValue::LocalFile(key))
    }

    fn web_file(&self, value: MValue) -> Result<MValue, PowerQueryError> {
        let key = value.into_text()?;
        if key.chars().any(|c| (c as u32) < 32) {
            return Err(unsupported());
        }
        let parsed = Url::parse(&key).map_err(|_| unsupported())?;
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(unsupported());
        }
        if parsed.host_str().is_none_or(str::is_empty) {
            return Err(unsupported());
        }
        let after_scheme = key.split_once("://").map(|(_, rest)| rest).unwrap_or("");
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') || !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(unsupported());
        }
        Ok(MValue::LocalFile(key))
    }

    fn workbook(
        &mut self,
        source: MValue,
        use_headers: Option<MValue>,
        delay_types: Option<MValue>,
    ) -> Result<MValue, PowerQueryError> {
        let MValue::LocalFile(key) = source else {
            return Err(invalid());
        };
        let promote_headers = match use_headers {
            None | Some(MValue::Scalar(Scalar::Null)) => false,
            Some(MValue::Scalar(Scalar::Bool(b))) => b,
            Some(_) => return Err(unsupported()),
        };
        match delay_types {
            None | Some(MValue::Scalar(Scalar::Null)) | Some(MValue::Scalar(Scalar::Bool(_))) => {}
            Some(_) => return Err(unsupported()),
        }
        let index = if let Some(&existing) = self.workbook_indices.get(&key) {
            existing
        } else {
            let raw = self
                .inputs
                .get(&key)
                .ok_or_else(|| PowerQueryError::new("excel_input_not_authorized"))?;
            let loaded = LoadedWorkbook::load(
                raw,
                self.deadline,
                &mut self.source_bytes,
                self.max_source_bytes,
                &mut self.inflated_bytes,
            )?;
            let idx = self.workbooks.len();
            self.workbooks.push(loaded);
            self.workbook_indices.insert(key, idx);
            idx
        };
        Ok(MValue::Workbook {
            index,
            promote_headers,
        })
    }

    fn json_document(
        &mut self,
        arguments: &[Expression],
        scope: &ScopeRef,
    ) -> Result<MValue, PowerQueryError> {
        if arguments.len() != 1 || arguments[0].kind != SyntaxKind::Call {
            return Err(unsupported());
        }
        let Some((loader, keys)) = arguments[0].children.split_first() else {
            return Err(unsupported());
        };
        if loader.kind != SyntaxKind::Name
            || loader.value != "File.Contents"
            || Scope::contains(scope, &loader.value)
            || keys.len() != 1
            || keys[0].kind != SyntaxKind::Name
            || Scope::contains(scope, &keys[0].value)
            || matches!(
                keys[0].value.as_str(),
                "null" | "true" | "false" | "Int64.Type" | "ExtraValues.Error" | "Order.Ascending"
            )
        {
            return Err(unsupported());
        }
        self.read_json(&keys[0].value)
    }

    fn read_json(&mut self, key: &str) -> Result<MValue, PowerQueryError> {
        let raw = self
            .json_inputs
            .and_then(|map| map.get(key))
            .ok_or_else(|| PowerQueryError::new("json_input_not_authorized"))?;
        self.source_bytes = self
            .source_bytes
            .checked_add(raw.len())
            .ok_or_else(|| PowerQueryError::new("hydration_budget"))?;
        if raw.len() > MAX_FILE_BYTES || self.source_bytes > self.max_source_bytes {
            return Err(PowerQueryError::new("hydration_budget"));
        }
        let text =
            std::str::from_utf8(raw).map_err(|_| PowerQueryError::new("json_input_invalid"))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut deserializer = serde_json::Deserializer::from_str(text);
        let value = StrictJsonSeed
            .deserialize(&mut deserializer)
            .map_err(|_| PowerQueryError::new("json_input_invalid"))?;
        deserializer
            .end()
            .map_err(|_| PowerQueryError::new("json_input_invalid"))?;
        self.check()?;
        Ok(value)
    }

    fn literal_table(
        &mut self,
        width: MValue,
        records: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let width_val = match width {
            MValue::Scalar(Scalar::Int(w)) if (1..=256).contains(&w) => w as usize,
            _ => return Err(unsupported()),
        };
        let raw_rows = records.into_list(None)?;
        self.reserve(raw_rows.len(), width_val)?;
        let columns: Vec<String> = (1..=width_val).map(|i| format!("Column{i}")).collect();
        let types = vec!["any".to_owned(); width_val];
        let mut rows = Vec::with_capacity(raw_rows.len());
        for row_val in raw_rows {
            let cells = row_val.into_list(Some(width_val))?;
            let mut row = Vec::with_capacity(width_val);
            for cell in cells {
                row.push(MValue::Scalar(cell.into_scalar()?));
            }
            rows.push(row);
        }
        Ok(EvalTable::new(columns, types, rows))
    }

    fn table_from_list(
        &mut self,
        values: MValue,
        splitter: MValue,
        columns: MValue,
        default: MValue,
        extra: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        if !matches!(splitter, MValue::SplitByNothing)
            || !matches!(columns, MValue::Scalar(Scalar::Null))
            || !matches!(default, MValue::Scalar(Scalar::Null))
            || !matches!(extra, MValue::ExtraValuesError)
        {
            return Err(unsupported());
        }
        let items = values.into_list(None)?;
        self.reserve(items.len(), 1)?;
        let rows = items.into_iter().map(|item| vec![item]).collect();
        Ok(EvalTable::new(
            vec!["Column1".to_owned()],
            vec!["any".to_owned()],
            rows,
        ))
    }

    fn expand_record(
        &mut self,
        source: MValue,
        column: MValue,
        fields: MValue,
        names: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let col_name = column.into_text()?;
        let index = column_indices(&table, &[col_name])?[0];
        let field_items = fields.into_list(None)?;
        let mut field_names = Vec::with_capacity(field_items.len());
        for item in field_items {
            field_names.push(item.into_text()?);
        }
        let name_items = names.into_list(Some(field_names.len()))?;
        let mut new_names = Vec::with_capacity(name_items.len());
        for item in name_items {
            new_names.push(item.into_text()?);
        }
        validate_columns(&field_names)?;
        let mut columns = Vec::with_capacity(table.columns.len() - 1 + new_names.len());
        columns.extend_from_slice(&table.columns[..index]);
        columns.extend(new_names.clone());
        columns.extend_from_slice(&table.columns[index + 1..]);
        let mut types = Vec::with_capacity(table.types.len() - 1 + new_names.len());
        types.extend_from_slice(&table.types[..index]);
        types.extend(std::iter::repeat_n("any".to_owned(), new_names.len()));
        types.extend_from_slice(&table.types[index + 1..]);
        validate_columns(&columns)?;
        self.reserve(table.rows.len(), columns.len())?;
        let mut rows = Vec::with_capacity(table.rows.len());
        for row in table.rows {
            self.check()?;
            let expanded = match &row[index] {
                MValue::Scalar(Scalar::Null) => {
                    vec![MValue::Scalar(Scalar::Null); field_names.len()]
                }
                MValue::Record(map) => field_names
                    .iter()
                    .map(|field| {
                        map.get(field)
                            .cloned()
                            .unwrap_or(MValue::Scalar(Scalar::Null))
                    })
                    .collect(),
                _ => return Err(invalid()),
            };
            let mut next = Vec::with_capacity(columns.len());
            next.extend_from_slice(&row[..index]);
            next.extend(expanded);
            next.extend_from_slice(&row[index + 1..]);
            rows.push(next);
        }
        Ok(EvalTable::new(columns, types, rows))
    }

    fn select(&mut self, source: MValue, selector: MValue) -> Result<MValue, PowerQueryError> {
        let MValue::Workbook {
            index,
            promote_headers,
        } = source
        else {
            return Err(invalid());
        };
        let MValue::Record(map) = selector else {
            return Err(invalid());
        };
        if map.len() != 2 || !map.contains_key("Item") || !map.contains_key("Kind") {
            return Err(unsupported());
        }
        let name = map["Item"].as_text()?.to_owned();
        let kind = map["Kind"].as_text()?.to_owned();
        let table = if kind == "Sheet" {
            let (values, formulas) = {
                let wb = self.workbooks.get_mut(index).ok_or_else(invalid)?;
                if !wb.has_sheet(&name) {
                    return Err(PowerQueryError::new("excel_item_missing"));
                }
                wb.sheet_range_and_formulas(&name)?
            };
            let max_end = match (values.end(), formulas.end()) {
                (Some((vr, vc)), Some((fr, fc))) => (vr.max(fr), vc.max(fc)),
                (Some(end), None) | (None, Some(end)) => end,
                (None, None) => (0, 0),
            };
            let table =
                self.read_cells(&values, &formulas, (1, 1, max_end.1 + 1, max_end.0 + 1))?;
            if promote_headers {
                self.promote_headers(MValue::Table(table), None)?
            } else {
                table
            }
        } else if kind == "Table" {
            let meta = {
                let wb = self.workbooks.get(index).ok_or_else(invalid)?;
                wb.table_meta(&name)
                    .cloned()
                    .ok_or_else(|| PowerQueryError::new("excel_item_missing"))?
            };
            let bounds = validate_table_meta(&meta)?;
            let (values, formulas) = {
                let wb = self.workbooks.get_mut(index).ok_or_else(invalid)?;
                wb.sheet_range_and_formulas(&meta.sheet_name)?
            };
            let table = self.read_cells(&values, &formulas, bounds)?;
            validate_columns(&meta.columns)?;
            if meta.columns.len() != table.columns.len() {
                return Err(invalid());
            }
            EvalTable::new(meta.columns, table.types, table.rows)
        } else {
            return Err(unsupported());
        };
        let mut record = BTreeMap::new();
        record.insert("Data".to_owned(), MValue::Table(table));
        Ok(MValue::Record(record))
    }

    fn read_cells(
        &mut self,
        values: &calamine::Range<calamine::Data>,
        formulas: &calamine::Range<String>,
        bounds: (u32, u32, u32, u32),
    ) -> Result<EvalTable, PowerQueryError> {
        let (c0, r0, c1, r1) = bounds;
        if c1 < c0 {
            return Err(invalid());
        }
        let width = (c1 - c0 + 1) as usize;
        let height = if r1 < r0 { 0 } else { (r1 - r0 + 1) as usize };
        self.reserve(height.max(1), width)?;
        let names: Vec<String> = (1..=width).map(|i| format!("Column{i}")).collect();
        if r1 < r0 {
            return Ok(EvalTable::new(
                names,
                vec!["any".to_owned(); width],
                Vec::new(),
            ));
        }
        let mut text_columns = vec![true; width];
        let mut populated = vec![false; width];
        let mut rows = Vec::with_capacity(height);
        for row_1based in r0..=r1 {
            self.check()?;
            let r = row_1based - 1;
            let mut row = Vec::with_capacity(width);
            for (offset, col_1based) in (c0..=c1).enumerate() {
                let c = col_1based - 1;
                if formulas
                    .get_value((r, c))
                    .is_some_and(|formula| !formula.is_empty())
                {
                    return Err(PowerQueryError::new("excel_cell_unsupported"));
                }
                let scalar = match values.get_value((r, c)) {
                    Some(cell) => cell_to_scalar(cell)?,
                    None => Scalar::Null,
                };
                if !matches!(scalar, Scalar::Null) {
                    populated[offset] = true;
                    if !matches!(scalar, Scalar::Text(_)) {
                        text_columns[offset] = false;
                    }
                }
                row.push(MValue::Scalar(scalar));
            }
            rows.push(row);
        }
        let types = populated
            .into_iter()
            .zip(text_columns)
            .map(|(present, text)| {
                if present && text {
                    "text".to_owned()
                } else {
                    "any".to_owned()
                }
            })
            .collect();
        Ok(EvalTable::new(names, types, rows))
    }

    fn promote_headers(
        &mut self,
        source: MValue,
        options: Option<MValue>,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let mut promote_all_scalars = false;
        if let Some(opt_val) = options {
            let MValue::Record(map) = opt_val else {
                return Err(unsupported());
            };
            for key in map.keys() {
                if key != "PromoteAllScalars" && key != "Culture" {
                    return Err(unsupported());
                }
            }
            if let Some(val) = map.get("PromoteAllScalars") {
                match val {
                    MValue::Scalar(Scalar::Bool(b)) => promote_all_scalars = *b,
                    _ => return Err(unsupported()),
                }
            }
            if let Some(val) = map.get("Culture") {
                match val {
                    MValue::Scalar(Scalar::Text(s)) if s == "en-US" => {}
                    _ => return Err(unsupported()),
                }
            }
        }
        if table.rows.is_empty() {
            return Ok(table);
        }
        let mut columns = Vec::with_capacity(table.columns.len());
        for (name, cell) in table.columns.iter().zip(&table.rows[0]) {
            match cell {
                MValue::Scalar(scalar @ (Scalar::Text(_) | Scalar::Int(_) | Scalar::Float(_))) => {
                    let text = convert_scalar(scalar.clone(), "text")?;
                    match text {
                        Scalar::Text(s) => columns.push(s),
                        _ => return Err(invalid()),
                    }
                }
                MValue::Scalar(scalar @ Scalar::Bool(_)) if promote_all_scalars => {
                    let text = convert_scalar(scalar.clone(), "text")?;
                    match text {
                        Scalar::Text(s) => columns.push(s),
                        _ => return Err(invalid()),
                    }
                }
                MValue::Scalar(Scalar::Date(_) | Scalar::DateTime(_) | Scalar::DateTimeZone(_))
                    if promote_all_scalars =>
                {
                    return Err(unsupported());
                }
                _ => columns.push(name.clone()),
            }
        }
        validate_columns(&columns)?;
        self.reserve(table.rows.len(), columns.len())?;
        Ok(EvalTable::new(
            columns,
            table.types,
            table.rows[1..].to_vec(),
        ))
    }

    fn rename_columns(
        &self,
        source: MValue,
        changes: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let mut names = table.columns;
        for entry in changes.into_list(None)? {
            let mut pair = entry.into_list(Some(2))?;
            let old = pair.remove(0).into_text()?;
            let new_name = pair.remove(0).into_text()?;
            if old != new_name && names.iter().any(|existing| existing == &new_name) {
                return Err(invalid());
            }
            let pos = names
                .iter()
                .position(|existing| existing == &old)
                .ok_or_else(invalid)?;
            names[pos] = new_name;
        }
        validate_columns(&names)?;
        Ok(EvalTable::new(names, table.types, table.rows))
    }

    fn select_columns(
        &mut self,
        source: MValue,
        columns: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let names = column_name_list(columns)?;
        let indices = column_indices(&table, &names)?;
        self.project_table(table, &indices)
    }

    fn remove_columns(
        &mut self,
        source: MValue,
        columns: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let names = column_name_list(columns)?;
        let removed: HashSet<usize> = column_indices(&table, &names)?.into_iter().collect();
        let kept: Vec<usize> = (0..table.columns.len())
            .filter(|idx| !removed.contains(idx))
            .collect();
        self.project_table(table, &kept)
    }

    fn project_table(
        &mut self,
        table: EvalTable,
        indices: &[usize],
    ) -> Result<EvalTable, PowerQueryError> {
        self.reserve(table.rows.len(), indices.len())?;
        let columns = indices.iter().map(|&i| table.columns[i].clone()).collect();
        let types = indices.iter().map(|&i| table.types[i].clone()).collect();
        let rows = table
            .rows
            .iter()
            .map(|row| indices.iter().map(|&i| row[i].clone()).collect())
            .collect();
        Ok(EvalTable::new(columns, types, rows))
    }

    fn add_index(
        &mut self,
        source: MValue,
        column: MValue,
        initial: Option<MValue>,
        step: Option<MValue>,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let col_name = column.into_text()?;
        let mut columns = table.columns;
        columns.push(col_name);
        validate_columns(&columns)?;
        let init_val = match initial {
            None => 0,
            Some(MValue::Scalar(Scalar::Int(v))) => v,
            Some(_) => return Err(unsupported()),
        };
        let step_val = match step {
            None => 1,
            Some(MValue::Scalar(Scalar::Int(v))) => v,
            Some(_) => return Err(unsupported()),
        };
        self.reserve(table.rows.len(), columns.len())?;
        let count = table.rows.len();
        let values = index_values(
            count,
            if count > 0 { init_val } else { 0 },
            if count > 1 { step_val } else { 0 },
        )
        .ok_or_else(invalid)?;
        let mut rows = table.rows;
        for (row, idx_val) in rows.iter_mut().zip(values) {
            row.push(MValue::Scalar(Scalar::Int(validate_int(idx_val)?)));
        }
        let mut types = table.types;
        types.push("int64".to_owned());
        Ok(EvalTable::new(columns, types, rows))
    }

    fn distinct_table(
        &mut self,
        source: MValue,
        criteria: Option<MValue>,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let names = match criteria {
            None | Some(MValue::Scalar(Scalar::Null)) => table.columns.clone(),
            Some(other) => column_name_list(other)?,
        };
        let indices = column_indices(&table, &names)?;
        if indices.is_empty() || indices.iter().any(|&i| table.types[i] == "any") {
            return Err(unsupported());
        }
        self.reserve(table.rows.len(), table.columns.len())?;
        let mut keys = Vec::with_capacity(table.rows.len());
        for row in &table.rows {
            self.check()?;
            let mut key_row = Vec::with_capacity(indices.len());
            for &i in &indices {
                key_row.push(scalar_to_row_key(row[i].as_scalar()?)?);
            }
            keys.push(key_row);
        }
        let positions = distinct_positions(keys).ok_or_else(invalid)?;
        let rows = positions
            .into_iter()
            .map(|i| table.rows[i].clone())
            .collect();
        Ok(EvalTable::new(table.columns, table.types, rows))
    }

    fn sort_table(
        &mut self,
        source: MValue,
        criteria: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let mut items = criteria.into_list(Some(1))?;
        let mut criterion = items.remove(0).into_list(Some(2))?;
        let col_name = criterion.remove(0).into_text()?;
        let order = criterion.remove(0);
        let indices = column_indices(&table, &[col_name])?;
        let index = indices[0];
        if !matches!(order, MValue::OrderAscending) || table.types[index] != "datetimezone" {
            return Err(unsupported());
        }
        self.reserve(table.rows.len(), table.columns.len())?;
        let mut timestamps = Vec::with_capacity(table.rows.len());
        for row in &table.rows {
            match &row[index] {
                MValue::Scalar(Scalar::Null) => timestamps.push(None),
                MValue::Scalar(Scalar::DateTimeZone(dt)) => timestamps.push(Some(*dt)),
                _ => return Err(invalid()),
            }
        }
        let positions = sort_timestamps(&timestamps).ok_or_else(invalid)?;
        let rows = positions
            .into_iter()
            .map(|i| table.rows[i].clone())
            .collect();
        Ok(EvalTable::new(table.columns, table.types, rows))
    }

    fn transform_types(
        &mut self,
        source: MValue,
        changes: MValue,
        culture: Option<MValue>,
    ) -> Result<EvalTable, PowerQueryError> {
        if let Some(c) = culture {
            match c {
                MValue::Scalar(Scalar::Text(s)) if s == "en-US" => {}
                _ => return Err(unsupported()),
            }
        }
        let table = source.into_table()?;
        let mut ops = Vec::new();
        for entry in changes.into_list(None)? {
            let mut pair = entry.into_list(Some(2))?;
            let col_name = pair.remove(0).into_text()?;
            let kind = pair.remove(0).type_name()?;
            ops.push((col_name, kind));
        }
        let names: Vec<String> = ops.iter().map(|(n, _)| n.clone()).collect();
        let indices = column_indices(&table, &names)?;
        self.reserve(table.rows.len(), table.columns.len())?;
        let mut targets: BTreeMap<usize, &'static str> = BTreeMap::new();
        for (&idx, (_, kind)) in indices.iter().zip(&ops) {
            targets.insert(idx, *kind);
        }
        let mut rows = Vec::with_capacity(table.rows.len());
        for row in table.rows {
            self.check()?;
            let mut transformed = row;
            for (&idx, &kind) in &targets {
                let scalar = transformed[idx].clone().into_scalar()?;
                let converted = convert_scalar(scalar, kind)?;
                transformed[idx] = MValue::Scalar(ensure_typed_value(converted, kind)?);
            }
            rows.push(transformed);
        }
        let mut types = table.types;
        for (&idx, &kind) in &targets {
            types[idx] = kind.to_owned();
        }
        Ok(EvalTable::new(table.columns, types, rows))
    }

    fn transform_columns(
        &mut self,
        source: MValue,
        changes: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let mut ops = Vec::new();
        for entry in changes.into_list(None)? {
            let mut parts = entry.into_list(None)?;
            if parts.len() != 2 && parts.len() != 3 {
                return Err(invalid());
            }
            let col_name = parts.remove(0).into_text()?;
            let function = parts.remove(0);
            let kind = if let Some(target) = parts.first() {
                target.type_name()?
            } else {
                "any"
            };
            ops.push((col_name, kind, function));
        }
        let names: Vec<String> = ops.iter().map(|(n, _, _)| n.clone()).collect();
        let indices = column_indices(&table, &names)?;
        self.reserve(table.rows.len(), table.columns.len())?;
        let mut targets: BTreeMap<usize, (&'static str, MValue)> = BTreeMap::new();
        for (&idx, (_, kind, func)) in indices.iter().zip(ops) {
            targets.insert(idx, (kind, func));
        }
        let mut rows = Vec::with_capacity(table.rows.len());
        for row in table.rows {
            self.check()?;
            let mut transformed = row;
            for (&idx, (kind, func)) in &targets {
                let applied = self.apply(func, transformed[idx].clone())?;
                transformed[idx] =
                    MValue::Scalar(ensure_typed_value(applied.into_scalar()?, kind)?);
            }
            rows.push(transformed);
        }
        let mut types = table.types;
        for (&idx, (kind, _)) in &targets {
            types[idx] = (*kind).to_owned();
        }
        Ok(EvalTable::new(table.columns, types, rows))
    }

    fn apply(&mut self, function: &MValue, argument: MValue) -> Result<MValue, PowerQueryError> {
        let MValue::Each { expr, scope } = function else {
            return Err(unsupported());
        };
        let child = Scope::child_each(Rc::clone(scope), argument);
        self.eval(expr, &child)
    }

    fn filter_rows(
        &mut self,
        source: MValue,
        predicate: MValue,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        self.reserve(table.rows.len(), table.columns.len())?;
        if !matches!(predicate, MValue::Each { .. }) {
            return Err(unsupported());
        }
        let mut kept = Vec::new();
        for row in table.rows {
            let mut record = BTreeMap::new();
            for (name, cell) in table.columns.iter().zip(&row) {
                record.insert(name.clone(), cell.clone());
            }
            if self
                .apply(&predicate, MValue::Record(record))?
                .as_logical()?
            {
                kept.push(row);
            }
        }
        Ok(EvalTable::new(table.columns, table.types, kept))
    }

    fn add_column(
        &mut self,
        source: MValue,
        column: MValue,
        function: MValue,
        target: Option<MValue>,
    ) -> Result<EvalTable, PowerQueryError> {
        let table = source.into_table()?;
        let name = column.into_text()?;
        if name.is_empty()
            || table.columns.iter().any(|existing| existing == &name)
            || !matches!(function, MValue::Each { .. })
        {
            return Err(invalid());
        }
        let kind = match target {
            None => "any",
            Some(ref t) => t.type_name()?,
        };
        self.reserve(table.rows.len(), table.columns.len() + 1)?;
        let mut rows = Vec::with_capacity(table.rows.len());
        for row in table.rows {
            let mut record = BTreeMap::new();
            for (col_name, cell) in table.columns.iter().zip(&row) {
                record.insert(col_name.clone(), cell.clone());
            }
            let value = self
                .apply(&function, MValue::Record(record))?
                .into_scalar()?;
            let typed = ensure_typed_value(value, kind)?;
            let mut next = row;
            next.push(MValue::Scalar(typed));
            rows.push(next);
        }
        let mut columns = table.columns;
        columns.push(name);
        let mut types = table.types;
        types.push(kind.to_owned());
        Ok(EvalTable::new(columns, types, rows))
    }
}

fn validate_columns(names: &[String]) -> Result<(), PowerQueryError> {
    let mut seen = HashSet::with_capacity(names.len());
    for name in names {
        if name.is_empty() || !seen.insert(name.as_str()) {
            return Err(invalid());
        }
    }
    Ok(())
}

fn column_name_list(value: MValue) -> Result<Vec<String>, PowerQueryError> {
    match value {
        MValue::Scalar(Scalar::Text(s)) => Ok(vec![s]),
        MValue::List(items) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                names.push(item.into_text()?);
            }
            Ok(names)
        }
        _ => Err(invalid()),
    }
}

fn column_indices(table: &EvalTable, names: &[String]) -> Result<Vec<usize>, PowerQueryError> {
    let by_name: BTreeMap<&str, usize> = table
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();
    let mut indices = Vec::with_capacity(names.len());
    let mut seen = HashSet::with_capacity(names.len());
    for name in names {
        let &idx = by_name.get(name.as_str()).ok_or_else(invalid)?;
        if !seen.insert(idx) {
            return Err(invalid());
        }
        indices.push(idx);
    }
    Ok(indices)
}

fn scalar_to_row_key(scalar: &Scalar) -> Result<RowKey, PowerQueryError> {
    validate_scalar(scalar)?;
    Ok(match scalar {
        Scalar::Null => RowKey::Null,
        Scalar::Bool(b) => RowKey::Logical(*b),
        Scalar::Int(i) => {
            let f = *i as f64;
            RowKey::Number(if f == 0.0 { 0 } else { f.to_bits() })
        }
        Scalar::Float(f) => RowKey::Number(if *f == 0.0 { 0 } else { f.to_bits() }),
        Scalar::Text(s) => RowKey::Text(s.clone()),
        Scalar::Date(d) => RowKey::Text(d.format("%Y-%m-%d").to_string()),
        Scalar::DateTime(dt) => RowKey::Text(format_naive_datetime(dt)),
        Scalar::DateTimeZone(dt) => RowKey::Text(format_utc_datetime(dt)),
    })
}

fn integer_divide(left: Scalar, right: Scalar) -> Result<Scalar, PowerQueryError> {
    if matches!(left, Scalar::Null) || matches!(right, Scalar::Null) {
        return Ok(Scalar::Null);
    }
    let l = left
        .as_f64()
        .ok_or_else(invalid)
        .and_then(validate_number)?;
    let r = right
        .as_f64()
        .ok_or_else(invalid)
        .and_then(validate_number)?;
    if r == 0.0 {
        return Err(invalid());
    }
    let q = (l / r).trunc();
    if !q.is_finite() || q.abs() > MAX_EXACT_INTEGER as f64 {
        return Err(invalid());
    }
    Ok(Scalar::Int(q as i64))
}

fn add_days(value: Scalar, days: Scalar) -> Result<Scalar, PowerQueryError> {
    if matches!(value, Scalar::Null) || matches!(days, Scalar::Null) {
        return Ok(Scalar::Null);
    }
    let count = days
        .as_f64()
        .ok_or_else(invalid)
        .and_then(validate_number)?;
    if count.fract() != 0.0 {
        return Err(unsupported());
    }
    let delta = TimeDelta::try_days(count as i64).ok_or_else(invalid)?;
    match value {
        Scalar::Date(d) => d
            .checked_add_signed(delta)
            .map(Scalar::Date)
            .ok_or_else(invalid),
        Scalar::DateTime(dt) => dt
            .checked_add_signed(delta)
            .map(Scalar::DateTime)
            .ok_or_else(invalid),
        Scalar::DateTimeZone(dt) => dt
            .checked_add_signed(delta)
            .map(Scalar::DateTimeZone)
            .ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

struct StrictJsonSeed;

impl<'de> DeserializeSeed<'de> for StrictJsonSeed {
    type Value = MValue;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StrictJsonSeed {
    type Value = MValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a valid JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(MValue::Scalar(Scalar::Null))
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(MValue::Scalar(Scalar::Bool(value)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        validate_int(value)
            .map(|i| MValue::Scalar(Scalar::Int(i)))
            .map_err(|_| E::custom("integer out of range"))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        if value > MAX_EXACT_INTEGER as u64 {
            return Err(E::custom("integer out of range"));
        }
        Ok(MValue::Scalar(Scalar::Int(value as i64)))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        validate_number(value)
            .map(|f| MValue::Scalar(Scalar::Float(f)))
            .map_err(|_| E::custom("number out of range"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(MValue::Scalar(Scalar::Text(value.to_owned())))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(StrictJsonSeed)? {
            items.push(item);
        }
        Ok(MValue::List(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut record = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if record.contains_key(&key) {
                return Err(de::Error::custom("duplicate key"));
            }
            let value = map.next_value_seed(StrictJsonSeed)?;
            record.insert(key, value);
        }
        Ok(MValue::Record(record))
    }
}
