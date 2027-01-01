use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::rc::Rc;

use base64::Engine;
use flate2::bufread::GzDecoder;
use flate2::{Decompress, FlushDecompress, Status};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

pub const PROTOCOL: &str = "dataviz.embedded-m.v1";
pub const MAX_EXPRESSION_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const MAX_MATERIALIZED_BYTES: usize = 64 * 1024 * 1024;
const MAX_WORK: usize = 4_000_000;
const MAX_ROWS: usize = 1_000_000;
const MAX_COLUMNS: usize = 2048;
const MAX_DEPTH: usize = 64;
const MAX_EXACT_INTEGER: u64 = 1 << 53;

const KEYWORDS: [&str; 21] = [
    "and",
    "as",
    "each",
    "else",
    "error",
    "false",
    "if",
    "in",
    "is",
    "let",
    "meta",
    "not",
    "null",
    "or",
    "otherwise",
    "section",
    "shared",
    "then",
    "true",
    "try",
    "type",
];
const FUNCTIONS: [&str; 15] = [
    "Binary.FromText",
    "Binary.Decompress",
    "Json.Document",
    "Table.FromColumns",
    "Table.FromRecords",
    "Table.FromRows",
    "Table.TransformColumnTypes",
    "Table.Combine",
    "Table.ColumnNames",
    "Table.SelectColumns",
    "Table.RemoveColumns",
    "Table.ReorderColumns",
    "Table.RenameColumns",
    "Table.FillDown",
    "Table.FillUp",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    Unsupported,
    Invalid,
    Budget,
}

impl DecodeError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Invalid => "invalid",
            Self::Budget => "budget",
        }
    }
}

type Result<T> = std::result::Result<T, DecodeError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    Any,
    Int64,
    Text,
    Logical,
}

impl ColumnType {
    pub fn code(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Int64 => "int64",
            Self::Text => "text",
            Self::Logical => "logical",
        }
    }

    fn accepts(self, value: &Value) -> bool {
        matches!(
            (self, value),
            (_, Value::Null)
                | (Self::Int64, Value::Number(_))
                | (Self::Text, Value::Text(_))
                | (Self::Logical, Value::Logical(_))
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Constant {
    Base64,
    GZip,
    Deflate,
    UseNull,
    ErrorOnMissing,
}

#[derive(Debug, Clone, Copy)]
struct ScalarType {
    kind: ColumnType,
    nullable: bool,
}

#[derive(Debug, Clone)]
enum TypeDescriptor {
    Scalar(ScalarType),
    Table(Rc<[(Rc<str>, ScalarType)]>),
}

fn scalar_type(kind: ColumnType, nullable: bool) -> Value {
    Value::Type(TypeDescriptor::Scalar(ScalarType { kind, nullable }))
}

#[derive(Debug, Clone)]
enum Value {
    Null,
    Logical(bool),
    Number(i64),
    Text(Rc<str>),
    List(Rc<[Value]>),
    Record(Rc<[(Rc<str>, Value)]>),
    Binary(Rc<[u8]>),
    Table(Rc<Table>),
    Constant(Constant),
    Type(TypeDescriptor),
}

#[derive(Debug)]
pub struct Table {
    columns: Vec<Rc<str>>,
    types: Vec<ColumnType>,
    rows: Rc<[Box<[Value]>]>,
}

impl Table {
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

#[derive(Default)]
struct Budget {
    work: usize,
    bytes: usize,
    decompressed: usize,
    rows: usize,
}

impl Budget {
    fn work(&mut self, amount: usize) -> Result<()> {
        self.work = self
            .work
            .checked_add(amount)
            .filter(|total| *total <= MAX_WORK)
            .ok_or(DecodeError::Budget)?;
        Ok(())
    }

    fn bytes(&mut self, amount: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(amount)
            .filter(|total| *total <= MAX_MATERIALIZED_BYTES)
            .ok_or(DecodeError::Budget)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Keyword(&'static str),
    Ident(Rc<str>),
    QuotedIdent(Rc<str>),
    Intrinsic(Rc<str>),
    Text(Rc<str>),
    Number(i64),
    Punct(char),
}

fn is_line_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

struct Lexer<'s> {
    source: &'s str,
    position: usize,
}

impl Lexer<'_> {
    fn peek(&self) -> Option<char> {
        self.source[self.position..].chars().next()
    }

    fn peek_second(&self) -> Option<char> {
        self.source[self.position..].chars().nth(1)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.position += c.len_utf8();
        Some(c)
    }

    fn quoted(&mut self) -> Result<Rc<str>> {
        let mut value = String::new();
        loop {
            match self.bump().ok_or(DecodeError::Invalid)? {
                '"' if self.peek() == Some('"') => {
                    self.bump();
                    value.push('"');
                }
                '"' => break,
                '#' if self.peek() == Some('(') => return Err(DecodeError::Unsupported),
                c if is_line_break(c) => return Err(DecodeError::Unsupported),
                c => value.push(c),
            }
        }
        Ok(Rc::from(value))
    }

    fn number(&mut self, negative: bool) -> Result<i64> {
        let start = self.position;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
        }
        if self
            .peek()
            .is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '_')
        {
            return Err(DecodeError::Unsupported);
        }
        let magnitude: u64 = self.source[start..self.position]
            .parse()
            .map_err(|_| DecodeError::Unsupported)?;
        if magnitude > MAX_EXACT_INTEGER {
            return Err(DecodeError::Unsupported);
        }
        let value = magnitude as i64;
        Ok(if negative { -value } else { value })
    }

    fn identifier(&mut self) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            let dotted = c == '.' && self.peek_second().is_some_and(is_ident_start);
            if !(c.is_alphanumeric() || c == '_' || dotted) {
                break;
            }
            name.push(c);
            self.bump();
        }
        name
    }

    fn skip_comment(&mut self) -> Result<bool> {
        match (self.peek(), self.peek_second()) {
            (Some('/'), Some('/')) => {
                while self.peek().is_some_and(|c| !is_line_break(c)) {
                    self.bump();
                }
                Ok(true)
            }
            (Some('/'), Some('*')) => {
                self.bump();
                self.bump();
                loop {
                    match self.bump().ok_or(DecodeError::Invalid)? {
                        '*' if self.peek() == Some('/') => {
                            self.bump();
                            return Ok(true);
                        }
                        _ => continue,
                    }
                }
            }
            _ => Ok(false),
        }
    }
}

fn tokens(source: &str, budget: &mut Budget) -> Result<Vec<Token>> {
    budget.bytes(source.len())?;
    let mut lexer = Lexer {
        source,
        position: 0,
    };
    let mut output = Vec::new();
    loop {
        while lexer.peek().is_some_and(char::is_whitespace) {
            lexer.bump();
        }
        if lexer.skip_comment()? {
            continue;
        }
        let Some(c) = lexer.peek() else { break };
        budget.work(1)?;
        budget.bytes(std::mem::size_of::<Token>())?;
        let token = if c == '"' {
            lexer.bump();
            Token::Text(lexer.quoted()?)
        } else if c == '#' && lexer.peek_second() == Some('"') {
            lexer.bump();
            lexer.bump();
            Token::QuotedIdent(lexer.quoted()?)
        } else if c == '#' && lexer.peek_second().is_some_and(char::is_alphabetic) {
            lexer.bump();
            Token::Intrinsic(Rc::from(lexer.identifier()))
        } else if c.is_ascii_digit() {
            Token::Number(lexer.number(false)?)
        } else if c == '-'
            && lexer
                .peek_second()
                .is_some_and(|next| next.is_ascii_digit())
        {
            lexer.bump();
            Token::Number(lexer.number(true)?)
        } else if is_ident_start(c) {
            let name = lexer.identifier();
            match KEYWORDS.iter().copied().find(|keyword| *keyword == name) {
                Some(keyword) => Token::Keyword(keyword),
                None => Token::Ident(Rc::from(name)),
            }
        } else if "{}[](),=".contains(c) {
            lexer.bump();
            Token::Punct(c)
        } else {
            return Err(DecodeError::Unsupported);
        };
        output.push(token);
    }
    Ok(output)
}

fn library_constant(name: &str) -> Option<Value> {
    Some(match name {
        "BinaryEncoding.Base64" => Value::Constant(Constant::Base64),
        "Compression.GZip" => Value::Constant(Constant::GZip),
        "Compression.Deflate" => Value::Constant(Constant::Deflate),
        "MissingField.UseNull" => Value::Constant(Constant::UseNull),
        "MissingField.Error" => Value::Constant(Constant::ErrorOnMissing),
        "Int64.Type" => scalar_type(ColumnType::Int64, false),
        "Text.Type" => scalar_type(ColumnType::Text, false),
        "Logical.Type" => scalar_type(ColumnType::Logical, false),
        _ => return None,
    })
}

struct Binding {
    value: Value,
    used: bool,
}

struct Evaluator {
    tokens: Vec<Token>,
    position: usize,
    scope: HashMap<Rc<str>, Binding>,
    budget: Budget,
}

impl Evaluator {
    fn take(&mut self) -> Result<Token> {
        let token = self
            .tokens
            .get(self.position)
            .cloned()
            .ok_or(DecodeError::Invalid)?;
        self.position += 1;
        Ok(token)
    }

    fn consume(&mut self, wanted: &Token) -> bool {
        if self.tokens.get(self.position) == Some(wanted) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, wanted: &Token) -> Result<()> {
        if self.consume(wanted) {
            Ok(())
        } else {
            Err(DecodeError::Invalid)
        }
    }

    fn sequence(&mut self, close: char, depth: usize) -> Result<Vec<Value>> {
        let mut values = Vec::new();
        if self.consume(&Token::Punct(close)) {
            return Ok(values);
        }
        loop {
            self.budget.bytes(std::mem::size_of::<Value>())?;
            values.push(self.expression(depth + 1)?);
            if self.consume(&Token::Punct(close)) {
                return Ok(values);
            }
            self.expect(&Token::Punct(','))?;
        }
    }

    fn document(&mut self) -> Result<Value> {
        let result = if self.consume(&Token::Keyword("let")) {
            self.let_expression(0, false)?
        } else {
            self.expression(0)?
        };
        if self.position != self.tokens.len() {
            return Err(DecodeError::Unsupported);
        }
        Ok(result)
    }

    fn let_expression(&mut self, depth: usize, types_only: bool) -> Result<Value> {
        let mut names = Vec::new();
        loop {
            let name = match self.take()? {
                Token::Ident(name) | Token::QuotedIdent(name) => name,
                _ => return Err(DecodeError::Invalid),
            };
            if FUNCTIONS.contains(&&*name) || library_constant(&name).is_some() {
                return Err(DecodeError::Unsupported);
            }
            if self.scope.contains_key(&name) {
                return Err(DecodeError::Invalid);
            }
            self.expect(&Token::Punct('='))?;
            let value = self.expression(depth + 1)?;
            if types_only && !matches!(value, Value::Type(TypeDescriptor::Scalar(_))) {
                return Err(DecodeError::Unsupported);
            }
            self.budget.bytes(std::mem::size_of::<Binding>())?;
            names.push(name.clone());
            self.scope.insert(name, Binding { value, used: false });
            if !self.consume(&Token::Punct(',')) {
                break;
            }
        }
        self.expect(&Token::Keyword("in"))?;
        let result = self.expression(depth + 1)?;
        for name in names {
            if !self.scope.remove(&name).ok_or(DecodeError::Invalid)?.used {
                return Err(DecodeError::Unsupported);
            }
        }
        if types_only && !matches!(result, Value::Type(TypeDescriptor::Table(_))) {
            return Err(DecodeError::Unsupported);
        }
        Ok(result)
    }

    fn primary_type(&mut self, depth: usize, allow_value: bool) -> Result<Value> {
        if depth > MAX_DEPTH {
            return Err(DecodeError::Budget);
        }
        match self.take()? {
            Token::Ident(name) if &*name == "nullable" => {
                let Value::Type(TypeDescriptor::Scalar(mut scalar)) =
                    self.primary_type(depth + 1, allow_value)?
                else {
                    return Err(DecodeError::Unsupported);
                };
                scalar.nullable = true;
                Ok(Value::Type(TypeDescriptor::Scalar(scalar)))
            }
            Token::Ident(name) if &*name == "text" => Ok(scalar_type(ColumnType::Text, false)),
            Token::Ident(name) if &*name == "logical" => {
                Ok(scalar_type(ColumnType::Logical, false))
            }
            Token::Ident(name) if &*name == "table" => {
                self.expect(&Token::Punct('['))?;
                let mut fields = Vec::new();
                let mut seen = HashSet::new();
                if !self.consume(&Token::Punct(']')) {
                    loop {
                        if fields.len() >= MAX_COLUMNS {
                            return Err(DecodeError::Budget);
                        }
                        let name = match self.take()? {
                            Token::Ident(name) | Token::QuotedIdent(name) => name,
                            _ => return Err(DecodeError::Unsupported),
                        };
                        if name.is_empty() || !seen.insert(name.clone()) {
                            return Err(DecodeError::Invalid);
                        }
                        self.expect(&Token::Punct('='))?;
                        let Value::Type(TypeDescriptor::Scalar(scalar)) =
                            self.primary_type(depth + 1, true)?
                        else {
                            return Err(DecodeError::Unsupported);
                        };
                        self.budget.work(1)?;
                        self.budget
                            .bytes(std::mem::size_of::<(Rc<str>, ScalarType)>())?;
                        fields.push((name, scalar));
                        if self.consume(&Token::Punct(']')) {
                            break;
                        }
                        self.expect(&Token::Punct(','))?;
                    }
                }
                Ok(Value::Type(TypeDescriptor::Table(Rc::from(fields))))
            }
            Token::Ident(name) | Token::QuotedIdent(name) if allow_value => {
                let value = if let Some(binding) = self.scope.get_mut(&name) {
                    binding.used = true;
                    binding.value.clone()
                } else {
                    library_constant(&name).ok_or(DecodeError::Unsupported)?
                };
                match value {
                    Value::Type(TypeDescriptor::Scalar(_)) => Ok(value),
                    _ => Err(DecodeError::Unsupported),
                }
            }
            _ => Err(DecodeError::Unsupported),
        }
    }

    fn expression(&mut self, depth: usize) -> Result<Value> {
        if depth > MAX_DEPTH {
            return Err(DecodeError::Budget);
        }
        let value = match self.take()? {
            Token::Text(text) => Ok(Value::Text(text)),
            Token::Number(value) => Ok(Value::Number(value)),
            Token::Keyword("null") => Ok(Value::Null),
            Token::Keyword("true") => Ok(Value::Logical(true)),
            Token::Keyword("false") => Ok(Value::Logical(false)),
            Token::Keyword("type") => self.primary_type(depth + 1, false),
            Token::Keyword("let") => self.let_expression(depth + 1, true),
            Token::Punct('(') => {
                let value = self.expression(depth + 1)?;
                self.expect(&Token::Punct(')'))?;
                Ok(value)
            }
            Token::Punct('{') => Ok(Value::List(Rc::from(self.sequence('}', depth)?))),
            Token::Intrinsic(name) if &*name == "table" => {
                self.expect(&Token::Punct('('))?;
                let args = self.sequence(')', depth)?;
                match args.as_slice() {
                    [columns, Value::List(rows)] => self.rows_table(rows, columns),
                    _ => Err(DecodeError::Unsupported),
                }
            }
            Token::Ident(name) | Token::QuotedIdent(name) => {
                if self.consume(&Token::Punct('(')) {
                    if self.scope.contains_key(&name) || !FUNCTIONS.contains(&&*name) {
                        return Err(DecodeError::Unsupported);
                    }
                    let args = self.sequence(')', depth)?;
                    self.call(&name, &args)
                } else if let Some(binding) = self.scope.get_mut(&name) {
                    binding.used = true;
                    Ok(binding.value.clone())
                } else {
                    library_constant(&name).ok_or(DecodeError::Unsupported)
                }
            }
            Token::Keyword(_) | Token::Intrinsic(_) => Err(DecodeError::Unsupported),
            Token::Punct(_) => Err(DecodeError::Invalid),
        }?;
        if self.consume(&Token::Keyword("meta")) {
            if !matches!(
                value,
                Value::Type(TypeDescriptor::Scalar(ScalarType {
                    kind: ColumnType::Text,
                    ..
                }))
            ) {
                return Err(DecodeError::Unsupported);
            }
            self.expect(&Token::Punct('['))?;
            if !self.consume(&Token::Ident(Rc::from("Serialized.Text")))
                && !self.consume(&Token::QuotedIdent(Rc::from("Serialized.Text")))
            {
                return Err(DecodeError::Unsupported);
            }
            self.expect(&Token::Punct('='))?;
            if !self.consume(&Token::Keyword("true")) || !self.consume(&Token::Punct(']')) {
                return Err(DecodeError::Unsupported);
            }
        }
        Ok(value)
    }

    fn call(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        match (name, args) {
            ("Binary.FromText", [Value::Text(text)])
            | ("Binary.FromText", [Value::Text(text), Value::Constant(Constant::Base64)]) => {
                self.budget
                    .bytes(base64::decoded_len_estimate(text.len()))?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(text.as_bytes())
                    .map_err(|_| DecodeError::Invalid)?;
                Ok(Value::Binary(Rc::from(bytes)))
            }
            ("Binary.Decompress", [Value::Binary(bytes), Value::Constant(compression)])
                if matches!(compression, Constant::GZip | Constant::Deflate) =>
            {
                self.decompress(bytes, *compression)
            }
            ("Json.Document", [Value::Binary(bytes)]) => self.json(bytes),
            ("Json.Document", [Value::Text(text)]) => self.json(text.as_bytes()),
            ("Table.FromRecords", [Value::List(records), columns]) => {
                self.records_table(records, columns, Constant::ErrorOnMissing)
            }
            ("Table.FromRecords", [Value::List(records), columns, Value::Constant(missing)])
                if matches!(missing, Constant::UseNull | Constant::ErrorOnMissing) =>
            {
                self.records_table(records, columns, *missing)
            }
            ("Table.FromRows", [Value::List(rows), columns]) => self.rows_table(rows, columns),
            ("Table.ColumnNames", [Value::Table(table)]) => {
                self.reserve_schema(table.columns.len())?;
                Ok(Value::List(
                    table.columns.iter().cloned().map(Value::Text).collect(),
                ))
            }
            ("Table.Combine", [Value::List(tables)]) => self.combine(tables, None),
            ("Table.Combine", [Value::List(tables), columns]) => {
                let names = self.column_names(columns)?;
                self.combine(tables, Some(names))
            }
            ("Table.RenameColumns", [Value::Table(table), Value::List(pairs)]) => {
                self.rename(table, pairs)
            }
            (
                "Table.SelectColumns"
                | "Table.RemoveColumns"
                | "Table.ReorderColumns"
                | "Table.FillUp"
                | "Table.FillDown",
                [Value::Table(table), columns],
            ) => {
                let names = match columns {
                    Value::Text(column)
                        if matches!(name, "Table.SelectColumns" | "Table.RemoveColumns") =>
                    {
                        vec![column.clone()]
                    }
                    _ => self.column_names(columns)?,
                };
                self.columns_operation(name, table, &names)
            }
            ("Table.FromColumns", [Value::List(lists), columns]) => {
                self.columns_table(lists, columns)
            }
            ("Table.TransformColumnTypes", [Value::Table(table), Value::List(transforms)]) => {
                self.transform_types(table, transforms)
            }
            (
                "Table.TransformColumnTypes",
                [
                    Value::Table(table),
                    Value::List(transforms),
                    Value::Text(culture),
                ],
            ) if &**culture == "en-US" => self.transform_types(table, transforms),
            _ => Err(DecodeError::Unsupported),
        }
    }

    fn decompressed_chunk(&mut self, output: &mut Vec<u8>, chunk: &[u8]) -> Result<()> {
        self.budget.decompressed = self
            .budget
            .decompressed
            .checked_add(chunk.len())
            .filter(|total| *total <= MAX_DECOMPRESSED_BYTES)
            .ok_or(DecodeError::Budget)?;
        self.budget.bytes(chunk.len())?;
        output.extend_from_slice(chunk);
        Ok(())
    }

    fn decompress(&mut self, compressed: &[u8], compression: Constant) -> Result<Value> {
        let mut output = Vec::new();
        let mut chunk = [0; 8192];
        if compression == Constant::GZip {
            let mut decoder = GzDecoder::new(compressed);
            loop {
                let count = decoder.read(&mut chunk).map_err(|_| DecodeError::Invalid)?;
                self.decompressed_chunk(&mut output, &chunk[..count])?;
                if count == 0 {
                    break;
                }
            }
            if !decoder.get_ref().is_empty() {
                return Err(DecodeError::Unsupported);
            }
        } else {
            let mut decoder = Decompress::new(false);
            loop {
                let consumed = decoder.total_in();
                let produced = decoder.total_out();
                let status = decoder
                    .decompress(
                        &compressed[consumed as usize..],
                        &mut chunk,
                        FlushDecompress::None,
                    )
                    .map_err(|_| DecodeError::Invalid)?;
                let count = (decoder.total_out() - produced) as usize;
                self.decompressed_chunk(&mut output, &chunk[..count])?;
                if status == Status::StreamEnd {
                    if decoder.total_in() != compressed.len() as u64 {
                        return Err(DecodeError::Unsupported);
                    }
                    break;
                }
                if consumed == decoder.total_in() && count == 0 {
                    return Err(DecodeError::Invalid);
                }
            }
        }
        Ok(Value::Binary(Rc::from(output)))
    }

    fn json(&mut self, bytes: &[u8]) -> Result<Value> {
        let mut context = JsonContext {
            budget: &mut self.budget,
            failure: None,
        };
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        let parsed = JsonSeed {
            context: &mut context,
            depth: 0,
        }
        .deserialize(&mut deserializer);
        let value = match parsed {
            Ok(value) => value,
            Err(_) => return Err(context.failure.unwrap_or(DecodeError::Invalid)),
        };
        deserializer.end().map_err(|_| DecodeError::Invalid)?;
        Ok(value)
    }

    fn reserve_cells(&mut self, rows: usize, columns: usize) -> Result<()> {
        self.budget.rows = self
            .budget
            .rows
            .checked_add(rows)
            .filter(|total| *total <= MAX_ROWS)
            .ok_or(DecodeError::Budget)?;
        let cells = rows.checked_mul(columns).ok_or(DecodeError::Budget)?;
        self.budget.work(cells)?;
        self.budget.bytes(
            cells
                .checked_mul(std::mem::size_of::<Value>())
                .and_then(|bytes| {
                    bytes.checked_add(rows.checked_mul(std::mem::size_of::<Box<[Value]>>())?)
                })
                .ok_or(DecodeError::Budget)?,
        )
    }

    fn reserve_schema(&mut self, columns: usize) -> Result<()> {
        if columns > MAX_COLUMNS {
            return Err(DecodeError::Budget);
        }
        self.budget.work(columns)?;
        self.budget
            .bytes(columns * (std::mem::size_of::<Rc<str>>() + std::mem::size_of::<ScalarType>()))
    }

    fn reserve_name(&mut self, name: &str) -> Result<()> {
        self.budget.work(name.len())?;
        self.budget.bytes(name.len())
    }

    fn column_names(&mut self, value: &Value) -> Result<Vec<Rc<str>>> {
        let Value::List(values) = value else {
            return Err(DecodeError::Unsupported);
        };
        self.reserve_schema(values.len())?;
        let mut seen = HashSet::new();
        values
            .iter()
            .map(|item| {
                let Value::Text(name) = item else {
                    return Err(DecodeError::Unsupported);
                };
                self.reserve_name(name)?;
                if name.is_empty() {
                    return Err(DecodeError::Unsupported);
                }
                if !seen.insert(name.clone()) {
                    return Err(DecodeError::Invalid);
                }
                Ok(name.clone())
            })
            .collect()
    }

    fn cell(&mut self, value: &Value) -> Result<Value> {
        match value {
            Value::Text(text) => {
                self.budget.bytes(text.len())?;
                Ok(value.clone())
            }
            Value::Null | Value::Logical(_) | Value::Number(_) => Ok(value.clone()),
            _ => Err(DecodeError::Unsupported),
        }
    }

    fn rows_table(&mut self, rows: &[Value], columns: &Value) -> Result<Value> {
        let (columns, types) = match columns {
            Value::Type(TypeDescriptor::Table(fields)) => {
                self.reserve_schema(fields.len())?;
                for (name, _) in fields.iter() {
                    self.reserve_name(name)?;
                }
                (
                    fields.iter().map(|(name, _)| name.clone()).collect(),
                    fields.iter().map(|(_, scalar)| *scalar).collect::<Vec<_>>(),
                )
            }
            _ => (self.column_names(columns)?, Vec::new()),
        };
        self.reserve_cells(rows.len(), columns.len())?;
        let mut output = Vec::with_capacity(rows.len());
        for row in rows {
            let Value::List(items) = row else {
                return Err(DecodeError::Invalid);
            };
            if items.len() != columns.len() {
                return Err(DecodeError::Invalid);
            }
            for (value, scalar) in items.iter().zip(&types) {
                if !scalar.kind.accepts(value) || (matches!(value, Value::Null) && !scalar.nullable)
                {
                    return Err(DecodeError::Unsupported);
                }
            }
            output.push(
                items
                    .iter()
                    .map(|item| self.cell(item))
                    .collect::<Result<Box<[Value]>>>()?,
            );
        }
        let table = Table {
            types: if types.is_empty() {
                vec![ColumnType::Any; columns.len()]
            } else {
                types.iter().map(|scalar| scalar.kind).collect()
            },
            columns,
            rows: Rc::from(output),
        };
        Ok(Value::Table(Rc::new(table)))
    }

    fn columns_table(&mut self, lists: &[Value], columns: &Value) -> Result<Value> {
        let columns = self.column_names(columns)?;
        let lists = lists
            .iter()
            .map(|list| match list {
                Value::List(items) => Ok(&**items),
                _ => Err(DecodeError::Invalid),
            })
            .collect::<Result<Vec<_>>>()?;
        let count = lists.first().map_or(0, |items| items.len());
        if lists.len() != columns.len() || lists.iter().any(|items| items.len() != count) {
            return Err(DecodeError::Unsupported);
        }
        self.reserve_cells(count, columns.len())?;
        let rows = (0..count)
            .map(|row| lists.iter().map(|items| self.cell(&items[row])).collect())
            .collect::<Result<Vec<Box<[Value]>>>>()?;
        Ok(new_table(columns, rows))
    }

    fn records_table(
        &mut self,
        records: &[Value],
        columns: &Value,
        missing: Constant,
    ) -> Result<Value> {
        let columns = self.column_names(columns)?;
        self.reserve_cells(records.len(), columns.len())?;
        let index: HashMap<&str, usize> = columns
            .iter()
            .enumerate()
            .map(|(position, name)| (&**name, position))
            .collect();
        let mut output = Vec::with_capacity(records.len());
        for record in records {
            let Value::Record(fields) = record else {
                return Err(DecodeError::Invalid);
            };
            let mut row: Vec<Option<Value>> = vec![None; columns.len()];
            for (name, value) in fields.iter() {
                let position = *index.get(&**name).ok_or(DecodeError::Unsupported)?;
                row[position] = Some(self.cell(value)?);
            }
            let row = row
                .into_iter()
                .map(|value| match (value, missing) {
                    (Some(value), _) => Ok(value),
                    (None, Constant::UseNull) => Ok(Value::Null),
                    (None, _) => Err(DecodeError::Invalid),
                })
                .collect::<Result<Box<[Value]>>>()?;
            output.push(row);
        }
        Ok(new_table(columns, output))
    }

    fn combine(&mut self, tables: &[Value], requested: Option<Vec<Rc<str>>>) -> Result<Value> {
        let project = requested.is_some();
        let mut columns = requested.unwrap_or_default();
        let mut positions: HashMap<_, _> = columns
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        let mut types = vec![None; columns.len()];
        let mut count = 0usize;
        for input in tables {
            let Value::Table(table) = input else {
                return Err(DecodeError::Invalid);
            };
            count = count
                .checked_add(table.rows.len())
                .ok_or(DecodeError::Budget)?;
            for (name, kind) in table.columns.iter().zip(&table.types) {
                self.budget.work(name.len())?;
                let index = if let Some(&index) = positions.get(name) {
                    index
                } else if project {
                    continue;
                } else {
                    if columns.len() >= MAX_COLUMNS {
                        return Err(DecodeError::Budget);
                    }
                    let index = columns.len();
                    positions.insert(name.clone(), index);
                    columns.push(name.clone());
                    types.push(None);
                    index
                };
                types[index] = Some(match types[index] {
                    Some(previous) if previous != *kind => ColumnType::Any,
                    _ => *kind,
                });
            }
        }
        self.reserve_schema(columns.len())?;
        self.reserve_cells(count, columns.len())?;
        let mut rows = Vec::with_capacity(count);
        for input in tables {
            let Value::Table(table) = input else {
                return Err(DecodeError::Invalid);
            };
            let mapping: Vec<_> = table
                .columns
                .iter()
                .enumerate()
                .filter_map(|(i, n)| Some((i, *positions.get(n)?)))
                .collect();
            for row in table.rows.iter() {
                let mut out = vec![Value::Null; columns.len()];
                for &(from, to) in &mapping {
                    out[to] = self.cell(&row[from])?;
                }
                rows.push(out.into_boxed_slice());
            }
        }
        let types = types
            .into_iter()
            .map(|t| t.unwrap_or(ColumnType::Any))
            .collect();
        Ok(Value::Table(Rc::new(Table {
            columns,
            types,
            rows: rows.into(),
        })))
    }

    fn rename(&mut self, table: &Table, pairs: &[Value]) -> Result<Value> {
        self.reserve_schema(table.columns.len())?;
        let mut columns = table.columns.clone();
        let mut positions: HashMap<_, _> = columns
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        let mut rename = |pair: &[Value]| {
            let [Value::Text(old), Value::Text(new)] = pair else {
                return Err(DecodeError::Invalid);
            };
            self.budget.work(old.len())?;
            self.reserve_name(new)?;
            let index = positions.remove(old).ok_or(DecodeError::Invalid)?;
            if new.is_empty() || positions.insert(new.clone(), index).is_some() {
                return Err(DecodeError::Invalid);
            }
            columns[index] = new.clone();
            Ok(())
        };
        if matches!(pairs.first(), Some(Value::Text(_))) {
            rename(pairs)?;
        } else {
            for pair in pairs {
                let Value::List(pair) = pair else {
                    return Err(DecodeError::Invalid);
                };
                rename(pair)?;
            }
        }
        Ok(Value::Table(Rc::new(Table {
            columns,
            types: table.types.clone(),
            rows: table.rows.clone(),
        })))
    }

    fn columns_operation(&mut self, op: &str, table: &Table, names: &[Rc<str>]) -> Result<Value> {
        for column in &table.columns {
            self.budget.work(column.len())?;
        }
        let positions: HashMap<_, _> = table
            .columns
            .iter()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        let chosen = names
            .iter()
            .map(|n| positions.get(n).copied().ok_or(DecodeError::Invalid))
            .collect::<Result<Vec<_>>>()?;
        let selected: HashSet<_> = chosen.iter().copied().collect();
        let mut order: Vec<_> = (0..table.columns.len()).collect();
        match op {
            "Table.SelectColumns" => order = chosen,
            "Table.RemoveColumns" => order.retain(|i| !selected.contains(i)),
            "Table.ReorderColumns" => {
                let mut slots = chosen.clone();
                slots.sort_unstable();
                for (slot, index) in slots.into_iter().zip(chosen) {
                    order[slot] = index;
                }
            }
            "Table.FillUp" | "Table.FillDown" => {}
            _ => return Err(DecodeError::Unsupported),
        }
        self.reserve_schema(order.len())?;
        self.reserve_cells(table.rows.len(), order.len())?;
        let columns = order.iter().map(|&i| table.columns[i].clone()).collect();
        let types = order.iter().map(|&i| table.types[i]).collect();
        let mut rows = Vec::with_capacity(table.rows.len());
        let mut last = vec![Value::Null; order.len()];
        let up = op == "Table.FillUp";
        for r in 0..table.rows.len() {
            let row = &table.rows[if up { table.rows.len() - 1 - r } else { r }];
            let mut out = Vec::with_capacity(order.len());
            for &i in &order {
                let cell = if (up || op == "Table.FillDown") && selected.contains(&i) {
                    if !matches!(row[i], Value::Null) {
                        last[i] = row[i].clone();
                    }
                    &last[i]
                } else {
                    &row[i]
                };
                out.push(self.cell(cell)?);
            }
            rows.push(out.into_boxed_slice());
        }
        if up {
            rows.reverse();
        }
        Ok(Value::Table(Rc::new(Table {
            columns,
            types,
            rows: rows.into(),
        })))
    }

    fn transform_types(&mut self, table: &Table, transforms: &[Value]) -> Result<Value> {
        self.reserve_schema(table.columns.len())?;
        for name in &table.columns {
            self.reserve_name(name)?;
        }
        let mut types = table.types.clone();
        let mut seen = HashSet::new();
        let mut conversions = Vec::new();
        for transform in transforms {
            let Value::List(pair) = transform else {
                return Err(DecodeError::Unsupported);
            };
            let [
                Value::Text(name),
                Value::Type(TypeDescriptor::Scalar(scalar)),
            ] = &**pair
            else {
                return Err(DecodeError::Unsupported);
            };
            self.budget.work(name.len())?;
            if !seen.insert(name.clone()) {
                return Err(DecodeError::Unsupported);
            }
            let position = table
                .columns
                .iter()
                .position(|column| column == name)
                .ok_or(DecodeError::Invalid)?;
            self.budget.work(table.rows.len())?;
            let mut convert = false;
            for row in table.rows.iter() {
                match (&row[position], scalar.kind) {
                    (Value::Text(text), ColumnType::Int64) => {
                        self.budget.work(text.len())?;
                        exact_integer_text(text)?;
                        convert = true;
                    }
                    (value, kind) if kind.accepts(value) => continue,
                    _ => return Err(DecodeError::Unsupported),
                }
            }
            if convert {
                conversions.push(position);
            }
            types[position] = scalar.kind;
        }
        let rows = if conversions.is_empty() {
            table.rows.clone()
        } else {
            self.reserve_cells(table.rows.len(), table.columns.len())?;
            let mut rows = Vec::with_capacity(table.rows.len());
            for row in table.rows.iter() {
                let mut row = row
                    .iter()
                    .map(|value| self.cell(value))
                    .collect::<Result<Box<[Value]>>>()?;
                for &position in &conversions {
                    if let Value::Text(text) = &row[position] {
                        self.budget.work(text.len())?;
                        row[position] = Value::Number(exact_integer_text(text)?);
                    }
                }
                rows.push(row);
            }
            Rc::from(rows)
        };
        Ok(Value::Table(Rc::new(Table {
            columns: table.columns.clone(),
            types,
            rows,
        })))
    }
}

fn exact_integer_text(text: &str) -> Result<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty()
        || digits.len() > 16
        || (digits.starts_with('0') && digits.len() != 1)
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || text == "-0"
    {
        return Err(DecodeError::Unsupported);
    }
    let value: i64 = text.parse().map_err(|_| DecodeError::Unsupported)?;
    if value.unsigned_abs() > MAX_EXACT_INTEGER {
        return Err(DecodeError::Unsupported);
    }
    Ok(value)
}

fn new_table(columns: Vec<Rc<str>>, rows: Vec<Box<[Value]>>) -> Value {
    Value::Table(Rc::new(Table {
        types: vec![ColumnType::Any; columns.len()],
        columns,
        rows: Rc::from(rows),
    }))
}

struct JsonContext<'b> {
    budget: &'b mut Budget,
    failure: Option<DecodeError>,
}

struct JsonSeed<'c, 'b> {
    context: &'c mut JsonContext<'b>,
    depth: usize,
}

impl JsonSeed<'_, '_> {
    fn reject<E: de::Error>(&mut self, kind: DecodeError) -> E {
        self.context.failure = Some(kind);
        E::custom(kind.code())
    }

    fn charge<E: de::Error>(&mut self, bytes: usize) -> std::result::Result<(), E> {
        if self.depth > MAX_DEPTH {
            return Err(self.reject(DecodeError::Budget));
        }
        let charged = self.context.budget.work(1).and_then(|()| {
            self.context
                .budget
                .bytes(bytes + std::mem::size_of::<Value>())
        });
        charged.map_err(|kind| self.reject(kind))
    }

    fn integer<E: de::Error>(
        &mut self,
        magnitude: u64,
        negative: bool,
    ) -> std::result::Result<Value, E> {
        self.charge(0)?;
        if magnitude > MAX_EXACT_INTEGER || (negative && magnitude == 0) {
            return Err(self.reject(DecodeError::Unsupported));
        }
        let value = magnitude as i64;
        Ok(Value::Number(if negative { -value } else { value }))
    }
}

impl<'de> DeserializeSeed<'de> for JsonSeed<'_, '_> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for JsonSeed<'_, '_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(mut self) -> std::result::Result<Value, E> {
        self.charge(0)?;
        Ok(Value::Null)
    }

    fn visit_bool<E: de::Error>(mut self, value: bool) -> std::result::Result<Value, E> {
        self.charge(0)?;
        Ok(Value::Logical(value))
    }

    fn visit_i64<E: de::Error>(mut self, value: i64) -> std::result::Result<Value, E> {
        self.integer(value.unsigned_abs(), value < 0)
    }

    fn visit_u64<E: de::Error>(mut self, value: u64) -> std::result::Result<Value, E> {
        self.integer(value, false)
    }

    fn visit_f64<E: de::Error>(mut self, _value: f64) -> std::result::Result<Value, E> {
        Err(self.reject(DecodeError::Unsupported))
    }

    fn visit_str<E: de::Error>(mut self, value: &str) -> std::result::Result<Value, E> {
        self.charge(value.len())?;
        Ok(Value::Text(Rc::from(value)))
    }

    fn visit_seq<A: SeqAccess<'de>>(
        mut self,
        mut sequence: A,
    ) -> std::result::Result<Value, A::Error> {
        self.charge(0)?;
        let depth = self.depth + 1;
        let mut items = Vec::new();
        while let Some(item) = sequence.next_element_seed(JsonSeed {
            context: &mut *self.context,
            depth,
        })? {
            items.push(item);
        }
        Ok(Value::List(Rc::from(items)))
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> std::result::Result<Value, A::Error> {
        self.charge(0)?;
        let depth = self.depth + 1;
        let mut fields: Vec<(Rc<str>, Value)> = Vec::new();
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            self.charge(key.len())?;
            let key: Rc<str> = Rc::from(key);
            if !seen.insert(key.clone()) {
                return Err(self.reject(DecodeError::Unsupported));
            }
            let value = map.next_value_seed(JsonSeed {
                context: &mut *self.context,
                depth,
            })?;
            fields.push((key, value));
        }
        Ok(Value::Record(Rc::from(fields)))
    }
}

pub fn decode(expression: &str) -> Result<Table> {
    if expression.len() > MAX_EXPRESSION_BYTES {
        return Err(DecodeError::Budget);
    }
    let mut budget = Budget::default();
    let tokens = tokens(expression, &mut budget)?;
    let mut evaluator = Evaluator {
        tokens,
        position: 0,
        scope: HashMap::new(),
        budget,
    };
    match evaluator.document()? {
        Value::Table(table) => Ok(Rc::try_unwrap(table).unwrap_or_else(|shared| Table {
            columns: shared.columns.clone(),
            types: shared.types.clone(),
            rows: shared.rows.clone(),
        })),
        _ => Err(DecodeError::Unsupported),
    }
}

struct CappedWriter {
    buffer: Vec<u8>,
    cap: usize,
}

impl Write for CappedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buffer.len().saturating_add(data.len()) > self.cap {
            return Err(io::Error::other("output cap"));
        }
        self.buffer.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_text(writer: &mut CappedWriter, text: &str) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, text).map_err(io::Error::other)
}

fn write_table(writer: &mut CappedWriter, table: &Table) -> io::Result<()> {
    write!(
        writer,
        "{{\"protocol\":\"{PROTOCOL}\",\"status\":\"ok\",\"table\":{{\"columns\":["
    )?;
    for (index, column) in table.columns.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",")?;
        }
        write_text(writer, column)?;
    }
    writer.write_all(b"],\"types\":[")?;
    for (index, kind) in table.types.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",")?;
        }
        write!(writer, "\"{}\"", kind.code())?;
    }
    writer.write_all(b"],\"rows\":[")?;
    for (row_index, row) in table.rows.iter().enumerate() {
        writer.write_all(if row_index > 0 { b",[" } else { b"[" })?;
        for (index, value) in row.iter().enumerate() {
            if index > 0 {
                writer.write_all(b",")?;
            }
            match value {
                Value::Null => writer.write_all(b"null")?,
                Value::Logical(flag) => write!(writer, "{flag}")?,
                Value::Number(number) => write!(writer, "{number}")?,
                Value::Text(text) => write_text(writer, text)?,
                _ => return Err(io::Error::other("non-scalar cell")),
            }
        }
        writer.write_all(b"]")?;
    }
    writer.write_all(b"]}}\n")
}

pub fn render(table: &Table, cap: usize) -> Result<Vec<u8>> {
    let mut writer = CappedWriter {
        buffer: Vec::new(),
        cap,
    };
    write_table(&mut writer, table).map_err(|_| DecodeError::Budget)?;
    Ok(writer.buffer)
}

pub fn render_status(error: DecodeError) -> Vec<u8> {
    format!(
        "{{\"protocol\":\"{PROTOCOL}\",\"status\":\"{}\"}}\n",
        error.code()
    )
    .into_bytes()
}

pub fn respond(input: &[u8]) -> Vec<u8> {
    if input.len() > MAX_EXPRESSION_BYTES {
        return render_status(DecodeError::Budget);
    }
    let Ok(expression) = std::str::from_utf8(input) else {
        return render_status(DecodeError::Invalid);
    };
    match decode(expression).and_then(|table| render(&table, MAX_OUTPUT_BYTES)) {
        Ok(output) => output,
        Err(error) => render_status(error),
    }
}
