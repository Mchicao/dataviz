use dataviz_pycompat::{
    is_space as is_py_whitespace, rstrip as py_rstrip, splitlines as py_splitlines,
    strip as py_strip,
};
use serde_json::{Map, Value};

const FENCE: &str = "```";
pub const MAX_BLOCKS: usize = 500_000;
pub const MAX_BLOCK_DEPTH: usize = 250;

#[derive(Debug, PartialEq)]
pub struct TmdlBlock {
    pub keyword: String,
    pub signature: String,
    pub name: String,
    pub inline_expr: String,
    pub multiline_expr: String,
    pub properties: Map<String, Value>,
    pub children: Vec<TmdlBlock>,
    pub raw_text: String,
}

struct BlockNode {
    keyword: String,
    signature: String,
    name: String,
    inline_expr: String,
    multiline_expr: String,
    properties: Map<String, Value>,
    child_indices: Vec<usize>,
    raw_text: String,
}

struct StackFrame {
    level: usize,
    node_idx: usize,
    start: usize,
    legacy: bool,
}

fn is_block_keyword(word: &str) -> bool {
    matches!(
        word,
        "model"
            | "role"
            | "tablePermission"
            | "table"
            | "column"
            | "calculatedColumn"
            | "calculatedTableColumn"
            | "measure"
            | "partition"
            | "hierarchy"
            | "relationship"
            | "expression"
            | "annotation"
            | "culture"
            | "perspective"
            | "queryGroup"
            | "var"
            | "refreshPolicy"
            | "detailRowsDefinition"
            | "group"
            | "modelExtensions"
            | "linguisticMetadata"
            | "dataSource"
            | "providerDataSource"
            | "structuredDataSource"
            | "changedProperty"
            | "removedProperty"
            | "extendedProperty"
            | "alternateOf"
    )
}

fn split_first_ws(s: &str) -> (&str, &str) {
    for (idx, ch) in s.char_indices() {
        if is_py_whitespace(ch) {
            let mut end = idx + ch.len_utf8();
            for (rel_idx, next_ch) in s[end..].char_indices() {
                if !is_py_whitespace(next_ch) {
                    end += rel_idx;
                    return (&s[..idx], &s[end..]);
                }
            }
            return (&s[..idx], "");
        }
    }
    (s, "")
}

fn first_word(s: &str) -> &str {
    split_first_ws(s).0
}

fn is_ascii_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn match_prop(content: &str) -> Option<(&str, &str)> {
    let bytes = content.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = 1usize;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    let key = &content[..end];
    let rest = content[end..].trim_start_matches(is_py_whitespace);
    let rest = rest.strip_prefix(':')?;
    let rest = rest.trim_start_matches(is_py_whitespace);
    Some((key, rest))
}

fn indent_level(line: &str, legacy: bool) -> usize {
    let mut tabs = 0usize;
    let mut spaces = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            tabs += 1;
        } else if ch == ' ' {
            spaces += 1;
        } else {
            break;
        }
    }
    if legacy && tabs > 0 {
        tabs
    } else {
        tabs + spaces / 4
    }
}

fn unquote(name: &str) -> String {
    if let Some(inner) = name.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        inner.replace("''", "'")
    } else {
        name.to_string()
    }
}

fn split_header(content: &str) -> (String, String, String) {
    let stripped = py_strip(content);
    let (keyword, rest_raw) = split_first_ws(stripped);
    let rest = py_strip(rest_raw);

    let mut inline_expr = String::new();
    let mut name = rest;
    let mut quoted = false;
    let mut chars = rest.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\'' {
            if quoted && chars.peek().is_some_and(|&(_, next)| next == '\'') {
                chars.next();
                continue;
            }
            quoted = !quoted;
        } else if ch == '=' && !quoted {
            name = py_strip(&rest[..idx]);
            inline_expr = py_strip(&rest[idx + 1..]).to_string();
            break;
        }
    }
    (keyword.to_string(), unquote(name), inline_expr)
}

fn indent_width(line: &str) -> usize {
    let mut width = 0usize;
    for b in line.bytes() {
        if b == b'\t' {
            width += 4;
        } else if b == b' ' {
            width += 1;
        } else {
            break;
        }
    }
    width
}

fn strip_indent(line: &str, width: usize) -> String {
    let mut removed = 0usize;
    let mut byte_idx = 0usize;
    for b in line.bytes() {
        if (b == b'\t' || b == b' ') && removed < width {
            removed += if b == b'\t' { 4 } else { 1 };
            byte_idx += 1;
        } else {
            break;
        }
    }
    let pad = removed.saturating_sub(width);
    let mut out = String::with_capacity(pad + line.len() - byte_idx);
    for _ in 0..pad {
        out.push(' ');
    }
    out.push_str(&line[byte_idx..]);
    out
}

fn metadata_line(content: &str) -> bool {
    if content.is_empty() {
        return false;
    }
    if match_prop(content).is_some() || is_ascii_ident(content) {
        return true;
    }
    let keyword = first_word(content);
    keyword != "var" && is_block_keyword(keyword)
}

fn raw_block(lines: &[&str], start: usize, mut end: usize) -> String {
    while end > start && py_strip(lines[end - 1]).is_empty() {
        end -= 1;
    }
    lines[start..end].join("\n")
}

fn read_expression(
    lines: &[&str],
    mut index: usize,
    block: &mut BlockNode,
    level: usize,
    legacy: bool,
) -> Result<(String, usize), &'static str> {
    let fenced = block.inline_expr == FENCE;
    let start = index;
    if legacy {
        let mut body: Vec<&str> = Vec::new();
        while index < lines.len() {
            let line = lines[index];
            if py_strip(line).is_empty() {
                index += 1;
                continue;
            }
            if !fenced && indent_level(line, true) <= level {
                break;
            }
            index += 1;
            block.raw_text.push('\n');
            block.raw_text.push_str(line);
            if fenced && py_strip(line) == FENCE {
                return Ok((body.join("\n"), index));
            }
            let trimmed = line.trim_matches(|c| c == '\t' || c == ' ');
            if trimmed != FENCE {
                body.push(trimmed);
            }
        }
        if fenced {
            return Err("unterminated_fence");
        }
        return Ok((body.join("\n"), index));
    }

    if fenced {
        while index < lines.len() && py_strip(lines[index]) != FENCE {
            index += 1;
        }
        if index == lines.len() {
            return Err("unterminated_fence");
        }
        let boundary = indent_width(lines[index]);
        let body = &lines[start..index];
        if body
            .iter()
            .any(|line| !py_strip(line).is_empty() && indent_width(line) < boundary)
        {
            return Ok((
                format!("{FENCE}\n{}\n{}", body.join("\n"), lines[index]),
                index + 1,
            ));
        }
        let expression = body
            .iter()
            .map(|line| strip_indent(line, boundary))
            .collect::<Vec<_>>()
            .join("\n");
        let out = if expression.is_empty() {
            FENCE.to_string()
        } else {
            expression
        };
        return Ok((out, index + 1));
    }

    let offset = if !block.name.is_empty() || is_block_keyword(&block.keyword) {
        2
    } else {
        1
    };
    let boundary = (level + offset) * 4;
    while index < lines.len() {
        let line = lines[index];
        if !py_strip(line).is_empty() && indent_width(line) < boundary {
            break;
        }
        index += 1;
    }
    let body = lines[start..index]
        .iter()
        .map(|line| {
            if !py_strip(line).is_empty() {
                strip_indent(line, boundary)
            } else {
                String::new()
            }
        })
        .collect::<Vec<_>>();
    let expression = py_rstrip(&body.join("\n")).to_string();
    if index < lines.len()
        && indent_width(lines[index]) > level * 4
        && !metadata_line(py_strip(lines[index]))
    {
        return Ok((format!("=\n{expression}"), index));
    }
    let out = if expression.is_empty() {
        "=".to_string()
    } else {
        expression
    };
    Ok((out, index))
}

pub fn parse_tmdl(text: &str) -> Result<Vec<TmdlBlock>, &'static str> {
    let lines = py_splitlines(text);
    let mut nodes: Vec<BlockNode> = Vec::new();
    let mut root_indices: Vec<usize> = Vec::new();
    let mut stack: Vec<StackFrame> = Vec::new();
    let mut index = 0usize;

    while index < lines.len() {
        let raw = lines[index];
        let content = py_strip(raw);
        if content.is_empty() {
            index += 1;
            continue;
        }
        let first = first_word(content);
        let security = matches!(first, "role" | "tablePermission")
            || stack.last().is_some_and(|frame| frame.legacy);
        let level = indent_level(raw, security);
        while stack.last().is_some_and(|frame| frame.level >= level) {
            let closed = stack.pop().ok_or("internal")?;
            if !closed.legacy {
                nodes[closed.node_idx].raw_text = raw_block(&lines, closed.start, index);
            }
        }

        if let Some((prop_key, prop_val)) = match_prop(content)
            && !is_block_keyword(prop_key)
            && let Some(parent_frame) = stack.last()
        {
            let parent = &mut nodes[parent_frame.node_idx];
            parent.properties.insert(
                prop_key.to_string(),
                Value::String(py_strip(prop_val).to_string()),
            );
            parent.raw_text.push('\n');
            parent.raw_text.push_str(raw);
            index += 1;
            continue;
        }

        let (keyword, name, inline_expr) = split_header(content);
        let signature = py_strip(&content[keyword.len()..]).to_string();
        let legacy = matches!(keyword.as_str(), "role" | "tablePermission")
            || stack.last().is_some_and(|frame| frame.legacy);

        if nodes.len() >= MAX_BLOCKS {
            return Err("block_budget");
        }
        if stack.len() >= MAX_BLOCK_DEPTH {
            return Err("depth_budget");
        }
        let node_idx = nodes.len();
        nodes.push(BlockNode {
            keyword,
            signature,
            name,
            inline_expr: inline_expr.clone(),
            multiline_expr: String::new(),
            properties: Map::new(),
            child_indices: Vec::new(),
            raw_text: raw.to_string(),
        });

        if let Some(parent_frame) = stack.last() {
            nodes[parent_frame.node_idx].child_indices.push(node_idx);
        } else {
            root_indices.push(node_idx);
        }
        stack.push(StackFrame {
            level,
            node_idx,
            start: index,
            legacy,
        });
        index += 1;

        if inline_expr == FENCE || (content.ends_with('=') && inline_expr.is_empty()) {
            let (multiline_expr, next_index) =
                read_expression(&lines, index, &mut nodes[node_idx], level, legacy)?;
            nodes[node_idx].multiline_expr = multiline_expr;
            index = next_index;
        } else if !inline_expr.is_empty() && !legacy {
            let mut following = index;
            while following < lines.len() && py_strip(lines[following]).is_empty() {
                following += 1;
            }
            if following < lines.len() && indent_width(lines[following]) >= (level + 2) * 4 {
                nodes[node_idx].inline_expr = format!("={inline_expr}");
            }
        }
    }

    for frame in stack {
        if !frame.legacy {
            nodes[frame.node_idx].raw_text = raw_block(&lines, frame.start, index);
        }
    }

    let mut built: Vec<Option<TmdlBlock>> = (0..nodes.len()).map(|_| None).collect();
    for idx in (0..nodes.len()).rev() {
        let node = &mut nodes[idx];
        let mut children = Vec::with_capacity(node.child_indices.len());
        for &child_idx in &node.child_indices {
            if let Some(child) = built[child_idx].take() {
                children.push(child);
            }
        }
        built[idx] = Some(TmdlBlock {
            keyword: std::mem::take(&mut node.keyword),
            signature: std::mem::take(&mut node.signature),
            name: std::mem::take(&mut node.name),
            inline_expr: std::mem::take(&mut node.inline_expr),
            multiline_expr: std::mem::take(&mut node.multiline_expr),
            properties: std::mem::take(&mut node.properties),
            children,
            raw_text: std::mem::take(&mut node.raw_text),
        });
    }

    let mut roots = Vec::with_capacity(root_indices.len());
    for idx in root_indices {
        if let Some(root) = built[idx].take() {
            roots.push(root);
        }
    }
    Ok(roots)
}
