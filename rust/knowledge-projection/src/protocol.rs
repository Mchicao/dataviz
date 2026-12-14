use serde::Serialize;
use std::fmt;
use std::io;

pub const PROTOCOL: u32 = 1;
pub const SCHEMA_VERSION: &str = "1.0.0";
pub const MODEL_SCHEMA_VERSION: &str = "2.0.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_nodes: usize,
    pub max_json_depth: usize,
    pub max_ast_depth: usize,
    pub max_entities: usize,
    pub max_fields: usize,
    pub max_relationships: usize,
    pub max_metrics: usize,
    pub max_memory_bytes: usize,
    pub max_work_units: usize,
    pub deadline_ms: u64,
}

pub const DEFAULT_BUDGET: Budget = Budget {
    max_input_bytes: 16 * 1024 * 1024,
    max_output_bytes: 32 * 1024 * 1024,
    max_nodes: 2_000_000,
    max_json_depth: 128,
    max_ast_depth: 64,
    max_entities: 2_048,
    max_fields: 16_384,
    max_relationships: 4_096,
    max_metrics: 4_096,
    max_memory_bytes: 128 * 1024 * 1024,
    max_work_units: 1_000_000,
    deadline_ms: 15_000,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrescanStats {
    pub nodes: usize,
    pub estimated_memory_bytes: usize,
    pub work_units: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Rejected,
    Invalid,
    Bounds,
    Unsupported,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Rejected => "rejected",
            Status::Invalid => "invalid",
            Status::Bounds => "bounds",
            Status::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionError {
    pub status: Status,
    pub code: &'static str,
    pub message: String,
}

impl ProjectionError {
    pub fn rejected(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Rejected,
            code,
            message: message.into(),
        }
    }

    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Invalid,
            code,
            message: message.into(),
        }
    }

    pub fn bounds(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Bounds,
            code,
            message: message.into(),
        }
    }

    pub fn unsupported(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Unsupported,
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}: {}",
            self.status.as_str(),
            self.code,
            self.message
        )
    }
}

impl std::error::Error for ProjectionError {}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    protocol: u32,
    status: &'a str,
    code: &'a str,
    message: &'a str,
}

pub fn error_response(error: &ProjectionError) -> Vec<u8> {
    serde_json::to_vec(&ErrorEnvelope {
        protocol: PROTOCOL,
        status: error.status.as_str(),
        code: error.code,
        message: &error.message,
    })
    .unwrap_or_else(|_| {
        br#"{"protocol":1,"status":"invalid","code":"serialization","message":"failed"}"#.to_vec()
    })
}

pub fn prescan_json_with_stats(
    input: &[u8],
    budget: &Budget,
) -> Result<PrescanStats, ProjectionError> {
    if input.is_empty() {
        return Err(ProjectionError::invalid("empty", "request body is empty"));
    }
    if input.len() > budget.max_input_bytes {
        return Err(ProjectionError::bounds(
            "input_bytes",
            "request exceeds max_input_bytes",
        ));
    }
    if input.len() > budget.max_memory_bytes {
        return Err(ProjectionError::bounds(
            "memory_budget",
            "request exceeds max_memory_bytes",
        ));
    }
    let byte_work = input.len().div_ceil(256);
    if byte_work > budget.max_work_units {
        return Err(ProjectionError::bounds(
            "work_budget_exceeded",
            "request prescan exceeded work budget",
        ));
    }

    let mut in_string = false;
    let mut escaped = false;
    let mut depth: usize = 0;
    let mut nodes: usize = 0;

    for &byte in input {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                nodes += 1;
            }
            b'{' | b'[' => {
                depth += 1;
                if depth > budget.max_json_depth {
                    return Err(ProjectionError::bounds(
                        "json_depth",
                        "request exceeds max_json_depth",
                    ));
                }
                nodes += 1;
            }
            b'}' | b']' => {
                if depth == 0 {
                    return Err(ProjectionError::invalid(
                        "malformed_json",
                        "unmatched closing delimiter",
                    ));
                }
                depth -= 1;
            }
            b',' | b':' => {
                nodes += 1;
            }
            _ => {}
        }
        if nodes > budget.max_nodes {
            return Err(ProjectionError::bounds(
                "json_nodes",
                "request exceeds max_nodes",
            ));
        }
    }

    if in_string || depth != 0 {
        return Err(ProjectionError::invalid(
            "malformed_json",
            "unterminated JSON input",
        ));
    }

    let work_units = byte_work.saturating_add(nodes.div_ceil(32));
    if work_units > budget.max_work_units {
        return Err(ProjectionError::bounds(
            "work_budget_exceeded",
            "request prescan exceeded work budget",
        ));
    }

    let estimated_memory_bytes = input.len().saturating_add(nodes.saturating_mul(40));
    if estimated_memory_bytes > budget.max_memory_bytes {
        return Err(ProjectionError::bounds(
            "memory_budget",
            "request exceeds max_memory_bytes",
        ));
    }

    Ok(PrescanStats {
        nodes,
        estimated_memory_bytes,
        work_units,
    })
}

pub fn prescan_json(input: &[u8], budget: &Budget) -> Result<(), ProjectionError> {
    prescan_json_with_stats(input, budget).map(|_| ())
}

pub struct BoundedWriter {
    buf: Vec<u8>,
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedWriter {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
            exceeded: false,
        }
    }

    pub fn exceeded(&self) -> bool {
        self.exceeded
    }

    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

impl io::Write for BoundedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let next = self.buf.len().saturating_add(data.len());
        if next > self.max_bytes {
            self.exceeded = true;
            return Err(io::Error::new(io::ErrorKind::WriteZero, "output_bytes"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn bounded_output(encoded: Vec<u8>, budget: &Budget) -> Vec<u8> {
    if encoded.len() > budget.max_output_bytes {
        return error_response(&ProjectionError::bounds(
            "output_bytes",
            "response exceeds max_output_bytes",
        ));
    }
    encoded
}
