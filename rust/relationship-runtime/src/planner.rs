use super::{Bounded, Output};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const LIMIT: usize = 65536;
const SEARCH_LIMIT: usize = 50_000_000;
type Adjacency = Vec<Vec<(usize, usize, bool)>>;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Cardinality {
    OneToOne,
    OneToMany,
    ManyToOne,
    ManyToMany,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Single,
    Both,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edge {
    source: usize,
    target: usize,
    cardinality: Cardinality,
    direction: Direction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    protocol: u32,
    op: String,
    count: usize,
    base: usize,
    edges: Bounded<Edge, LIMIT>,
    references: Bounded<usize, LIMIT>,
    policies: Bounded<usize, LIMIT>,
}

#[derive(Clone, Copy, Default, Serialize)]
struct Node {
    child: usize,
    edge: usize,
    depth: usize,
    semijoin: bool,
    selected: bool,
    secured_path: bool,
    required: bool,
}

#[derive(Serialize)]
struct Response {
    protocol: u32,
    op: &'static str,
    ambiguous: bool,
    nodes: Vec<Node>,
}

fn reaches(adjacent: &Adjacency, base: usize, target: usize, skip: usize, unique: bool) -> bool {
    let mut seen = vec![false; adjacent.len()];
    seen[base] = true;
    let mut pending = vec![base];
    while let Some(parent) = pending.pop() {
        for &(child, edge, one) in &adjacent[parent] {
            if edge == skip || (unique && !one) || seen[child] {
                continue;
            }
            if child == target {
                return true;
            }
            seen[child] = true;
            pending.push(child);
        }
    }
    false
}

fn contested(
    adjacent: &Adjacency,
    nodes: &[Node],
    parents: &[usize],
    base: usize,
    edges: &[Edge],
) -> bool {
    let doubled = |parent: usize, child: usize, used: usize| {
        edges.iter().enumerate().any(|(index, edge)| {
            index != used
                && [parent, child].contains(&edge.source)
                && [parent, child].contains(&edge.target)
        })
    };
    let mut work = 0;
    for (target, node) in nodes.iter().enumerate() {
        if node.depth == 0 || !node.selected {
            continue;
        }
        let unique = !node.semijoin;
        let mut step = target;
        while step != base {
            let used = nodes[step].edge;
            work += adjacent.len() + edges.len();
            if work > SEARCH_LIMIT
                || doubled(parents[step], step, used)
                || reaches(adjacent, base, target, used, unique)
            {
                return true;
            }
            step = parents[step];
        }
    }
    false
}

pub(super) fn execute(raw: &[u8]) -> Result<Vec<u8>, ()> {
    let Request {
        protocol,
        op,
        count,
        base,
        edges,
        references,
        policies,
    } = serde_json::from_slice(raw).map_err(|_| ())?;
    if protocol != 1 || op != "plan_lookups" || count > LIMIT || base >= count {
        return Err(());
    }
    let secured = !policies.0.is_empty();
    let mut adjacent = vec![Vec::new(); count];
    for (index, edge) in edges.0.iter().enumerate() {
        if edge.source >= count || edge.target >= count {
            return Err(());
        }
        let one_source = matches!(
            edge.cardinality,
            Cardinality::OneToOne | Cardinality::OneToMany
        );
        let one_target = matches!(
            edge.cardinality,
            Cardinality::OneToOne | Cardinality::ManyToOne
        );
        let both = matches!(edge.direction, Direction::Both)
            || (secured && matches!(edge.cardinality, Cardinality::ManyToMany));
        if both || one_target || !one_source {
            adjacent[edge.source].push((edge.target, index, one_target));
        }
        if both || one_source {
            adjacent[edge.target].push((edge.source, index, one_source));
        }
    }
    let mut nodes = vec![Node::default(); count];
    for owner in references.0 {
        nodes.get_mut(owner).ok_or(())?.selected = true;
    }
    for owner in policies.0 {
        nodes.get_mut(owner).ok_or(())?.secured_path = true;
    }
    let mut seen = vec![false; count];
    seen[base] = true;
    let mut parents = vec![base; count];
    let mut order = Vec::new();
    for lookups in [true, false] {
        let mut queue = std::iter::once(base)
            .chain(order.iter().copied())
            .collect::<VecDeque<_>>();
        while let Some(parent) = queue.pop_front() {
            for &(child, edge, unique) in &adjacent[parent] {
                if seen[child] || (lookups && !unique) {
                    continue;
                }
                seen[child] = true;
                parents[child] = parent;
                nodes[child] = Node {
                    child,
                    edge,
                    depth: nodes[parent].depth + 1,
                    semijoin: nodes[parent].semijoin || !unique,
                    ..nodes[child]
                };
                order.push(child);
                queue.push_back(child);
            }
        }
    }
    let ambiguous = edges
        .0
        .iter()
        .filter(|e| seen[e.source] && seen[e.target])
        .count()
        != order.len()
        && (secured || contested(&adjacent, &nodes, &parents, base, &edges.0));
    let mut result = Vec::with_capacity(order.len());
    for child in order.into_iter().rev() {
        let mut node = nodes[child];
        node.selected |= node.secured_path;
        node.required |= node.secured_path || (node.selected && node.semijoin);
        let edge = &edges.0[node.edge];
        let parent = if edge.source == child {
            edge.target
        } else {
            edge.source
        };
        nodes[parent].selected |= node.selected;
        nodes[parent].secured_path |= node.secured_path;
        nodes[parent].required |= node.required;
        result.push(node);
    }
    result.sort_unstable_by_key(|node| (node.depth, node.child));
    let mut output = Output(Vec::new());
    serde_json::to_writer(
        &mut output,
        &Response {
            protocol,
            op: "plan_lookups",
            ambiguous,
            nodes: result,
        },
    )
    .map_err(|_| ())?;
    Ok(output.0)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    #[test]
    fn directed_paths_and_parallel_edges() {
        let edge = json!({"source":0,"target":1,"cardinality":"one_to_many","direction":"single"});
        let mut request = json!({"protocol":1,"op":"plan_lookups","count":3,"base":0,
            "edges":[edge, {"source":1,"target":2,"cardinality":"many_to_one","direction":"single"}],
            "references":[],"policies":[2]});
        let run = |r: &Value| -> Value {
            serde_json::from_slice(&super::super::execute_bytes(
                &serde_json::to_vec(r).unwrap(),
            ))
            .unwrap()
        };
        assert_eq!(run(&request)["nodes"], json!([]));
        request["edges"][0]["direction"] = json!("both");
        let plan = run(&request);
        assert_eq!(plan["ambiguous"], false);
        assert_eq!(plan["nodes"][0]["required"], true);
        assert_eq!(plan["nodes"][1]["semijoin"], true);
        request["edges"].as_array_mut().unwrap().push(edge);
        assert_eq!(run(&request)["ambiguous"], true);
        request["policies"] = json!([]);
        assert_eq!(run(&request)["ambiguous"], false);
        request["references"] = json!([2]);
        assert_eq!(run(&request)["ambiguous"], true);
        request["base"] = json!(3);
        assert_eq!(run(&request)["status"], "error");
    }

    #[test]
    fn single_many_to_many_edges_filter_one_way_unless_a_policy_needs_them() {
        let run = |base: usize, direction: &str, policies: &[usize]| -> Value {
            let request = json!({"protocol":1,"op":"plan_lookups","count":2,"base":base,
                "edges":[{"source":0,"target":1,"cardinality":"many_to_many","direction":direction}],
                "references":[1 - base],"policies":policies});
            serde_json::from_slice(&super::super::execute_bytes(
                &serde_json::to_vec(&request).unwrap(),
            ))
            .unwrap()
        };
        let cases: [(usize, &str, &[usize], bool); 5] = [
            (0, "single", &[], true),
            (1, "single", &[], false),
            (1, "both", &[], true),
            (0, "single", &[1], true),
            (1, "single", &[0], true),
        ];
        for (base, direction, policies, reached) in cases {
            let nodes = &run(base, direction, policies)["nodes"];
            let label = format!("{base} {direction} {policies:?}");
            assert_eq!(
                nodes.as_array().unwrap().len(),
                usize::from(reached),
                "{label}"
            );
            if reached {
                assert_eq!(nodes[0]["semijoin"], true, "{label}");
                assert_eq!(nodes[0]["required"], true, "{label}");
                assert_eq!(nodes[0]["secured_path"], !policies.is_empty(), "{label}");
            }
        }
    }

    #[test]
    fn lookups_win_over_detours_and_only_used_tables_must_be_unambiguous() {
        let link = |source: usize, target: usize, direction: &str| json!({"source":source,"target":target,"cardinality":"many_to_one","direction":direction});
        let run = |edges: &[Value], references: &[usize], policies: &[usize]| -> Value {
            let request = json!({"protocol":1,"op":"plan_lookups","count":4,"base":0,
                "edges":edges,"references":references,"policies":policies});
            serde_json::from_slice(&super::super::execute_bytes(
                &serde_json::to_vec(&request).unwrap(),
            ))
            .unwrap()
        };
        let edges = [
            link(0, 1, "both"),
            link(3, 1, "both"),
            link(3, 2, "single"),
            link(1, 2, "single"),
        ];
        let plan = run(&edges, &[2], &[]);
        assert_eq!(plan["ambiguous"], false);
        let node = plan["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["child"] == 2)
            .unwrap();
        assert_eq!(
            (&node["edge"], &node["semijoin"]),
            (&json!(3), &json!(false))
        );
        assert_eq!(run(&edges, &[], &[2])["ambiguous"], true);
        let diamond = [
            link(0, 1, "single"),
            link(0, 2, "single"),
            link(1, 3, "single"),
            link(2, 3, "single"),
        ];
        assert_eq!(run(&diamond, &[1, 2], &[])["ambiguous"], false);
        assert_eq!(run(&diamond, &[3], &[])["ambiguous"], true);
        assert_eq!(run(&diamond, &[3], &[1])["ambiguous"], true);
    }
}
