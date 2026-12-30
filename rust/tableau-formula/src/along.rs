use super::Node;

fn place(node: &Node) -> Option<String> {
    let value = &node.value;
    match value["kind"].as_str()? {
        "literal" => value["value"].as_i64().map(|place| place.to_string()),
        "window" => match value["op"].as_str()? {
            end @ ("first" | "last") => Some(end.to_owned()),
            _ => None,
        },
        _ => None,
    }
}

fn bound(node: &Node, unbounded: &str) -> Option<String> {
    match place(node)?.as_str() {
        end if end == unbounded => Some("*".to_owned()),
        "first" | "last" => None,
        place => Some(place.to_owned()),
    }
}

fn frame(name: &str, args: &[Node]) -> Option<String> {
    let [_, from, to] = args else {
        return (args.len() == 1).then(|| format!("{name}:*:*"));
    };
    let from = bound(from, "first")?;
    let to = bound(to, "last")?;
    let is_empty = matches!(
        (from.parse::<i64>(), to.parse::<i64>()),
        (Ok(from), Ok(to)) if from > to
    );
    (!is_empty).then(|| format!("{name}:{from}:{to}"))
}

fn rank(method: &str, args: &[Node]) -> Option<String> {
    let method = match method {
        "" => "competition",
        "_dense" => "dense",
        "_modified" => "modified",
        "_unique" => "unique",
        "_percentile" => "percentile",
        _ => return None,
    };
    let direction = match args {
        [_] if method == "percentile" => "asc".to_owned(),
        [_] => "desc".to_owned(),
        [_, direction] => direction.value["value"].as_str()?.to_ascii_lowercase(),
        _ => return None,
    };
    matches!(direction.as_str(), "asc" | "desc").then(|| format!("rank:{method}:{direction}"))
}

pub(super) fn operation(function: &str, args: &[Node]) -> Option<(String, usize)> {
    if let Some(name @ ("sum" | "avg" | "min" | "max" | "count" | "product")) =
        function.strip_prefix("running_")
    {
        return (args.len() == 1).then(|| (format!("{name}:*:0"), 1));
    }
    if let Some(name @ ("sum" | "avg" | "min" | "max" | "count" | "median")) =
        function.strip_prefix("window_")
    {
        return Some((frame(name, args)?, 1));
    }
    if let Some(method) = function.strip_prefix("rank") {
        return Some((rank(method, args)?, 1));
    }
    match (function, args) {
        ("index" | "first" | "last" | "size", []) => Some((function.to_owned(), 0)),
        ("total", [_]) => Some((function.to_owned(), 1)),
        ("lookup", [_]) => Some(("lookup:0".to_owned(), 1)),
        ("lookup", [_, offset]) => Some((format!("lookup:{}", place(offset)?), 1)),
        _ => None,
    }
}
