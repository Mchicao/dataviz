use crate::{
    Cell, Dataset, Expression, SemanticModel,
    dataset::scalar,
    errors::*,
    model::Policy,
    sql::{Bindings, ident},
};
use dataviz_dataset_snapshot::PhysicalField;
use dataviz_query_runtime::scalar::{Scalar, cmp_scalars, eq_scalars};
use dataviz_service_core::{Principal, ServiceResult};
use std::cmp::Ordering;
use std::collections::BTreeSet;

pub const DATA_ROLE_PREFIX: &str = "data_role:";
pub const ASSIGNED_ROLE_PREFIX: &str = "data_role_assigned:";
const EXACT_FLOAT_INTEGERS: f64 = 9_007_199_254_740_992.0;

pub(crate) fn is_data_role(principal: &str) -> bool {
    [DATA_ROLE_PREFIX, ASSIGNED_ROLE_PREFIX]
        .iter()
        .any(|prefix| principal.starts_with(prefix))
}
pub(crate) struct Access<'a> {
    pub tenant: &'a str,
    pub principal: Option<&'a Principal>,
    pub roles: &'a BTreeSet<String>,
}
impl Access<'_> {
    pub fn check(&self) -> ServiceResult<()> {
        if self.principal.is_some_and(|p| p.tenant_id != self.tenant) {
            return Err(denied("RLS identity does not belong to the tenant."));
        }
        Ok(())
    }
    fn principal_value(&self, name: &str) -> ServiceResult<(Scalar, &'static str)> {
        if is_data_role(name) {
            return Ok((Scalar::Bool(self.roles.contains(name)), "boolean"));
        }
        let p = self.principal.ok_or_else(insecure)?;
        let v: &str = match name {
            "" | "id" => &p.id,
            "tenant_id" => &p.tenant_id,
            "email" => p.email.as_deref().unwrap_or_default(),
            _ => return Err(denied("RLS requires a trusted identity attribute.")),
        };
        if v.trim().is_empty() {
            return Err(denied("A required RLS identity attribute is missing."));
        }
        Ok((Scalar::String(v.into()), "string"))
    }
}
fn reads_roles(policy: &Policy) -> bool {
    let mut found = !policy.roles.is_empty();
    policy.expression.walk(&mut |e| {
        found |= e.kind == "principal" && is_data_role(&e.name);
    });
    found
}
pub fn uses_roles(model: &SemanticModel) -> bool {
    model.rls_intents.iter().any(reads_roles)
}
fn has_a_role(model: &SemanticModel, roles: &BTreeSet<String>) -> bool {
    model.rls_intents.iter().any(|policy| {
        let mut found = !policy.roles.is_disjoint(roles);
        policy.expression.walk(&mut |e| {
            found |= e.kind == "principal"
                && e.name.starts_with(DATA_ROLE_PREFIX)
                && roles.contains(&e.name);
        });
        found
    })
}
fn closed_entities(resolved: &SemanticModel, roles: &BTreeSet<String>) -> BTreeSet<String> {
    let applies = |policy: &Policy| policy.roles.is_empty() || !policy.roles.is_disjoint(roles);
    resolved
        .rls_intents
        .iter()
        .filter(|policy| {
            if applies(policy) {
                return known(&policy.expression) == Some(false);
            }
            !resolved.rls_intents.iter().any(|other| {
                other.entity == policy.entity && !other.roles.is_empty() && applies(other)
            })
        })
        .map(|policy| policy.entity.clone())
        .collect()
}
#[derive(Default)]
pub(crate) struct HiddenEntities {
    by_role: BTreeSet<String>,
    always: BTreeSet<String>,
}
impl HiddenEntities {
    pub fn find(
        source: &SemanticModel,
        resolved: &SemanticModel,
        roles: &BTreeSet<String>,
    ) -> Self {
        if !uses_roles(source) || has_a_role(source, roles) {
            return Self::default();
        }
        let mut open = source.clone();
        open.rls_intents.retain(|policy| !reads_roles(policy));
        Self {
            by_role: closed_entities(resolved, roles),
            always: closed_entities(&for_viewer(&open, roles), roles),
        }
    }
    pub fn need_a_role(&self, owners: &[String]) -> bool {
        owners.iter().any(|owner| self.by_role.contains(owner))
            && !owners.iter().any(|owner| self.always.contains(owner))
    }
}
pub(crate) fn is_viewer_only(policy: &Policy) -> bool {
    let mut reads_rows = false;
    policy.expression.walk(&mut |e| {
        reads_rows |= !matches!(
            e.kind.as_str(),
            "literal" | "principal" | "binary" | "unary" | "func"
        );
    });
    policy.roles.is_empty() && !reads_rows
}
fn truth(value: bool) -> Expression {
    Expression {
        kind: "literal".into(),
        value: value.into(),
        data_type: "boolean".into(),
        ..Default::default()
    }
}
fn known(e: &Expression) -> Option<bool> {
    e.value
        .as_bool()
        .filter(|_| e.kind == "literal" && e.children.is_empty())
}
fn settle(e: &Expression, roles: &BTreeSet<String>) -> Expression {
    if e.kind == "principal" && is_data_role(&e.name) {
        return truth(roles.contains(&e.name));
    }
    let children = e
        .children
        .iter()
        .map(|child| settle(child, roles))
        .collect::<Vec<_>>();
    match (e.kind.as_str(), e.op.as_str(), children.as_slice()) {
        ("binary", op @ ("and" | "or"), [left, right]) => {
            let decisive = op == "or";
            match (known(left), known(right)) {
                (Some(value), _) | (_, Some(value)) if value == decisive => return truth(value),
                (Some(_), _) => return right.clone(),
                (_, Some(_)) => return left.clone(),
                _ => {}
            }
        }
        ("unary", "not", [only]) => {
            if let Some(value) = known(only) {
                return truth(!value);
            }
        }
        _ => {}
    }
    Expression {
        children,
        ..e.clone()
    }
}
fn reachable<'a>(model: &'a SemanticModel, entity: &'a str) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::from([entity]);
    loop {
        let before = found.len();
        for edge in model.relationships.iter().filter(|edge| edge.active) {
            let ends = [edge.from_entity.as_str(), edge.to_entity.as_str()];
            if ends.iter().any(|end| found.contains(end)) {
                found.extend(ends);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}
pub(crate) fn for_viewer(model: &SemanticModel, roles: &BTreeSet<String>) -> SemanticModel {
    let mut resolved = model.clone();
    for policy in &mut resolved.rls_intents {
        policy.expression = settle(&policy.expression, roles);
    }
    let mut spread: Vec<Policy> = Vec::new();
    for policy in &resolved.rls_intents {
        let covered = |entity: &str, spread: &[Policy]| {
            spread
                .iter()
                .any(|other| other.entity == entity && other.expression == policy.expression)
        };
        if !is_viewer_only(policy)
            || known(&policy.expression) == Some(true)
            || covered(&policy.entity, &spread)
        {
            continue;
        }
        for entity in reachable(model, &policy.entity) {
            if entity != policy.entity && !covered(entity, &spread) {
                spread.push(Policy {
                    entity: entity.to_owned(),
                    ..policy.clone()
                });
            }
        }
    }
    resolved.rls_intents.extend(spread);
    resolved
}
pub fn require_physical_rls_identity(model: &SemanticModel, entity: &str) -> ServiceResult<()> {
    for p in model.rls_intents.iter().filter(|p| p.entity == entity) {
        let mut bad = false;
        p.expression.walk(&mut |e| {
            if e.kind == "field_ref"
                && (e.entity.is_empty() || e.entity == entity)
                && model
                    .field(entity, &e.name)
                    .is_some_and(|f| f.expression.is_some() || f.physical() != f.name)
            {
                bad = true
            }
        });
        if bad {
            return Err(denied("RLS physical mapping is not safely supported."));
        }
    }
    Ok(())
}
#[derive(Clone)]
enum Rule {
    Value(Scalar),
    Field(usize, String),
    Op(String, Vec<Rule>),
}
fn exact_number_mix(args: &[Rule], kinds: &[&str]) -> bool {
    kinds
        .iter()
        .all(|kind| matches!(*kind, "int64" | "float64"))
        && args.iter().any(|arg| match arg {
            Rule::Value(Scalar::Int(value)) => value
                .to_string()
                .parse::<f64>()
                .is_ok_and(|value| value.abs() < EXACT_FLOAT_INTEGERS),
            Rule::Value(Scalar::Float(value)) => value.abs() < EXACT_FLOAT_INTEGERS,
            _ => false,
        })
}
fn bind(
    e: &Expression,
    owner: &str,
    columns: &[String],
    fields: Option<&[PhysicalField]>,
    access: &Access<'_>,
) -> ServiceResult<(Rule, &'static str)> {
    let mut args = Vec::new();
    let mut kinds = Vec::new();
    for c in &e.children {
        let (r, t) = bind(c, owner, columns, fields, access)?;
        args.push(r);
        kinds.push(t)
    }
    let n = args.len();
    let op = if e.kind == "func" { &e.name } else { &e.op };
    let t = match e.kind.as_str() {
        "literal" if n == 0 => {
            let s = scalar(&e.value).map_err(|_| insecure())?;
            let t = match &s {
                Scalar::String(_) => "string",
                Scalar::Bool(_) => "boolean",
                Scalar::Int(_) => "int64",
                Scalar::Float(_) => "float64",
                Scalar::Null => "null",
                _ => return Err(insecure()),
            };
            return Ok((Rule::Value(s), t));
        }
        "principal" if n == 0 => {
            let (value, kind) = access.principal_value(&e.name)?;
            return Ok((Rule::Value(value), kind));
        }
        "field_ref" if n == 0 && (e.entity.is_empty() || e.entity == owner) => {
            let i = columns
                .iter()
                .position(|c| c == &e.name)
                .ok_or_else(insecure)?;
            let t = if let Some(f) = fields {
                match f.get(i).ok_or_else(insecure)?.physical_type.as_str() {
                    "boolean" if e.data_type != "boolean" => "untyped_bool",
                    v @ ("boolean" | "string" | "float64" | "int64") => v,
                    _ => return Err(insecure()),
                }
            } else if e.data_type == "boolean" {
                "boolean"
            } else {
                "unknown"
            };
            return Ok((Rule::Field(i, e.name.clone()), t));
        }
        "binary" if n == 2 => match op.as_str() {
            "and" | "or" if kinds.iter().all(|&v| v == "boolean") => "boolean",
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => {
                if fields.is_some()
                    && !kinds.contains(&"null")
                    && kinds[0].replace("untyped_bool", "boolean")
                        != kinds[1].replace("untyped_bool", "boolean")
                    && !exact_number_mix(&args, &kinds)
                {
                    return Err(insecure());
                }
                "boolean"
            }
            _ => return Err(insecure()),
        },
        "unary" if n == 1 && op == "not" && kinds[0] == "boolean" => "boolean",
        "func" if op == "is_blank" && n == 1 => "boolean",
        "func"
            if kinds
                .iter()
                .all(|k| matches!(*k, "string" | "null" | "unknown")) =>
        {
            match op.as_str() {
                "lower" | "upper" | "trim" if n == 1 => "string",
                "contains" if n == 2 => "boolean",
                _ => return Err(insecure()),
            }
        }
        _ => return Err(insecure()),
    };
    Ok((Rule::Op(op.clone(), args), t))
}
fn rules(
    model: &SemanticModel,
    owner: &str,
    columns: &[String],
    fields: Option<&[PhysicalField]>,
    access: &Access<'_>,
) -> ServiceResult<Vec<Rule>> {
    access.check()?;
    if model.rls_intents.is_empty() {
        return Ok(vec![]);
    }
    if access.principal.is_none() {
        return Err(denied("Semantic RLS requires an authenticated principal."));
    }
    if model.entity(owner).is_none() {
        return Err(denied("RLS datasource has no canonical entity."));
    }
    require_physical_rls_identity(model, owner)?;
    let mut active = Vec::new();
    let mut restricted = false;
    let mut granted = false;
    for p in model.rls_intents.iter().filter(|p| p.entity == owner) {
        let (rule, t) = bind(&p.expression, owner, columns, fields, access)?;
        if t != "boolean" {
            return Err(denied("RLS policy must return a boolean."));
        }
        if p.roles.iter().any(|r| r.trim().is_empty()) {
            return Err(denied("RLS policy roles are invalid."));
        }
        if !p.roles.is_empty() {
            restricted = true;
            if p.roles.is_disjoint(access.roles) {
                continue;
            }
            granted = true
        }
        active.push(rule)
    }
    if restricted && !granted {
        return Ok(vec![Rule::Value(Scalar::Bool(false))]);
    }
    Ok(active)
}
impl Rule {
    fn evaluate(&self, row: &[Cell]) -> ServiceResult<Scalar> {
        use Scalar::{Bool, Null, String as Text};
        let (op, args) = match self {
            Self::Value(v) => return Ok(v.clone()),
            Self::Field(i, _) => {
                return match row.get(*i) {
                    Some(Cell::Scalar(v @ (Null | Bool(_) | Text(_) | Scalar::Int(_)))) => {
                        Ok(v.clone())
                    }
                    Some(Cell::Scalar(Scalar::Float(f))) if f.is_finite() => Ok(Scalar::Float(*f)),
                    _ => Err(insecure()),
                };
            }
            Self::Op(op, args) => (
                op.as_str(),
                args.iter()
                    .map(|a| a.evaluate(row))
                    .collect::<ServiceResult<Vec<_>>>()?,
            ),
        };
        Ok(match (op, args.as_slice()) {
            ("is_blank", [x]) => Bool(matches!(x, Null) || matches!(x,Text(t) if t.is_empty())),
            ("trim", [Text(x)]) => Text(dataviz_query_runtime::text::python_strip(x).into()),
            ("lower", [Text(x)]) => {
                Text(dataviz_query_runtime::text::python_lower(x).ok_or_else(insecure)?)
            }
            ("upper", [Text(x)]) => {
                Text(dataviz_query_runtime::text::python_upper(x).ok_or_else(insecure)?)
            }
            ("contains", [Text(x), Text(y)]) => Bool(x.contains(y)),
            ("contains", [Text(x), Null]) => Bool(x.contains("None")),
            ("contains", [Null, _]) => Bool(false),
            ("not", [Bool(b)]) => Bool(!b),
            (_, [Null]) => Null,
            ("and" | "or", [a, b])
                if matches!(a, Bool(_) | Null) && matches!(b, Bool(_) | Null) =>
            {
                let target = Bool(op == "or");
                if a == &target || b == &target {
                    target
                } else if a == &Null || b == &Null {
                    Null
                } else {
                    Bool(op == "and")
                }
            }
            (_, [Null, _] | [_, Null]) => Null,
            (_, [a, b]) if matches!(a, Bool(_)) == matches!(b, Bool(_)) => {
                let cmp = || cmp_scalars(a, b).map_err(|_| insecure());
                Bool(match op {
                    "eq" => eq_scalars(a, b),
                    "ne" => !eq_scalars(a, b),
                    "lt" => cmp()? == Ordering::Less,
                    "le" => cmp()? != Ordering::Greater,
                    "gt" => cmp()? == Ordering::Greater,
                    "ge" => cmp()? != Ordering::Less,
                    _ => return Err(insecure()),
                })
            }
            _ => return Err(insecure()),
        })
    }
    fn sql(&self, params: &mut Bindings, fields: &[PhysicalField]) -> ServiceResult<String> {
        let (op, args) = match self {
            Self::Value(v) => return params.bind(v),
            Self::Field(i, name) => {
                let c = ident(name)?;
                return Ok(if fields[*i].physical_type.as_str() == "float64" {
                    format!(
                        "CASE WHEN NOT isfinite({c}) THEN error('Invalid RLS value') ELSE {c} END"
                    )
                } else {
                    c
                });
            }
            Self::Op(op, args) => (
                op.as_str(),
                args.iter()
                    .map(|a| a.sql(params, fields))
                    .collect::<ServiceResult<Vec<_>>>()?,
            ),
        };
        Ok(match (op, args.as_slice()) {
            ("not", [a]) => format!("NOT ({a})"),
            ("is_blank", [a]) => format!("COALESCE(CAST(({a}) AS VARCHAR),'') = ''"),
            ("contains", [a, b]) => format!("COALESCE(contains({a},COALESCE({b},'None')),FALSE)"),
            ("trim", [a]) => crate::sql::trimmed(a),
            ("lower" | "upper", [a]) => crate::sql::mapped_text(a, op)?,
            (_, [a, b]) => {
                let sign = match op {
                    "and" => "AND",
                    "or" => "OR",
                    "eq" => "=",
                    "ne" => "<>",
                    "lt" => "<",
                    "le" => "<=",
                    "gt" => ">",
                    "ge" => ">=",
                    _ => return Err(insecure()),
                };
                format!("(({a}) {sign} ({b}))")
            }
            _ => return Err(insecure()),
        })
    }
}
pub(crate) fn compile(
    model: &SemanticModel,
    owner: &str,
    fields: &[PhysicalField],
    access: &Access<'_>,
    params: &mut Bindings,
) -> ServiceResult<String> {
    let names = fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
    let active = rules(model, owner, &names, Some(fields), access)?;
    let mut clauses = vec!["TRUE".to_owned()];
    for rule in active {
        clauses.push(format!("({}) IS TRUE", rule.sql(params, fields)?))
    }
    Ok(clauses.join(" AND "))
}
pub(crate) fn filter(
    model: &SemanticModel,
    dataset: &Dataset,
    access: &Access<'_>,
) -> ServiceResult<impl Fn(&[Cell]) -> ServiceResult<bool> + use<>> {
    let active = rules(model, &dataset.name, &dataset.columns, None, access)?;
    Ok(move |row: &[Cell]| {
        for rule in &active {
            if rule.evaluate(row)? != Scalar::Bool(true) {
                return Ok(false);
            }
        }
        Ok(true)
    })
}
