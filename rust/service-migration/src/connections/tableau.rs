use std::collections::{BTreeMap, BTreeSet};

use dataviz_service_core::external_source::{
    ColumnRef, Comparison, EntitySource, ExternalSource, JoinKind, Relation, RowFilter,
    SourceConnector, SourceLiteral, SourceServer,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use roxmltree::{Document, Node};
use serde_json::Value;

use super::{
    Dataset, Extraction, Located, bind_columns, custom_sql, entity_source, server, unsupported,
};
use crate::ir_compiler::{items, text};
use crate::tableau_xml::{attr, bare, brackets, child_text, children, datasource_name};

const MAX_JOIN_DEPTH: usize = 32;
const LOCAL_CLASSES: [&str; 9] = [
    "hyper",
    "dataengine",
    "excel-direct",
    "excel",
    "textscan",
    "msaccess",
    "semistructpassivestore-direct",
    "ogrdirect",
    "webdata-direct",
];

struct Connection<'a> {
    id: &'a str,
    server: Extraction<SourceServer>,
    schema: &'a str,
}

fn connection<'a>(id: &'a str, node: Node<'a, '_>) -> Connection<'a> {
    let connector = match attr(node, "class") {
        "postgres" => Ok(SourceConnector::Postgres),
        "redshift" => Ok(SourceConnector::Redshift),
        "sqlserver" | "azure_sqldb" | "azure_sql_dw" => Ok(SourceConnector::SqlServer),
        "mysql" => Ok(SourceConnector::MySql),
        "sqlproxy" => unsupported(
            "it uses a data source published on Tableau Server; migrate that data source as well",
        ),
        class if LOCAL_CLASSES.contains(&class) => {
            unsupported("it reads a local file; upload that file as a data source")
        }
        class => unsupported(format!("the \"{class}\" connector is not available")),
    };
    let server = connector.and_then(|connector| {
        if !attr(node, "one-time-sql").trim().is_empty() {
            return unsupported("it runs initial SQL when it connects");
        }
        server(
            connector,
            attr(node, "server"),
            attr(node, "port"),
            attr(node, "dbname"),
            attr(node, "username"),
        )
    });
    Connection {
        id,
        server,
        schema: attr(node, "schema"),
    }
}

struct Reader<'a, 'c> {
    connections: &'c [Connection<'a>],
    used: Option<&'c Connection<'a>>,
    aliases: BTreeSet<String>,
}

impl<'a, 'c> Reader<'a, 'c> {
    fn uses(&mut self, node: Node<'a, '_>) -> Extraction<&'c Connection<'a>> {
        let id = attr(node, "connection");
        let found = match (id, self.connections) {
            ("", [only]) => only,
            _ => self
                .connections
                .iter()
                .find(|connection| connection.id == id)
                .ok_or("one of its tables has no connection")?,
        };
        if self.used.is_some_and(|used| used.id != found.id) {
            return unsupported("it joins tables from different databases");
        }
        self.used = Some(found);
        Ok(found)
    }

    fn alias(&mut self, node: Node<'_, '_>) -> Extraction<String> {
        let alias = attr(node, "name").to_owned();
        if alias.is_empty() || !self.aliases.insert(alias.clone()) {
            return unsupported("its tables do not have unique names");
        }
        Ok(alias)
    }

    fn relation(&mut self, node: Node<'a, '_>, depth: usize) -> Extraction<Relation> {
        if depth > MAX_JOIN_DEPTH {
            return unsupported("it joins too many tables");
        }
        match attr(node, "type") {
            "table" => {
                let connection = self.uses(node)?;
                let server = connection.server.as_ref().map_err(Clone::clone)?;
                let (schema, name) = match brackets(attr(node, "table")).as_slice() {
                    [name] => (connection.schema.to_owned(), name.clone()),
                    [schema, name] => (schema.clone(), name.clone()),
                    [database, schema, name] if *database == server.database => {
                        (schema.clone(), name.clone())
                    }
                    [_, _, _] => return unsupported("one of its tables is in another database"),
                    _ => return unsupported("one of its tables has no name"),
                };
                Ok(Relation::Table {
                    schema,
                    name,
                    alias: self.alias(node)?,
                })
            }
            "text" => {
                self.uses(node)?.server.as_ref().map_err(Clone::clone)?;
                let raw = node.text().unwrap_or_default();
                if raw.contains("<[") {
                    return unsupported("its custom SQL uses a Tableau parameter");
                }
                let sql = raw.replace("<<", "<").replace(">>", ">");
                Ok(Relation::Query {
                    sql: custom_sql(&sql)?,
                    alias: self.alias(node)?,
                })
            }
            "join" => {
                let join = match attr(node, "join").to_ascii_lowercase().as_str() {
                    "" | "inner" => JoinKind::Inner,
                    "left" => JoinKind::Left,
                    "right" => JoinKind::Right,
                    "full" => JoinKind::Full,
                    other => return unsupported(format!("the \"{other}\" join is not supported")),
                };
                let sides: Vec<_> = children(node, "relation").collect();
                let [left, right] = sides.as_slice() else {
                    return unsupported("one of its joins does not have two sides");
                };
                let left = Box::new(self.relation(*left, depth + 1)?);
                let right = Box::new(self.relation(*right, depth + 1)?);
                let mut on = Vec::new();
                for expression in
                    children(node, "clause").flat_map(|clause| children(clause, "expression"))
                {
                    join_columns(expression, &mut on)?;
                }
                if on.is_empty() {
                    return unsupported("one of its joins has no condition");
                }
                Ok(Relation::Join {
                    join,
                    left,
                    right,
                    on,
                })
            }
            "collection" => {
                let tables: Vec<_> = children(node, "relation").collect();
                match tables.as_slice() {
                    [only] => self.relation(*only, depth + 1),
                    _ => unsupported("it relates several tables instead of joining them"),
                }
            }
            "union" => unsupported("it unites several tables"),
            other => unsupported(format!("the \"{other}\" table type is not supported")),
        }
    }
}

fn join_columns(node: Node<'_, '_>, on: &mut Vec<(ColumnRef, ColumnRef)>) -> Extraction<()> {
    let sides: Vec<_> = children(node, "expression").collect();
    match attr(node, "op").to_ascii_uppercase().as_str() {
        "AND" => sides
            .into_iter()
            .try_for_each(|side| join_columns(side, on)),
        "=" => {
            let column = |node: &Node<'_, '_>| {
                let source = attr(*node, "op");
                match brackets(source).as_slice() {
                    [relation, column]
                        if source.starts_with('[')
                            && source.ends_with(']')
                            && children(*node, "expression").next().is_none() =>
                    {
                        Ok(ColumnRef {
                            relation: relation.clone(),
                            column: column.clone(),
                        })
                    }
                    _ => unsupported("one of its joins uses a calculation"),
                }
            };
            let [left, right] = sides.as_slice() else {
                return unsupported("one of its joins is incomplete");
            };
            on.push((column(left)?, column(right)?));
            Ok(())
        }
        _ => unsupported("one of its joins compares columns with something other than \"=\""),
    }
}

fn named_connections<'a>(node: Node<'a, '_>) -> Vec<Connection<'a>> {
    if attr(node, "class") != "federated" {
        return vec![connection("", node)];
    }
    children(node, "named-connections")
        .flat_map(|list| children(list, "named-connection"))
        .filter_map(|named| {
            children(named, "connection")
                .next()
                .map(|node| connection(attr(named, "name"), node))
        })
        .collect()
}

fn column_map(node: Node<'_, '_>) -> BTreeMap<String, ColumnRef> {
    let mut columns = BTreeMap::new();
    for map in children(node, "cols").flat_map(|cols| children(cols, "map")) {
        if let [relation, column] = brackets(attr(map, "value")).as_slice() {
            columns.insert(
                bare(attr(map, "key")).to_owned(),
                ColumnRef {
                    relation: relation.clone(),
                    column: column.clone(),
                },
            );
        }
    }
    for record in
        children(node, "metadata-records").flat_map(|list| children(list, "metadata-record"))
    {
        let remote = child_text(record, "remote-name");
        let local = bare(child_text(record, "local-name"));
        if attr(record, "class") == "column" && !remote.is_empty() && !local.is_empty() {
            columns
                .entry(local.to_owned())
                .or_insert_with(|| ColumnRef {
                    relation: bare(child_text(record, "parent-name")).to_owned(),
                    column: remote.to_owned(),
                });
        }
    }
    columns
}

fn plain_column(reference: &str) -> Extraction<String> {
    let name = brackets(reference)
        .pop()
        .ok_or("a data source filter has no column")?;
    match name.split(':').collect::<Vec<_>>().as_slice() {
        [_] => Ok(name),
        ["none", column, "nk" | "ok" | "qk"] => Ok((*column).to_owned()),
        _ => unsupported("a data source filter uses a derived column"),
    }
}

fn literal(raw: &str) -> Extraction<SourceLiteral> {
    let inside = |mark: char| {
        raw.strip_prefix(mark)
            .and_then(|raw| raw.strip_suffix(mark))
    };
    if let Some(text) = inside('"') {
        return Ok(SourceLiteral::Text(text.replace("\"\"", "\"")));
    }
    if let Some(date) = inside('#') {
        return Ok(match date.len() {
            0..=10 => SourceLiteral::Date(date.to_owned()),
            _ => SourceLiteral::DateTime(date.to_owned()),
        });
    }
    match raw {
        "%null%" => Ok(SourceLiteral::Null),
        "true" => Ok(SourceLiteral::Boolean(true)),
        "false" => Ok(SourceLiteral::Boolean(false)),
        _ if raw.parse::<f64>().is_ok_and(f64::is_finite) => {
            Ok(SourceLiteral::Number(raw.to_owned()))
        }
        _ => unsupported("a data source filter has a value that is not supported"),
    }
}

struct Filters<F> {
    column: F,
}

impl<F: Fn(&str) -> Option<ColumnRef>> Filters<F> {
    fn compare(&self, column: &str, comparison: Comparison, raw: &str) -> Extraction<RowFilter> {
        let name = plain_column(column)?;
        let column = (self.column)(&name).ok_or("a data source filter uses a calculated column")?;
        Ok(RowFilter::Compare {
            column,
            comparison,
            literal: literal(raw)?,
        })
    }

    fn group(&self, node: Node<'_, '_>, level: &str, keep: bool) -> Extraction<Option<RowFilter>> {
        let level = match attr(node, "level") {
            "" => level,
            level => level,
        };
        let nested: Vec<_> = children(node, "groupfilter").collect();
        match (attr(node, "function"), nested.as_slice()) {
            ("level-members", []) if keep => Ok(None),
            ("member", []) => match attr(node, "member") {
                "%all%" if keep => Ok(None),
                raw => {
                    let comparison = if keep { Comparison::Eq } else { Comparison::Ne };
                    self.compare(level, comparison, raw).map(Some)
                }
            },
            ("union", [_, ..]) => {
                let mut items = Vec::new();
                for item in nested {
                    match self.group(item, level, keep)? {
                        Some(item) => items.push(item),
                        None => return Ok(None),
                    }
                }
                Ok(Some(if keep {
                    RowFilter::Any { items }
                } else {
                    RowFilter::All { items }
                }))
            }
            ("except", [all, excluded]) if keep && attr(*all, "function") == "level-members" => {
                self.group(*excluded, level, false)
            }
            ("range", []) if keep => {
                let mut items = Vec::new();
                for (name, comparison) in [("from", Comparison::Ge), ("to", Comparison::Le)] {
                    if !attr(node, name).is_empty() {
                        items.push(self.compare(level, comparison, attr(node, name))?);
                    }
                }
                Ok(Some(RowFilter::All { items }))
            }
            _ => unsupported("a data source filter is too complex"),
        }
    }

    fn filter(&self, node: Node<'_, '_>) -> Extraction<Vec<RowFilter>> {
        let column = attr(node, "column");
        match attr(node, "class") {
            "" | "categorical" => children(node, "groupfilter")
                .map(|group| self.group(group, column, true))
                .filter_map(Result::transpose)
                .collect(),
            "quantitative" if matches!(attr(node, "included-values"), "" | "in-range") => {
                [("min", Comparison::Ge), ("max", Comparison::Le)]
                    .into_iter()
                    .filter(|(tag, _)| !child_text(node, tag).is_empty())
                    .map(|(tag, comparison)| {
                        self.compare(column, comparison, child_text(node, tag))
                    })
                    .collect()
            }
            _ => unsupported("a data source filter is too complex"),
        }
    }
}

fn extract(
    datasource: Node<'_, '_>,
    entity: &Value,
    secured: &BTreeSet<(String, String)>,
) -> Extraction<ExternalSource> {
    let node = children(datasource, "connection")
        .next()
        .ok_or("it has no connection")?;
    let connections = named_connections(node);
    let mut found: Option<(Relation, SourceServer)> = None;
    for relation in node.children().filter(|child| {
        let tag = child.tag_name().name();
        tag == "relation" || tag.ends_with("...relation")
    }) {
        let mut reader = Reader {
            connections: &connections,
            used: None,
            aliases: BTreeSet::new(),
        };
        let relation = reader.relation(relation, 0)?;
        let server = reader.used.ok_or("it has no connection")?.server.clone()?;
        let current = (relation, server);
        if found.as_ref().is_some_and(|found| *found != current) {
            return unsupported("it describes its tables in two different ways");
        }
        found = Some(current);
    }
    let Some((relation, server)) = found else {
        if let Some(reason) = connections
            .iter()
            .find_map(|connection| connection.server.as_ref().err())
        {
            return Err(reason.clone());
        }
        return unsupported("it does not list its tables");
    };
    if children(datasource, "extract").any(|extract| children(extract, "filter").next().is_some()) {
        return unsupported("its extract keeps only part of the rows");
    }
    let only = match relation.aliases().as_slice() {
        [alias] => Some((*alias).to_owned()),
        _ => None,
    };
    let known: BTreeSet<String> = relation.aliases().into_iter().map(str::to_owned).collect();
    let columns: BTreeMap<String, ColumnRef> = column_map(node)
        .into_iter()
        .filter_map(|(name, mut column)| {
            if let Some(alias) = &only {
                column.relation.clone_from(alias);
            }
            known.contains(&column.relation).then_some((name, column))
        })
        .collect();
    let owner = datasource_name(datasource);
    let translator = Filters {
        column: |name: &str| columns.get(name).cloned(),
    };
    let mut filters = Vec::new();
    for filter in children(datasource, "filter") {
        if !secured.contains(&(owner.to_owned(), attr(filter, "column").to_owned())) {
            filters.extend(translator.filter(filter)?);
        }
    }
    bind_columns(
        entity,
        Dataset {
            server,
            relation,
            filters,
        },
        |name| {
            columns.get(name).map(|from| Located {
                from: from.clone(),
                types: Vec::new(),
            })
        },
    )
}

pub struct DataSourceFilter {
    pub datasource: String,
    pub label: String,
    pub column: String,
    pub rows: Result<Vec<RowFilter>, String>,
}

impl DataSourceFilter {
    pub fn obstacle(&self, is_packaged: impl Fn(&str) -> bool) -> Option<&str> {
        match &self.rows {
            Err(reason) => Some(reason),
            Ok(rows) => rows
                .iter()
                .flat_map(RowFilter::columns)
                .any(|column| !is_packaged(&column.column))
                .then_some("a data source filter uses a calculated column"),
        }
    }
}

pub fn data_source_filters(
    xml: &str,
    secured: &BTreeSet<(String, String)>,
) -> ServiceResult<Vec<DataSourceFilter>> {
    let document = parse(xml)?;
    let translator = Filters {
        column: |name: &str| {
            Some(ColumnRef {
                relation: String::new(),
                column: name.to_owned(),
            })
        },
    };
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for datasource in datasources(&document) {
        let name = datasource_name(datasource);
        if !seen.insert(name) {
            continue;
        }
        let label = match attr(datasource, "caption") {
            "" => name,
            caption => caption,
        };
        for filter in children(datasource, "filter") {
            let column = attr(filter, "column");
            if secured.contains(&(name.to_owned(), column.to_owned())) {
                continue;
            }
            found.push(DataSourceFilter {
                datasource: name.to_owned(),
                label: label.to_owned(),
                column: column.to_owned(),
                rows: translator.filter(filter),
            });
        }
    }
    Ok(found)
}

fn parse(xml: &str) -> ServiceResult<Document<'_>> {
    Document::parse(xml.trim_start_matches('\u{feff}'))
        .map_err(|_| ServiceError::bad_request("The Tableau workbook is not valid XML."))
}

fn datasources<'a, 'i>(document: &'a Document<'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    children(document.root_element(), "datasources").flat_map(|list| children(list, "datasource"))
}

fn reads_local_file(datasource: Node<'_, '_>) -> bool {
    children(datasource, "connection")
        .flat_map(|node| node.descendants())
        .any(|node| node.has_tag_name("connection") && LOCAL_CLASSES.contains(&attr(node, "class")))
}

pub fn sources(
    xml: &str,
    semantic_model: &Value,
    secured: &BTreeSet<(String, String)>,
    has_data: impl Fn(&str) -> bool,
) -> ServiceResult<Vec<EntitySource>> {
    let document = parse(xml)?;
    let entities = items(semantic_model, "entities");
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for datasource in datasources(&document) {
        let name = datasource_name(datasource);
        let Some(entity) = entities.iter().find(|entity| text(entity, "name") == name) else {
            continue;
        };
        if !seen.insert(name) {
            continue;
        }
        if has_data(name) && reads_local_file(datasource) {
            continue;
        }
        found.push(entity_source(name, extract(datasource, entity, secured)));
    }
    Ok(found)
}
