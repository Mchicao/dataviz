use serde_json::{Value, json};

use crate::ir_compiler::text;

const MAX_NOTICES: usize = 50;
pub(crate) const MAX_LISTED_NAMES: usize = 8;
const MAX_MESSAGE_CHARS: usize = 500;
const LASTING: [&str; 8] = [
    "SECURITY_POLICY_REQUIRES_REVIEW",
    "SECURITY_ROLES_REQUIRE_MEMBERS",
    "SECURITY_ROLES_CANNOT_COMBINE",
    "SECURITY_POLICY_NOT_APPLIED",
    "DATA_SOURCE_FILTER_NOT_APPLIED",
    "TABLEAU_FEATURE_NOT_MIGRATED",
    "VISUAL_ROWS_LIMITED",
    "POWER_BI_IMPORT_NOTE",
];

pub(crate) fn listed(names: &[&str]) -> String {
    let shown = names[..names.len().min(MAX_LISTED_NAMES)].join(", ");
    match names.len().saturating_sub(MAX_LISTED_NAMES) {
        0 => shown,
        others => format!("{shown} and {others} more"),
    }
}

pub(crate) fn lasting(diagnostics: &[Value]) -> Value {
    LASTING
        .iter()
        .flat_map(|code| {
            diagnostics
                .iter()
                .filter(move |diagnostic| text(diagnostic, "code") == *code)
        })
        .take(MAX_NOTICES)
        .map(|diagnostic| {
            let message: String = text(diagnostic, "message")
                .chars()
                .take(MAX_MESSAGE_CHARS)
                .collect();
            json!({"code": diagnostic["code"], "message": message})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_comes_first_and_solved_steps_are_left_out() {
        let mut diagnostics = vec![json!({"code": "POWER_BI_IMPORT_NOTE", "message": "note"}); 60];
        diagnostics.push(json!({"code": "EXTERNAL_DATA_REQUIRED", "message": "connect"}));
        diagnostics.push(json!({
            "code": "SECURITY_POLICY_REQUIRES_REVIEW",
            "severity": "warning",
            "message": "x".repeat(900),
        }));
        let notices = lasting(&diagnostics);
        let notices = notices.as_array().unwrap();
        assert_eq!(notices.len(), MAX_NOTICES);
        assert_eq!(
            notices[0],
            json!({"code": "SECURITY_POLICY_REQUIRES_REVIEW", "message": "x".repeat(500)})
        );
        assert!(
            notices[1..]
                .iter()
                .all(|notice| notice["code"] == "POWER_BI_IMPORT_NOTE")
        );
    }
}
