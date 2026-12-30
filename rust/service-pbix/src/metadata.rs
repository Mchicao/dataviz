use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use dataviz_pycompat::{casefold, is_space};
use dataviz_service_migration::calculation_items::{CalculationGroup, CalculationItems};
use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use tempfile::NamedTempFile;

use crate::error::{DecodeBudget, PbixModelError, PbixResult, invalid_measure_expression};
use crate::schema::{dax_references_table, is_binary, scan_dax_measure_references};

const SQL_STEPS_PER_CHECK: i32 = 10_000;

pub struct TempSqliteDb {
    conn: Connection,
    _file: NamedTempFile,
}

impl TempSqliteDb {
    pub fn open_from_bytes(bytes: &[u8], budget: &DecodeBudget) -> PbixResult<Self> {
        let mut temp = NamedTempFile::new().map_err(|_| PbixModelError::failed("TempFileError"))?;
        temp.write_all(bytes)
            .map_err(|_| PbixModelError::failed("TempFileError"))?;
        temp.as_file()
            .sync_all()
            .map_err(|_| PbixModelError::failed("TempFileError"))?;
        let uri = sqlite_immutable_uri(temp.path())?;
        let sql_error = |_| PbixModelError::invalid("SQLError");
        let mut conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(sql_error)?;
        let limit = budget.clone();
        conn.progress_handler(
            SQL_STEPS_PER_CHECK,
            Some(move || limit.check_deadline().is_err()),
        )
        .map_err(sql_error)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)
            .map_err(sql_error)?;
        let _ = conn.execute_batch("PRAGMA query_only = ON;");
        Ok(Self { conn, _file: temp })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

fn sqlite_immutable_uri(path: &Path) -> PbixResult<String> {
    let raw = path
        .to_str()
        .ok_or_else(|| PbixModelError::invalid("invalid_path"))?;
    let normalized = raw.replace('\\', "/");
    let mut encoded = String::with_capacity(normalized.len() + 32);
    encoded.push_str("file:");
    if !normalized.starts_with('/') {
        encoded.push_str("///");
    } else {
        encoded.push_str("//");
    }
    for byte in normalized.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(char::from(byte));
            }
            _ => {
                encoded.push('%');
                let hi = char::from_digit(u32::from(byte >> 4), 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase();
                let lo = char::from_digit(u32::from(byte & 0x0f), 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase();
                encoded.push(hi);
                encoded.push(lo);
            }
        }
    }
    encoded.push_str("?mode=ro&immutable=1");
    Ok(encoded)
}

fn map_type(code: i64) -> Option<&'static str> {
    match code {
        2 => Some("string"),
        6 => Some("int64"),
        8 => Some("double"),
        9 => Some("dateTime"),
        10 => Some("decimal"),
        11 => Some("boolean"),
        _ => None,
    }
}

fn unsupported_type_reason(code: i64) -> &'static str {
    match code {
        19 => "column_data_type_unknown",
        20 => "column_data_type_variant",
        _ => "column_data_type_other",
    }
}

fn map_summary(code: i64) -> Option<&'static str> {
    match code {
        1 => Some("default"),
        2 => Some("none"),
        3 => Some("sum"),
        4 => Some("min"),
        5 => Some("max"),
        6 => Some("count"),
        7 => Some("average"),
        8 => Some("distinctCount"),
        _ => None,
    }
}

fn map_cardinality(code: i64) -> Option<&'static str> {
    match code {
        1 => Some("one"),
        2 => Some("many"),
        _ => None,
    }
}

fn model_mode_reason(mode: i64) -> &'static str {
    match mode {
        1 => "model_mode_direct_query",
        2 => "model_mode_push",
        4 => "model_mode_dual",
        5 => "model_mode_direct_lake",
        _ => "model_mode_other",
    }
}

fn column_state_reason(state: i64) -> &'static str {
    match state {
        3 => "column_state_no_data",
        4 => "column_state_calc_needed",
        5 | 7 | 8 | 10 => "column_state_error",
        _ => "column_state_other",
    }
}

fn partition_type_source(kind: i64) -> Option<&'static str> {
    match kind {
        1 => Some("query"),
        2 => Some("calculated"),
        4 => Some("m"),
        _ => None,
    }
}

fn partition_type_reason(kind: i64) -> &'static str {
    match kind {
        1 => "partition_type_query",
        3 => "partition_type_none",
        5 => "partition_type_entity",
        6 => "partition_type_calc_group",
        7 => "partition_type_inferred",
        _ => "partition_type_other",
    }
}

fn partition_mode_reason(mode: i64) -> &'static str {
    match mode {
        1 => "partition_mode_direct_query",
        3 => "partition_mode_push",
        4 => "partition_mode_dual",
        5 => "partition_mode_direct_lake",
        _ => "partition_mode_other",
    }
}

fn partition_state_reason(state: i64) -> &'static str {
    match state {
        3 => "partition_state_no_data",
        5 | 7 | 8 | 10 => "partition_state_error",
        _ => "partition_state_other",
    }
}

fn measure_state_reason(state: i64) -> &'static str {
    match state {
        3 => "measure_state_no_data",
        4 => "measure_state_calc_needed",
        5 => "measure_state_semantic_error",
        7 => "measure_state_evaluation_error",
        8 => "measure_state_dependency_error",
        10 => "measure_state_syntax_error",
        _ => "measure_state_other",
    }
}

fn relationship_state_reason(state: i64) -> &'static str {
    match state {
        3 => "relationship_state_no_data",
        5 | 7 | 8 | 10 => "relationship_state_error",
        _ => "relationship_state_other",
    }
}

fn validate_nonempty_text(value: Option<String>) -> PbixResult<String> {
    let text = value.ok_or_else(|| PbixModelError::invalid("empty_text"))?;
    if text.chars().all(is_space) || text.contains('\0') {
        return Err(PbixModelError::invalid("empty_text"));
    }
    Ok(text)
}

pub(crate) fn is_nonempty_text_str(value: &str) -> bool {
    !value.chars().all(is_space) && !value.contains('\0')
}

fn ensure_unique_names(names: impl IntoIterator<Item = String>) -> PbixResult<()> {
    let mut seen = HashSet::new();
    for name in names {
        if !is_nonempty_text_str(&name) {
            return Err(PbixModelError::invalid("empty_text"));
        }
        if !seen.insert(casefold(&name)) {
            return Err(PbixModelError::invalid("duplicate_name"));
        }
    }
    Ok(())
}

pub(crate) fn row_opt_string(row: &rusqlite::Row<'_>, idx: usize) -> PbixResult<Option<String>> {
    match row
        .get_ref(idx)
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        ValueRef::Null => Ok(None),
        ValueRef::Text(bytes) => {
            let s =
                std::str::from_utf8(bytes).map_err(|_| PbixModelError::invalid("empty_text"))?;
            Ok(Some(s.to_owned()))
        }
        _ => Err(PbixModelError::invalid("empty_text")),
    }
}

pub(crate) fn row_opt_i64(row: &rusqlite::Row<'_>, idx: usize) -> PbixResult<Option<i64>> {
    match row
        .get_ref(idx)
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(v) => Ok(Some(v)),
        _ => Ok(None),
    }
}

pub(crate) fn row_opt_f64(row: &rusqlite::Row<'_>, idx: usize) -> PbixResult<Option<f64>> {
    match row
        .get_ref(idx)
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(v) => Ok(Some(v as f64)),
        ValueRef::Real(v) => Ok(Some(v)),
        _ => Ok(None),
    }
}

fn extract_roles(conn: &Connection) -> PbixResult<Vec<Value>> {
    let sql_error = |_| PbixModelError::invalid("SQLError");
    let mut roles: Vec<(i64, Value)> = Vec::new();
    let mut statement = conn
        .prepare("SELECT ID,Name,ModelPermission FROM [Role] ORDER BY ID")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let unreadable = || PbixModelError::security("security_role");
        let id = row_opt_i64(row, 0)?.ok_or_else(unreadable)?;
        let name = row_opt_string(row, 1)?
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(unreadable)?;
        let permission = match row_opt_i64(row, 2)? {
            Some(2) => "read",
            Some(3) => "readRefresh",
            Some(5) => "administrator",
            _ => "none",
        };
        roles.push((
            id,
            json!({"name": name, "modelPermission": permission, "tablePermissions": []}),
        ));
    }
    ensure_unique_names(
        roles
            .iter()
            .filter_map(|(_, role)| role["name"].as_str().map(str::to_owned)),
    )?;
    let object_permission = if table_has_column(conn, "TablePermission", "MetadataPermission")? {
        "COALESCE(p.MetadataPermission,0)<>0"
    } else {
        "0"
    };
    let sql = format!(
        "SELECT p.RoleID,t.Name,p.FilterExpression,{object_permission},\
         EXISTS(SELECT 1 FROM ColumnPermission c WHERE c.TablePermissionID=p.ID) \
         FROM TablePermission p LEFT JOIN [Table] t ON t.ID=p.TableID ORDER BY p.ID"
    );
    let mut statement = conn.prepare(&sql).map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let unreadable = || PbixModelError::security("security_table_permission");
        let owner = row_opt_i64(row, 0)?.ok_or_else(unreadable)?;
        let table = row_opt_string(row, 1)?.ok_or_else(unreadable)?;
        let role = roles
            .iter_mut()
            .find(|(id, _)| *id == owner)
            .map(|(_, role)| role)
            .ok_or_else(unreadable)?;
        if row_opt_i64(row, 3)?.unwrap_or(0) != 0 || row_opt_i64(row, 4)?.unwrap_or(0) != 0 {
            role["objectPermissions"] = json!(true);
        }
        role["tablePermissions"]
            .as_array_mut()
            .ok_or_else(unreadable)?
            .push(json!({
                "name": table,
                "filterExpression": row_opt_string(row, 2)?.unwrap_or_default(),
            }));
    }
    Ok(roles.into_iter().map(|(_, role)| role).collect())
}

pub(crate) fn table_has_column(conn: &Connection, table: &str, column: &str) -> PbixResult<bool> {
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut rows = stmt
        .query([])
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    while let Some(row) = rows
        .next()
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        if row_opt_string(row, 1)?.as_deref() == Some(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sqlite_table_exists(conn: &Connection, table: &str) -> PbixResult<bool> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1")
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    stmt.exists([table])
        .map_err(|_| PbixModelError::invalid("SQLError"))
}

#[derive(Debug)]
pub struct ExtractedMetadata {
    pub model: Value,
    pub counts: Vec<usize>,
}

pub struct MetadataLimits {
    pub max_tables: usize,
    pub max_rows: usize,
    pub max_cells: usize,
}

fn calculation_group_tables(conn: &Connection) -> PbixResult<HashMap<i64, bool>> {
    let sql_error = |_| PbixModelError::invalid("SQLError");
    conn.prepare(
        "SELECT g.TableID,EXISTS(SELECT 1 FROM Measure m WHERE m.TableID=g.TableID) \
         FROM CalculationGroup g",
    )
    .map_err(sql_error)?
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
    .map_err(sql_error)?
    .collect::<Result<_, _>>()
    .map_err(sql_error)
}

type NamedRow = (i64, Option<String>, Option<String>);

fn calculation_items(conn: &Connection) -> PbixResult<CalculationItems> {
    let sql_error = |_| PbixModelError::invalid("SQLError");
    let read = |sql: &str| -> PbixResult<Vec<NamedRow>> {
        conn.prepare(sql)
            .map_err(sql_error)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(sql_error)?
            .collect::<Result<_, _>>()
            .map_err(sql_error)
    };
    let mut groups: BTreeMap<i64, CalculationGroup> = BTreeMap::new();
    for (id, name, _) in
        read("SELECT t.ID,t.Name,NULL FROM [Table] t JOIN CalculationGroup g ON g.TableID=t.ID")?
    {
        groups.entry(id).or_default().table = name.unwrap_or_default();
    }
    for (id, name, source) in read(
        "SELECT c.TableID,COALESCE(c.ExplicitName,c.InferredName),c.SourceColumn FROM [Column] c \
         JOIN CalculationGroup g ON g.TableID=c.TableID WHERE c.Type<>3",
    )? {
        let columns = &mut groups.entry(id).or_default().columns;
        columns.extend(name.map(|name| (name, source)));
    }
    if sqlite_table_exists(conn, "CalculationItem")? {
        for (id, name, expression) in read(
            "SELECT g.TableID,i.Name,i.Expression FROM CalculationItem i \
             JOIN CalculationGroup g ON g.ID=i.CalculationGroupID WHERE i.State=1",
        )? {
            let items = &mut groups.entry(id).or_default().items;
            items.extend(name.zip(expression));
        }
    }
    if sqlite_table_exists(conn, "CalculationExpression")? {
        for (id, _, expression) in read(
            "SELECT g.TableID,NULL,e.Expression FROM CalculationExpression e \
             JOIN CalculationGroup g ON g.ID=e.CalculationGroupID",
        )? {
            let selections = &mut groups.entry(id).or_default().selections;
            selections.push(expression.unwrap_or_default());
        }
    }
    let measures = read("SELECT ID,Name,NULL FROM Measure")?;
    let measures: Vec<String> = measures
        .into_iter()
        .filter_map(|(_, name, _)| name)
        .collect();
    Ok(CalculationItems::new(
        groups.into_values().collect(),
        &measures,
    ))
}

fn model_culture(conn: &Connection) -> Option<String> {
    conn.query_row("SELECT Culture FROM Model", [], |row| {
        row.get::<_, Option<String>>(0)
    })
    .ok()
    .flatten()
    .filter(|culture| !culture.is_empty())
}

pub fn extract_metadata(
    conn: &Connection,
    limits: &MetadataLimits,
) -> PbixResult<ExtractedMetadata> {
    let mut mode_stmt = conn
        .prepare("SELECT DefaultMode FROM Model")
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let modes: Vec<i64> = mode_stmt
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(|_| PbixModelError::invalid("SQLError"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    if modes.len() != 1 {
        return Err(PbixModelError::invalid("model_row_count"));
    }
    if modes[0] != 0 {
        return Err(PbixModelError::unsupported(model_mode_reason(modes[0])));
    }
    let culture = model_culture(conn);
    let group_ids = calculation_group_tables(conn)?;
    let mut group_names: Vec<String> = Vec::new();

    let mut table_stmt = conn
        .prepare("SELECT ID,Name,IsHidden FROM [Table] WHERE SystemFlags<>1 ORDER BY ID")
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let raw_tables: Vec<(i64, String, bool)> = {
        let mut rows = table_stmt
            .query([])
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        let mut list = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|_| PbixModelError::invalid("SQLError"))?
        {
            let tid = row_opt_i64(row, 0)?.ok_or_else(|| PbixModelError::invalid("SQLError"))?;
            let name = row_opt_string(row, 1)?.unwrap_or_default();
            let hidden = row_opt_i64(row, 2)?.unwrap_or(0) != 0;
            list.push((tid, name, hidden));
        }
        list
    };

    let mut table_order: Vec<i64> = Vec::new();
    let mut table_map: HashMap<i64, Value> = HashMap::new();
    let mut table_names_by_id: HashMap<i64, String> = HashMap::new();
    let mut col_names: HashMap<(i64, i64), String> = HashMap::new();
    let mut omitted_ids: HashSet<(i64, i64)> = HashSet::new();
    let mut counts: Vec<usize> = Vec::new();
    let mut total_rows = 0usize;
    let mut total_cells = 0usize;

    for (tid, tname, hidden) in raw_tables {
        if table_map.len() >= limits.max_tables {
            return Err(PbixModelError::budget("max_tables"));
        }
        let group_with_measures = group_ids.get(&tid).copied();
        if group_with_measures.is_some() {
            group_names.push(validate_nonempty_text(Some(tname.clone()))?);
        }
        if group_with_measures == Some(false) {
            continue;
        }
        let ((columns, omitted), (partitions, count)) = if group_with_measures.is_some() {
            Default::default()
        } else {
            let columns = extract_columns(conn, tid, &mut col_names, &mut omitted_ids)?;
            let partitions = extract_partitions(conn, tid, !columns.0.is_empty())?;
            (columns, partitions)
        };
        let has_columns = !columns.is_empty();
        if has_columns {
            total_rows = total_rows
                .checked_add(count)
                .filter(|&r| r <= limits.max_rows)
                .ok_or_else(|| PbixModelError::budget("max_rows"))?;
            let table_cells = count
                .checked_mul(columns.len())
                .ok_or_else(|| PbixModelError::budget("max_cells"))?;
            total_cells = total_cells
                .checked_add(table_cells)
                .filter(|&c| c <= limits.max_cells)
                .ok_or_else(|| PbixModelError::budget("max_cells"))?;
        }
        counts.push(if has_columns { count } else { 0 });
        table_names_by_id.insert(tid, tname.clone());
        table_order.push(tid);
        let mut table = json!({
            "name": tname,
            "isHidden": hidden,
            "columns": columns,
            "measures": [],
            "partitions": partitions,
        });
        if !omitted.is_empty() {
            table["omittedColumns"] = omitted.into();
        }
        table_map.insert(tid, table);
    }

    if table_order.is_empty() {
        return Err(PbixModelError::unsupported("model_no_tables"));
    }

    if sqlite_table_exists(conn, "Hierarchy")? {
        let mut h_stmt = conn
            .prepare(
                "SELECT h.TableID,h.ID,h.Name,l.Name,l.ColumnID FROM [Hierarchy] h \
                 JOIN [Level] l ON l.HierarchyID=h.ID ORDER BY h.ID,l.Ordinal",
            )
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        let mut h_rows = h_stmt
            .query([])
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        let mut h_indices: HashMap<(i64, i64), usize> = HashMap::new();
        while let Some(row) = h_rows
            .next()
            .map_err(|_| PbixModelError::invalid("SQLError"))?
        {
            let Some(tid) = row_opt_i64(row, 0)? else {
                continue;
            };
            if !table_map.contains_key(&tid) || group_ids.contains_key(&tid) {
                continue;
            }
            let hid = row_opt_i64(row, 1)?.ok_or_else(|| PbixModelError::invalid("SQLError"))?;
            let h_name = validate_nonempty_text(row_opt_string(row, 2)?)?;
            let l_name = validate_nonempty_text(row_opt_string(row, 3)?)?;
            let cid = row_opt_i64(row, 4)?.unwrap_or(0);
            let col_name = col_names.get(&(tid, cid)).cloned();
            let tbl = table_map
                .get_mut(&tid)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| PbixModelError::invalid("SQLError"))?;
            let hierarchies = tbl
                .entry("hierarchies")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| PbixModelError::invalid("SQLError"))?;
            let idx = if let Some(&existing) = h_indices.get(&(tid, hid)) {
                existing
            } else {
                let new_idx = hierarchies.len();
                hierarchies.push(json!({"name": h_name, "levels": []}));
                h_indices.insert((tid, hid), new_idx);
                new_idx
            };
            if let Some(levels) = hierarchies[idx]
                .get_mut("levels")
                .and_then(Value::as_array_mut)
            {
                levels.push(json!({"name": l_name, "column": col_name}));
            }
        }
    }

    ensure_unique_names(
        table_order
            .iter()
            .filter_map(|id| table_names_by_id.get(id).cloned()),
    )?;

    let mut table_columns_cf: HashSet<(String, String)> = HashSet::new();
    for tid in &table_order {
        let t_cf = casefold(&table_names_by_id[tid]);
        if let Some(cols) = table_map[tid].get("columns").and_then(Value::as_array) {
            for col in cols {
                if let Some(cname) = col.get("name").and_then(Value::as_str) {
                    table_columns_cf.insert((t_cf.clone(), casefold(cname)));
                }
            }
        }
    }

    let groups_cf: HashSet<String> = group_names.iter().map(|name| casefold(name)).collect();
    let items = if groups_cf.is_empty() {
        None
    } else {
        Some(calculation_items(conn)?)
    };
    let mut seen_measures: HashSet<String> = HashSet::new();
    let mut measure_locations: HashMap<String, (i64, usize)> = HashMap::new();
    let mut raw_expressions: HashMap<String, String> = HashMap::new();
    let mut invalid_reasons: HashMap<String, String> = HashMap::new();

    {
        let mut m_stmt = conn
            .prepare(
                "SELECT TableID,Name,Expression,FormatString,IsHidden,State \
                 FROM Measure ORDER BY ID",
            )
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        let mut rows = m_stmt
            .query([])
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        while let Some(row) = rows
            .next()
            .map_err(|_| PbixModelError::invalid("SQLError"))?
        {
            let tid = row_opt_i64(row, 0)?.ok_or_else(|| PbixModelError::invalid("SQLError"))?;
            if !table_map.contains_key(&tid) {
                return Err(PbixModelError::invalid("measure_unknown_table"));
            }
            let measure_name = validate_nonempty_text(row_opt_string(row, 1)?)?;
            let name_cf = casefold(&measure_name);
            let table_cf = casefold(&table_names_by_id[&tid]);
            if seen_measures.contains(&name_cf)
                || table_columns_cf.contains(&(table_cf, name_cf.clone()))
            {
                return Err(PbixModelError::invalid("duplicate_name"));
            }
            seen_measures.insert(name_cf.clone());

            let expr_ref = row
                .get_ref(2)
                .map_err(|_| PbixModelError::invalid("SQLError"))?;
            let fmt_ref = row
                .get_ref(3)
                .map_err(|_| PbixModelError::invalid("SQLError"))?;
            let hidden_ref = row
                .get_ref(4)
                .map_err(|_| PbixModelError::invalid("SQLError"))?;
            let state_ref = row
                .get_ref(5)
                .map_err(|_| PbixModelError::invalid("SQLError"))?;

            let mut invalid_reason: Option<String> = None;
            match state_ref {
                ValueRef::Integer(1) => {}
                ValueRef::Integer(other) => {
                    invalid_reason = Some(measure_state_reason(other).to_owned());
                }
                _ => {
                    invalid_reason = Some("measure_state_other".to_owned());
                }
            }

            let mut expr_str = match expr_ref {
                ValueRef::Text(b) => std::str::from_utf8(b).ok().map(str::to_owned),
                _ => None,
            };
            let inlined = items.as_ref().zip(expr_str.as_deref());
            if let Some(inlined) = inlined.and_then(|(items, expr)| items.inlined(expr)) {
                expr_str = Some(inlined);
            }
            let fmt_str = match fmt_ref {
                ValueRef::Null => Some(String::new()),
                ValueRef::Text(b) => std::str::from_utf8(b).ok().map(str::to_owned),
                _ => None,
            };
            let hidden_val = match hidden_ref {
                ValueRef::Null => Some(false),
                ValueRef::Integer(0) => Some(false),
                ValueRef::Integer(1) => Some(true),
                _ => None,
            };

            if invalid_reason.is_none() {
                if expr_str.as_deref().is_none_or(|s| !is_nonempty_text_str(s)) {
                    invalid_reason = Some("measure_invalid_expression".to_owned());
                } else if fmt_str.as_deref().is_none_or(|s| s.contains('\0')) {
                    invalid_reason = Some("measure_invalid_format".to_owned());
                } else if hidden_val.is_none() {
                    invalid_reason = Some("measure_invalid_metadata".to_owned());
                } else if !groups_cf.is_empty()
                    && expr_str
                        .as_deref()
                        .is_some_and(|expr| dax_references_table(expr, &groups_cf))
                {
                    invalid_reason = Some("measure_calculation_group".to_owned());
                }
            }

            let measure_val = if let Some(reason) = invalid_reason {
                let safe_fmt = fmt_str.filter(|s| !s.contains('\0')).unwrap_or_default();
                let safe_hidden = hidden_val.unwrap_or(false);
                let marker = invalid_measure_expression(&reason)?;
                invalid_reasons.insert(name_cf.clone(), reason.clone());
                json!({
                    "name": measure_name,
                    "expression": marker,
                    "formatString": safe_fmt,
                    "isHidden": safe_hidden,
                    "invalidReason": reason,
                })
            } else {
                let expr = expr_str.unwrap_or_default();
                let fmt = fmt_str.unwrap_or_default();
                let hidden = hidden_val.unwrap_or(false);
                raw_expressions.insert(name_cf.clone(), expr.clone());
                json!({
                    "name": measure_name,
                    "expression": expr,
                    "formatString": fmt,
                    "isHidden": hidden,
                })
            };

            let measures = table_map
                .get_mut(&tid)
                .and_then(|t| t.get_mut("measures"))
                .and_then(Value::as_array_mut)
                .ok_or_else(|| PbixModelError::invalid("SQLError"))?;
            let idx = measures.len();
            measures.push(measure_val);
            measure_locations.insert(name_cf, (tid, idx));
        }
    }

    if !invalid_reasons.is_empty() {
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
        let (grouped, mut broken): (Vec<String>, Vec<String>) = invalid_reasons
            .keys()
            .cloned()
            .partition(|name_cf| invalid_reasons[name_cf].as_str() == "measure_calculation_group");
        for (name_cf, expr) in &raw_expressions {
            match scan_dax_measure_references(expr, &seen_measures, &table_columns_cf, None) {
                None => {
                    invalid_reasons
                        .insert(name_cf.clone(), "measure_state_dependency_error".to_owned());
                    broken.push(name_cf.clone());
                }
                Some(refs) => {
                    for target_cf in refs {
                        dependents
                            .entry(target_cf)
                            .or_default()
                            .push(name_cf.clone());
                    }
                }
            }
        }
        for (mut queue, reason) in [
            (broken, "measure_state_dependency_error"),
            (grouped, "measure_calculation_group"),
        ] {
            while let Some(invalid_cf) = queue.pop() {
                for dep_cf in dependents.get(&invalid_cf).into_iter().flatten() {
                    if !invalid_reasons.contains_key(dep_cf) {
                        invalid_reasons.insert(dep_cf.clone(), reason.to_owned());
                        queue.push(dep_cf.clone());
                    }
                }
            }
        }
        for (dep_cf, reason) in &invalid_reasons {
            if raw_expressions.contains_key(dep_cf)
                && let Some(&(tid, idx)) = measure_locations.get(dep_cf)
                && let Some(m) = table_map
                    .get_mut(&tid)
                    .and_then(|t| t.get_mut("measures"))
                    .and_then(Value::as_array_mut)
                    .and_then(|arr| arr.get_mut(idx))
                    .and_then(Value::as_object_mut)
            {
                m.insert(
                    "expression".to_owned(),
                    Value::String(invalid_measure_expression(reason)?),
                );
                m.insert("invalidReason".to_owned(), Value::String(reason.clone()));
            }
        }
        let blocking: HashSet<String> = invalid_reasons
            .iter()
            .filter(|(_, reason)| reason.as_str() != "measure_calculation_group")
            .map(|(name_cf, _)| name_cf.clone())
            .collect();
        for tid in &table_order {
            let t_cf = casefold(&table_names_by_id[tid]);
            if let Some(cols) = table_map[tid].get("columns").and_then(Value::as_array) {
                for col in cols {
                    if col.get("type").and_then(Value::as_str) != Some("calculated") {
                        continue;
                    }
                    let expr = col
                        .get("expression")
                        .and_then(Value::as_str)
                        .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
                    let refs = scan_dax_measure_references(
                        expr,
                        &seen_measures,
                        &table_columns_cf,
                        Some(&t_cf),
                    );
                    if refs.is_none_or(|r| !r.is_disjoint(&blocking)) {
                        return Err(PbixModelError::unsupported("column_state_error"));
                    }
                }
            }
        }
    }

    let mut has_data_table = false;
    for tid in &table_order {
        let cols_empty = table_map[tid]
            .get("columns")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        let measures_empty = table_map[tid]
            .get("measures")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        if cols_empty && measures_empty {
            return Err(PbixModelError::unsupported("table_no_columns"));
        }
        if !cols_empty {
            has_data_table = true;
        }
    }
    if !has_data_table {
        return Err(PbixModelError::unsupported("model_no_data_tables"));
    }

    let mut expressions = Vec::new();
    let mut expr_names = Vec::new();
    {
        let mut e_stmt = conn
            .prepare("SELECT Name,Kind,Expression FROM Expression ORDER BY ID")
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        let mut rows = e_stmt
            .query([])
            .map_err(|_| PbixModelError::invalid("SQLError"))?;
        while let Some(row) = rows
            .next()
            .map_err(|_| PbixModelError::invalid("SQLError"))?
        {
            let name = row_opt_string(row, 0)?.unwrap_or_default();
            let kind = row_opt_i64(row, 1)?.unwrap_or(-1);
            if kind != 0 {
                return Err(PbixModelError::unsupported("expression_kind_other"));
            }
            let expression = validate_nonempty_text(row_opt_string(row, 2)?)?;
            expr_names.push(name.clone());
            expressions.push(json!({"name": name, "kind": "m", "expression": expression}));
        }
    }
    ensure_unique_names(expr_names)?;

    let relationships = extract_relationships(
        conn,
        &table_map,
        &table_names_by_id,
        &col_names,
        &omitted_ids,
    )?;

    let ordered_tables: Vec<Value> = table_order
        .into_iter()
        .filter_map(|id| table_map.remove(&id))
        .collect();

    let mut model = json!({
        "tables": ordered_tables,
        "relationships": relationships,
        "expressions": expressions,
    });
    let roles = extract_roles(conn)?;
    if !roles.is_empty() {
        model["roles"] = roles.into();
    }
    if !group_names.is_empty() {
        model["calculationGroups"] = group_names.into();
    }
    if let Some(culture) = culture {
        model["culture"] = culture.into();
    }
    Ok(ExtractedMetadata { model, counts })
}

fn extract_columns(
    conn: &Connection,
    table_id: i64,
    names: &mut HashMap<(i64, i64), String>,
    omitted_ids: &mut HashSet<(i64, i64)>,
) -> PbixResult<(Vec<Value>, Vec<Value>)> {
    let mut stmt = conn
        .prepare(
            "SELECT ID, COALESCE(ExplicitName,InferredName), Type, State, ExplicitDataType, \
             InferredDataType, SourceColumn, Expression, IsHidden, IsKey, FormatString, \
             SummarizeBy, SortByColumnID \
             FROM [Column] WHERE TableID=?1 AND Type<>3 ORDER BY ID",
        )
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut rows = stmt
        .query([table_id])
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut columns = Vec::new();
    let mut omitted = Vec::new();
    let mut sorts: Vec<(usize, i64)> = Vec::new();
    let mut col_names_list = Vec::new();

    while let Some(row) = rows
        .next()
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        let cid = row_opt_i64(row, 0)?.ok_or_else(|| PbixModelError::invalid("SQLError"))?;
        let name_opt = row_opt_string(row, 1)?;
        let kind = row_opt_i64(row, 2)?.unwrap_or(-1);
        let state = row_opt_i64(row, 3)?.unwrap_or(-1);
        let explicit = row_opt_i64(row, 4)?.unwrap_or(-1);
        let inferred = row_opt_i64(row, 5)?.unwrap_or(-1);
        let source = row_opt_string(row, 6)?;
        let expression = row_opt_string(row, 7)?;
        let hidden = row_opt_i64(row, 8)?.unwrap_or(0) != 0;
        let is_key = row_opt_i64(row, 9)?.unwrap_or(0) != 0;
        let fmt = row_opt_string(row, 10)?.unwrap_or_default();
        let summary = row_opt_i64(row, 11)?.unwrap_or(-1);
        let sort_by = row_opt_i64(row, 12)?;

        let data_type = if explicit == 1 { inferred } else { explicit };
        if is_binary(data_type) {
            let name = validate_nonempty_text(name_opt)?;
            col_names_list.push(name.clone());
            omitted_ids.insert((table_id, cid));
            omitted.push(json!({"name": name, "dataType": "binary"}));
            continue;
        }
        if state != 1 {
            return Err(PbixModelError::unsupported(column_state_reason(state)));
        }
        if !matches!(kind, 1 | 2 | 4) {
            return Err(PbixModelError::unsupported("column_type_other"));
        }
        let type_name = map_type(data_type)
            .ok_or_else(|| PbixModelError::unsupported(unsupported_type_reason(data_type)))?;
        let summary_name = map_summary(summary)
            .ok_or_else(|| PbixModelError::unsupported("column_summarize_by"))?;
        let name = validate_nonempty_text(name_opt)?;
        names.insert((table_id, cid), name.clone());
        col_names_list.push(name.clone());

        let mut col = Map::new();
        col.insert("name".to_owned(), Value::String(name.clone()));
        col.insert("dataType".to_owned(), Value::String(type_name.to_owned()));
        col.insert("isHidden".to_owned(), Value::Bool(hidden));
        col.insert("isKey".to_owned(), Value::Bool(is_key));
        col.insert("formatString".to_owned(), Value::String(fmt));
        col.insert(
            "summarizeBy".to_owned(),
            Value::String(summary_name.to_owned()),
        );
        if kind == 2 {
            let expr = validate_nonempty_text(expression)?;
            col.insert("type".to_owned(), Value::String("calculated".to_owned()));
            col.insert("expression".to_owned(), Value::String(expr));
        } else {
            let src = source.filter(|s| !s.is_empty()).unwrap_or(name);
            col.insert("sourceColumn".to_owned(), Value::String(src));
            if kind == 4 {
                col.insert(
                    "type".to_owned(),
                    Value::String("calculatedTableColumn".to_owned()),
                );
            }
        }
        let idx = columns.len();
        if let Some(sb) = sort_by
            && sb != 0
        {
            sorts.push((idx, sb));
        }
        columns.push(Value::Object(col));
    }

    for (idx, sort_by) in sorts {
        if omitted_ids.contains(&(table_id, sort_by)) {
            continue;
        }
        let target = names
            .get(&(table_id, sort_by))
            .ok_or_else(|| PbixModelError::invalid("missing_sort_by_column"))?;
        if let Some(obj) = columns[idx].as_object_mut() {
            obj.insert("sortByColumn".to_owned(), Value::String(target.clone()));
        }
    }
    ensure_unique_names(col_names_list)?;
    Ok((columns, omitted))
}

fn extract_partitions(
    conn: &Connection,
    table_id: i64,
    has_columns: bool,
) -> PbixResult<(Vec<Value>, usize)> {
    let mut stmt = conn
        .prepare(
            "SELECT p.Name,p.Type,p.Mode,p.State, \
             CASE WHEN p.Type<>1 THEN p.QueryDefinition END,s.RecordCount \
             FROM Partition p LEFT JOIN PartitionStorage ps ON ps.ID=p.PartitionStorageID \
             LEFT JOIN SegmentMapStorage s ON s.ID=ps.SegmentMapStorageID \
             WHERE p.TableID=?1 ORDER BY ps.StoragePosition",
        )
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut rows = stmt
        .query([table_id])
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut partitions = Vec::new();
    let mut names = Vec::new();
    let mut total_rows = 0usize;

    while let Some(row) = rows
        .next()
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        let name = row_opt_string(row, 0)?.unwrap_or_default();
        let kind = row_opt_i64(row, 1)?.unwrap_or(-1);
        let mode = row_opt_i64(row, 2)?.unwrap_or(-1);
        let state = row_opt_i64(row, 3)?.unwrap_or(-1);
        let query = row_opt_string(row, 4)?;
        let count_opt = row_opt_i64(row, 5)?;

        let Some(source_type) = partition_type_source(kind) else {
            return Err(PbixModelError::unsupported(partition_type_reason(kind)));
        };
        if kind == 1 && !has_columns {
            return Err(PbixModelError::unsupported(partition_type_reason(kind)));
        }
        if !matches!(mode, 0 | 2) {
            return Err(PbixModelError::unsupported(partition_mode_reason(mode)));
        }
        if state != 1 {
            return Err(PbixModelError::unsupported(partition_state_reason(state)));
        }
        if has_columns {
            let count = count_opt
                .filter(|&c| c >= 0)
                .ok_or_else(|| PbixModelError::invalid("partition_record_count"))?;
            let count_usize =
                usize::try_from(count).map_err(|_| PbixModelError::budget("max_rows"))?;
            total_rows = total_rows
                .checked_add(count_usize)
                .ok_or_else(|| PbixModelError::budget("max_rows"))?;
        }
        let expression = if kind == 1 {
            String::new()
        } else {
            validate_nonempty_text(query)?
        };
        names.push(name.clone());
        partitions.push(json!({
            "name": name,
            "mode": "import",
            "source": {"type": source_type, "expression": expression},
        }));
    }

    if partitions.is_empty() {
        return Err(PbixModelError::unsupported("table_no_partitions"));
    }
    ensure_unique_names(names)?;
    Ok((partitions, total_rows))
}

fn extract_relationships(
    conn: &Connection,
    tables: &HashMap<i64, Value>,
    table_names: &HashMap<i64, String>,
    col_names: &HashMap<(i64, i64), String>,
    omitted_ids: &HashSet<(i64, i64)>,
) -> PbixResult<Vec<Value>> {
    let mut column_types: HashMap<(i64, String), String> = HashMap::new();
    for (&tid, table) in tables {
        if let Some(cols) = table.get("columns").and_then(Value::as_array) {
            for col in cols {
                if let (Some(n), Some(t)) = (
                    col.get("name").and_then(Value::as_str),
                    col.get("dataType").and_then(Value::as_str),
                ) {
                    column_types.insert((tid, n.to_owned()), t.to_owned());
                }
            }
        }
    }

    let mut stmt = conn
        .prepare(
            "SELECT Name,Type,State,IsActive,CrossFilteringBehavior,FromTableID,FromColumnID, \
             FromCardinality,ToTableID,ToColumnID,ToCardinality,JoinOnDateBehavior \
             FROM Relationship ORDER BY ID",
        )
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut rows = stmt
        .query([])
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut result = Vec::new();
    let mut names = Vec::new();

    while let Some(row) = rows
        .next()
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        let name = row_opt_string(row, 0)?.unwrap_or_default();
        let kind = row_opt_i64(row, 1)?.unwrap_or(-1);
        let state = row_opt_i64(row, 2)?.unwrap_or(-1);
        let active = row_opt_i64(row, 3)?.unwrap_or(-1);
        let cross = row_opt_i64(row, 4)?.unwrap_or(-1);
        let ft = row_opt_i64(row, 5)?.unwrap_or(-1);
        let fc = row_opt_i64(row, 6)?.unwrap_or(-1);
        let fcard = row_opt_i64(row, 7)?.unwrap_or(-1);
        let tt = row_opt_i64(row, 8)?.unwrap_or(-1);
        let tc = row_opt_i64(row, 9)?.unwrap_or(-1);
        let tcard = row_opt_i64(row, 10)?.unwrap_or(-1);
        let join = row_opt_i64(row, 11)?.unwrap_or(-1);

        if omitted_ids.contains(&(ft, fc)) || omitted_ids.contains(&(tt, tc)) {
            continue;
        }
        if kind != 1 {
            return Err(PbixModelError::unsupported("relationship_type_other"));
        }
        if state != 1 {
            return Err(PbixModelError::unsupported(relationship_state_reason(
                state,
            )));
        }
        if !matches!(active, 0 | 1) {
            return Err(PbixModelError::unsupported("relationship_active_other"));
        }
        if !matches!(join, 1 | 2) {
            return Err(PbixModelError::unsupported(
                "relationship_join_on_date_other",
            ));
        }
        let fcard_name = map_cardinality(fcard)
            .ok_or_else(|| PbixModelError::unsupported("relationship_cardinality_other"))?;
        let tcard_name = map_cardinality(tcard)
            .ok_or_else(|| PbixModelError::unsupported("relationship_cardinality_other"))?;
        let cross_name = match cross {
            1 => "oneDirection",
            2 => "bothDirections",
            3 => {
                return Err(PbixModelError::unsupported(
                    "relationship_cross_filter_auto",
                ));
            }
            _ => {
                return Err(PbixModelError::unsupported(
                    "relationship_cross_filter_other",
                ));
            }
        };
        let (Some(from_table), Some(to_table), Some(from_col), Some(to_col)) = (
            table_names.get(&ft),
            table_names.get(&tt),
            col_names.get(&(ft, fc)),
            col_names.get(&(tt, tc)),
        ) else {
            return Err(PbixModelError::invalid("relationship_missing_endpoint"));
        };
        let mut rel = Map::new();
        rel.insert("name".to_owned(), Value::String(name.clone()));
        rel.insert("isActive".to_owned(), Value::Bool(active == 1));
        rel.insert("fromTable".to_owned(), Value::String(from_table.clone()));
        rel.insert("fromColumn".to_owned(), Value::String(from_col.clone()));
        rel.insert("toTable".to_owned(), Value::String(to_table.clone()));
        rel.insert("toColumn".to_owned(), Value::String(to_col.clone()));
        rel.insert(
            "fromCardinality".to_owned(),
            Value::String(fcard_name.to_owned()),
        );
        rel.insert(
            "toCardinality".to_owned(),
            Value::String(tcard_name.to_owned()),
        );
        rel.insert(
            "crossFilteringBehavior".to_owned(),
            Value::String(cross_name.to_owned()),
        );
        if join == 2 {
            let from_dt = column_types
                .get(&(ft, from_col.clone()))
                .map(String::as_str);
            let to_dt = column_types.get(&(tt, to_col.clone())).map(String::as_str);
            if from_dt != Some("dateTime") || to_dt != Some("dateTime") {
                return Err(PbixModelError::unsupported(
                    "relationship_join_date_part_only",
                ));
            }
            rel.insert(
                "joinOnDateBehavior".to_owned(),
                Value::String("datePartOnly".to_owned()),
            );
        }
        names.push(name);
        result.push(Value::Object(rel));
    }
    ensure_unique_names(names)?;
    Ok(result)
}
