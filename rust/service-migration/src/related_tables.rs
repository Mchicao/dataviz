use std::collections::{BTreeMap, BTreeSet};

use dataviz_pycompat::casefold;
use roxmltree::{Document, Node};

use crate::dataset::{Datasets, MaterializedDataset};
use crate::file_sources::{
    datasource_nodes, many_end, object_graph, operands, relations, unique_ends,
};
use crate::source_ast::{SourceAst, SourceNode};
use crate::tableau_xml::{attr, bare, brackets, child_text, children, datasource_name};

const REPEATED_ROWS: &str = "repeated rows";
const UNMATCHED_ROWS: &str = "unmatched rows";

pub(crate) struct RelatedTable {
    pub name: String,
    pub key: Option<String>,
    pub fields: BTreeSet<String>,
    pub is_repeated: bool,
    pub is_unmatched: bool,
}

struct Object {
    id: String,
    title: String,
    names: BTreeSet<String>,
}

pub(crate) fn left_out_rows(name: &str) -> Option<(String, bool)> {
    let mut parts = brackets(name).into_iter();
    let (Some(table), Some(rows), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    match rows.as_str() {
        REPEATED_ROWS => Some((table, true)),
        UNMATCHED_ROWS => Some((table, false)),
        _ => None,
    }
}

fn relation_names(node: Node<'_, '_>, found: &mut BTreeSet<String>) {
    if !attr(node, "name").is_empty() {
        found.insert(casefold(attr(node, "name")));
    }
    for nested in relations(node) {
        relation_names(nested, found);
    }
}

fn objects(graph: Node<'_, '_>) -> Vec<Object> {
    children(graph, "objects")
        .flat_map(|objects| children(objects, "object"))
        .map(|object| {
            let id = attr(object, "id");
            let relation = children(object, "properties")
                .find(|properties| attr(*properties, "context").is_empty())
                .and_then(|properties| relations(properties).next());
            let mut names = BTreeSet::from([casefold(id)]);
            if let Some(relation) = relation {
                relation_names(relation, &mut names);
            }
            Object {
                id: id.to_owned(),
                title: match relation.map_or("", |relation| attr(relation, "name")) {
                    "" => id,
                    name => name,
                }
                .to_owned(),
                names,
            }
        })
        .collect()
}

struct Edge<'a> {
    ends: [&'a str; 2],
    keys: Option<[&'a str; 2]>,
    unique: [bool; 2],
}

fn edges<'a>(graph: Node<'a, '_>) -> Vec<Edge<'a>> {
    children(graph, "relationships")
        .flat_map(|list| children(list, "relationship"))
        .filter_map(|edge| {
            let end = |tag: &'static str| Some(attr(children(edge, tag).next()?, "object-id"));
            Some(Edge {
                ends: [end("first-end-point")?, end("second-end-point")?],
                keys: children(edge, "expression").next().and_then(operands),
                unique: unique_ends(edge),
            })
        })
        .collect()
}

fn recorded_owners(datasource: Node<'_, '_>, objects: &[Object]) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    let records = children(datasource, "extract")
        .flat_map(|extract| children(extract, "connection"))
        .flat_map(|connection| children(connection, "metadata-records"))
        .flat_map(|records| children(records, "metadata-record"))
        .filter(|record| attr(*record, "class") == "column");
    for record in records {
        let table = casefold(bare(child_text(record, "parent-name")));
        let owner = objects
            .iter()
            .position(|object| object.names.contains(&table));
        let field = brackets(child_text(record, "local-name")).pop();
        if let (Some(field), Some(owner)) = (field, owner) {
            found.entry(field).or_insert(owner);
        }
    }
    found
}

fn owners(datasource: Node<'_, '_>, objects: &[Object]) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    for map in datasource
        .descendants()
        .filter(|node| node.has_tag_name("cols"))
        .flat_map(|cols| children(cols, "map"))
    {
        let [table, _]: [String; 2] = brackets(attr(map, "value")).try_into().unwrap_or_default();
        let table = casefold(&table);
        let owner = objects
            .iter()
            .position(|object| object.names.contains(&table));
        if let (Some(field), Some(owner)) = (brackets(attr(map, "key")).pop(), owner) {
            found.entry(field).or_insert(owner);
        }
    }
    if found.is_empty() {
        return recorded_owners(datasource, objects);
    }
    found
}

fn base_object<'a>(source: &SourceNode, objects: &'a [Object]) -> Option<&'a str> {
    let federation = source.attribute("federation")?;
    let is_described = federation["kind"] == "files";
    let table = match is_described {
        true => &federation["root"],
        false => federation,
    };
    if table["kind"] != "table" {
        return None;
    }
    let name = table["name"].as_str()?;
    let key = casefold(name);
    let prefix = format!("{key}_");
    let mut found = objects.iter().filter(|object| {
        let id = casefold(&object.id);
        match is_described {
            true => object.title == name,
            false => id == key || id.starts_with(&prefix),
        }
    });
    match (found.next(), found.next()) {
        (Some(object), None) => Some(&object.id),
        _ => None,
    }
}

fn of_datasource(
    datasource: Node<'_, '_>,
    source: Option<&SourceNode>,
    dataset: &MaterializedDataset,
) -> Option<Vec<RelatedTable>> {
    let graph = object_graph(datasource)?;
    let edges = edges(graph);
    let ends = edges.first()?.ends;
    let objects = objects(graph);
    let many = match edges.as_slice() {
        [edge] => many_end(edge.unique).map(|end| edge.ends[end]),
        _ => None,
    };
    let main = many
        .into_iter()
        .chain(source.and_then(|source| base_object(source, &objects)))
        .chain(ends)
        .find(|table| edges.iter().all(|edge| edge.ends.contains(table)))?;
    let owners = owners(datasource, &objects);
    let is_loaded = |field: &str| dataset.schema.iter().any(|column| column.name == field);
    let left_out: Vec<_> = dataset
        .omitted_columns
        .iter()
        .filter_map(|name| left_out_rows(name))
        .collect();
    let related = objects
        .iter()
        .enumerate()
        .filter(|(_, object)| object.id != main)
        .filter_map(|(at, object)| {
            let fields: BTreeSet<String> = owners
                .iter()
                .filter(|(field, owner)| **owner == at && is_loaded(field))
                .map(|(field, _)| field.clone())
                .collect();
            if fields.is_empty() {
                return None;
            }
            let mut keys = edges
                .iter()
                .filter(|edge| edge.ends.contains(&object.id.as_str()))
                .map(|edge| {
                    edge.keys
                        .map(|keys| keys[usize::from(edge.ends[0] == main)])
                });
            let key = match (keys.next(), keys.next()) {
                (Some(key), None) => key.map(|key| bare(key).to_owned()),
                _ => None,
            };
            let has_left_out = |wanted: bool| {
                left_out.iter().any(|(table, is_repeated)| {
                    *is_repeated == wanted && object.names.contains(&casefold(table))
                })
            };
            Some(RelatedTable {
                name: object.title.clone(),
                key: key.filter(|key| fields.contains(key)),
                is_repeated: has_left_out(true),
                is_unmatched: has_left_out(false),
                fields,
            })
        })
        .collect::<Vec<_>>();
    (!related.is_empty()).then_some(related)
}

pub(crate) fn find(
    workbook: &str,
    source_ast: &SourceAst,
    datasets: &Datasets,
) -> BTreeMap<String, Vec<RelatedTable>> {
    let Ok(document) = Document::parse(workbook.trim_start_matches('\u{feff}')) else {
        return BTreeMap::new();
    };
    datasource_nodes(&document)
        .filter_map(|datasource| {
            let name = datasource_name(datasource);
            let source = source_ast
                .root
                .children
                .iter()
                .find(|node| node.kind == "datasource" && node.name == name);
            let related = of_datasource(datasource, source, datasets.get(name)?)?;
            Some((name.to_owned(), related))
        })
        .collect()
}
