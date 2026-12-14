from __future__ import annotations

import re
from dataclasses import dataclass, field

from core.importers.powerbi.rust_tmdl_reader import dispatch_parse_tmdl

_BLOCK_KEYWORDS: frozenset[str] = frozenset(
    {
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
    }
)

_PROP_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.*)$")
_QUOTED_RE = re.compile(r"^'(.*)'$")
_FENCE = "```"


def _indent_level(line: str, legacy: bool = False) -> int:
    tabs = 0
    spaces = 0
    for ch in line:
        if ch == "\t":
            tabs += 1
        elif ch == " ":
            spaces += 1
        else:
            break
    return tabs if legacy and tabs else tabs + spaces // 4


def _unquote(name: str) -> str:
    m = _QUOTED_RE.match(name)
    return m.group(1).replace("''", "'") if m else name


@dataclass
class TmdlBlock:
    keyword: str
    signature: str = ""
    name: str = ""
    inline_expr: str = ""
    multiline_expr: str = ""
    properties: dict[str, str] = field(default_factory=dict)
    children: list[TmdlBlock] = field(default_factory=list)
    raw_text: str = ""

    def __post_init__(self) -> None:
        if self.children is None or isinstance(self.children, type):
            object.__setattr__(self, "children", [])
        elif not isinstance(self.children, list):
            object.__setattr__(self, "children", list(self.children))

    @property
    def expression(self) -> str:
        if self.inline_expr and self.inline_expr != _FENCE:
            return self.inline_expr
        return self.multiline_expr

    def child(self, keyword: str, name: str | None = None) -> TmdlBlock | None:
        for c in self.children:
            if c.keyword == keyword and (name is None or c.name == name):
                return c
        return None

    def children_of(self, keyword: str) -> list[TmdlBlock]:
        return [c for c in self.children if c.keyword == keyword]


def _split_header(content: str) -> tuple[str, str, str]:
    stripped = content.strip()
    sp = stripped.split(None, 1)
    keyword = sp[0] if sp else ""
    rest = sp[1].strip() if len(sp) > 1 else ""

    inline_expr = ""
    name = rest
    quoted = False
    index = 0
    while index < len(rest):
        char = rest[index]
        if char == "'":
            if quoted and index + 1 < len(rest) and rest[index + 1] == "'":
                index += 2
                continue
            quoted = not quoted
        elif char == "=" and not quoted:
            name = rest[:index].strip()
            inline_expr = rest[index + 1 :].strip()
            break
        index += 1
    return keyword, _unquote(name), inline_expr


def _indent_width(line: str) -> int:
    return sum(4 if c == "\t" else 1 for c in line[: len(line) - len(line.lstrip("\t "))])


def _strip_indent(line: str, width: int) -> str:
    removed = 0
    index = 0
    while index < len(line) and line[index] in "\t " and removed < width:
        removed += 4 if line[index] == "\t" else 1
        index += 1
    return " " * max(0, removed - width) + line[index:]


def _metadata_line(content: str) -> bool:
    if _PROP_RE.match(content) or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", content):
        return True
    keyword = content.split(None, 1)[0]
    return keyword != "var" and keyword in _BLOCK_KEYWORDS


def _raw_block(lines: list[str], start: int, end: int) -> str:
    while end > start and not lines[end - 1].strip():
        end -= 1
    return "\n".join(lines[start:end])


def _read_expression(
    lines: list[str], index: int, block: TmdlBlock, level: int, legacy: bool
) -> tuple[str, int]:
    fenced = block.inline_expr == _FENCE
    start = index
    if legacy:
        body = []
        closed = not fenced
        while index < len(lines):
            line = lines[index]
            if not line.strip():
                index += 1
                continue
            if not fenced and _indent_level(line, legacy=True) <= level:
                break
            index += 1
            block.raw_text += "\n" + line
            if fenced and line.strip() == _FENCE:
                closed = True
                break
            if line.strip("\t ") != _FENCE:
                body.append(line.strip("\t "))
        if not closed:
            raise ValueError("Unterminated fenced TMDL expression")
        return "\n".join(body), index

    if fenced:
        while index < len(lines) and lines[index].strip() != _FENCE:
            index += 1
        if index == len(lines):
            raise ValueError("Unterminated fenced TMDL expression")
        boundary = _indent_width(lines[index])
        body = lines[start:index]
        if any(line.strip() and _indent_width(line) < boundary for line in body):
            return _FENCE + "\n" + "\n".join(body) + "\n" + lines[index], index + 1
        expression = "\n".join(_strip_indent(line, boundary) for line in body)
        return expression or _FENCE, index + 1

    offset = 2 if block.name or block.keyword in _BLOCK_KEYWORDS else 1
    boundary = (level + offset) * 4
    while index < len(lines):
        line = lines[index]
        if line.strip() and _indent_width(line) < boundary:
            break
        index += 1
    body = [_strip_indent(line, boundary) if line.strip() else "" for line in lines[start:index]]
    expression = "\n".join(body).rstrip()
    if (
        index < len(lines)
        and _indent_width(lines[index]) > level * 4
        and not _metadata_line(lines[index].strip())
    ):
        return "=\n" + expression, index
    return expression or "=", index


def _parse_tmdl_python(text: str) -> list[TmdlBlock]:
    lines = text.splitlines()
    blocks: list[TmdlBlock] = []
    stack: list[tuple[int, TmdlBlock, int, bool]] = []
    index = 0
    while index < len(lines):
        raw = lines[index]
        content = raw.strip()
        if not content:
            index += 1
            continue
        security = content.split(None, 1)[0] in {"role", "tablePermission"} or bool(
            stack and stack[-1][3]
        )
        level = _indent_level(raw, legacy=security)
        while stack and stack[-1][0] >= level:
            _, closed, start, legacy = stack.pop()
            if not legacy:
                closed.raw_text = _raw_block(lines, start, index)

        prop_match = _PROP_RE.match(content)
        if prop_match and prop_match.group(1) not in _BLOCK_KEYWORDS and stack:
            parent = stack[-1][1]
            parent.properties[prop_match.group(1)] = prop_match.group(2).strip()
            parent.raw_text += "\n" + raw
            index += 1
            continue

        keyword, name, inline_expr = _split_header(content)
        block = TmdlBlock(
            keyword=keyword,
            signature=content[len(keyword) :].strip(),
            name=name,
            inline_expr=inline_expr,
            raw_text=raw,
        )
        legacy = keyword in {"role", "tablePermission"} or bool(stack and stack[-1][3])
        if stack:
            stack[-1][1].children.append(block)
        else:
            blocks.append(block)
        stack.append((level, block, index, legacy))
        index += 1
        if inline_expr == _FENCE or (content.endswith("=") and not inline_expr):
            block.multiline_expr, index = _read_expression(lines, index, block, level, legacy)
        elif inline_expr and not legacy:
            following = index
            while following < len(lines) and not lines[following].strip():
                following += 1
            if following < len(lines) and _indent_width(lines[following]) >= (level + 2) * 4:
                block.inline_expr = "=" + inline_expr

    for _, block, start, legacy in stack:
        if not legacy:
            block.raw_text = _raw_block(lines, start, index)
    return blocks


def parse_tmdl(text: str) -> list[TmdlBlock]:
    return dispatch_parse_tmdl(text, _parse_tmdl_python)


__all__ = ["TmdlBlock", "parse_tmdl"]
