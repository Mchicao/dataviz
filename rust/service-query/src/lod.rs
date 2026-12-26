use crate::{
    Expression,
    errors::*,
    fixed::{FIRST_ROW, FIRST_VALUE, contains, over, partition},
    sql::{Sql, arguments},
};
use dataviz_service_core::ServiceResult;
#[derive(Default)]
pub(crate) struct Derived {
    entries: Vec<(Expression, String)>,
}
fn dimensions(e: &Expression, group: &[Expression]) -> ServiceResult<Vec<Expression>> {
    let Some((body, keys)) = e.children.split_first() else {
        return Err(unsupported());
    };
    if !contains(body, &["agg"]) || e.children.iter().any(|e| contains(e, &["lod"])) {
        return Err(unsupported());
    }
    let named = |set: &[Expression], key: &Expression| {
        set.iter().any(|k| {
            k == key || (k.kind == "field_ref" && key.kind == k.kind && k.name == key.name)
        })
    };
    match e.name.as_str() {
        "exclude" => Ok(group.iter().filter(|k| !named(keys, k)).cloned().collect()),
        "include" => Ok(group
            .iter()
            .chain(keys.iter().filter(|k| !named(group, k)))
            .cloned()
            .collect()),
        _ => Err(unsupported()),
    }
}
impl Derived {
    pub fn column(&mut self, sql: &mut Sql<'_>, e: &Expression) -> ServiceResult<String> {
        if e.kind == "field_ref" {
            return sql.expr(e);
        }
        if let Some(i) = self.entries.iter().position(|(k, _)| k == e) {
            return Ok(format!("__snapshot_derived_{i}"));
        }
        let value = match e.kind.as_str() {
            "lod" => {
                let keys = dimensions(e, &sql.query.group_by)?;
                let window = partition(sql, &keys)?;
                over(sql, &e.children[0], &window)?
            }
            FIRST_ROW => {
                let mut keys = sql.query.group_by.clone();
                keys.extend(e.children.iter().cloned());
                format!("row_number() OVER ({})=1", partition(sql, &keys)?)
            }
            "func" | "conditional" | "unary" | "literal" => sql.expr(e)?,
            "binary" if matches!(e.op.as_str(), "and" | "or") => {
                format!("coalesce({},FALSE)", sql.expr(e)?)
            }
            "binary" => sql.expr(e)?,
            _ => return Err(unsupported()),
        };
        let alias = format!("__snapshot_derived_{}", self.entries.len());
        self.entries
            .push((e.clone(), format!("{value} AS {alias}")));
        Ok(alias)
    }
    fn row(&mut self, sql: &mut Sql<'_>, e: &Expression) -> ServiceResult<String> {
        if matches!(e.kind.as_str(), "lod" | FIRST_ROW) {
            return self.column(sql, e);
        }
        if !contains(e, &["lod"]) {
            return sql.expr(e);
        }
        let args = arguments(e, |child| self.row(sql, child))?;
        sql.combine(e, &args)
    }
    pub fn projection(
        &mut self,
        sql: &mut Sql<'_>,
        e: &Expression,
        grouped: bool,
    ) -> ServiceResult<String> {
        let (name, lod, condition) = if e.kind == "lod" && e.name == FIRST_VALUE {
            let col = sql.expr(&e.children[0])?;
            return Ok(if grouped {
                format!("first({col} ORDER BY __snapshot_row)")
            } else {
                col
            });
        } else if e.kind == "lod" {
            let col = self.column(sql, e)?;
            if !grouped {
                return Ok(col);
            }
            if e.name != "include" {
                return Ok(format!("first({col} ORDER BY __snapshot_row)"));
            }
            ("sum", e, None)
        } else if e.kind == "agg"
            && e.children
                .first()
                .is_some_and(|c| c.kind == "lod" && c.name == "include")
        {
            (e.name.as_str(), &e.children[0], e.children.get(1))
        } else if !contains(e, &["lod", FIRST_ROW]) {
            return sql.expr(e);
        } else if e.kind == "window" {
            return sql.window(e, |sql, child| self.projection(sql, child, grouped));
        } else {
            let args = arguments(e, |child| {
                if e.kind == "agg" {
                    self.row(sql, child)
                } else {
                    self.projection(sql, child, grouped)
                }
            })?;
            return sql.combine(e, &args);
        };
        let col = self.column(sql, lod)?;
        let mut parts = Vec::new();
        for (i, k) in dimensions(lod, &sql.query.group_by)?.iter().enumerate() {
            parts.push(format!("k{i}:={}", self.column(sql, k)?))
        }
        parts.push(format!("v:={col}"));
        let bucket = format!("struct_pack({})", parts.join(","));
        let mut filters = Vec::new();
        if let Some(c) = condition {
            filters.push(sql.expr(c)?)
        }
        if matches!(name, "count" | "count_distinct") {
            filters.push(format!("{col} IS NOT NULL"));
            let distinct = if name == "count" { bucket } else { col };
            return Ok(format!(
                "COUNT(DISTINCT {distinct}) FILTER (WHERE {})",
                filters.join(" AND ")
            ));
        }
        if !matches!(name, "sum" | "min" | "max" | "avg") {
            return Err(unsupported());
        }
        let filter = if filters.is_empty() {
            String::new()
        } else {
            format!(" FILTER (WHERE {})", filters.join(" AND "))
        };
        Ok(format!(
            "list_{name}(list_transform(list_distinct(list({bucket}){filter}),lambda s:s.v))"
        ))
    }
    pub fn source(self, data: String) -> String {
        if self.entries.is_empty() {
            return data;
        }
        let columns = self
            .entries
            .into_iter()
            .map(|(_, sql)| sql)
            .collect::<Vec<_>>()
            .join(",");
        format!("(SELECT *,{columns} FROM {data})")
    }
}
