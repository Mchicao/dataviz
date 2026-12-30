use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;

use dataviz_pycompat::casefold;
use roxmltree::{Document, Node};
use serde_json::{Value, json};

use crate::dataset::Datasets;
use crate::notices::{OLD_EXTRACT, listed};
use crate::powerbi_runtime::warning;
use crate::source_ast::{SourceAst, SourceNode};
use crate::tableau_xml::{attr, bare, brackets, children, datasource_name};

const MAX_DEPTH: usize = 32;
const HYPER_HEADER: [u8; 5] = *b"Hyper";
const OLD_EXTRACT_HEADER: [u8; 5] = [0x20, 0x02, 0x01, 0x62, 0xa0];
const TEXT_SUFFIXES: [&str; 4] = [".csv", ".tab", ".tsv", ".txt"];
const EXCEL_SUFFIXES: [&str; 2] = [".xls", ".xlsx"];

fn safe_member(raw: &str) -> Option<String> {
    let path = raw.trim().replace('\\', "/");
    let is_relative = !path.is_empty() && !path.starts_with('/') && !path.contains(':');
    (is_relative && !path.split('/').any(|part| part == "..")).then_some(path)
}

fn has_suffix(path: &str, suffixes: &[&str]) -> bool {
    let path = path.to_ascii_lowercase();
    suffixes.iter().any(|suffix| path.ends_with(suffix))
}

fn header(root: &Path, member: &str) -> Option<[u8; 5]> {
    let mut found = [0; 5];
    File::open(root.join(safe_member(member)?))
        .and_then(|mut file| file.read_exact(&mut found))
        .ok()?;
    Some(found)
}

fn is_readable(root: &Path, member: &str) -> bool {
    match has_suffix(member, &[".hyper"]) {
        true => header(root, member) == Some(HYPER_HEADER),
        false => safe_member(member).is_some_and(|member| root.join(member).is_file()),
    }
}

pub(crate) fn relations<'a, 'i>(node: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(|child| {
        let tag = child.tag_name().name();
        child.is_element() && (tag == "relation" || tag.ends_with("...relation"))
    })
}

pub(crate) fn object_graph<'a, 'i>(datasource: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    datasource.children().find(|child| {
        let tag = child.tag_name().name();
        tag == "object-graph" || tag.ends_with(".true...object-graph")
    })
}

fn main_relation<'a, 'i>(connection: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    let found: Vec<_> = relations(connection).collect();
    found
        .iter()
        .find(|node| node.tag_name().name().ends_with(".true...relation"))
        .or(found.first())
        .copied()
}

struct Files<'a, 'i> {
    connections: Vec<(&'a str, Node<'a, 'i>)>,
    root: &'a Path,
    names: BTreeSet<String>,
    tables: Vec<Value>,
    members: Vec<String>,
}

impl<'a, 'i> Files<'a, 'i> {
    fn new(connection: Node<'a, 'i>, root: &'a Path) -> Self {
        let named: Vec<_> = children(connection, "named-connections")
            .flat_map(|list| children(list, "named-connection"))
            .filter_map(|named| Some((attr(named, "name"), children(named, "connection").next()?)))
            .collect();
        Self {
            connections: match named.is_empty() {
                true => vec![("", connection)],
                false => named,
            },
            root,
            names: BTreeSet::new(),
            tables: Vec::new(),
            members: Vec::new(),
        }
    }

    fn add(&mut self, name: &str, mut table: Value) -> Option<Value> {
        if name.is_empty() || !self.names.insert(casefold(name.trim_end_matches('$'))) {
            return None;
        }
        table["name"] = name.into();
        self.tables.push(table);
        Some(json!({"kind": "table", "name": name}))
    }

    fn part(&mut self, node: Node<'a, 'i>, extra: &[(String, String)]) -> Option<Value> {
        if attr(node, "type") != "table" {
            return None;
        }
        let id = attr(node, "connection");
        let connection = match self.connections.as_slice() {
            [(_, only)] => *only,
            connections => connections.iter().find(|(name, _)| *name == id)?.1,
        };
        let source = brackets(attr(node, "table"));
        let [table] = source.as_slice() else {
            return None;
        };
        let filename = attr(connection, "filename");
        let declared = children(node, "columns").next();
        let mut columns = declared.map(columns_of).unwrap_or_default();
        columns.extend_from_slice(extra);
        let mut part = json!({"name": attr(node, "name"), "columns": columns});
        let member = match attr(connection, "class") {
            "textscan" => {
                let shown = table.rsplit(['\\', '/']).next()?;
                let (directory, name) = match attr(connection, "directory") {
                    "" => filename.rsplit_once(['\\', '/']).unwrap_or(("", filename)),
                    directory => (directory, filename),
                };
                let file = match name.replace('.', "#") == shown {
                    true => name.to_owned(),
                    false => shown.replace('#', "."),
                };
                let format = |name: &str| declared.map_or("", |node| attr(node, name));
                part["text"] = json!({
                    "separator": match format("separator") {
                        "" => ",",
                        separator => separator,
                    },
                    "charset": format("character-set"),
                    "locale": format("locale"),
                    "header": format("header") != "no",
                });
                match directory {
                    "" => file,
                    directory => format!("{directory}/{file}"),
                }
            }
            "excel-direct" | "excel" => {
                part["sheet"] = table.as_str().into();
                filename.to_owned()
            }
            _ => return None,
        };
        let member = safe_member(&member)?;
        let suffixes: &[&str] = match part.get("text") {
            Some(_) => &TEXT_SUFFIXES,
            None => &EXCEL_SUFFIXES,
        };
        if !has_suffix(&member, suffixes) || !self.root.join(&member).is_file() {
            return None;
        }
        part["file"] = member.as_str().into();
        if !self.members.contains(&member) {
            self.members.push(member);
        }
        Some(part)
    }

    fn relation(&mut self, node: Node<'a, 'i>, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        let nested: Vec<_> = relations(node).collect();
        match (attr(node, "type"), nested.as_slice()) {
            ("table", _) => {
                let part = self.part(node, &[])?;
                self.add(attr(node, "name"), json!({"parts": [part]}))
            }
            ("union", [_, ..]) => {
                let united = columns_of(children(node, "columns").next()?);
                let parts = nested
                    .iter()
                    .map(|table| self.part(*table, &[]))
                    .collect::<Option<Vec<_>>>()?;
                if united.is_empty() {
                    return None;
                }
                self.add(
                    attr(node, "name"),
                    json!({"parts": parts, "united": united}),
                )
            }
            ("pivot", [source]) => {
                let (pivot, fields) = pivot_of(node)?;
                let part = self.part(*source, &fields)?;
                self.add(attr(node, "name"), json!({"parts": [part], "pivot": pivot}))
            }
            ("join" | "", [left, right]) => {
                let left = self.relation(*left, depth + 1)?;
                let right = self.relation(*right, depth + 1)?;
                join_of(node, left, right)
            }
            ("collection", [only]) => self.relation(*only, depth + 1),
            _ => None,
        }
    }

    fn collection(
        &mut self,
        nodes: &[Node<'a, 'i>],
        datasource: Node<'a, 'i>,
        connection: Node<'a, 'i>,
        leaf: Option<&str>,
    ) -> Option<(Value, Vec<Value>)> {
        let edges = related_tables(object_graph(datasource)?, connection)?;
        let ends = edges.first()?.tables.iter().map(String::as_str);
        let many = match edges.as_slice() {
            [edge] => many_end(edge.unique).map(|end| edge.tables[end].as_str()),
            _ => None,
        };
        let root = many.into_iter().chain(leaf).chain(ends).find(|table| {
            edges
                .iter()
                .all(|edge| edge.tables.iter().any(|name| name == table))
        })?;
        let named = |name: &str| nodes.iter().find(|node| attr(**node, "name") == name);
        let base = self.relation(*named(root)?, 0)?;
        let mut lookups = Vec::new();
        for edge in &edges {
            let at = usize::from(edge.tables[0] != *root);
            let table = &edge.tables[1 - at];
            let Some(node) = named(table) else {
                continue;
            };
            self.relation(*node, 0)?;
            lookups.push(json!({
                "table": table,
                "left": edge.fields[at],
                "right": edge.fields[1 - at],
                "key": edge.keys[1 - at],
            }));
        }
        Some((base, lookups))
    }
}

fn columns_of(node: Node<'_, '_>) -> Vec<(String, String)> {
    children(node, "column")
        .map(|column| {
            (
                attr(column, "name").to_owned(),
                attr(column, "datatype").to_ascii_lowercase(),
            )
        })
        .collect()
}

fn pivot_of(node: Node<'_, '_>) -> Option<(Value, Vec<(String, String)>)> {
    let types: BTreeMap<_, _> = columns_of(children(node, "columns").next()?)
        .into_iter()
        .collect();
    let labels: Vec<_> = children(node, "tag").collect();
    let groups: Vec<_> = children(node, "groups")
        .flat_map(|groups| children(groups, "group"))
        .collect();
    let ([labels], [group]) = (labels.as_slice(), groups.as_slice()) else {
        return None;
    };
    let (names, values) = (attr(*labels, "name"), attr(*group, "name"));
    let datatype = |name: &str| types.get(name).cloned().unwrap_or_default();
    let fields = children(*group, "field")
        .map(|field| brackets(attr(field, "name")).pop())
        .collect::<Option<Vec<_>>>()?;
    let pivot = json!({
        "names": names,
        "names_type": datatype(names),
        "values": values,
        "labels": children(*labels, "value")
            .map(|value| bare(attr(value, "name")))
            .collect::<Vec<_>>(),
        "fields": fields,
    });
    let fields = fields
        .into_iter()
        .map(|field| (field, datatype(values)))
        .collect();
    Some((pivot, fields))
}

pub(crate) fn operands<'a, 'i>(expression: Node<'a, 'i>) -> Option<[&'a str; 2]> {
    let sides: Vec<_> = children(expression, "expression").collect();
    let [left, right] = sides.as_slice() else {
        return None;
    };
    let is_plain = |node: &Node<'_, '_>| children(*node, "expression").next().is_none();
    (attr(expression, "op") == "=" && is_plain(left) && is_plain(right))
        .then(|| [attr(*left, "op"), attr(*right, "op")])
}

pub(crate) fn unique_ends(relationship: Node<'_, '_>) -> [bool; 2] {
    ["first-end-point", "second-end-point"].map(|tag| {
        children(relationship, tag)
            .next()
            .is_some_and(|end| attr(end, "unique-key") == "true")
    })
}

pub(crate) fn many_end(unique: [bool; 2]) -> Option<usize> {
    unique
        .contains(&true)
        .then(|| unique.iter().position(|is_unique| !is_unique))?
}

fn join_of(node: Node<'_, '_>, left: Value, right: Value) -> Option<Value> {
    let kind = match attr(node, "join").to_ascii_lowercase().as_str() {
        "" => "inner".to_owned(),
        kind => kind.to_owned(),
    };
    let expressions: Vec<_> = children(node, "clause")
        .flat_map(|clause| children(clause, "expression"))
        .collect();
    let [expression] = expressions.as_slice() else {
        return None;
    };
    let [first, second] = operands(*expression)?;
    let is_constant = |text: &str| !text.is_empty() && !text.contains('[');
    if kind == "inner" && first == second && is_constant(first) {
        return Some(json!({"kind": "join", "join": "cross", "left": left, "right": right}));
    }
    let (first, second) = (brackets(first), brackets(second));
    let ([left_table, left_field], [right_table, right_field]) =
        (first.as_slice(), second.as_slice())
    else {
        return None;
    };
    Some(json!({
        "kind": "join",
        "join": kind,
        "left": left,
        "right": right,
        "left_table": left_table,
        "left_field": left_field,
        "right_table": right_table,
        "right_field": right_field,
    }))
}

struct Edge {
    tables: [String; 2],
    fields: [String; 2],
    keys: [String; 2],
    unique: [bool; 2],
}

fn related_tables(graph: Node<'_, '_>, connection: Node<'_, '_>) -> Option<Vec<Edge>> {
    let objects: BTreeMap<&str, &str> = children(graph, "objects")
        .flat_map(|objects| children(objects, "object"))
        .filter_map(|object| {
            let relation = children(object, "properties")
                .find(|properties| attr(*properties, "context").is_empty())
                .and_then(|properties| relations(properties).next())?;
            Some((attr(object, "id"), attr(relation, "name")))
        })
        .collect();
    let fields: BTreeMap<&str, String> = children(connection, "cols")
        .flat_map(|cols| children(cols, "map"))
        .filter_map(|map| Some((attr(map, "key"), brackets(attr(map, "value")).pop()?)))
        .collect();
    children(graph, "relationships")
        .flat_map(|list| children(list, "relationship"))
        .map(|edge| {
            let endpoint = |tag: &'static str| {
                let id = attr(children(edge, tag).next()?, "object-id");
                objects.get(id).map(|name| (*name).to_owned())
            };
            let field = |name: &str| {
                fields
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| bare(name).to_owned())
            };
            let [left, right] = operands(children(edge, "expression").next()?)?;
            Some(Edge {
                tables: [endpoint("first-end-point")?, endpoint("second-end-point")?],
                fields: [field(left), field(right)],
                keys: [left.to_owned(), right.to_owned()],
                unique: unique_ends(edge),
            })
        })
        .collect()
}

fn described(
    datasource: Node<'_, '_>,
    root: &Path,
    leaf: Option<&str>,
) -> Option<(Value, Vec<String>)> {
    let connection = children(datasource, "connection").next()?;
    let relation = main_relation(connection)?;
    let nested: Vec<_> = relations(relation).collect();
    let mut files = Files::new(connection, root);
    let (base, lookups) = match (attr(relation, "type"), nested.as_slice()) {
        ("collection", [_, _, ..]) => files.collection(&nested, datasource, connection, leaf)?,
        _ => (files.relation(relation, 0)?, Vec::new()),
    };
    let federation = json!({
        "kind": "files",
        "tables": files.tables,
        "root": base,
        "lookups": lookups,
    });
    Some((federation, files.members))
}

fn relates_tables(datasource: Node<'_, '_>) -> bool {
    children(datasource, "connection")
        .next()
        .and_then(main_relation)
        .is_some_and(|relation| {
            attr(relation, "type") == "collection" && relations(relation).nth(1).is_some()
        })
}

fn reads_text(datasource: Node<'_, '_>) -> bool {
    children(datasource, "connection")
        .flat_map(|connection| connection.descendants())
        .any(|node| node.has_tag_name("connection") && attr(node, "class") == "textscan")
}

pub(crate) fn datasource_nodes<'a, 'i>(
    document: &'a Document<'i>,
) -> impl Iterator<Item = Node<'a, 'i>> {
    children(document.root_element(), "datasources")
        .flat_map(|list| children(list, "datasource"))
        .filter(|node| datasource_name(*node) != "Parameters")
}

fn packaged_files(node: &SourceNode) -> Vec<&str> {
    listed_files(node, "packaged_files")
}

fn listed_files<'a>(node: &'a SourceNode, key: &str) -> Vec<&'a str> {
    node.attribute(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn count_rows(datasource: &mut SourceNode, table: &Value, formula: Value) {
    let mut counts = datasource
        .children
        .iter_mut()
        .filter(|node| node.attribute("counted_table") == Some(table));
    if let (Some(count), None) = (counts.next(), counts.next()) {
        count.attributes.insert("formula".into(), formula);
    }
}

fn count_table_rows(datasource: &mut SourceNode, federation: &Value) {
    let root = &federation["root"];
    if root["kind"] == "table" {
        count_rows(datasource, &root["name"], json!("1"));
    }
    for lookup in federation["lookups"].as_array().into_iter().flatten() {
        if let Some(key) = lookup["key"].as_str() {
            count_rows(datasource, &lookup["table"], format!("COUNT({key})").into());
        }
    }
}

pub(crate) fn attach(workbook: &str, root: &Path, source_ast: &mut SourceAst) {
    let Ok(document) = Document::parse(workbook.trim_start_matches('\u{feff}')) else {
        return;
    };
    for datasource in datasource_nodes(&document) {
        let name = datasource_name(datasource);
        let Some(node) = source_ast
            .root
            .children
            .iter_mut()
            .find(|node| node.kind == "datasource" && node.name == name)
        else {
            continue;
        };
        let listed = packaged_files(node);
        let readable: Vec<_> = listed
            .iter()
            .filter(|member| is_readable(root, member))
            .collect();
        let is_unsupported = node
            .attribute("federation")
            .is_some_and(|federation| federation["kind"] == "unsupported");
        let has_extract = readable
            .iter()
            .any(|member| has_suffix(member, &[".hyper"]));
        let is_complete = listed.len() == 1
            && !readable.is_empty()
            && !is_unsupported
            && !relates_tables(datasource)
            && !reads_text(datasource);
        if has_extract || is_complete {
            continue;
        }
        let leaf = node
            .attribute("federation")
            .filter(|federation| federation["kind"] == "table")
            .and_then(|federation| federation["name"].as_str());
        if let Some((federation, members)) = described(datasource, root, leaf) {
            count_table_rows(node, &federation);
            node.attributes.insert("federation".into(), federation);
            node.attributes
                .insert("packaged_files".into(), members.into());
        }
    }
}

fn has_unclear_extract(node: &SourceNode, root: &Path) -> bool {
    let extracts = |files: Vec<&str>| -> BTreeSet<String> {
        files
            .into_iter()
            .filter(|file| has_suffix(file, &[".hyper"]) && is_readable(root, file))
            .filter_map(safe_member)
            .collect()
    };
    let packaged = extracts(packaged_files(node));
    let named = extracts(listed_files(node, "extract_files"));
    packaged.len() > 1 && packaged.intersection(&named).count() != 1
}

fn is_old_extract(datasource: Node<'_, '_>, root: &Path) -> bool {
    datasource
        .descendants()
        .filter(|node| node.has_tag_name("connection"))
        .any(|connection| header(root, attr(connection, "dbname")) == Some(OLD_EXTRACT_HEADER))
}

pub(crate) fn missing_data(
    workbook: &str,
    root: &Path,
    source_ast: &SourceAst,
    datasets: &Datasets,
) -> Vec<Value> {
    let Ok(document) = Document::parse(workbook.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let mut old = Vec::new();
    let mut unclear = Vec::new();
    let mut unreadable = Vec::new();
    for datasource in datasource_nodes(&document) {
        let name = datasource_name(datasource);
        if datasets.contains_key(name) {
            continue;
        }
        let shown = match attr(datasource, "caption") {
            "" => name,
            caption => caption,
        };
        if is_old_extract(datasource, root) {
            old.push(shown);
        } else if source_ast
            .root
            .children
            .iter()
            .any(|node| node.name == name && has_unclear_extract(node, root))
        {
            unclear.push(shown);
        } else if source_ast.root.children.iter().any(|node| {
            node.name == name
                && packaged_files(node)
                    .iter()
                    .filter_map(|member| safe_member(member))
                    .any(|member| root.join(member).is_file())
        }) {
            unreadable.push(shown);
        }
    }
    let mut warnings = Vec::new();
    if !old.is_empty() {
        warnings.push(warning(
            OLD_EXTRACT,
            format!(
                "Not migrated from Tableau: data in the old .tde extract format ({}). Open the workbook in a current version of Tableau, refresh the extracts, save it and import it again.",
                listed(&old)
            ),
        ));
    }
    let mut not_migrated = |message| {
        warnings.push(warning("TABLEAU_FEATURE_NOT_MIGRATED", message));
    };
    if !unclear.is_empty() {
        not_migrated(format!(
            "Not migrated from Tableau: data sources with several packaged extracts where the workbook does not name one ({}). Their visuals show no data.",
            listed(&unclear)
        ));
    }
    if !unreadable.is_empty() {
        not_migrated(format!(
            "Not migrated from Tableau: packaged data that could not be read ({}). Its visuals show no data.",
            listed(&unreadable)
        ));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;

    const WORKBOOK: &str = r#"<workbook><datasources>
      <datasource name='plain' caption='Plain'><connection class='federated'><named-connections>
        <named-connection name='t'><connection class='textscan' directory='Data' filename='a.b.csv'/></named-connection></named-connections>
        <relation connection='t' name='a.b.csv' table='[a#b#csv]' type='table'><columns character-set='UTF-8' header='yes' locale='en_US' separator=','><column name='Id' datatype='integer'/></columns></relation>
      </connection></datasource>
      <datasource name='union'><connection class='federated'><named-connections>
        <named-connection name='t'><connection class='textscan' directory='Data' filename='one.txt'/></named-connection></named-connections>
        <relation all='true' name='one.txt+' type='union'><columns><column name='Id' datatype='integer'/><column name='Table Name' datatype='string'/></columns>
          <relation connection='t' name='one.txt' table='[one#txt]' type='table'><columns separator='&#9;'><column name='Id' datatype='integer'/></columns></relation>
          <relation connection='t' name='two.txt' table='[C:\Old\two#txt]' type='table'><columns separator='&#9;'><column name='Id' datatype='integer'/></columns></relation>
        </relation></connection></datasource>
      <datasource name='pivot'><connection class='federated'><named-connections>
        <named-connection name='x'><connection class='excel-direct' filename='Data/wide.xlsx'/></named-connection></named-connections>
        <relation name='Pivot' type='pivot'><columns><column name='Year' datatype='integer'/><column name='Value' datatype='real'/></columns>
          <tag name='Year'><value name='[1960]'/></tag><groups><group name='Value'><field name='[Data].[1960]'/></group></groups>
          <relation connection='x' name='Data' table='[Data$]' type='table'><columns header='no'><column name='Country' datatype='string'/></columns></relation>
        </relation></connection></datasource>
      <datasource name='cross'><connection class='federated'><named-connections>
        <named-connection name='t'><connection class='textscan' directory='Data' filename='one.txt'/></named-connection>
        <named-connection name='x'><connection class='excel-direct' filename='Data/wide.xlsx'/></named-connection></named-connections>
        <relation join='inner' type='join'><clause type='join'><expression op='='><expression op='1'/><expression op='1'/></expression></clause>
          <relation connection='t' name='one.txt' table='[one#txt]' type='table'/><relation connection='x' name='Dates' table='[Dates$]' type='table'/>
        </relation></connection></datasource>
      <datasource name='related'><connection class='federated'><named-connections>
        <named-connection name='t'><connection class='textscan' directory='Data' filename='one.txt'/></named-connection></named-connections>
        <_.fcp.Model.false...relation connection='t' name='two.txt' table='[two#txt]' type='table'/>
        <_.fcp.Model.true...relation type='collection'>
          <relation connection='t' name='one.txt' table='[one#txt]' type='table'/><relation connection='t' name='two.txt' table='[two#txt]' type='table'/>
        </_.fcp.Model.true...relation>
        <cols><map key='[Id (two)]' value='[two.txt].[Id]'/></cols></connection>
        <_.fcp.Model.true...object-graph><objects>
          <object id='A'><properties context=''><relation name='one.txt' type='table'/></properties></object>
          <object id='B'><properties context=''><relation name='two.txt' type='table'/></properties></object></objects>
          <relationships><relationship><expression op='='><expression op='[Id]'/><expression op='[Id (two)]'/></expression><first-end-point object-id='A'/><second-end-point object-id='B'/></relationship></relationships>
        </_.fcp.Model.true...object-graph></datasource>
      <datasource name='absent'><connection class='federated'><named-connections>
        <named-connection name='t'><connection class='textscan' directory='C:/Users/me' filename='one.txt'/></named-connection></named-connections>
        <relation connection='t' name='one.txt' table='[one#txt]' type='table'/></connection></datasource>
      <datasource name='old' caption='Old Sales'><connection class='federated'/><extract><connection class='hyper' dbname='Data/old.hyper'/></extract></datasource>
      <datasource name='broken'><connection class='federated'/></datasource>
    </datasources></workbook>"#;

    fn node(name: &str, files: &[&str]) -> SourceNode {
        let mut node = SourceNode::power_bi(format!("sn_{name}"), "datasource", "datasource", name);
        node.attributes
            .insert("packaged_files".into(), json!(files));
        node
    }

    fn packaged() -> (tempfile::TempDir, SourceAst) {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("Data")).unwrap();
        for name in ["a.b.csv", "one.txt", "two.txt", "wide.xlsx"] {
            std::fs::write(root.path().join("Data").join(name), "x").unwrap();
        }
        let mut old = OLD_EXTRACT_HEADER.to_vec();
        old.extend([0; 32]);
        std::fs::write(root.path().join("Data/old.hyper"), old).unwrap();
        let mut document = SourceNode::power_bi("sn_root".into(), "document", "workbook", "w");
        document.children = vec![
            node("plain", &["a.b.csv"]),
            node("union", &[]),
            node("pivot", &["Data/wide.xlsx"]),
            node("cross", &["Data/wide.xlsx"]),
            node("related", &[]),
            node("absent", &[]),
            node("old", &["Data/old.hyper"]),
            node("broken", &["Data/wide.xlsx"]),
        ];
        for at in [2, 3] {
            document.children[at]
                .attributes
                .insert("federation".into(), json!({"kind": "unsupported"}));
        }
        let ast = SourceAst {
            origin_kind: "tableau".into(),
            root: document,
            provenance: None,
            metadata: Map::new(),
        };
        (root, ast)
    }

    #[test]
    fn packaged_files_describe_the_data_sources_that_read_them() {
        let (root, mut ast) = packaged();
        ast.root.children[4].children = ["one.txt", "two.txt"]
            .map(|table| {
                let mut count = SourceNode::power_bi(
                    format!("sn_{table}"),
                    "calculation",
                    "calculation",
                    table,
                );
                count.attributes = Map::from_iter([
                    ("counted_table".into(), json!(table)),
                    ("formula".into(), json!("COUNT_ROWS()")),
                ]);
                count
            })
            .into();
        attach(WORKBOOK, root.path(), &mut ast);
        let federation = |at: usize| &ast.root.children[at].attributes["federation"];
        assert_eq!(
            federation(0)["tables"][0]["parts"][0],
            json!({
                "name": "a.b.csv",
                "columns": [["Id", "integer"]],
                "text": {"separator": ",", "charset": "UTF-8", "locale": "en_US", "header": true},
                "file": "Data/a.b.csv",
            })
        );
        assert_eq!(
            ast.root.children[1].attributes["packaged_files"],
            json!(["Data/one.txt", "Data/two.txt"])
        );
        assert_eq!(federation(1)["tables"][0]["united"][1][0], "Table Name");
        assert_eq!(
            federation(2)["tables"][0]["pivot"],
            json!({"names": "Year", "names_type": "integer", "values": "Value", "labels": ["1960"], "fields": ["1960"]})
        );
        assert_eq!(
            federation(2)["tables"][0]["parts"][0]["columns"],
            json!([["Country", "string"], ["1960", "real"]])
        );
        assert_eq!(federation(3)["root"]["join"], "cross");
        assert_eq!(federation(4)["root"]["name"], "one.txt");
        assert_eq!(
            federation(4)["lookups"],
            json!([{"table": "two.txt", "left": "Id", "right": "Id", "key": "[Id (two)]"}])
        );
        let formulas: Vec<_> = ast.root.children[4]
            .children
            .iter()
            .map(|count| &count.attributes["formula"])
            .collect();
        assert_eq!(formulas, ["1", "COUNT([Id (two)])"]);
        assert!(!ast.root.children[5].attributes.contains_key("federation"));
    }

    #[test]
    fn one_packaged_text_file_keeps_its_format() {
        let workbook = r#"<workbook><datasources>
          <datasource name='text'><connection class='federated'><named-connections>
            <named-connection name='t'><connection class='textscan' directory='' filename='Data/a.b.csv'/></named-connection></named-connections>
            <relation connection='t' name='a.b.csv' table='[a#b#csv]' type='table'><columns character-set='windows-1252' header='no' locale='de_DE' separator=';'><column name='Day' datatype='date'/></columns></relation>
          </connection></datasource>
          <datasource name='book'><connection class='federated'><named-connections>
            <named-connection name='x'><connection class='excel-direct' filename='Data/wide.xlsx'/></named-connection></named-connections>
            <relation connection='x' name='Data' table='[Data$]' type='table'/>
          </connection></datasource>
        </datasources></workbook>"#;
        let (root, mut ast) = packaged();
        ast.root.children = vec![
            node("text", &["Data/a.b.csv"]),
            node("book", &["Data/wide.xlsx"]),
        ];
        for (at, name) in ["a.b.csv", "Data"].into_iter().enumerate() {
            ast.root.children[at]
                .attributes
                .insert("federation".into(), json!({"kind": "table", "name": name}));
        }
        attach(workbook, root.path(), &mut ast);
        let [text, book] = ast.root.children.as_slice() else {
            panic!("two data sources");
        };
        assert_eq!(
            text.attributes["federation"],
            json!({
                "kind": "files",
                "tables": [{"name": "a.b.csv", "parts": [{
                    "name": "a.b.csv",
                    "columns": [["Day", "date"]],
                    "text": {"separator": ";", "charset": "windows-1252", "locale": "de_DE", "header": false},
                    "file": "Data/a.b.csv",
                }]}],
                "root": {"kind": "table", "name": "a.b.csv"},
                "lookups": [],
            })
        );
        assert_eq!(text.attributes["packaged_files"], json!(["Data/a.b.csv"]));
        assert_eq!(
            book.attributes["federation"],
            json!({"kind": "table", "name": "Data"})
        );
    }

    #[test]
    fn the_base_relation_of_the_workbook_is_the_root() {
        for (leaf, root, lookup) in [
            ("one.txt", "one.txt", "two.txt"),
            ("two.txt", "two.txt", "one.txt"),
            ("absent.txt", "one.txt", "two.txt"),
        ] {
            let (folder, mut ast) = packaged();
            ast.root.children[4]
                .attributes
                .insert("federation".into(), json!({"kind": "table", "name": leaf}));
            attach(WORKBOOK, folder.path(), &mut ast);
            let federation = &ast.root.children[4].attributes["federation"];
            assert_eq!(federation["root"]["name"], root);
            assert_eq!(federation["lookups"][0]["table"], lookup);
        }
    }

    #[test]
    fn the_end_with_repeated_keys_is_the_root() {
        let first = "<first-end-point object-id='A'";
        let second = "<second-end-point object-id='B'";
        let marked = |workbook: &str, end: &str| {
            workbook.replace(
                end,
                &format!("{end} guaranteed-value='true' unique-key='true'"),
            )
        };
        for (workbook, leaf, root) in [
            (marked(WORKBOOK, second), "two.txt", "one.txt"),
            (marked(WORKBOOK, first), "one.txt", "two.txt"),
            (
                marked(&marked(WORKBOOK, first), second),
                "two.txt",
                "two.txt",
            ),
        ] {
            let (folder, mut ast) = packaged();
            ast.root.children[4]
                .attributes
                .insert("federation".into(), json!({"kind": "table", "name": leaf}));
            attach(&workbook, folder.path(), &mut ast);
            let federation = &ast.root.children[4].attributes["federation"];
            assert_eq!(federation["root"]["name"], root);
            assert_ne!(federation["lookups"][0]["table"], root);
        }
    }

    #[test]
    fn data_sources_without_data_are_named() {
        let (root, ast) = packaged();
        let notices = missing_data(WORKBOOK, root.path(), &ast, &Datasets::new());
        let messages: Vec<_> = notices
            .iter()
            .filter_map(|notice| notice["message"].as_str())
            .collect();
        assert_eq!(notices[0]["code"], OLD_EXTRACT);
        assert_eq!(notices[1]["code"], "TABLEAU_FEATURE_NOT_MIGRATED");
        assert_eq!(
            messages,
            [
                "Not migrated from Tableau: data in the old .tde extract format (Old Sales). Open the workbook in a current version of Tableau, refresh the extracts, save it and import it again.",
                "Not migrated from Tableau: packaged data that could not be read (pivot, cross, broken). Its visuals show no data.",
            ]
        );
    }

    #[test]
    fn data_sources_with_an_unclear_extract_are_named() {
        let (root, mut ast) = packaged();
        for name in ["a.hyper", "b.hyper"] {
            std::fs::write(root.path().join("Data").join(name), "Hyper").unwrap();
        }
        let files = json!(["Data/a.hyper", "Data/b.hyper"]);
        let plain = &mut ast.root.children[0].attributes;
        plain.insert("packaged_files".into(), files);
        let unclear = "Not migrated from Tableau: data sources with several packaged extracts where the workbook does not name one (Plain). Their visuals show no data.";
        let is_named = |ast: &SourceAst| {
            missing_data(WORKBOOK, root.path(), ast, &Datasets::new())
                .iter()
                .any(|notice| notice["message"] == unclear)
        };
        assert!(is_named(&ast));
        let plain = &mut ast.root.children[0].attributes;
        plain.insert("extract_files".into(), json!(["Data/b.hyper"]));
        assert!(!is_named(&ast));
    }
}
