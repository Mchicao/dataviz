use dataviz_dax_lowering::power_query_syntax::{self as parser, Kind};

use crate::model::PowerQueryError;

pub const PROTOCOL: &str = parser::PROTOCOL;
pub const MAX_SOURCE_BYTES: usize = 128 * 1024;
pub const MAX_NODES: usize = 12_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxKind {
    Binding,
    Call,
    Each,
    Field,
    Let,
    List,
    Name,
    Not,
    Number,
    Operation,
    Record,
    Select,
    Text,
    Type,
}

impl SyntaxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Binding => "binding",
            Self::Call => "call",
            Self::Each => "each",
            Self::Field => "field",
            Self::Let => "let",
            Self::List => "list",
            Self::Name => "name",
            Self::Not => "not",
            Self::Number => "number",
            Self::Operation => "operation",
            Self::Record => "record",
            Self::Select => "select",
            Self::Text => "text",
            Self::Type => "type",
        }
    }

    fn from_parser(kind: Kind) -> Self {
        match kind {
            Kind::Binding => Self::Binding,
            Kind::Call => Self::Call,
            Kind::Each => Self::Each,
            Kind::Field => Self::Field,
            Kind::Let => Self::Let,
            Kind::List => Self::List,
            Kind::Name => Self::Name,
            Kind::Not => Self::Not,
            Kind::Number => Self::Number,
            Kind::Operation => Self::Operation,
            Kind::Record => Self::Record,
            Kind::Select => Self::Select,
            Kind::Text => Self::Text,
            Kind::Type => Self::Type,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expression {
    pub kind: SyntaxKind,
    pub value: String,
    pub children: Vec<Expression>,
}

impl Expression {
    pub fn new(kind: SyntaxKind, value: impl Into<String>, children: Vec<Expression>) -> Self {
        Self {
            kind,
            value: value.into(),
            children,
        }
    }
}

fn build_tree(nodes: Vec<parser::Node>) -> Result<Expression, PowerQueryError> {
    if nodes.len() > MAX_NODES {
        return Err(PowerQueryError::new("m_parser_unavailable"));
    }
    let mut stack: Vec<Expression> = Vec::new();
    for node in nodes {
        let count = node.2;
        if count > stack.len() {
            return Err(PowerQueryError::new("m_parser_unavailable"));
        }
        let start = stack.len() - count;
        let children = stack.split_off(start);
        stack.push(Expression {
            kind: SyntaxKind::from_parser(node.0),
            value: node.1,
            children,
        });
    }
    if stack.len() != 1 {
        return Err(PowerQueryError::new("m_parser_unavailable"));
    }
    stack
        .pop()
        .ok_or_else(|| PowerQueryError::new("m_parser_unavailable"))
}

pub fn parse_power_query(source: &str) -> Result<Expression, PowerQueryError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(PowerQueryError::new("m_budget"));
    }
    match parser::parse_source(source) {
        Ok(nodes) => build_tree(nodes),
        Err(code @ ("m_budget" | "m_invalid" | "m_unsupported")) => Err(PowerQueryError::new(code)),
        Err(reason) => {
            tracing::error!(%reason, "power_query_parser_failed");
            Err(PowerQueryError::new("m_parser_unavailable"))
        }
    }
}
