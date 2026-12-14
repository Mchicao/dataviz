use dataviz_pycompat::strip;

use regex::{Regex, RegexBuilder};
use std::sync::LazyLock;

const WS: &str = r"\p{White_Space}\x{1c}-\x{1f}";

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static rls pattern is valid")
}

static BYPASS_PREDICATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?i)\b(1[{WS}]*=[{WS}]*1|0[{WS}]*=[{WS}]*0|TRUE[{WS}]*\([{WS}]*\)|\bTRUE\b|'a'[{WS}]*=[{WS}]*'a'|'\w+'[{WS}]*=[{WS}]*'\w+'|\d+[{WS}]*=[{WS}]*\d+)\b|--|\x2f\x2a|\x2f\x2f"
    ))
});

static PREDICATE_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r#"'(?:''|[^'])*'|"(?:""|[^"])*"|\x60(?:\x60\x60|[^\x60])*\x60|\[(?:\]\]|[^\]])*\]|\|\||[@:$]?\w+|[^{WS}]"#
    ))
});

pub struct ContractViolation {
    pub reason: &'static str,
    pub message: String,
}

pub enum ContractOutcome {
    Violation(ContractViolation),
    Rejected(&'static str),
}

const COMPARISON_TOKENS: [&str; 11] = [
    "=", "<", ">", "!", "in", "is", "not", "like", "ilike", "distinct", "from",
];

fn is_comparison_token(token: &str) -> bool {
    COMPARISON_TOKENS
        .iter()
        .any(|candidate| token.eq_ignore_ascii_case(candidate))
}

fn is_operand_prefix(tokens: &[&str], index: usize) -> bool {
    let token = tokens[index];
    let following = tokens.get(index + 1).copied().unwrap_or("");
    matches!(token, "(" | ".")
        || matches!(following, "." | "(")
        || (token.starts_with('\'') && following.starts_with('['))
}

fn has_self_comparison(tokens: &[&str], is_column: &dyn Fn(&str) -> bool) -> bool {
    let count = tokens.len();
    for (index, token) in tokens.iter().enumerate() {
        if !is_column(token) {
            continue;
        }
        let mut start = index + 1;
        while start < count && tokens[start] == ")" {
            start += 1;
        }
        let mut end = start;
        while end < count && is_comparison_token(tokens[end]) {
            end += 1;
        }
        if end == start {
            continue;
        }
        let in_list = tokens[start..end]
            .iter()
            .any(|op| op.eq_ignore_ascii_case("in"));
        if in_list && end < count && tokens[end] == "(" {
            let mut depth = 0usize;
            for candidate in &tokens[end..] {
                match *candidate {
                    "(" => depth += 1,
                    ")" => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    _ if is_column(candidate) => return true,
                    _ => {}
                }
            }
            continue;
        }
        while end < count && is_operand_prefix(tokens, end) {
            end += 1;
        }
        if end < count && is_column(tokens[end]) {
            return true;
        }
    }
    false
}

fn predicate_shape(
    expression: &str,
    tenant_column: &str,
    dax_possible: bool,
) -> Result<Option<bool>, &'static str> {
    if BYPASS_PREDICATE_RE.is_match(expression) {
        return Ok(None);
    }
    let identifier_delimiters = ['[', ']', '"', '\x60'];
    let column = tenant_column.trim_matches(identifier_delimiters);
    let unicode_column = (!column.is_ascii())
        .then(|| {
            RegexBuilder::new(&format!(r"\A{}\z", regex::escape(column)))
                .case_insensitive(true)
                .build()
        })
        .transpose()
        .map_err(|_| "column_pattern_budget")?;
    let tokens: Vec<&str> = PREDICATE_TOKEN
        .find_iter(expression)
        .map(|value| value.as_str())
        .collect();
    let double_quote_is_literal = dax_possible && tokens.iter().any(|token| token.starts_with('['));
    let is_column = |token: &str| -> bool {
        if column.is_empty()
            || token.starts_with('\'')
            || (double_quote_is_literal && token.starts_with('"'))
        {
            return false;
        }
        let identifier = token.trim_matches(identifier_delimiters);
        identifier.eq_ignore_ascii_case(column)
            || unicode_column
                .as_ref()
                .is_some_and(|re| re.is_match(identifier))
    };
    let mut depth = 0usize;
    let mut found_column = false;
    for &token in &tokens {
        match token {
            "(" => depth += 1,
            ")" if depth > 0 => depth -= 1,
            ")" | "||" | ";" | "'" | "\"" | "\x60" | "[" | "]" | "\0" => return Ok(None),
            _ if token.eq_ignore_ascii_case("or") || token.eq_ignore_ascii_case("union") => {
                return Ok(None);
            }
            _ => found_column |= is_column(token),
        }
    }
    if depth != 0 || has_self_comparison(&tokens, &is_column) {
        return Ok(None);
    }
    Ok(Some(found_column))
}

pub fn validate_role_contract(
    role_name: &str,
    _table_name: &str,
    filter_expression: &str,
    tenant_key_column: &str,
    expected_tenant_id: Option<&str>,
) -> Result<(), ContractOutcome> {
    let Some(tenant_id) = expected_tenant_id else {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "empty_expected_tenant_id",
            message: "Expected tenant ID must not be empty.".to_string(),
        }));
    };
    if strip(tenant_id).is_empty() {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "empty_expected_tenant_id",
            message: "Expected tenant ID must not be empty.".to_string(),
        }));
    }

    let expr = strip(filter_expression);
    if expr.is_empty() {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "empty_filter_expression",
            message: format!("RLS role '{role_name}' filter expression cannot be empty."),
        }));
    }

    if expr.contains('\0') {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "null_byte",
            message: "Null bytes in RLS filter expression are forbidden.".to_string(),
        }));
    }

    let shape =
        predicate_shape(expr, tenant_key_column, true).map_err(ContractOutcome::Rejected)?;
    let Some(found_column) = shape else {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "bypass_predicate",
            message: format!("RLS role '{role_name}' contains illegal bypass predicate."),
        }));
    };

    if !found_column {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "missing_tenant_column",
            message: format!(
                "RLS role '{role_name}' must reference tenant column '{tenant_key_column}'."
            ),
        }));
    }

    Ok(())
}

pub fn validate_sql_tenant_predicate(
    sql_predicate: Option<&str>,
    tenant_column: &str,
) -> Result<String, ContractOutcome> {
    let Some(raw) = sql_predicate else {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "empty_sql_predicate",
            message: "SQL predicate must not be empty.".to_string(),
        }));
    };
    let cleaned = strip(raw);
    if cleaned.is_empty() {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "empty_sql_predicate",
            message: "SQL predicate must not be empty.".to_string(),
        }));
    }

    let shape =
        predicate_shape(cleaned, tenant_column, false).map_err(ContractOutcome::Rejected)?;
    let Some(found_column) = shape else {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "sql_bypass_predicate",
            message: "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."
                .to_string(),
        }));
    };

    if !found_column {
        return Err(ContractOutcome::Violation(ContractViolation {
            reason: "sql_missing_tenant_column",
            message: format!("SQL predicate must filter by '{tenant_column}'."),
        }));
    }

    Ok(cleaned.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_balanced_conjunctive_predicate_with_a_tenant_identifier() {
        for expression in [
            "region = 'tenant_id'",
            "previous_tenant_id = 'blue'",
            "(tenant_id = 'blue'",
            "tenant_id = 'blue')",
            "tenant_id = 'blue' OR region = 'west'",
            "tenant_id = 'blue' || region = 'west'",
            "tenant_id = 'blue';",
            "tenant_id = 'blue' UNION SELECT region",
        ] {
            assert!(validate_sql_tenant_predicate(Some(expression), "tenant_id").is_err());
            assert!(
                validate_role_contract("r", "t", expression, "tenant_id", Some("blue")).is_err()
            );
        }
        assert!(
            validate_role_contract(
                "r",
                "t",
                "[region] = \"tenant_id\"",
                "tenant_id",
                Some("blue")
            )
            .is_err()
        );
        assert!(
            validate_sql_tenant_predicate(Some("(\"tenant_id\" = 'blue OR west')"), "tenant_id")
                .is_ok()
        );
    }

    #[test]
    fn rejects_empty_tenant_column_literal_references_and_self_comparisons() {
        assert!(validate_sql_tenant_predicate(Some("region = 'west'"), "").is_err());
        assert!(validate_role_contract("r", "t", "region = 'west'", "", Some("blue")).is_err());
        assert!(validate_sql_tenant_predicate(Some("region = 'tenant_id'"), "tenant_id").is_err());
        for expression in [
            "tenant_id = tenant_id",
            "tenant_id == tenant_id",
            "tenant_id >= tenant_id",
            "tenant_id IN (tenant_id)",
            "tenant_id IN ('blue', tenant_id)",
            "t.tenant_id = t.tenant_id",
            "[tenant_id] = [TENANT_ID]",
            "lower(tenant_id) = lower(tenant_id)",
            "tenant_id IS NOT DISTINCT FROM \"tenant_id\"",
            "'Orders'[tenant_id] = 'Orders'[tenant_id]",
        ] {
            assert!(
                validate_sql_tenant_predicate(Some(expression), "tenant_id").is_err(),
                "{expression}"
            );
            assert!(
                validate_role_contract("r", "t", expression, "tenant_id", Some("blue")).is_err(),
                "{expression}"
            );
        }
        for expression in [
            "tenant_id = 'blue'",
            "[TENANT_ID] = @tenant",
            "tenant_id IN ('blue', 'green')",
            "tenant_id = :tenant AND region = 'west'",
            "\"dbo\".\"orders\".\"tenant_id\" = $1",
        ] {
            assert!(
                validate_sql_tenant_predicate(Some(expression), "tenant_id").is_ok(),
                "{expression}"
            );
        }
        assert!(
            validate_role_contract(
                "r",
                "t",
                "USERPRINCIPALNAME() = [Tenant_Key]",
                "tenant_key",
                Some("blue")
            )
            .is_ok()
        );
    }
}
