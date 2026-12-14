use regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::Hash;
use std::sync::LazyLock;

pub const MAX_XML_NODES: usize = 500_000;
pub const MAX_XML_DEPTH: usize = 256;

static FORMULA_CASE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\[(.*?)\]\s*=\s*'([^']*)'\s*THEN\s*'([^']*)'").unwrap());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterInfo {
    pub column: String,
    pub filter_type: String,
    pub values: Vec<String>,
    pub min_value: String,
    pub max_value: String,
    pub sheets_using: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterAnalysis {
    pub datasource_name: String,
    pub filters: Vec<FilterInfo>,
    pub suggested_where: String,
    pub potential_reduction: String,
}

struct OrderedMap<K, V> {
    entries: Vec<(K, V)>,
    index: HashMap<K, usize>,
}

impl<K: Clone + Eq + Hash, V> OrderedMap<K, V> {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn contains_key(&self, key: &K) -> bool {
        self.index.contains_key(key)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let idx = *self.index.get(key)?;
        Some(&mut self.entries[idx].1)
    }

    fn entry_or_insert_with(&mut self, key: K, init: impl FnOnce() -> V) -> &mut V {
        if let Some(&idx) = self.index.get(&key) {
            return &mut self.entries[idx].1;
        }
        let idx = self.entries.len();
        self.entries.push((key.clone(), init()));
        self.index.insert(key, idx);
        &mut self.entries[idx].1
    }

    fn insert(&mut self, key: K, value: V) {
        if let Some(&idx) = self.index.get(&key) {
            self.entries[idx].1 = value;
            return;
        }
        let idx = self.entries.len();
        self.entries.push((key.clone(), value));
        self.index.insert(key, idx);
    }
}

fn xml_tag_matches(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

fn clean_tableau_column_name(raw: &str, mapping: Option<&HashMap<String, String>>) -> String {
    if raw.contains("Measure Names") {
        return "Measure Names".to_owned();
    }

    if let Some(m) = mapping
        && let Some(mapped) = m.get(raw)
    {
        return mapped.clone();
    }

    let clean = raw.trim_matches(['[', ']']);
    if let Some(m) = mapping
        && let Some(mapped) = m.get(clean)
    {
        return mapped.clone();
    }

    let mut name = clean;

    if name.contains("].") {
        name = name
            .rsplit("].")
            .next()
            .unwrap_or("")
            .trim_matches(['[', ']']);
    }

    if name.contains(':') {
        let parts: Vec<&str> = name.split(':').collect();
        let agg = parts[0].to_lowercase();
        if matches!(agg.as_str(), "sum" | "avg" | "min" | "max" | "count") && parts.len() >= 2 {
            let mut base_name = parts[1];
            if let Some(m) = mapping
                && let Some(mapped) = m.get(base_name)
            {
                base_name = mapped.as_str();
            }
            return format!("{}({base_name})", parts[0].to_uppercase());
        }

        if parts.len() >= 2 {
            name = parts[1];
        }
    }

    name.to_owned()
}

fn parse_formula_to_where(formula: &str, name_to_caption: &HashMap<String, String>) -> String {
    let mut col_vals: OrderedMap<String, BTreeSet<String>> = OrderedMap::new();
    for caps in FORMULA_CASE_RE.captures_iter(formula) {
        let col = caps.get(1).map_or("", |m| m.as_str());
        let val = caps.get(2).map_or("", |m| m.as_str());
        let result = caps.get(3).map_or("", |m| m.as_str());
        let result_lower = result.to_lowercase();
        if result_lower.contains("considerar") && !result_lower.contains("no") {
            let clean_col = clean_tableau_column_name(col, Some(name_to_caption));
            col_vals
                .entry_or_insert_with(clean_col, BTreeSet::new)
                .insert(val.to_owned());
        }
    }

    if col_vals.entries.is_empty() {
        return String::new();
    }

    let mut conditions = Vec::with_capacity(col_vals.entries.len());
    for (col, vals) in col_vals.entries {
        if vals.len() > 1 {
            let v_str = vals
                .into_iter()
                .map(|v| format!("'{v}'"))
                .collect::<Vec<_>>()
                .join(", ");
            conditions.push(format!("{col} IN ({v_str})"));
        } else if let Some(first) = vals.into_iter().next() {
            conditions.push(format!("{col} = '{first}'"));
        }
    }
    conditions.join(" AND ")
}

pub fn analyze_twb_xml(xml: &str) -> Result<Vec<FilterAnalysis>, &'static str> {
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES as u32,
            entity_resolver: None,
        },
    )
    .map_err(|err| match err {
        roxmltree::Error::NodesLimitReached => "xml_node_budget",
        _ => "invalid_xml",
    })?;

    let mut pending = vec![(doc.root(), 1usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_XML_DEPTH {
            return Err("xml_depth_budget");
        }
        for child in node.children() {
            pending.push((child, depth + 1));
        }
    }

    let root = doc.root_element();
    let mut ds_filters: OrderedMap<String, OrderedMap<String, FilterInfo>> = OrderedMap::new();
    let mut name_to_caption: HashMap<String, String> = HashMap::new();
    let mut calc_formulas: HashMap<String, String> = HashMap::new();

    for ds in root
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "datasource"))
    {
        for col in ds
            .descendants()
            .skip(1)
            .filter(|n| xml_tag_matches(*n, "column"))
        {
            let name = col.attribute("name").unwrap_or("");
            let caption = col.attribute("caption").unwrap_or("");

            if !name.is_empty() && !caption.is_empty() {
                let clean_key = name.trim_matches(['[', ']']);
                name_to_caption.insert(clean_key.to_owned(), caption.to_owned());
                name_to_caption.insert(name.to_owned(), caption.to_owned());
            }

            if let Some(calc) = col.children().find(|n| xml_tag_matches(*n, "calculation")) {
                let formula = calc.attribute("formula").unwrap_or("");
                if !name.is_empty() {
                    calc_formulas
                        .insert(name.trim_matches(['[', ']']).to_owned(), formula.to_owned());
                }
                if !caption.is_empty() {
                    calc_formulas.insert(caption.to_owned(), formula.to_owned());
                }
            }
        }
    }

    for ds in root
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "datasource"))
    {
        let Some(ds_name) = ds
            .attribute("name")
            .filter(|s| !s.is_empty())
            .or_else(|| ds.attribute("caption").filter(|s| !s.is_empty()))
        else {
            continue;
        };

        for col in ds
            .descendants()
            .skip(1)
            .filter(|n| xml_tag_matches(*n, "column"))
        {
            let caption = col
                .attribute("caption")
                .or_else(|| col.attribute("name"))
                .unwrap_or("")
                .trim_matches(['[', ']']);
            if let Some(calc) = col.children().find(|n| xml_tag_matches(*n, "calculation")) {
                let formula = calc.attribute("formula").unwrap_or("");
                if formula.to_lowercase().contains("considerar")
                    || caption.to_lowercase().contains("considerar")
                {
                    let parsed = parse_formula_to_where(formula, &name_to_caption);
                    if !parsed.is_empty() {
                        let key = format!("{ds_name}:FILTER_{caption}");
                        let filters_map =
                            ds_filters.entry_or_insert_with(ds_name.to_owned(), OrderedMap::new);
                        if !filters_map.contains_key(&key) {
                            filters_map.insert(
                                key,
                                FilterInfo {
                                    column: caption.to_owned(),
                                    filter_type: "calculated_sql".to_owned(),
                                    values: vec![parsed],
                                    min_value: String::new(),
                                    max_value: String::new(),
                                    sheets_using: vec!["(Calculated Logic)".to_owned()],
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    for ws in root
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "worksheet"))
    {
        let ws_name = ws.attribute("name").unwrap_or("");

        for filter_elem in ws
            .descendants()
            .skip(1)
            .filter(|n| xml_tag_matches(*n, "filter"))
        {
            let column = filter_elem.attribute("column").unwrap_or("");
            let mut ds_name = filter_elem.attribute("datasource").unwrap_or("").to_owned();

            if column.is_empty() {
                continue;
            }

            if ds_name.is_empty() && column.starts_with('[') {
                let first_part = column.split("].[").next().unwrap_or(column);
                ds_name = first_part.trim_matches(['[', ']']).to_owned();
            }

            if ds_name.is_empty() {
                ds_name = "unknown".to_owned();
            }

            let column_clean = clean_tableau_column_name(column, Some(&name_to_caption));

            let mut suggested_logic = String::new();
            let raw_key = column.trim_matches(['[', ']']);
            if let Some(formula) = calc_formulas.get(raw_key) {
                let parsed = parse_formula_to_where(formula, &name_to_caption);
                if !parsed.is_empty() {
                    suggested_logic = parsed;
                }
            } else if let Some(formula) = calc_formulas.get(&column_clean) {
                let parsed = parse_formula_to_where(formula, &name_to_caption);
                if !parsed.is_empty() {
                    suggested_logic = parsed;
                }
            }

            let mut filter_type = "categorical".to_owned();
            let mut values = Vec::new();
            let mut min_val = String::new();
            let mut max_val = String::new();

            for gf in filter_elem
                .descendants()
                .skip(1)
                .filter(|n| xml_tag_matches(*n, "groupfilter"))
            {
                for member in gf.children().filter(|n| xml_tag_matches(*n, "groupfilter")) {
                    if let Some(val) = member.attribute("member")
                        && !val.is_empty()
                    {
                        let clean_val = val.trim_matches('"');
                        if !clean_val.starts_with('%') && !clean_val.ends_with('%') {
                            values.push(clean_val.to_owned());
                        }
                    }
                }
            }

            if let Some(range_elem) = filter_elem
                .descendants()
                .skip(1)
                .find(|n| xml_tag_matches(*n, "range"))
            {
                filter_type = "range".to_owned();
                min_val = range_elem.attribute("from").unwrap_or("").to_owned();
                max_val = range_elem.attribute("to").unwrap_or("").to_owned();
            }

            let col_lower = column.to_lowercase();
            if col_lower.contains("date") || col_lower.contains("fecha") {
                filter_type = "date".to_owned();
            }

            let key = format!("{ds_name}:{column_clean}");
            let filters_map = ds_filters.entry_or_insert_with(ds_name, OrderedMap::new);
            if let Some(existing) = filters_map.get_mut(&key) {
                existing.sheets_using.push(ws_name.to_owned());
                for v in values {
                    if !existing.values.contains(&v) {
                        existing.values.push(v);
                    }
                }
            } else {
                if !suggested_logic.is_empty() {
                    filter_type = "calculated_sql".to_owned();
                    values = vec![suggested_logic];
                }
                filters_map.insert(
                    key,
                    FilterInfo {
                        column: column_clean,
                        filter_type,
                        values,
                        min_value: min_val,
                        max_value: max_val,
                        sheets_using: vec![ws_name.to_owned()],
                    },
                );
            }
        }
    }

    let mut results = Vec::new();
    for (ds_name, filters_map) in ds_filters.entries {
        let filters: Vec<FilterInfo> = filters_map
            .entries
            .into_iter()
            .map(|(_, info)| info)
            .collect();
        if filters.is_empty() {
            continue;
        }

        let mut where_clauses = Vec::new();
        let mut seen_conditions = HashSet::new();

        for f in &filters {
            let mut condition = String::new();
            let col_name = clean_tableau_column_name(&f.column, Some(&name_to_caption));

            if col_name.contains("Measure Names") || col_name.contains("Nombres de medidas") {
                continue;
            }

            if f.filter_type == "calculated_sql" && !f.values.is_empty() {
                condition = f.values[0].clone();
            } else if f.filter_type == "categorical" && !f.values.is_empty() {
                let mut vals = f
                    .values
                    .iter()
                    .take(10)
                    .map(|v| format!("'{v}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                if f.values.len() > 10 {
                    vals.push_str(&format!(" -- +{} más", f.values.len() - 10));
                }
                condition = format!("{col_name} IN ({vals})");
            } else if f.filter_type == "date"
                && (!f.min_value.is_empty() || !f.max_value.is_empty())
            {
                if !f.min_value.is_empty() && !f.max_value.is_empty() {
                    condition =
                        format!("{col_name} BETWEEN '{}' AND '{}'", f.min_value, f.max_value);
                } else if !f.min_value.is_empty() {
                    condition = format!("{col_name} >= '{}'", f.min_value);
                } else if !f.max_value.is_empty() {
                    condition = format!("{col_name} <= '{}'", f.max_value);
                }
            } else if f.filter_type == "range"
                && (!f.min_value.is_empty() || !f.max_value.is_empty())
            {
                condition = format!("{col_name} BETWEEN {} AND {}", f.min_value, f.max_value);
            }

            if !condition.is_empty() && !seen_conditions.contains(&condition) {
                seen_conditions.insert(condition.clone());
                where_clauses.push(condition);
            }
        }

        let suggested_where = if where_clauses.is_empty() {
            "-- No se detectaron filtros específicos".to_owned()
        } else {
            where_clauses.join(" AND\n    ")
        };

        let has_date_filters = filters.iter().any(|f| f.filter_type == "date");
        let potential_reduction = if has_date_filters {
            "🔴 ALTO - Filtros de fecha detectados.".to_owned()
        } else if where_clauses.len() > 2 {
            "🟡 MEDIO - Múltiples filtros detectados.".to_owned()
        } else {
            "🟢 BAJO - Pocos filtros.".to_owned()
        };

        results.push(FilterAnalysis {
            datasource_name: ds_name,
            filters,
            suggested_where,
            potential_reduction,
        });
    }

    Ok(results)
}

pub fn get_common_date_filters(analyses: &[FilterAnalysis]) -> Vec<(String, Vec<String>)> {
    let mut date_columns: OrderedMap<String, BTreeSet<String>> = OrderedMap::new();

    for analysis in analyses {
        for f in &analysis.filters {
            if f.filter_type == "date" {
                if !f.min_value.is_empty() {
                    date_columns
                        .entry_or_insert_with(f.column.clone(), BTreeSet::new)
                        .insert(format!("min:{}", f.min_value));
                }
                if !f.max_value.is_empty() {
                    date_columns
                        .entry_or_insert_with(f.column.clone(), BTreeSet::new)
                        .insert(format!("max:{}", f.max_value));
                }
            }
        }
    }

    date_columns
        .entries
        .into_iter()
        .map(|(col, vals)| (col, vals.into_iter().collect()))
        .collect()
}
