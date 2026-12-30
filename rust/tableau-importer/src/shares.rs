const RUNNING: [&str; 6] = ["pcto", "cum", "rank", "diff", "pcdf", "win"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub base: String,
    prefix: String,
    pub over: Vec<String>,
}

pub struct View {
    pub rows: Vec<String>,
    pub columns: Vec<String>,
    pub marks: Vec<String>,
}

enum Shown {
    Dimension(String),
    Names,
    Value,
    Unknown,
}

pub(super) fn parts(pill: &str) -> Option<(&str, &str)> {
    let body = pill
        .rsplit_once(':')
        .filter(|(_, tail)| !tail.is_empty() && tail.bytes().all(|item| item.is_ascii_digit()))
        .map_or(pill, |(body, _)| body);
    let body = [":nk", ":ok", ":qk"]
        .iter()
        .find_map(|kind| body.strip_suffix(kind))?;
    let (prefix, base) = body.split_once(':')?;
    (!prefix.is_empty() && !base.is_empty()).then_some((prefix, base))
}

fn shown(pill: &str) -> Shown {
    if pill == ":Measure Names" || pill == "Measure Names" {
        return Shown::Names;
    }
    if super::is_virtual_pill(pill) {
        return Shown::Value;
    }
    match parts(pill) {
        Some(("none", name)) if !name.contains(['[', ']']) => Shown::Dimension(name.to_owned()),
        Some((prefix, _)) if super::AGGREGATES.contains(&prefix) || is_running(prefix) => {
            Shown::Value
        }
        _ => Shown::Unknown,
    }
}

pub(super) fn is_running(prefix: &str) -> bool {
    RUNNING.contains(&prefix)
}

fn dimensions(pills: &[String]) -> Option<(Vec<String>, bool)> {
    let mut names = Vec::new();
    let mut lists_measures = false;
    for pill in pills {
        match shown(pill) {
            Shown::Dimension(name) if !names.contains(&name) => names.push(name),
            Shown::Dimension(_) | Shown::Value => {}
            Shown::Names => lists_measures = true,
            Shown::Unknown => return None,
        }
    }
    Some((names, lists_measures))
}

pub(super) fn aggregate(prefix: &str) -> Option<(&'static str, &'static str)> {
    Some(match prefix {
        "sum" => ("SUM", ""),
        "avg" => ("AVG", "Avg. "),
        "min" => ("MIN", "Min. "),
        "max" => ("MAX", "Max. "),
        "cnt" | "count" => ("COUNT", "Count of "),
        "ctd" | "cntd" => ("COUNTD", "Distinct count of "),
        "usr" => ("", ""),
        _ => return None,
    })
}

impl Share {
    pub fn read(pill: &str, ordering: &str, field: Option<&str>, view: &View) -> Option<Share> {
        let (prefix, base) = parts(pill.strip_prefix("pcto:")?)?;
        aggregate(prefix)?;
        if base.contains(['[', ']']) {
            return None;
        }
        let (rows, names_rows) = dimensions(&view.rows)?;
        let (columns, names_columns) = dimensions(&view.columns)?;
        let (mut marks, _) = dimensions(&view.marks)?;
        marks.retain(|name| !rows.contains(name) && !columns.contains(name));
        let (near, lists_measures) = match ordering {
            "Field" => {
                let field = field?;
                let name = match shown(field) {
                    Shown::Dimension(name) => name,
                    _ if field.contains([':', '[', ']']) => return None,
                    _ => field.to_owned(),
                };
                let is_placed = [&rows, &columns, &marks]
                    .iter()
                    .any(|names| names.contains(&name));
                return is_placed.then(|| Share {
                    base: base.to_owned(),
                    prefix: prefix.to_owned(),
                    over: vec![name],
                });
            }
            "Rows" => (columns, names_columns),
            "Columns" => (rows, names_rows),
            _ => return None,
        };
        if lists_measures || near.is_empty() == marks.is_empty() {
            return None;
        }
        Some(Share {
            base: base.to_owned(),
            prefix: prefix.to_owned(),
            over: if near.is_empty() { marks } else { near },
        })
    }

    pub fn name(&self) -> String {
        let over = self.over.join(", ");
        format!("{} ({} share over {over})", self.base, self.prefix)
    }

    pub fn caption(&self, title: &str) -> String {
        let label = aggregate(&self.prefix).map_or("", |(_, label)| label);
        format!("% of Total {label}{title}")
    }

    pub fn formula(&self) -> String {
        let value = match aggregate(&self.prefix) {
            Some((function, _)) if !function.is_empty() => format!("{function}([{}])", self.base),
            _ => format!("[{}]", self.base),
        };
        format!(
            "{value} / {{EXCLUDE [{}] : {value}}}",
            self.over.join("], [")
        )
    }
}
