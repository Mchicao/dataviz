use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const PROTOCOL: &str = "dataviz.tableau_import.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = MAX_XML_BYTES * 6 + 65536;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_NODES: u32 = 100_000;
const MAX_DEPTH: usize = 64;
const MAX_SCALAR_BYTES: usize = 1024 * 1024;
const MAX_VISITS: usize = 2_000_000;
type Result<T> = std::result::Result<T, &'static str>;
type Object = Map<String, Value>;

fn elements<'a, 'i>(n: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(Node::is_element)
}

fn is_relation_tag(name: &str) -> bool {
    name == "relation" || name.ends_with("...relation")
}

fn tag<'a>(n: Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn attr<'a>(n: Node<'a, '_>, key: &str) -> &'a str {
    n.attribute(key).unwrap_or("")
}

fn first<'a>(n: Node<'a, '_>, keys: &[&str], fallback: &'a str) -> &'a str {
    keys.iter()
        .map(|key| attr(n, key))
        .find(|value| !value.is_empty())
        .unwrap_or(fallback)
}

fn text(n: Node<'_, '_>) -> String {
    n.children()
        .take_while(|child| !child.is_element())
        .filter(Node::is_text)
        .filter_map(|child| child.text())
        .collect()
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    elements(n)
        .find(|node| tag(*node) == name && node.tag_name().namespace().is_none())
        .or_else(|| elements(n).find(|node| tag(*node) == name))
}

fn direct_text(n: Node<'_, '_>, name: &str) -> String {
    let plain = elements(n)
        .find(|node| tag(*node) == name && node.tag_name().namespace().is_none())
        .map(text)
        .unwrap_or_default();
    if !plain.is_empty() {
        return plain.to_owned();
    }
    elements(n)
        .find(|node| tag(*node) == name)
        .map(text)
        .unwrap_or_default()
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|v| seen.insert(v.clone()))
        .collect()
}

fn id(path: &[&str]) -> Result<String> {
    if path.iter().any(|segment| segment.is_empty()) {
        return Err("invalid_identity");
    }
    let mut digest = Sha256::new();
    digest.update(b"tableau");
    for segment in path {
        digest.update(b"\x1f");
        digest.update(segment.as_bytes());
    }
    Ok(format!("sn_{:x}", digest.finalize())[..19].to_owned())
}

fn pystr(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(number) if number.is_f64() => {
            let rendered = format!("{:?}", number.as_f64().unwrap_or_default());
            match rendered.split_once('e') {
                Some((mantissa, exponent)) => match exponent.parse::<i32>() {
                    Ok(exponent) => format!("{mantissa}e{exponent:+03}"),
                    Err(_) => rendered,
                },
                None => rendered,
            }
        }
        _ => v.to_string(),
    }
}

struct Parser {
    visits: Cell<usize>,
    output: Cell<usize>,
    fields: Regex,
    qualified: Regex,
    wildcard: Regex,
    wildcard_any: Regex,
    not: Regex,
    security: Regex,
    unescape: Regex,
    integer: Regex,
    float: Regex,
}

impl Parser {
    fn new() -> Result<Self> {
        let re = |pattern| Regex::new(pattern).map_err(|_| "internal");
        Ok(Self {
            visits: Cell::new(0),
            output: Cell::new(0),
            fields: re(r"(?:\[[^\]]+\]\.)?\[([^\]]+)\]")?,
            qualified: re(r"\[([^\]]+)\]\.\[([^\]]+)\]")?,
            wildcard: re(
                r#"(?is)\A(CONTAINS|STARTSWITH|ENDSWITH)\s*\(\s*(?:STR\s*\(\s*\[[^\]]+\]\s*\)|\[[^\]]+\])\s*,\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')\s*\)\z"#,
            )?,
            wildcard_any: re(r"(?i)\b(CONTAINS|STARTSWITH|ENDSWITH)\s*\(")?,
            not: re(r"(?i)^\s*NOT\s+")?,
            security: re(
                r"(?i)\b(?:ISCURRENTUSER|ISMEMBEROF|USERNAME|FULLNAME|USERDOMAIN|USERATTRIBUTE)\s*\(",
            )?,
            unescape: re(r#"\\(['"\\])"#)?,
            integer: re(r"\A[+-]?[0-9](?:_?[0-9])*\z")?,
            float: re(
                r"(?i)\A[+-]?(?:(?:[0-9](?:_?[0-9])*)?(?:\.(?:[0-9](?:_?[0-9])*)?)|[0-9](?:_?[0-9])*)(?:e[+-]?[0-9](?:_?[0-9])*)?\z",
            )?,
        })
    }

    fn charge(&self, bytes: usize) -> Result<()> {
        let next = self.output.get().saturating_add(bytes);
        if next > MAX_OUTPUT_BYTES {
            return Err("output_limit");
        }
        self.output.set(next);
        Ok(())
    }

    fn walk<'a, 'i>(&self, n: Node<'a, 'i>) -> Result<Vec<Node<'a, 'i>>> {
        let mut result = Vec::new();
        for node in n.descendants() {
            let count = self.visits.get() + 1;
            if count > MAX_VISITS {
                return Err("traversal_limit");
            }
            self.visits.set(count);
            if node.is_element() {
                result.push(node);
            }
        }
        Ok(result)
    }

    fn attrs(&self, n: Node<'_, '_>) -> Result<Object> {
        let mut attrs = Object::new();
        for a in n.attributes() {
            self.charge(
                32 + 6 * (a.name().len() + a.namespace().unwrap_or("").len() + a.value().len()),
            )?;
            let key = match a.namespace() {
                Some(ns) => format!("{{{ns}}}{}", a.name()),
                None => a.name().to_owned(),
            };
            attrs.insert(key, json!(a.value()));
        }
        Ok(attrs)
    }

    fn known_structure(
        &self,
        root: Node<'_, '_>,
        allowed: &[&str],
        retained: &[&str],
    ) -> Result<()> {
        let mut pending = vec![root];
        while let Some(n) = pending.pop() {
            let visits = self.visits.get() + 1;
            if visits > MAX_VISITS {
                return Err("traversal_limit");
            }
            self.visits.set(visits);
            if retained.contains(&tag(n)) {
                continue;
            }
            if !allowed.contains(&tag(n)) {
                return Err("unsupported_structure");
            }
            pending.extend(elements(n));
        }
        Ok(())
    }

    fn raw(&self, n: Node<'_, '_>) -> Result<Value> {
        self.charge(64 + 6 * (tag(n).len() + text(n).len()))?;
        let mut raw = Object::new();
        raw.insert("tag".into(), json!(tag(n)));
        let attrs = self.attrs(n)?;
        if !attrs.is_empty() {
            raw.insert("attrib".into(), attrs.into());
        }
        if !text(n).trim().is_empty() {
            raw.insert("text".into(), json!(text(n).trim()));
        }
        let children = elements(n)
            .map(|c| self.raw(c))
            .collect::<Result<Vec<_>>>()?;
        if !children.is_empty() {
            raw.insert("children".into(), children.into());
        }
        Ok(raw.into())
    }

    fn node(
        &self,
        path: &[&str],
        classification: (&str, &str),
        name: &str,
        attrs: Object,
        raw: Value,
        children: Vec<Value>,
    ) -> Result<Value> {
        let (kind, origin_tag) = classification;
        self.charge(256 + 6 * (name.len() + origin_tag.len()))?;
        Ok(
            json!({"node_id": id(path)?, "kind": kind, "origin_kind": "tableau", "origin_tag": origin_tag, "name": name, "attributes": attrs, "raw_payload": raw, "children": children}),
        )
    }

    fn unknown(&self, n: Node<'_, '_>, owner: &str, name: &str, index: usize) -> Result<Value> {
        self.node(
            &[owner, name, tag(n), &index.to_string()],
            ("unknown", tag(n)),
            tag(n),
            self.attrs(n)?,
            self.raw(n)?,
            vec![],
        )
    }

    fn refs(&self, s: &str) -> Vec<String> {
        unique(self.fields.captures_iter(s).map(|c| c[1].to_owned()))
    }

    fn literal(&self, s: &str) -> Result<Value> {
        let v = s.trim();
        if v.starts_with('"') && v.ends_with('"') {
            return Ok(serde_json::from_str(v).unwrap_or_else(|_| {
                json!(
                    v.get(1..v.len().saturating_sub(1))
                        .unwrap_or("")
                        .replace("\\\"", "\"")
                        .replace("\\'", "'")
                )
            }));
        }
        if v.starts_with('\'') && v.ends_with('\'') {
            return Ok(json!(self.unescape.replace_all(
                v.get(1..v.len().saturating_sub(1)).unwrap_or(""),
                "$1"
            )));
        }
        if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
            return Ok(json!(v.eq_ignore_ascii_case("true")));
        }
        let normalized = v.replace('_', "");
        if normalized.len() > 4300 && (self.integer.is_match(v) || self.float.is_match(v)) {
            return Err("unsupported_literal");
        }
        if v.contains(['.', 'e', 'E']) && self.float.is_match(v) {
            if let Ok(number) = normalized.parse::<f64>() {
                if !number.is_finite() {
                    return Err("unsupported_literal");
                }
                return Ok(json!(number));
            }
        } else if self.integer.is_match(v) {
            if let Ok(number) = normalized.parse::<i64>() {
                return Ok(json!(number));
            }
            let digits = normalized
                .trim_start_matches(['+', '-'])
                .trim_start_matches('0');
            let canonical = format!(
                "{}{}",
                if normalized.starts_with('-') { "-" } else { "" },
                if digits.is_empty() { "0" } else { digits }
            );
            return serde_json::from_str(&canonical).map_err(|_| "unsupported_literal");
        } else if v
            .chars()
            .any(|c| dataviz_pycompat::py_isnumeric(c) && !c.is_ascii())
            && v.chars().all(|c| {
                dataviz_pycompat::py_isnumeric(c) || ['+', '-', '_', '.', 'e', 'E'].contains(&c)
            })
        {
            return Err("unsupported_literal");
        }
        Ok(json!(v))
    }

    fn packaged(&self, n: Node<'_, '_>) -> Result<Vec<String>> {
        let mut values = Vec::new();
        for c in self.walk(n)? {
            if tag(c) != "connection" {
                continue;
            }
            for key in ["dbname", "filename"] {
                let value = attr(c, key).replace('\\', "/").trim().to_owned();
                let drive = value.as_bytes().get(1) == Some(&b':')
                    && value
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphabetic)
                    && value.as_bytes().get(2) == Some(&b'/');
                let suffix = value
                    .rsplit('/')
                    .find(|part| !part.is_empty() && *part != ".")
                    .unwrap_or("")
                    .rsplit_once('.')
                    .filter(|(stem, _)| !stem.is_empty())
                    .map(|(_, suffix)| suffix.to_lowercase());
                if !value.is_empty()
                    && !value.starts_with('/')
                    && !drive
                    && !value.split('/').any(|p| p == "..")
                    && suffix
                        .as_deref()
                        .is_some_and(|s| ["csv", "hyper", "xls", "xlsx"].contains(&s))
                {
                    values.push(value);
                }
            }
        }
        Ok(unique(values))
    }

    fn bindings(&self, n: Node<'_, '_>) -> Result<Object> {
        let mut bindings = Object::new();
        for extract in elements(n).filter(|n| tag(*n) == "extract") {
            for connection in elements(extract).filter(|n| tag(*n) == "connection") {
                let mut columns = Object::new();
                for cols in elements(connection).filter(|n| tag(*n) == "cols") {
                    for mapping in elements(cols).filter(|n| tag(*n) == "map") {
                        let key = attr(mapping, "key");
                        let value = attr(mapping, "value");
                        if key.is_empty() || value.is_empty() {
                            continue;
                        }
                        let logical = key.trim_matches(['[', ']']);
                        if columns.get(logical).is_some_and(|old| old != value) {
                            return Err("conflicting_bindings");
                        }
                        columns.insert(logical.into(), json!(value));
                    }
                }
                if !columns.is_empty() {
                    for member in self.packaged(connection)? {
                        if bindings
                            .get(&member)
                            .is_some_and(|old| old != &json!(columns))
                        {
                            return Err("conflicting_bindings");
                        }
                        self.charge(serde_json::to_vec(&columns).map_err(|_| "internal")?.len())?;
                        bindings.insert(member, json!(columns));
                    }
                }
            }
        }
        Ok(bindings)
    }

    fn root_relations<'a, 'i>(&self, n: Node<'a, 'i>) -> Result<Vec<Node<'a, 'i>>> {
        let mut roots = Vec::new();
        let mut stack: Vec<Node<'a, 'i>> = elements(n).collect();
        stack.reverse();
        while let Some(current) = stack.pop() {
            let count = self.visits.get() + 1;
            if count > MAX_VISITS {
                return Err("traversal_limit");
            }
            self.visits.set(count);
            if is_relation_tag(tag(current)) {
                roots.push(current);
                continue;
            }
            let children: Vec<_> = elements(current).collect();
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        Ok(roots)
    }

    fn relation_spec(&self, n: Node<'_, '_>) -> Result<Option<(Value, usize)>> {
        if !is_relation_tag(tag(n)) {
            return Ok(None);
        }
        self.charge(128)?;
        let relation_type = attr(n, "type");
        if relation_type == "table" {
            let name = first(n, &["name", "table"], "").trim_matches(['[', ']']);
            return Ok((!name.is_empty()).then(|| (json!({"kind": "table", "name": name}), 1)));
        }
        if !matches!(relation_type, "" | "join") {
            return Ok(None);
        }
        let relations: Vec<_> = elements(n).filter(|n| is_relation_tag(tag(*n))).collect();
        if relations.len() != 2 {
            return Ok(None);
        }
        let Some(expression) = elements(n)
            .find(|n| tag(*n) == "clause")
            .and_then(|c| elements(c).next())
        else {
            return Ok(None);
        };
        if tag(expression) != "expression" || attr(expression, "op") != "=" {
            return Ok(None);
        }
        let operands: Vec<_> = elements(expression).collect();
        if operands.len() != 2
            || operands
                .iter()
                .any(|operand| tag(*operand) != "expression" || elements(*operand).next().is_some())
        {
            return Ok(None);
        }
        let refs: Vec<_> = operands
            .iter()
            .map(|n| {
                self.qualified
                    .captures(attr(*n, "op"))
                    .filter(|c| c.get(0).is_some_and(|m| m.as_str() == attr(*n, "op")))
            })
            .collect();
        let (Some(lref), Some(rref)) = (&refs[0], &refs[1]) else {
            return Ok(None);
        };
        let (Some((left, lc)), Some((right, rc))) = (
            self.relation_spec(relations[0])?,
            self.relation_spec(relations[1])?,
        ) else {
            return Ok(None);
        };
        Ok(Some((
            json!({"kind":"join", "join": dataviz_pycompat::py_lower(n.attribute("join").unwrap_or("inner")), "left":left,"right":right,"left_table":&lref[1],"left_field":&lref[2],"right_table":&rref[1],"right_field":&rref[2]}),
            lc + rc,
        )))
    }

    fn relation(&self, n: Node<'_, '_>, ds: &str, idx: usize) -> Result<Value> {
        self.known_structure(
            n,
            &[
                "connection",
                "relation",
                "named-connections",
                "named-connection",
                "metadata-records",
                "metadata-record",
                "attribute",
                "attributes",
                "aggregation",
                "approx-count",
                "clause",
                "collation",
                "cols",
                "column",
                "columns",
                "contains-null",
                "expression",
                "family",
                "local-name",
                "local-type",
                "map",
                "object-id",
                "ordinal",
                "padded-semantics",
                "parent-name",
                "precision",
                "refresh",
                "refresh-event",
                "remote-alias",
                "remote-name",
                "remote-type",
                "scale",
                "width",
                "_.fcp.ObjectModelEncapsulateLegacy.false...relation",
                "_.fcp.ObjectModelEncapsulateLegacy.true...relation",
                "_.fcp.ObjectModelEncapsulateLegacy.true...object-id",
            ],
            &[],
        )?;
        let fallback = format!("rel_{idx}");
        let name = first(n, &["name", "table"], &fallback);
        let mut children = Vec::new();
        for (i, c) in elements(n)
            .filter(|n| ["relation", "connection"].contains(&tag(*n)))
            .enumerate()
        {
            children.push(
                self.relation(
                    c,
                    ds,
                    idx.checked_mul(100)
                        .and_then(|v| v.checked_add(i + 1))
                        .ok_or("identity_limit")?,
                )?,
            );
        }
        let mut attrs = self.attrs(n)?;
        if !text(n).trim().is_empty() {
            attrs.insert("text".into(), json!(text(n).trim()));
        }
        self.node(
            &["datasource", ds, "relation", name, &idx.to_string()],
            ("relationship", "relation"),
            name,
            attrs,
            Value::Null,
            children,
        )
    }

    fn parse_table_calc(&self, tc: Node<'_, '_>) -> Result<Value> {
        let mut order_fields = Vec::new();
        let mut addressing_fields = Vec::new();
        for n in self.walk(tc)? {
            let t = tag(n);
            if t == "order" {
                if let Some(last) = self.refs(attr(n, "field")).pop() {
                    order_fields.push(last);
                }
            } else if t == "addressing" {
                for field in elements(n) {
                    if tag(field) == "field" {
                        let value = text(field);
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            addressing_fields.push(trimmed.to_owned());
                        }
                    }
                }
            }
        }
        let mut spec = Object::new();
        spec.insert("ordering_type".into(), json!(attr(tc, "ordering-type")));
        spec.insert("order_fields".into(), json!(order_fields));
        for (xml_key, out_key) in [
            ("ordering-field", "ordering_field"),
            ("field", "field"),
            ("type", "type"),
            ("at-the-level", "at_the_level"),
            ("restarting-every", "restarting_every"),
            ("sort-field", "sort_field"),
            ("sort-order", "sort_order"),
        ] {
            let value = attr(tc, xml_key).trim();
            if !value.is_empty() {
                spec.insert(out_key.into(), json!(value));
            }
        }
        if !addressing_fields.is_empty() {
            spec.insert("addressing_fields".into(), json!(addressing_fields));
        }
        Ok(spec.into())
    }

    fn worksheet_table_calcs(&self, view: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut specs = Vec::new();
        for dep in elements(view) {
            if tag(dep) != "datasource-dependencies" {
                continue;
            }
            let ds_name = attr(dep, "datasource");
            for child_node in elements(dep) {
                if tag(child_node) != "column-instance" {
                    continue;
                }
                let mut tcs = Vec::new();
                for tc in elements(child_node) {
                    if tag(tc) == "table-calc" {
                        tcs.push(self.parse_table_calc(tc)?);
                    }
                }
                if tcs.is_empty() {
                    continue;
                }
                specs.push(json!({
                    "datasource": ds_name,
                    "instance": attr(child_node, "name"),
                    "column": attr(child_node, "column"),
                    "derivation": attr(child_node, "derivation"),
                    "table_calcs": tcs,
                }));
            }
        }
        Ok(specs)
    }

    fn worksheet_sorts(&self, all: &[Node<'_, '_>]) -> Vec<Value> {
        let mut sorts = Vec::new();
        for &elem in all {
            match tag(elem) {
                "computed-sort" => sorts.push(json!({
                    "kind": "computed",
                    "column": attr(elem, "column"),
                    "direction": attr(elem, "direction"),
                    "using": attr(elem, "using"),
                })),
                "shelf-sort-v2" | "shelf-sort" => sorts.push(json!({
                    "kind": "shelf",
                    "column": first(elem, &["dimension-to-sort", "column"], ""),
                    "direction": attr(elem, "direction"),
                    "using": first(elem, &["measure-to-sort-by", "using"], ""),
                    "shelf": attr(elem, "shelf"),
                })),
                "single-value-per-nest-shelf-sort" => sorts.push(json!({
                    "kind": "single_value_per_nest",
                    "column": first(elem, &["dimension-to-sort", "column"], ""),
                    "direction": attr(elem, "direction"),
                    "using": first(elem, &["measure-to-sort-by", "using"], ""),
                    "shelf": attr(elem, "shelf"),
                })),
                "alphabetic-sort" => sorts.push(json!({
                    "kind": "alphabetic",
                    "column": attr(elem, "column"),
                    "direction": attr(elem, "direction"),
                })),
                "manual-sort" => sorts.push(json!({
                    "kind": "manual",
                    "column": attr(elem, "column"),
                    "direction": attr(elem, "direction"),
                })),
                "sort" => sorts.push(json!({
                    "kind": "sort",
                    "column": first(elem, &["column", "dimension-to-sort"], ""),
                    "direction": attr(elem, "direction"),
                    "using": first(elem, &["using", "measure-to-sort-by"], ""),
                })),
                _ => {}
            }
        }
        sorts
    }

    fn column(&self, n: Node<'_, '_>, ds: &str, idx: usize) -> Result<Value> {
        self.known_structure(
            n,
            &[
                "column",
                "addressing",
                "alias",
                "aliases",
                "bin",
                "calculation",
                "field",
                "member",
                "members",
                "order",
                "range",
                "table-calc",
                "value",
            ],
            &[],
        )?;
        let fallback = format!("col_{idx}");
        let name = first(n, &["name", "caption"], &fallback);
        let calc = child(n, "calculation");
        let (kind, origin) =
            if !attr(n, "param-domain-type").is_empty() || ds.to_lowercase() == "parameters" {
                ("parameter", "parameter")
            } else if calc.is_some() || n.attribute("formula").is_some() {
                ("calculation", "calculation")
            } else {
                ("field", "column")
            };
        let mut attrs = self.attrs(n)?;
        if let Some(calc) = calc {
            attrs.insert("calculation".into(), self.attrs(calc)?.into());
            if !attr(calc, "formula").is_empty() {
                attrs.insert("formula".into(), json!(attr(calc, "formula")));
            }
            if let Some(tc) = elements(calc).find(|n| tag(*n) == "table-calc") {
                let parsed = self.parse_table_calc(tc)?;
                let mut basic = Object::new();
                if let Some(obj) = parsed.as_object() {
                    basic.insert(
                        "ordering_type".into(),
                        obj.get("ordering_type")
                            .cloned()
                            .unwrap_or_else(|| json!("")),
                    );
                    basic.insert(
                        "order_fields".into(),
                        obj.get("order_fields")
                            .cloned()
                            .unwrap_or_else(|| json!([])),
                    );
                    let has_extra = obj.len() > 2;
                    attrs.insert("table_calc".into(), basic.into());
                    if has_extra {
                        attrs.insert("table_calc_spec".into(), parsed);
                    }
                }
            }
            if attr(calc, "class") == "categorical-bin" {
                let mut mapping = Object::new();
                for bin in elements(calc).filter(|n| tag(*n) == "bin") {
                    let target = self.literal(attr(bin, "value"))?;
                    for value in
                        elements(bin).filter(|n| tag(*n) == "value" && !text(*n).is_empty())
                    {
                        mapping.insert(pystr(&self.literal(&text(value))?), target.clone());
                    }
                }
                if let Some(source) = self.refs(attr(calc, "column")).pop() {
                    attrs.insert("group_source".into(), json!(source));
                    attrs.insert("group_mapping".into(), mapping.into());
                }
            }
        }
        self.node(
            &["datasource", ds, origin, name, &idx.to_string()],
            (kind, origin),
            name,
            attrs,
            Value::Null,
            vec![],
        )
    }

    fn set(&self, n: Node<'_, '_>, ds: &str, idx: usize) -> Result<Value> {
        let fallback = format!("set_{idx}");
        let name = first(n, &["name", "caption"], &fallback);
        let mut target = String::new();
        let mut members = Vec::new();
        let mut security = Vec::new();
        for g in self
            .walk(n)?
            .into_iter()
            .filter(|n| tag(*n) == "groupfilter")
        {
            if target.is_empty() && !attr(g, "level").is_empty() {
                target = self.refs(attr(g, "level")).pop().unwrap_or_default();
            }
            let member = attr(g, "member");
            if !member.is_empty() {
                if target.is_empty() {
                    target = self.refs(member).pop().unwrap_or_default();
                }
                if attr(g, "function") != "empty-level" {
                    members.push(self.literal(member)?);
                }
            }
            let expression = attr(g, "expression");
            if !expression.is_empty() && self.security.is_match(expression) {
                security.push(expression);
            }
        }
        let mut attrs = self.attrs(n)?;
        attrs.insert("set_target".into(), json!(target));
        attrs.insert("default_members".into(), members.into());
        let identity = n
            .attributes()
            .find(|a| a.name() == "ui-builder")
            .is_some_and(|a| a.value().eq_ignore_ascii_case("identity-set"));
        if identity || !security.is_empty() {
            attrs.insert("security_policy".into(), json!(true));
            attrs.insert("security_kind".into(), json!("tableau_identity_set"));
            attrs.insert("security_expressions".into(), json!(security));
            attrs.insert("requires_manual_review".into(), json!(true));
        }
        self.node(
            &["datasource", ds, "set", name],
            ("parameter", "set"),
            name,
            attrs,
            self.raw(n)?,
            vec![],
        )
    }

    fn datasources(&self, container: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        for (idx, ds) in elements(container).enumerate() {
            if tag(ds) != "datasource" {
                return Err("unsupported_structure");
            }
            let fallback = format!("ds_{idx}");
            let name = first(ds, &["name", "caption"], &fallback);
            let mut children = Vec::new();
            let mut drill_paths = Vec::new();
            let mut count = 0;
            for c in elements(ds) {
                if tag(c) == "drill-paths" {
                    self.known_structure(c, &["drill-paths", "drill-path", "field"], &[])?;
                    for path in elements(c).filter(|n| tag(*n) == "drill-path") {
                        let levels = elements(path)
                            .filter(|n| tag(*n) == "field" && !text(*n).is_empty())
                            .filter_map(|n| self.refs(text(n).trim()).pop())
                            .collect::<Vec<_>>();
                        if levels.len() >= 2 {
                            drill_paths.push(json!({"name":attr(path,"name"),"levels":levels}));
                        }
                    }
                    continue;
                }
                count += 1;
                children.push(match tag(c) {
                    "relation" | "connection" => self.relation(c, name, count)?,
                    "column" => self.column(c, name, count)?,
                    "group" => self.set(c, name, count)?,
                    "filter" => self.filter(c, name, "datasource", count)?,
                    _ => self.unknown(c, "datasource", name, count)?,
                });
            }
            let mut attrs = self.attrs(ds)?;
            if !drill_paths.is_empty() {
                attrs.insert("drill_paths".into(), drill_paths.into());
            }
            let packaged = self.packaged(ds)?;
            if !packaged.is_empty() {
                attrs.insert("packaged_files".into(), json!(packaged));
            }
            let bindings = self.bindings(ds)?;
            if !bindings.is_empty() {
                attrs.insert("extract_column_bindings".into(), bindings.into());
            }
            let roots = self.root_relations(ds)?;
            if !roots.is_empty() {
                let mut best = None;
                for n in &roots {
                    if let Some((spec, leaves)) = self.relation_spec(*n)?
                        && best.as_ref().is_none_or(|(_, count)| leaves > *count)
                    {
                        best = Some((spec, leaves));
                    }
                }
                if let Some((spec, _)) = best {
                    attrs.insert("federation".into(), spec);
                } else {
                    attrs.insert("federation".into(), json!({"kind": "unsupported"}));
                }
            }
            nodes.push(self.node(
                &["datasource", name],
                ("datasource", "datasource"),
                name,
                attrs,
                Value::Null,
                children,
            )?);
        }
        Ok(nodes)
    }

    fn filter(&self, n: Node<'_, '_>, owner: &str, owner_type: &str, idx: usize) -> Result<Value> {
        let fallback = format!("filter_{idx}");
        let name = first(n, &["column", "name"], &fallback);
        let mut attrs = self.attrs(n)?;
        let all = self.walk(n)?;
        let groups: Vec<_> = all
            .iter()
            .copied()
            .filter(|n| tag(*n) == "groupfilter")
            .collect();
        let members = groups
            .iter()
            .filter(|n| attr(**n, "function") == "member" && n.attribute("member").is_some())
            .map(|n| self.literal(attr(*n, "member")))
            .collect::<Result<Vec<_>>>()?;
        if !members.is_empty() {
            let exclusive = groups.iter().any(|n| {
                n.attributes()
                    .find(|a| a.name() == "ui-enumeration")
                    .is_some_and(|a| a.value().eq_ignore_ascii_case("exclusive"))
                    || attr(*n, "function") == "except"
            });
            let op = match (exclusive, members.len() == 1) {
                (true, true) => "ne",
                (true, false) => "not_in",
                (false, true) => "eq",
                (false, false) => "in",
            };
            attrs.insert("operator".into(), json!(op));
            attrs.insert("values".into(), members.into());
        }
        if let Some(range) = all.iter().find(|n| tag(**n) == "range") {
            let lower = range
                .attribute("from")
                .or_else(|| range.attribute("min"))
                .filter(|s| !s.is_empty());
            let upper = range
                .attribute("to")
                .or_else(|| range.attribute("max"))
                .filter(|s| !s.is_empty());
            let op = match (lower, upper) {
                (Some(_), Some(_)) => "between",
                (Some(_), None) => "gte",
                (None, Some(_)) => "lte",
                _ => "",
            };
            if !op.is_empty() {
                attrs.insert("operator".into(), json!(op));
                attrs.insert(
                    "values".into(),
                    lower
                        .into_iter()
                        .chain(upper)
                        .map(|s| self.literal(s))
                        .collect::<Result<Vec<_>>>()?
                        .into(),
                );
                attrs.insert("filter_kind".into(), json!("range"));
            }
        }
        if let Some(top) = groups.iter().find(|n| attr(**n, "function") == "end") {
            let order = self
                .walk(*top)?
                .into_iter()
                .find(|n| tag(*n) == "groupfilter" && attr(*n, "function") == "order");
            let order_attr = |key| {
                order
                    .map(|o| o.attribute(key).unwrap_or("None"))
                    .unwrap_or("")
            };
            attrs.insert("filter_kind".into(), json!("top_n"));
            attrs.insert(
                "top_n".into(),
                json!({
                    "end": dataviz_pycompat::py_lower(first(*top, &["end"], "top")),
                    "count": self.literal(attr(*top, "count"))?,
                    "units": dataviz_pycompat::py_lower(first(*top, &["units"], "records")),
                    "direction": dataviz_pycompat::py_lower(order_attr("direction")),
                    "expression": order_attr("expression"),
                }),
            );
            attrs.insert("manual_reason".into(), json!("top_n execution pending"));
        }
        if first(n, &["class", "filter_type"], "").eq_ignore_ascii_case("relative-date")
            || [
                "first-period",
                "last-period",
                "period-type",
                "period-type-v2",
            ]
            .iter()
            .any(|k| n.attribute(*k).is_some())
        {
            attrs.insert("filter_kind".into(), json!("relative_date"));
            attrs.insert("relative_date".into(),json!({"first_period":n.attribute("first-period"),"last_period":n.attribute("last-period"),"period":n.attribute("period-type-v2").or_else(|| n.attribute("period-type"))}));
            attrs.insert(
                "manual_reason".into(),
                json!("relative-date execution pending"),
            );
        }
        for g in groups {
            let expression = attr(g, "expression");
            if attr(g, "function") != "filter" || expression.is_empty() {
                continue;
            }
            let mut value = expression.trim();
            let negated = self.not.is_match(value);
            if negated {
                value = self
                    .not
                    .find(value)
                    .map(|m| &value[m.end()..])
                    .unwrap_or(value);
            }
            if value.starts_with('(') && value.ends_with(')') {
                value = value[1..value.len() - 1].trim();
            }
            if let Some(captures) = self.wildcard.captures(value) {
                let operator = match captures[1].to_uppercase().as_str() {
                    "CONTAINS" => "contains",
                    "STARTSWITH" => "starts_with",
                    _ => "ends_with",
                };
                attrs.insert(
                    "operator".into(),
                    json!(if negated {
                        format!("not_{operator}")
                    } else {
                        operator.into()
                    }),
                );
                attrs.insert(
                    "values".into(),
                    json!([pystr(&self.literal(&captures[2])?)]),
                );
                attrs.insert("filter_kind".into(), json!("wildcard"));
            } else if self.wildcard_any.is_match(expression) {
                attrs.insert("filter_kind".into(), json!("wildcard"));
                attrs.insert(
                    "manual_reason".into(),
                    json!("unparseable wildcard expression"),
                );
            }
        }
        self.node(
            &[owner_type, owner, "filter", name, &idx.to_string()],
            ("filter", "filter"),
            name,
            attrs,
            self.raw(n)?,
            vec![],
        )
    }

    fn forecast(&self, n: Node<'_, '_>, ws: &str, table: Node<'_, '_>) -> Result<Value> {
        let columns = direct_text(table, "cols").to_lowercase();
        let period = [
            ("mn:", "month"),
            ("qr:", "quarter"),
            ("wk:", "week"),
            ("dy:", "day"),
            ("yr:", "year"),
        ]
        .into_iter()
        .find(|(token, _)| columns.contains(token))
        .map(|(_, period)| period)
        .unwrap_or("month");
        let confidence = n
            .attribute("band-confidence-level")
            .unwrap_or("95")
            .parse::<f64>()
            .map_err(|_| "invalid_numeric")?;
        if !confidence.is_finite() {
            return Err("invalid_numeric");
        }
        let ignore_last = n
            .attribute("ignore-last")
            .unwrap_or("0")
            .parse::<i64>()
            .map_err(|_| "invalid_numeric")?;
        let attrs = json!({"enabled":attr(n,"enabled").eq_ignore_ascii_case("true"),"confidence_level":confidence,"fill_missing":attr(n,"fill-type") == "fill-missing","ignore_last":ignore_last,"model_family":n.attribute("model-type").unwrap_or("auto"),"range":n.attribute("range-type").unwrap_or("auto"),"prediction_intervals":attr(n,"show-prediction-bands").eq_ignore_ascii_case("true"),"aggregate_before_fit":attr(n,"auto-forecast-agg").eq_ignore_ascii_case("true"),"period":period});
        self.node(
            &["worksheet", ws, "forecast"],
            ("forecast", "forecast-specification"),
            "forecast",
            attrs.as_object().cloned().ok_or("internal")?,
            self.raw(n)?,
            vec![],
        )
    }

    fn worksheets(&self, container: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        for (idx, ws) in elements(container).enumerate() {
            if tag(ws) != "worksheet" {
                return Err("unsupported_structure");
            }
            let fallback = format!("sheet_{idx}");
            let name = first(ws, &["name"], &fallback);
            let mut attrs = self.attrs(ws)?;
            let mut title = name.to_owned();
            for n in self.walk(ws)?.into_iter().filter(|n| tag(*n) == "title") {
                let mut joined = String::new();
                for t in n.descendants().filter(Node::is_text) {
                    let part = t.text().unwrap_or("");
                    if joined.len().saturating_add(part.len()) > MAX_SCALAR_BYTES {
                        return Err("scalar_limit");
                    }
                    joined.push_str(part);
                }
                if !joined.trim().is_empty() {
                    let trimmed = joined.trim();
                    let matches = trimmed.matches("<Sheet Name>").count();
                    let expanded = matches
                        .checked_mul(name.len())
                        .and_then(|replacement| {
                            (trimmed.len() - matches * "<Sheet Name>".len())
                                .checked_add(replacement)
                        })
                        .ok_or("scalar_limit")?;
                    if expanded > MAX_SCALAR_BYTES {
                        return Err("scalar_limit");
                    }
                    title = trimmed.replace("<Sheet Name>", name);
                    break;
                }
            }
            attrs.insert("title".into(), json!(title));
            let mut children = Vec::new();
            let mut count = 0;
            let mut encodings: HashMap<String, Vec<String>> = HashMap::new();
            if let Some(table) = child(ws, "table") {
                self.known_structure(
                    table,
                    &[
                        "table",
                        "view",
                        "addressing",
                        "aggregation",
                        "alias",
                        "aliases",
                        "alphabetic-sort",
                        "bin",
                        "breakdown",
                        "bucket",
                        "calculation",
                        "cols",
                        "column",
                        "column-instance",
                        "computed-sort",
                        "datasource",
                        "datasource-dependencies",
                        "datasources",
                        "dictionary",
                        "dimension",
                        "dimensions-to-sort",
                        "encoding",
                        "encodings",
                        "field",
                        "filter",
                        "forecast-specification",
                        "format",
                        "formatted-text",
                        "groupfilter",
                        "manual-sort",
                        "mapsource",
                        "mapsources",
                        "max",
                        "min",
                        "order",
                        "pane",
                        "panes",
                        "rows",
                        "run",
                        "shelf-sort",
                        "shelf-sort-v2",
                        "shelf-sorts",
                        "single-value-per-nest-shelf-sort",
                        "single-value-per-nest-shelf-sorts",
                        "slices",
                        "sort",
                        "sort-filter",
                        "sort-filter-info",
                        "style",
                        "style-rule",
                        "table-calc",
                        "value",
                    ],
                    &["pane", "filter", "forecast-specification"],
                )?;
                if let Some(f) = child(table, "forecast-specification") {
                    children.push(self.forecast(f, name, table)?);
                }
                if let Some(panes) = child(table, "panes") {
                    for (pidx, pane) in elements(panes).enumerate() {
                        count += 1;
                        let mark = child(pane, "mark")
                            .map(|n| attr(n, "class"))
                            .unwrap_or_else(|| pane.attribute("mark-class").unwrap_or("automatic"));
                        children.push(self.node(
                            &[
                                "worksheet",
                                name,
                                "mark",
                                &pidx.to_string(),
                                &count.to_string(),
                            ],
                            ("visual", "mark"),
                            if mark.is_empty() { "automatic" } else { mark },
                            self.attrs(pane)?,
                            self.raw(pane)?,
                            vec![],
                        )?);
                        for n in self.walk(pane)? {
                            let channel = dataviz_pycompat::py_lower(tag(n));
                            if [
                                "color", "detail", "geometry", "label", "lod", "path", "size",
                                "text",
                            ]
                            .contains(&channel.as_str())
                            {
                                let fields = self.refs(first(n, &["column", "field"], ""));
                                if !fields.is_empty() {
                                    encodings.entry(channel).or_default().extend(fields);
                                }
                            }
                        }
                    }
                }
                if let Some(view) = child(table, "view") {
                    let dependencies = unique(
                        elements(view)
                            .filter(|n| {
                                tag(*n) == "datasource-dependencies"
                                    && !attr(*n, "datasource").is_empty()
                            })
                            .map(|n| attr(n, "datasource").to_owned()),
                    );
                    if !dependencies.is_empty() {
                        attrs.insert("datasources".into(), json!(dependencies));
                    }
                    let ws_table_calcs = self.worksheet_table_calcs(view)?;
                    if !ws_table_calcs.is_empty() {
                        attrs.insert("table_calcs".into(), json!(ws_table_calcs));
                    }
                }
                let all = self.walk(table)?;
                let ws_sorts = self.worksheet_sorts(&all);
                if !ws_sorts.is_empty() {
                    attrs.insert("sorts".into(), json!(ws_sorts));
                }
                for shelf in ["rows", "cols"] {
                    if let Some(s) = all
                        .iter()
                        .rev()
                        .find(|n| tag(**n).to_lowercase() == shelf && !text(**n).trim().is_empty())
                    {
                        count += 1;
                        let mut sa = Object::new();
                        sa.insert("text".into(), json!(text(*s).trim()));
                        sa.extend(self.attrs(*s)?);
                        attrs.insert(
                            if shelf == "cols" { "columns" } else { "rows" }.into(),
                            json!(self.refs(text(*s).trim())),
                        );
                        children.push(self.node(
                            &["worksheet", name, "shelf", shelf, &count.to_string()],
                            ("layout_zone", "shelf"),
                            shelf,
                            sa,
                            Value::Null,
                            vec![],
                        )?);
                    }
                }
                for f in all.into_iter().filter(|n| tag(*n) == "filter") {
                    count += 1;
                    children.push(self.filter(f, name, "worksheet", count)?);
                }
            }
            if !encodings.is_empty() {
                let encoding: Object = encodings
                    .into_iter()
                    .map(|(k, v)| (k, json!(unique(v))))
                    .collect();
                attrs.insert("encodings".into(), encoding.into());
            }
            for n in elements(ws).filter(|n| tag(*n) != "table") {
                count += 1;
                children.push(if tag(n) == "filter" {
                    self.filter(n, name, "worksheet", count)?
                } else {
                    self.unknown(n, "worksheet", name, count)?
                });
            }
            nodes.push(self.node(
                &["worksheet", name],
                ("page", "worksheet"),
                name,
                attrs,
                Value::Null,
                children,
            )?);
        }
        Ok(nodes)
    }

    fn zone(&self, n: Node<'_, '_>, db: &str, key: &str) -> Result<Value> {
        self.known_structure(
            n,
            &[
                "zone",
                "add-in",
                "button",
                "button-visual-state",
                "capturedDeltas",
                "column",
                "dashboard",
                "datasource",
                "flipboard",
                "format",
                "formatted-text",
                "instance-settings",
                "layout-cache",
                "run",
                "selection-collection",
                "setting",
                "story-point",
                "story-points",
                "toggle-action",
                "tooltip-text",
                "type-settings",
                "worksheet",
                "zone-style",
            ],
            &[],
        )?;
        let zone_id = first(n, &["id"], key);
        let name = first(n, &["name", "type"], zone_id);
        let children = elements(n)
            .enumerate()
            .filter(|(_, n)| tag(*n) == "zone")
            .map(|(i, n)| self.zone(n, db, &format!("{key}_{i}")))
            .collect::<Result<Vec<_>>>()?;
        self.node(
            &["dashboard", db, "zone", zone_id, key],
            ("layout_zone", "zone"),
            name,
            self.attrs(n)?,
            Value::Null,
            children,
        )
    }

    fn controls(&self, n: &Value, controls: &mut Vec<Value>) -> Result<()> {
        if n["kind"] == "layout_zone" {
            let attrs = n["attributes"].as_object().ok_or("internal")?;
            let get = |keys: &[&str]| {
                keys.iter()
                    .filter_map(|key| attrs.get(*key).and_then(Value::as_str))
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_owned()
            };
            let kind = get(&["type", "type-v2"]).to_lowercase();
            if ["filter", "paramctrl", "parameter", "quickfilter"].contains(&kind.as_str()) {
                let raw = get(&["param", "field", "name"]);
                let target = self.refs(&raw).pop().unwrap_or_else(|| raw.trim().into());
                if !target.is_empty() {
                    let float = |keys: &[&str]| -> Result<f64> {
                        let value = keys
                            .iter()
                            .find_map(|key| attrs.get(*key).and_then(Value::as_str))
                            .unwrap_or("");
                        let v = if value.is_empty() {
                            0.0
                        } else {
                            value.parse::<f64>().map_err(|_| "invalid_numeric")?
                        };
                        if !v.is_finite() {
                            return Err("invalid_numeric");
                        }
                        Ok(v)
                    };
                    let z = get(&["z_order"]);
                    let z = if z.is_empty() {
                        0
                    } else {
                        z.parse::<i64>().map_err(|_| "invalid_numeric")?
                    };
                    let mut control = Object::new();
                    let key = if ["paramctrl", "parameter"].contains(&kind.as_str()) {
                        "parameter"
                    } else {
                        "field"
                    };
                    control.insert(key.into(), json!(target));
                    let title = get(&["title"]);
                    control.insert(
                        "title".into(),
                        json!(if title.is_empty() { target } else { title }),
                    );
                    control.insert("type".into(), json!(kind));
                    control.insert("layout".into(),json!({"x":float(&["x"])?,"y":float(&["y"])?,"width":float(&["w","width"])?,"height":float(&["h","height"])?,"z_index":z,"layout_mode":if get(&["floating"]).is_empty() { "tiled" } else { "floating" }}));
                    if key == "field"
                        && let Some(q) = self.qualified.captures(&raw)
                    {
                        control.insert("datasource".into(), json!(q[1].trim()));
                    }
                    controls.push(control.into());
                }
            }
        }
        for child in n["children"].as_array().ok_or("internal")? {
            self.controls(child, controls)?;
        }
        Ok(())
    }

    fn navigators(&self, db: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut seen = HashSet::new();
        let mut configs = Vec::new();
        for n in self.walk(db)?.into_iter().filter(|n| tag(*n) == "add-in") {
            let identity = n
                .attributes()
                .map(|a| a.value().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");
            if !identity.contains("hierarchynavigator") && !identity.contains("hierarchy-navigator")
            {
                continue;
            }
            let instance = attr(n, "instance-id");
            if !instance.is_empty() && seen.contains(instance) {
                continue;
            }
            let raw = self
                .walk(n)?
                .into_iter()
                .find(|n| tag(*n) == "setting" && attr(*n, "key") == "data")
                .map(|n| attr(n, "value"))
                .unwrap_or("");
            let Ok(config) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if !config.is_object() {
                continue;
            }
            if !instance.is_empty() {
                seen.insert(instance);
            }
            let mut record = json!({"instance_id":instance,"config":config});
            if let Some(parent) = n.parent().filter(|p| tag(*p) == "zone") {
                let geometry = self.attrs(parent)?;
                if !geometry.is_empty() {
                    record["geometry"] = geometry.into();
                }
            }
            configs.push(record);
        }
        Ok(configs)
    }

    fn dashboards(&self, container: Node<'_, '_>) -> Result<Vec<Value>> {
        let mut nodes = Vec::new();
        for (idx, db) in elements(container).enumerate() {
            if tag(db) != "dashboard" {
                return Err("unsupported_structure");
            }
            let fallback = format!("dash_{idx}");
            let name = first(db, &["name"], &fallback);
            let mut count = 0;
            let mut children = Vec::new();
            for n in elements(db) {
                match tag(n) {
                    "zones" => {
                        for (i, z) in elements(n).enumerate() {
                            count += 1;
                            children.push(self.zone(z, name, &format!("z_{i}_{count}"))?);
                        }
                    }
                    "actions" => children.extend(self.actions(n, name, "dashboard")?),
                    _ => {
                        count += 1;
                        children.push(self.unknown(n, "dashboard", name, count)?);
                    }
                }
            }
            let mut attrs = self.attrs(db)?;
            let mut controls = Vec::new();
            for n in &children {
                self.controls(n, &mut controls)?;
            }
            if !controls.is_empty() {
                attrs.insert("controls".into(), controls.into());
            }
            let nav = self.navigators(db)?;
            if !nav.is_empty() {
                attrs.insert("hierarchy_navigators".into(), nav.into());
            }
            nodes.push(self.node(
                &["dashboard", name],
                ("page", "dashboard"),
                name,
                attrs,
                Value::Null,
                children,
            )?);
        }
        Ok(nodes)
    }

    fn actions(
        &self,
        container: Node<'_, '_>,
        owner: &str,
        owner_type: &str,
    ) -> Result<Vec<Value>> {
        self.known_structure(
            container,
            &[
                "actions",
                "datasources",
                "datasource",
                "datasource-dependencies",
                "column",
                "edit-group-action",
                "edit-parameter-action",
                "activation",
                "agg-type",
                "param",
                "params",
                "source",
                "_.fcp.GroupActionAddRemove.true...add-or-remove-marks",
                "_.fcp.ParameterActionClearSelection.true...clear-option",
            ],
            &["action"],
        )?;
        let mut nodes = Vec::new();
        for (i, n) in elements(container)
            .filter(|n| tag(*n) == "action")
            .enumerate()
        {
            let fallback = format!("action_{i}");
            let name = first(n, &["name"], &fallback);
            let mut attrs = self.attrs(n)?;
            for c in elements(n) {
                match tag(c) {
                    "activation" => {
                        attrs.insert("activation".into(), json!(attr(c, "type")));
                        attrs.insert(
                            "auto_clear".into(),
                            json!(attr(c, "auto-clear").eq_ignore_ascii_case("true")),
                        );
                    }
                    "source" => {
                        attrs.insert("source_dashboard".into(), json!(attr(c, "dashboard")));
                        attrs.insert(
                            "source_worksheet".into(),
                            json!(c.attribute("worksheet").unwrap_or(attr(c, "sheet"))),
                        );
                    }
                    "command" => {
                        attrs.insert("command".into(), json!(attr(c, "command")));
                        for p in elements(c)
                            .filter(|n| tag(*n) == "param" && !attr(*n, "name").is_empty())
                        {
                            attrs.insert(
                                format!("command_{}", attr(p, "name").replace('-', "_")),
                                json!(attr(p, "value")),
                            );
                        }
                    }
                    "link" => {
                        attrs.insert("target_url".into(), json!(attr(c, "expression")));
                    }
                    _ => {}
                }
            }
            nodes.push(self.node(
                &[owner_type, owner, "action", name, &i.to_string()],
                ("unknown", "action"),
                name,
                attrs,
                self.raw(n)?,
                vec![],
            )?);
        }
        Ok(nodes)
    }

    fn workbook(&self, root: Node<'_, '_>, name: &str) -> Result<Value> {
        let mut children = Vec::new();
        let mut count = 0;
        for n in elements(root) {
            match tag(n) {
                "datasources" => children.extend(self.datasources(n)?),
                "worksheets" => children.extend(self.worksheets(n)?),
                "dashboards" => children.extend(self.dashboards(n)?),
                "actions" => children.extend(self.actions(n, name, "workbook")?),
                _ => {
                    count += 1;
                    children.push(self.unknown(n, "workbook", name, count)?);
                }
            }
        }
        let mut dependencies: HashMap<&str, Vec<Node<'_, '_>>> = HashMap::new();
        for n in self
            .walk(root)?
            .into_iter()
            .filter(|n| tag(*n) == "datasource-dependencies" && !attr(*n, "datasource").is_empty())
        {
            dependencies
                .entry(attr(n, "datasource"))
                .or_default()
                .extend(elements(n).filter(|n| tag(*n) == "column"));
        }
        for ds in &mut children {
            if ds["kind"] != "datasource" {
                continue;
            }
            let dsname = ds["name"].as_str().ok_or("internal")?.to_owned();
            let Some(columns) = dependencies.get(dsname.as_str()) else {
                continue;
            };
            let list = ds["children"].as_array_mut().ok_or("internal")?;
            let mut existing = list
                .iter()
                .filter(|c| {
                    matches!(
                        c["kind"].as_str(),
                        Some("field" | "calculation" | "parameter")
                    )
                })
                .filter_map(|c| c["name"].as_str().map(str::to_owned))
                .collect::<HashSet<_>>();
            for (i, n) in columns.iter().enumerate() {
                let col = first(*n, &["name", "caption"], "");
                if !col.is_empty() && existing.insert(col.to_owned()) {
                    list.push(self.column(*n, &dsname, 100_000 + i)?);
                }
            }
        }
        let mut attrs = Object::new();
        attrs.insert("version".into(), json!(attr(root, "version")));
        attrs.insert("attrib".into(), self.attrs(root)?.into());
        self.node(
            &["workbook", name],
            ("document", "workbook"),
            name,
            attrs,
            Value::Null,
            children,
        )
    }
}

pub fn import_request(input: &[u8]) -> Result<Value> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("input_limit");
    }
    let request: Value = serde_json::from_slice(input).map_err(|_| "invalid_request")?;
    let object = request.as_object().ok_or("invalid_request")?;
    if object.len() != 5 || request["protocol"] != PROTOCOL {
        return Err("invalid_request");
    }
    let xml = request["xml"].as_str().ok_or("invalid_request")?;
    let name = request["source_name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or("invalid_request")?;
    let workbook = request["workbook_name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or("invalid_request")?;
    let provenance = request["provenance"].as_object().ok_or("invalid_request")?;
    if provenance.len() != 5
        || provenance.get("schema_version").and_then(Value::as_str) != Some("1.0")
        || provenance.get("hash_algorithm").and_then(Value::as_str) != Some("sha256")
        || provenance.get("origin").and_then(Value::as_str) != Some("tableau")
    {
        return Err("invalid_request");
    }
    let hash = provenance
        .get("artifact_hash")
        .and_then(Value::as_str)
        .ok_or("invalid_request")?;
    let path = provenance
        .get("artifact_path")
        .and_then(Value::as_str)
        .ok_or("invalid_request")?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || path.is_empty()
        || path.len() > 16384
        || path.starts_with('/')
        || path.contains('\\')
        || path.split('/').any(|p| p == ".." || p.is_empty())
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Err("invalid_request");
    }
    if xml.len() > MAX_XML_BYTES {
        return Err("input_limit");
    }
    preflight(xml)?;
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
            entity_resolver: None,
        },
    )
    .map_err(|error| match error {
        roxmltree::Error::NodesLimitReached => "node_limit",
        _ => "invalid_xml",
    })?;
    let mut pending = vec![(doc.root(), 1)];
    while let Some((n, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            return Err("depth_limit");
        }
        if n.attributes().any(|a| {
            (matches!(a.name(), "ui-builder" | "ui-enumeration")
                || (tag(n) == "filter" && a.name() == "class"))
                && !a.value().is_ascii()
        }) {
            return Err("unsupported_structure");
        }
        if n.is_element() && text(n).len() > MAX_SCALAR_BYTES {
            return Err("scalar_limit");
        }
        if n.text().is_some_and(|s| s.len() > MAX_SCALAR_BYTES)
            || n.attributes()
                .any(|a| a.value().len() > MAX_SCALAR_BYTES || a.name().len() > MAX_SCALAR_BYTES)
        {
            return Err("scalar_limit");
        }
        pending.extend(n.children().map(|c| (c, depth + 1)));
    }
    let parser = Parser::new()?;
    let root = parser.workbook(doc.root_element(), workbook)?;
    let mut ids = HashSet::new();
    let mut pending = vec![&root];
    while let Some(n) = pending.pop() {
        if !ids.insert(n["node_id"].as_str().ok_or("internal")?) {
            return Err("duplicate_identity");
        }
        pending.extend(n["children"].as_array().ok_or("internal")?);
    }
    Ok(
        json!({"schema_version":"2.0.0","origin_kind":"tableau","root":root,"provenance":provenance,"metadata":{"source_name":name}}),
    )
}

fn preflight(xml: &str) -> Result<()> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(xml);
    let mut depth = 1usize;
    let mut nodes = 0u32;
    let mut attributes = 0usize;
    loop {
        let event = reader.read_event().map_err(|_| "invalid_xml")?;
        nodes += 1;
        if nodes > MAX_NODES * 2 {
            return Err("node_limit");
        }
        match event {
            Event::Start(ref element) | Event::Empty(ref element) => {
                if depth + 1 > MAX_DEPTH {
                    return Err("depth_limit");
                }
                if element.name().as_ref().len() > MAX_SCALAR_BYTES {
                    return Err("scalar_limit");
                }
                let mut element_attributes = 0usize;
                for a in element.attributes().with_checks(false) {
                    element_attributes += 1;
                    attributes += 1;
                    if element_attributes > 1024 || attributes > 200_000 {
                        return Err("attribute_limit");
                    }
                    let a = a.map_err(|_| "invalid_xml")?;
                    if a.value.len() > MAX_SCALAR_BYTES || a.key.as_ref().len() > MAX_SCALAR_BYTES {
                        return Err("scalar_limit");
                    }
                }
                if matches!(event, Event::Start(_)) {
                    depth += 1;
                }
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or("invalid_xml")?,
            Event::DocType(_) => return Err("unsafe_xml"),
            Event::Decl(declaration) => {
                if let Some(encoding) = declaration.encoding() {
                    let encoding = encoding.map_err(|_| "invalid_xml")?;
                    if !encoding.eq_ignore_ascii_case(b"utf-8")
                        && !encoding.eq_ignore_ascii_case(b"utf8")
                    {
                        return Err("unsupported_encoding");
                    }
                }
            }
            Event::Text(t) if t.len() > MAX_SCALAR_BYTES => return Err("scalar_limit"),
            Event::CData(t) if t.len() > MAX_SCALAR_BYTES => return Err("scalar_limit"),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(())
}
