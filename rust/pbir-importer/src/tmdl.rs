use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(crate) struct Block {
    pub keyword: String,
    pub name: String,
    pub signature: String,
    pub inline: String,
    pub expression: String,
    pub properties: BTreeMap<String, String>,
    pub children: Vec<Block>,
    pub raw: String,
}

impl Block {
    pub fn prop(&self, key: &str) -> &str {
        self.get(key).unwrap_or("")
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.properties.get(key).map(String::as_str)
    }

    pub fn child(&self, keyword: &str) -> Option<&Block> {
        self.children.iter().find(|c| c.keyword == keyword)
    }

    pub fn payload(&self) -> Value {
        json!({"keyword": self.keyword, "name": self.name, "expression": self.expression,
            "properties": self.properties, "raw_text": self.raw,
            "children": self.children.iter().map(|c| json!({"keyword": c.keyword,
                "name": c.name, "properties": c.properties, "expression": c.expression})).collect::<Vec<_>>()})
    }
}

fn indent(line: &str) -> usize {
    let mut tabs = 0;
    let mut spaces = 0;
    for c in line.chars() {
        match c {
            '\t' => tabs += 1,
            ' ' => spaces += 1,
            _ => break,
        }
    }
    tabs + spaces / 4
}

fn legacy_indent(line: &str) -> usize {
    let tabs = line
        .chars()
        .take_while(|c| matches!(c, '\t' | ' '))
        .filter(|c| *c == '\t')
        .count();
    if tabs > 0 { tabs } else { indent(line) }
}

pub(crate) fn unquote(name: &str) -> String {
    name.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map_or_else(|| name.to_owned(), |inner| inner.replace("''", "'"))
}

fn header(content: &str) -> (&str, &str, &str, &str) {
    let (keyword, rest) = content.find(is_py_space).map_or((content, ""), |i| {
        (&content[..i], content[i..].trim_matches(is_py_space))
    });
    let mut quoted = false;
    let mut chars = rest.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\'' {
            if quoted && chars.peek().is_some_and(|(_, next)| *next == '\'') {
                chars.next();
                continue;
            }
            quoted = !quoted;
        } else if c == '=' && !quoted {
            return (
                keyword,
                rest[..i].trim_matches(is_py_space),
                rest[i + 1..].trim_matches(is_py_space),
                rest,
            );
        }
    }
    (keyword, rest, "", rest)
}

const BLOCK_KEYWORDS: &[&str] = &[
    "model",
    "role",
    "tablePermission",
    "table",
    "column",
    "calculatedColumn",
    "calculatedTableColumn",
    "measure",
    "partition",
    "hierarchy",
    "relationship",
    "expression",
    "annotation",
    "culture",
    "perspective",
    "queryGroup",
    "var",
    "refreshPolicy",
    "detailRowsDefinition",
    "group",
    "modelExtensions",
    "linguisticMetadata",
    "dataSource",
    "providerDataSource",
    "structuredDataSource",
    "changedProperty",
    "removedProperty",
    "extendedProperty",
    "alternateOf",
];

const BOOLEAN_PROPERTIES: &[&str] = &[
    "isHidden",
    "isPrivate",
    "isKey",
    "isUnique",
    "isNullable",
    "isDefault",
    "isActive",
    "isAvailableInMdx",
    "isDefaultLabel",
    "isDefaultImage",
    "isNameInferred",
    "isDataTypeInferred",
    "isSimpleMeasure",
    "keepUniqueRows",
    "discourageImplicitMeasures",
    "discourageCompositeModels",
    "forceUniqueNames",
    "showAsVariationsOnly",
    "excludeFromModelRefresh",
    "excludeFromAutomaticAggregations",
    "systemManaged",
    "relyOnReferentialIntegrity",
    "retainDataTillForceCalculate",
    "fastCombine",
    "legacyRedirects",
    "returnErrorValuesAsNull",
];

pub(crate) fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn property(content: &str, security: bool) -> Option<(&str, &str)> {
    let key_len = content
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    let key = &content[..key_len];
    let first = *content.as_bytes().first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') || BLOCK_KEYWORDS.contains(&key) {
        return None;
    }
    let rest = content[key_len..].trim_matches(is_py_space);
    if rest.is_empty() && !security && BOOLEAN_PROPERTIES.contains(&key) {
        return Some((key, "true"));
    }
    let value = rest.strip_prefix(':')?.trim_matches(is_py_space);
    Some((key, value))
}

const DESCRIPTION: &str = "///";

fn read_description(lines: &[&str], index: &mut usize) -> String {
    let level = indent(lines[*index]);
    let mut text = Vec::new();
    while let Some(line) = lines.get(*index) {
        let content = line.trim_matches(is_py_space);
        if !content.is_empty() {
            let Some(part) = content
                .strip_prefix(DESCRIPTION)
                .filter(|_| indent(line) == level)
            else {
                break;
            };
            text.push(part.strip_prefix(' ').unwrap_or(part));
        }
        *index += 1;
    }
    text.join("\n")
}

fn declares_object(line: &str, level: usize) -> bool {
    let content = line.trim_matches(is_py_space);
    indent(line) == level && !content.starts_with(DESCRIPTION) && property(content, false).is_none()
}

fn py_lines(text: &str) -> PyLines<'_> {
    PyLines { rest: text }
}

struct PyLines<'a> {
    rest: &'a str,
}

impl<'a> Iterator for PyLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let rest = self.rest;
        if rest.is_empty() {
            return None;
        }
        for (index, c) in rest.char_indices() {
            let width = match c {
                '\r' => usize::from(rest.as_bytes().get(index + 1) == Some(&b'\n')) + 1,
                '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}'
                | '\u{2028}' | '\u{2029}' => c.len_utf8(),
                _ => continue,
            };
            let (line, tail) = rest.split_at(index + width);
            self.rest = tail;
            return Some(&line[..index]);
        }
        self.rest = "";
        Some(rest)
    }
}

pub(crate) fn parse(text: &str) -> Result<Vec<Block>, &'static str> {
    let lines: Vec<_> = py_lines(text).collect();
    let mut index = 0;
    parse_level(&lines, &mut index, None, false)
}

fn indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|c| matches!(c, '\t' | ' '))
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn strip_indent(line: &str, width: usize) -> String {
    let mut removed = 0;
    let mut index = 0;
    for (i, c) in line.char_indices() {
        if !matches!(c, '\t' | ' ') || removed >= width {
            break;
        }
        removed += if c == '\t' { 4 } else { 1 };
        index = i + c.len_utf8();
    }
    " ".repeat(removed.saturating_sub(width)) + &line[index..]
}

fn metadata_line(content: &str) -> bool {
    let key_len = content
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
        .count();
    let colon_property = content.as_bytes().first().is_some_and(|c| {
        (c.is_ascii_alphabetic() || *c == b'_')
            && content[key_len..]
                .trim_start_matches(is_py_space)
                .starts_with(':')
    });
    let identifier = content.as_bytes().first().is_some_and(|c| {
        (c.is_ascii_alphabetic() || *c == b'_')
            && content
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    });
    let keyword = content.split(is_py_space).next().unwrap_or("");
    colon_property || identifier || (keyword != "var" && BLOCK_KEYWORDS.contains(&keyword))
}

const UNTERMINATED: &str = "Unterminated fenced TMDL expression";

fn read_expression(
    lines: &[&str],
    index: &mut usize,
    block: &mut Block,
    level: usize,
    legacy: bool,
) -> Result<String, &'static str> {
    let fenced = block.inline == "```";
    let start = *index;
    if legacy {
        let mut body = Vec::new();
        let mut closed = !fenced;
        while *index < lines.len() {
            let line = lines[*index];
            if line.trim_matches(is_py_space).is_empty() {
                *index += 1;
                continue;
            }
            if !fenced && legacy_indent(line) <= level {
                break;
            }
            *index += 1;
            block.raw.push('\n');
            block.raw.push_str(line);
            if fenced && line.trim_matches(is_py_space) == "```" {
                closed = true;
                break;
            }
            if line.trim_matches(['\t', ' ']) != "```" {
                body.push(line.trim_matches(['\t', ' ']));
            }
        }
        return if closed {
            Ok(body.join("\n"))
        } else {
            Err(UNTERMINATED)
        };
    }
    if fenced {
        while *index < lines.len() && lines[*index].trim_matches(is_py_space) != "```" {
            *index += 1;
        }
        if *index == lines.len() {
            return Err(UNTERMINATED);
        }
        let boundary = indent_width(lines[*index]);
        let body = &lines[start..*index];
        let invalid = body.iter().any(|line| {
            !line.trim_matches(is_py_space).is_empty() && indent_width(line) < boundary
        });
        let expression = if invalid {
            "```\n".to_owned() + &body.join("\n") + "\n" + lines[*index]
        } else {
            body.iter()
                .map(|line| strip_indent(line, boundary))
                .collect::<Vec<_>>()
                .join("\n")
        };
        *index += 1;
        return Ok(if expression.is_empty() {
            "```".to_owned()
        } else {
            expression
        });
    }
    let offset = if !block.name.is_empty() || BLOCK_KEYWORDS.contains(&block.keyword.as_str()) {
        2
    } else {
        1
    };
    let boundary = (level + offset) * 4;
    while *index < lines.len() {
        let line = lines[*index];
        if !line.trim_matches(is_py_space).is_empty() && indent_width(line) < boundary {
            break;
        }
        *index += 1;
    }
    let body = lines[start..*index]
        .iter()
        .map(|line| {
            if line.trim_matches(is_py_space).is_empty() {
                String::new()
            } else {
                strip_indent(line, boundary)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let expression = body.trim_end_matches(is_py_space);
    if *index < lines.len()
        && indent_width(lines[*index]) > level * 4
        && !metadata_line(lines[*index].trim_matches(is_py_space))
    {
        return Ok("=\n".to_owned() + expression);
    }
    Ok(if expression.is_empty() {
        "=".to_owned()
    } else {
        expression.to_owned()
    })
}

fn parse_level(
    lines: &[&str],
    index: &mut usize,
    parent: Option<usize>,
    security: bool,
) -> Result<Vec<Block>, &'static str> {
    let mut blocks = Vec::new();
    let nested = parent.is_some();
    while *index < lines.len()
        && parent.is_none_or(|p| {
            lines[*index].trim_matches(is_py_space).is_empty()
                || if security {
                    legacy_indent(lines[*index]) > p
                } else {
                    indent(lines[*index]) > p
                }
        })
        && (!nested || blocks.is_empty())
    {
        if lines[*index].trim_matches(is_py_space).is_empty() {
            *index += 1;
            continue;
        }
        let mut start = *index;
        let described = !security
            && lines[start]
                .trim_matches(is_py_space)
                .starts_with(DESCRIPTION);
        let description = described.then(|| read_description(lines, index));
        let orphan = described
            && !lines
                .get(*index)
                .is_some_and(|line| declares_object(line, indent(lines[start])));
        if !orphan {
            start = *index;
        }
        let raw = lines[start];
        let content = raw.trim_matches(is_py_space);
        let (keyword, name, expr, signature) = header(content);
        let legacy = security || matches!(keyword, "role" | "tablePermission");
        let level = if legacy {
            legacy_indent(raw)
        } else {
            indent(raw)
        };
        let mut block = Block {
            keyword: keyword.into(),
            name: unquote(name),
            signature: signature.into(),
            inline: expr.into(),
            expression: expr.into(),
            raw: raw.into(),
            ..Block::default()
        };
        if orphan {
            block = Block {
                keyword: DESCRIPTION.into(),
                name: description.unwrap_or_default(),
                ..Block::default()
            };
        } else {
            if let Some(text) = description {
                block.properties.insert("description".into(), text);
            }
            *index += 1;
            if expr == "```" || (content.ends_with('=') && expr.is_empty()) {
                block.expression = read_expression(lines, index, &mut block, level, legacy)?;
            } else if !expr.is_empty() && !legacy {
                let mut following = *index;
                while following < lines.len()
                    && lines[following].trim_matches(is_py_space).is_empty()
                {
                    following += 1;
                }
                if following < lines.len() && indent_width(lines[following]) >= (level + 2) * 4 {
                    block.expression = "=".to_owned() + expr;
                    block.inline = block.expression.clone();
                }
            }
        }
        while *index < lines.len() {
            let line = lines[*index];
            if line.trim_matches(is_py_space).is_empty() {
                *index += 1;
                continue;
            }
            if (if legacy {
                legacy_indent(line)
            } else {
                indent(line)
            }) <= level
            {
                break;
            }
            if let Some((key, value)) = property(line.trim_matches(is_py_space), legacy) {
                block.properties.insert(key.into(), value.into());
                block.raw.push('\n');
                block.raw.push_str(line);
                *index += 1;
            } else {
                block
                    .children
                    .extend(parse_level(lines, index, Some(level), legacy)?);
            }
        }
        if !legacy {
            let mut end = *index;
            while end > start && lines[end - 1].trim_matches(is_py_space).is_empty() {
                end -= 1;
            }
            block.raw = lines[start..end].join("\n");
        }
        blocks.push(block);
    }
    Ok(blocks)
}
