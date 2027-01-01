use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use dataviz_pycompat::casefold;
use dataviz_service_core::external_source::{
    ColumnRef, ColumnType, Comparison, EntitySource, ExternalSource, Relation, RowFilter,
    SourceConnector, SourceLiteral, SourceServer,
};
use serde_json::Value;

use super::code::CodeReader;
use super::mquery::{self, Expr};
use super::{
    Dataset, Extraction, Located, bind_columns, custom_sql, entity_source, server, unsupported,
};
use crate::ir_compiler::{items, text};
use crate::source_ast::{SourceAst, SourceNode};

const ALIAS: &str = "source";
const MAX_STEPS: usize = 50_000;
const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone)]
struct Shaped {
    server: SourceServer,
    relation: Relation,
    columns: BTreeMap<String, (String, Vec<ColumnType>)>,
    gone: BTreeSet<String>,
    only: Option<BTreeSet<String>>,
    filters: Vec<RowFilter>,
}

impl Shaped {
    fn new(server: SourceServer, relation: Relation) -> Self {
        Self {
            server,
            relation,
            columns: BTreeMap::new(),
            gone: BTreeSet::new(),
            only: None,
            filters: Vec::new(),
        }
    }

    fn column(&self, name: &str) -> Option<(String, Vec<ColumnType>)> {
        if self.only.as_ref().is_some_and(|only| !only.contains(name)) {
            return None;
        }
        match self.columns.get(name) {
            Some(found) => Some(found.clone()),
            None if self.gone.contains(name) => None,
            None => Some((name.to_owned(), Vec::new())),
        }
    }

    fn known(&self, name: &str) -> Extraction<(String, Vec<ColumnType>)> {
        self.column(name)
            .ok_or_else(|| format!("its query uses the column \"{name}\" after removing it"))
    }

    fn remove(&mut self, name: &str) {
        self.columns.remove(name);
        self.gone.insert(name.to_owned());
        if let Some(only) = &mut self.only {
            only.remove(name);
        }
    }

    fn add(&mut self, name: String, column: (String, Vec<ColumnType>)) {
        if let Some(only) = &mut self.only {
            only.insert(name.clone());
        }
        self.columns.insert(name, column);
    }
}

#[derive(Debug, Clone)]
enum Found {
    Plain(Expr),
    Server {
        connector: SourceConnector,
        address: String,
    },
    Database(SourceServer),
    Schema(SourceServer, String),
    Table(Box<Shaped>),
    NavigationRow(Box<Found>),
}

struct Scope<'a> {
    names: BTreeMap<String, Expr>,
    parent: Option<&'a Scope<'a>>,
}

#[derive(Default)]
struct Reader {
    steps: Cell<usize>,
    depth: Cell<usize>,
}

fn record_text(record: &Expr, name: &str) -> Option<String> {
    let Expr::Record(fields) = record else {
        return None;
    };
    fields
        .iter()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| match value {
            Expr::Text(text) => Some(text.clone()),
            _ => None,
        })
}

fn names_in(value: &Expr) -> Extraction<Vec<String>> {
    let name = |value: &Expr| match value {
        Expr::Text(name) => Ok(name.clone()),
        _ => unsupported("its query chooses columns with a calculation"),
    };
    match value {
        Expr::List(items) => items.iter().map(name).collect(),
        single => Ok(vec![name(single)?]),
    }
}

fn pairs(value: &Expr) -> Extraction<Vec<(String, Expr)>> {
    let pair = |value: &Expr| match value {
        Expr::List(items) => match items.as_slice() {
            [Expr::Text(name), second] => Ok((name.clone(), second.clone())),
            _ => unsupported("its query changes columns with a calculation"),
        },
        _ => unsupported("its query changes columns with a calculation"),
    };
    match value {
        Expr::List(items) if matches!(items.first(), Some(Expr::Text(_))) => Ok(vec![pair(value)?]),
        Expr::List(items) => items.iter().map(pair).collect(),
        _ => unsupported("its query changes columns with a calculation"),
    }
}

fn declared_type(value: &Expr) -> Extraction<Option<ColumnType>> {
    let (Expr::Type(name) | Expr::Name(name)) = value else {
        return unsupported("its query changes a column to a type that is not supported");
    };
    Ok(Some(match name.as_str() {
        "any" => return Ok(None),
        "text" | "Text.Type" => ColumnType::Text,
        "Int64.Type" | "Int32.Type" => ColumnType::Integer,
        "number" | "Number.Type" | "Decimal.Type" | "Double.Type" | "Percentage.Type" => {
            ColumnType::Decimal
        }
        "Currency.Type" => ColumnType::Currency,
        "logical" | "Logical.Type" => ColumnType::Boolean,
        "date" | "Date.Type" => ColumnType::Date,
        "datetime" | "DateTime.Type" => ColumnType::DateTime,
        name => {
            return unsupported(format!(
                "its query changes a column to \"{name}\", which is not supported"
            ));
        }
    }))
}

fn calendar(parts: &[Expr]) -> Option<String> {
    let numbers = parts
        .iter()
        .map(|part| match part {
            Expr::Number(number) => number.parse::<u32>().ok(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    match numbers.as_slice() {
        [year, month, day] => Some(format!("{year:04}-{month:02}-{day:02}")),
        [year, month, day, hour, minute, second] => Some(format!(
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
        )),
        _ => None,
    }
}

impl Reader {
    fn lookup<'s>(scope: &'s Scope<'s>, name: &str) -> Option<(&'s Expr, &'s Scope<'s>)> {
        let mut current = Some(scope);
        while let Some(scope) = current {
            if let Some(found) = scope.names.get(name) {
                return Some((found, scope));
            }
            current = scope.parent;
        }
        None
    }

    fn plain(&self, value: &Expr, scope: &Scope<'_>) -> Extraction<Expr> {
        match self.read(value, scope)? {
            Found::Plain(value) => Ok(value),
            _ => unsupported("its query uses a table where a value was expected"),
        }
    }

    fn text(&self, value: Option<&Expr>, scope: &Scope<'_>) -> Extraction<String> {
        match value.map(|value| self.plain(value, scope)).transpose()? {
            Some(Expr::Text(text)) => Ok(text),
            _ => unsupported("its server or database is not a fixed text"),
        }
    }

    fn table(&self, value: Option<&Expr>, scope: &Scope<'_>) -> Extraction<Shaped> {
        match value.map(|value| self.read(value, scope)).transpose()? {
            Some(Found::Table(table)) => Ok(*table),
            _ => unsupported("its query transforms something other than a table"),
        }
    }

    fn read(&self, value: &Expr, scope: &Scope<'_>) -> Extraction<Found> {
        self.steps.set(self.steps.get() + 1);
        self.depth.set(self.depth.get() + 1);
        if self.steps.get() > MAX_STEPS || self.depth.get() > MAX_DEPTH {
            return unsupported("its query is too complex");
        }
        let found = self.evaluate(value, scope);
        self.depth.set(self.depth.get() - 1);
        found
    }

    fn evaluate(&self, value: &Expr, scope: &Scope<'_>) -> Extraction<Found> {
        match value {
            Expr::Let(steps, result) => {
                let inner = Scope {
                    names: steps.iter().cloned().collect(),
                    parent: Some(scope),
                };
                self.read(result, &inner)
            }
            Expr::Name(name) if matches!(name.as_str(), "RangeStart" | "RangeEnd") => {
                unsupported("it uses incremental refresh")
            }
            Expr::Name(name) => match Self::lookup(scope, name) {
                Some((found, owner)) => self.read(found, owner),
                None => Ok(Found::Plain(value.clone())),
            },
            Expr::List(items) => Ok(Found::Plain(Expr::List(
                items
                    .iter()
                    .map(|item| self.plain(item, scope))
                    .collect::<Extraction<_>>()?,
            ))),
            Expr::Record(fields) => Ok(Found::Plain(Expr::Record(
                fields
                    .iter()
                    .map(|(name, value)| Ok((name.clone(), self.plain(value, scope)?)))
                    .collect::<Extraction<_>>()?,
            ))),
            Expr::Binary("&", left, right) => {
                match (self.plain(left, scope)?, self.plain(right, scope)?) {
                    (Expr::Text(left), Expr::Text(right)) => {
                        Ok(Found::Plain(Expr::Text(left + &right)))
                    }
                    _ => unsupported("its query calculates values before loading them"),
                }
            }
            Expr::Item(owner, key) => {
                let key = self.plain(key, scope)?;
                self.navigate(self.read(owner, scope)?, &key)
            }
            Expr::Field(owner, name) => match self.read(owner, scope)? {
                Found::NavigationRow(found) if name == "Data" => Ok(*found),
                _ => unsupported("its query reads a value from inside another table"),
            },
            Expr::Call(function, arguments) => match function.as_ref() {
                Expr::Name(name) => self.call(name, arguments, scope),
                _ => unsupported("its query defines a function"),
            },
            Expr::Binary(..) | Expr::Each(_) | Expr::Row(_) => {
                unsupported("its query calculates values before loading them")
            }
            _ => Ok(Found::Plain(value.clone())),
        }
    }

    fn navigate(&self, owner: Found, key: &Expr) -> Extraction<Found> {
        let name = record_text(key, "Name");
        let item = record_text(key, "Item");
        let schema = record_text(key, "Schema");
        let table = |server: SourceServer, schema: String, name: String| {
            Found::Table(Box::new(Shaped::new(
                server,
                Relation::Table {
                    schema,
                    name,
                    alias: ALIAS.into(),
                },
            )))
        };
        let found = match (owner, schema, item.or(name)) {
            (Found::Server { connector, address }, None, Some(database)) => {
                Found::Database(server(connector, &address, "", &database, "")?)
            }
            (Found::Database(server), Some(schema), Some(name)) => table(server, schema, name),
            (Found::Database(server), Some(schema), None)
            | (Found::Database(server), None, Some(schema)) => Found::Schema(server, schema),
            (Found::Schema(server, schema), None, Some(name)) => table(server, schema, name),
            (Found::Schema(server, owner), Some(schema), Some(name)) if schema == owner => {
                table(server, schema, name)
            }
            _ => return unsupported("its query opens the table in a way that is not supported"),
        };
        Ok(Found::NavigationRow(Box::new(found)))
    }

    fn open(
        &self,
        connector: SourceConnector,
        arguments: &[Expr],
        scope: &Scope<'_>,
    ) -> Extraction<Found> {
        let address = self.text(arguments.first(), scope)?;
        let database = self.text(arguments.get(1), scope)?;
        let server = server(connector, &address, "", &database, "")?;
        let options = match arguments.get(2) {
            Some(options) => self.plain(options, scope)?,
            None => Expr::Null,
        };
        Ok(match record_text(&options, "Query") {
            Some(sql) => query(server, &sql)?,
            None => Found::Database(server),
        })
    }

    fn call(&self, name: &str, arguments: &[Expr], scope: &Scope<'_>) -> Extraction<Found> {
        let connector = match name {
            "Sql.Database" => Some(SourceConnector::SqlServer),
            "PostgreSQL.Database" => Some(SourceConnector::Postgres),
            "MySQL.Database" => Some(SourceConnector::MySql),
            "AmazonRedshift.Database" => Some(SourceConnector::Redshift),
            _ => None,
        };
        if let Some(connector) = connector {
            return self.open(connector, arguments, scope);
        }
        match name {
            "Sql.Databases" => {
                return Ok(Found::Server {
                    connector: SourceConnector::SqlServer,
                    address: self.text(arguments.first(), scope)?,
                });
            }
            "Value.NativeQuery" => return self.native(arguments, scope),
            "#date" | "#datetime" => {
                let parts = arguments
                    .iter()
                    .map(|part| self.plain(part, scope))
                    .collect::<Extraction<Vec<_>>>()?;
                return Ok(Found::Plain(Expr::Call(
                    Box::new(Expr::Name(name.to_owned())),
                    parts,
                )));
            }
            "Table.Buffer" | "Table.StopFolding" | "Table.ReorderColumns" => {
                return Ok(Found::Table(Box::new(
                    self.table(arguments.first(), scope)?,
                )));
            }
            _ => {}
        }
        let shaping = matches!(
            name,
            "Table.SelectColumns"
                | "Table.RemoveColumns"
                | "Table.RenameColumns"
                | "Table.TransformColumnTypes"
                | "Table.SelectRows"
        );
        if !shaping {
            return unsupported(match name.split_once('.') {
                Some(("Table" | "List" | "Text" | "Date" | "Number" | "Record", _)) => {
                    format!("its query uses {name}, which is not supported")
                }
                _ => format!("{name} is not available as a connection"),
            });
        }
        let mut table = self.table(arguments.first(), scope)?;
        let change = arguments
            .get(1)
            .ok_or("its query uses syntax that is not supported")?;
        if name == "Table.SelectRows" {
            let Expr::Each(condition) = change else {
                return unsupported("its query filters rows with a function");
            };
            let filter = self.filter(condition, &table, scope)?;
            table.filters.push(filter);
            return Ok(Found::Table(Box::new(table)));
        }
        let change = self.plain(change, scope)?;
        match name {
            "Table.SelectColumns" => {
                let names = names_in(&change)?;
                for name in &names {
                    table.known(name)?;
                }
                table.only = Some(names.into_iter().collect());
            }
            "Table.RemoveColumns" => {
                for name in names_in(&change)? {
                    table.remove(&name);
                }
            }
            "Table.RenameColumns" => {
                let mut renamed = Vec::new();
                for (old, new) in pairs(&change)? {
                    let Expr::Text(new) = new else {
                        return unsupported("its query changes columns with a calculation");
                    };
                    renamed.push((new, table.known(&old)?));
                    table.remove(&old);
                }
                for (name, column) in renamed {
                    table.add(name, column);
                }
            }
            _ => {
                for (name, declared) in pairs(&change)? {
                    let (remote, mut types) = table.known(&name)?;
                    if let Some(declared) = declared_type(&declared)? {
                        types.push(declared);
                    }
                    table.add(name, (remote, types));
                }
            }
        }
        Ok(Found::Table(Box::new(table)))
    }

    fn native(&self, arguments: &[Expr], scope: &Scope<'_>) -> Extraction<Found> {
        let owner = arguments
            .first()
            .map(|owner| self.read(owner, scope))
            .transpose()?;
        let Some(Found::Database(server)) = owner else {
            return unsupported("its query sends SQL to something other than a database");
        };
        let parameters = arguments
            .get(2)
            .map(|parameters| self.plain(parameters, scope))
            .transpose()?;
        let empty = match &parameters {
            None | Some(Expr::Null) => true,
            Some(Expr::Record(fields)) => fields.is_empty(),
            Some(Expr::List(items)) => items.is_empty(),
            Some(_) => false,
        };
        if !empty {
            return unsupported("its SQL uses parameters");
        }
        query(server, &self.text(arguments.get(1), scope)?)
    }

    fn filter(&self, condition: &Expr, table: &Shaped, scope: &Scope<'_>) -> Extraction<RowFilter> {
        let Expr::Binary(operator, left, right) = condition else {
            return unsupported("its query filters rows with a calculation");
        };
        if matches!(*operator, "and" | "or") {
            let items = vec![
                self.filter(left, table, scope)?,
                self.filter(right, table, scope)?,
            ];
            return Ok(match *operator {
                "and" => RowFilter::All { items },
                _ => RowFilter::Any { items },
            });
        }
        let (column, value, mirrored) = match (left.as_ref(), right.as_ref()) {
            (Expr::Row(column), value) => (column, value, false),
            (value, Expr::Row(column)) => (column, value, true),
            _ => return unsupported("its query filters rows with a calculation"),
        };
        let comparison = match (*operator, mirrored) {
            ("=", _) => Comparison::Eq,
            ("<>", _) => Comparison::Ne,
            ("<", false) | (">", true) => Comparison::Lt,
            ("<=", false) | (">=", true) => Comparison::Le,
            (">", false) | ("<", true) => Comparison::Gt,
            (">=", false) | ("<=", true) => Comparison::Ge,
            _ => return unsupported("its query filters rows with a calculation"),
        };
        let literal = match self.plain(value, scope)? {
            Expr::Null => SourceLiteral::Null,
            Expr::Bool(value) => SourceLiteral::Boolean(value),
            Expr::Number(value) => SourceLiteral::Number(value),
            Expr::Text(value) => SourceLiteral::Text(value),
            Expr::Call(function, parts) => {
                let value =
                    calendar(&parts).ok_or("its query filters rows with an invalid date")?;
                if *function == Expr::Name("#date".into()) && parts.len() == 3 {
                    SourceLiteral::Date(value)
                } else if parts.len() == 6 {
                    SourceLiteral::DateTime(value)
                } else {
                    return unsupported("its query filters rows with an invalid date");
                }
            }
            _ => return unsupported("its query filters rows with a calculation"),
        };
        let (column, types) = table.known(column)?;
        if !types.is_empty() && !matches!(literal, SourceLiteral::Null) {
            let same_kind = types.iter().all(|kind| {
                matches!(
                    (kind, &literal),
                    (ColumnType::Text, SourceLiteral::Text(_))
                        | (
                            ColumnType::Integer | ColumnType::Decimal,
                            SourceLiteral::Number(_)
                        )
                        | (ColumnType::Boolean, SourceLiteral::Boolean(_))
                        | (ColumnType::DateTime, SourceLiteral::DateTime(_))
                )
            });
            if !same_kind {
                return unsupported("its query filters a column after changing its type");
            }
        }
        Ok(RowFilter::Compare {
            column: ColumnRef {
                relation: ALIAS.into(),
                column,
            },
            comparison,
            literal,
        })
    }
}

fn query(server: SourceServer, sql: &str) -> Extraction<Found> {
    Ok(Found::Table(Box::new(Shaped::new(
        server,
        Relation::Query {
            sql: custom_sql(sql)?,
            alias: ALIAS.into(),
        },
    ))))
}

fn joined_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(lines) => lines
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map(|lines| lines.join("\n")),
        _ => None,
    }
}

struct Partition {
    name: String,
    kind: String,
    expression: String,
}

fn partitions(table: &SourceNode) -> Vec<Partition> {
    let mut found: Vec<_> = table
        .children
        .iter()
        .filter(|child| child.origin_tag == "partition")
        .map(|child| {
            let attribute = |name: &str| {
                child
                    .attribute(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            Partition {
                name: child.name.clone(),
                kind: attribute("source_kind"),
                expression: attribute("source_expression"),
            }
        })
        .collect();
    if let Some(Value::Array(raw)) = table
        .raw_payload
        .as_ref()
        .and_then(|raw| raw.get("partitions"))
        .filter(|_| found.is_empty())
    {
        found.extend(raw.iter().map(|partition| {
            let source = &partition["source"];
            Partition {
                name: text(partition, "name").to_owned(),
                kind: text(source, "type").to_owned(),
                expression: joined_text(&source["expression"]).unwrap_or_default(),
            }
        }));
    }
    found
}

fn extract(
    entity: &Value,
    expression: &str,
    shared: &Scope<'_>,
    owner: &SourceNode,
    secured: bool,
    keys: &BTreeSet<(String, String)>,
) -> Extraction<ExternalSource> {
    let mut stored = BTreeSet::new();
    for field in &owner.children {
        if field
            .attribute("materialized_calculation")
            .and_then(Value::as_bool)
            != Some(true)
        {
            continue;
        }
        if secured {
            return unsupported(
                "the model has security roles and this table contains a stored calculated column",
            );
        }
        if field.attribute("is_key").and_then(Value::as_bool) == Some(true)
            || keys.contains(&(casefold(&owner.name), casefold(&field.name)))
        {
            return unsupported("a stored calculated column is used as a key");
        }
        stored.insert(field.name.as_str());
    }
    let reader = Reader::default();
    let Found::Table(table) = reader.read(&mquery::parse(expression)?, shared)? else {
        return unsupported("its query does not end in a database table");
    };
    let dataset = Dataset {
        server: table.server.clone(),
        relation: table.relation.clone(),
        filters: table.filters.clone(),
    };
    bind_columns(entity, dataset, |name| {
        if stored.contains(name) {
            return None;
        }
        table.column(name).map(|(column, types)| Located {
            from: ColumnRef {
                relation: ALIAS.into(),
                column,
            },
            types,
        })
    })
}

pub fn sources(source: &SourceAst, semantic_model: &Value) -> Vec<EntitySource> {
    let nodes = source.root.walk();
    let secured = nodes.iter().any(|node| node.origin_tag == "security_role");
    let mut keys = BTreeSet::new();
    for relation in nodes
        .iter()
        .filter(|node| node.origin_tag == "relationship")
    {
        for (table, columns) in [("from_table", "from_columns"), ("to_table", "to_columns")] {
            if let Some(owner) = relation.attribute(table).and_then(Value::as_str)
                && let Some(fields) = relation.attribute(columns).and_then(Value::as_array)
            {
                keys.extend(
                    fields
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|name| (casefold(owner), casefold(name))),
                );
            }
        }
    }
    let expressions: BTreeMap<String, String> = nodes
        .iter()
        .filter(|node| node.origin_tag == "expression")
        .filter_map(|node| {
            Some((
                node.name.clone(),
                joined_text(node.attribute("expression")?)?,
            ))
        })
        .collect();
    let shared = Scope {
        names: expressions
            .iter()
            .filter_map(|(name, expression)| Some((name.clone(), mquery::parse(expression).ok()?)))
            .collect(),
        parent: None,
    };
    let mut code = CodeReader::new(&expressions, &shared.names);
    let entities = items(semantic_model, "entities");
    nodes
        .iter()
        .filter(|node| node.kind == "datasource" && node.origin_tag == "table")
        .filter_map(|table| {
            let entity = entities
                .iter()
                .find(|entity| text(entity, "name") == table.name)?;
            let partitions = partitions(table);
            let source = match partitions.as_slice() {
                [] => return None,
                [only] if !only.kind.eq_ignore_ascii_case("m") => return None,
                [only] => extract(entity, &only.expression, &shared, table, secured, &keys),
                _ => unsupported("it is divided into several partitions"),
            };
            let several = partitions.len() > 1;
            let queries = partitions
                .iter()
                .filter(|partition| partition.kind.eq_ignore_ascii_case("m"))
                .map(|partition| {
                    let name = if several {
                        &partition.name
                    } else {
                        &table.name
                    };
                    (name.as_str(), partition.expression.as_str())
                });
            Some(EntitySource {
                code: code.read(queries),
                ..entity_source(&table.name, source)
            })
        })
        .collect()
}
