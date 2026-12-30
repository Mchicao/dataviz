use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::ir_compiler::text;

const MAX_NOTICES: usize = 50;
pub(crate) const MAX_LISTED_NAMES: usize = 8;
const MAX_MESSAGE_CHARS: usize = 500;
pub(crate) const OLD_EXTRACT: &str = "TABLEAU_OLD_EXTRACT";
const FORMULA_NOT_CONVERTED: &str = "TABLEAU_FORMULA_NOT_CONVERTED";
const FILTER_NOT_APPLIED: &str = "TABLEAU_FILTER_NOT_APPLIED";
const ACTION_NOT_MIGRATED: &str = "TABLEAU_ACTION_NOT_MIGRATED";
pub(crate) const SETTINGS_NOT_KEPT: &str = "TABLEAU_SETTINGS_NOT_KEPT";
const FEATURE_NOT_MIGRATED: &str = "TABLEAU_FEATURE_NOT_MIGRATED";
const LASTING: [&str; 13] = [
    "SECURITY_POLICY_REQUIRES_REVIEW",
    "SECURITY_ROLES_REQUIRE_MEMBERS",
    "SECURITY_ROLES_CANNOT_COMBINE",
    "SECURITY_POLICY_NOT_APPLIED",
    "DATA_SOURCE_FILTER_NOT_APPLIED",
    OLD_EXTRACT,
    FORMULA_NOT_CONVERTED,
    FILTER_NOT_APPLIED,
    ACTION_NOT_MIGRATED,
    SETTINGS_NOT_KEPT,
    FEATURE_NOT_MIGRATED,
    "VISUAL_ROWS_LIMITED",
    "POWER_BI_IMPORT_NOTE",
];

pub(crate) fn unmigrated_code(kind: &str) -> &'static str {
    match kind {
        "calculated_field" => FORMULA_NOT_CONVERTED,
        "filter" => FILTER_NOT_APPLIED,
        "action" => ACTION_NOT_MIGRATED,
        _ => FEATURE_NOT_MIGRATED,
    }
}

fn setting_title(element: &str) -> Option<&'static str> {
    const FEATURES: [(&str, &str); 3] = [
        ("_.fcp.MarkAnimation.", "animations"),
        ("_.fcp.DashboardExportButton.", "export buttons"),
        ("_.fcp.Layers.", "map layers"),
    ];
    let name = element.rsplit('/').next().unwrap_or(element);
    let feature = FEATURES.iter().find(|(key, _)| name.starts_with(key));
    feature.map(|(_, title)| *title).or(match name {
        "annotations" => Some("annotations"),
        "currentDeltas" | "page-trail-options" | "pages" => Some("options of the Pages shelf"),
        "mark-labels" => Some("labels placed by hand"),
        "natural-sort" => Some("natural sorting"),
        "show-full-range" => Some("empty dates and values on the axis"),
        "subtotals" => Some("subtotals"),
        "tooltip-style" => Some("the style of tooltips"),
        _ => None,
    })
}

pub(crate) fn lost_settings(elements: &[&str]) -> String {
    let titles: BTreeSet<&str> = elements
        .iter()
        .filter_map(|name| setting_title(name))
        .collect();
    let others = elements
        .iter()
        .filter(|name| setting_title(name).is_none())
        .count();
    let mut shown: Vec<String> = titles.into_iter().map(str::to_owned).collect();
    if others > 0 {
        shown.push(format!("internal settings of Tableau ({others})"));
    }
    format!(
        "Not kept from Tableau: {}. Compare the sheets with the original and adjust them in the editor.",
        shown.join(", ")
    )
}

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
    fn lost_settings_are_named_in_plain_words() {
        let advice = "Compare the sheets with the original and adjust them in the editor.";
        for (elements, shown) in [
            (
                vec![
                    "table/_.fcp.MarkAnimation.true...style-rule",
                    "table/annotations",
                    "table/pages",
                    "table/page-trail-options",
                    "connection/statistics",
                    "table/_.fcp.ObjectModelTableType.true...column",
                ],
                "animations, annotations, options of the Pages shelf, internal settings of Tableau (2)",
            ),
            (vec!["column/desc"], "internal settings of Tableau (1)"),
            (vec!["table/subtotals"], "subtotals"),
        ] {
            assert_eq!(
                lost_settings(&elements),
                format!("Not kept from Tableau: {shown}. {advice}")
            );
        }
    }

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
