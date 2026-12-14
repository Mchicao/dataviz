use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

static TMDL_OBJECT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*(?:column|measure)\s+(?:'([^']+)'|"([^"]+)"|([^\s=]+))"#)
        .expect("valid tmdl regex")
});

const MN_RANGES: &[(u32, u32)] = &[
    (0x0300, 0x036F),
    (0x0483, 0x0487),
    (0x0591, 0x05BD),
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0610, 0x061A),
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DC),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0711, 0x0711),
    (0x0730, 0x074A),
    (0x07A6, 0x07B0),
    (0x07EB, 0x07F3),
    (0x07FD, 0x07FD),
    (0x0816, 0x0819),
    (0x081B, 0x0823),
    (0x0825, 0x0827),
    (0x0829, 0x082D),
    (0x0859, 0x085B),
    (0x0897, 0x089F),
    (0x08CA, 0x08E1),
    (0x08E3, 0x0902),
    (0x093A, 0x093A),
    (0x093C, 0x093C),
    (0x0941, 0x0948),
    (0x094D, 0x094D),
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0981),
    (0x09BC, 0x09BC),
    (0x09C1, 0x09C4),
    (0x09CD, 0x09CD),
    (0x09E2, 0x09E3),
    (0x09FE, 0x09FE),
    (0x0A01, 0x0A02),
    (0x0A3C, 0x0A3C),
    (0x0A41, 0x0A42),
    (0x0A47, 0x0A48),
    (0x0A4B, 0x0A4D),
    (0x0A51, 0x0A51),
    (0x0A70, 0x0A71),
    (0x0A75, 0x0A75),
    (0x0A81, 0x0A82),
    (0x0ABC, 0x0ABC),
    (0x0AC1, 0x0AC5),
    (0x0AC7, 0x0AC8),
    (0x0ACD, 0x0ACD),
    (0x0AE2, 0x0AE3),
    (0x0AFA, 0x0AFF),
    (0x0B01, 0x0B01),
    (0x0B3C, 0x0B3C),
    (0x0B3F, 0x0B3F),
    (0x0B41, 0x0B44),
    (0x0B4D, 0x0B4D),
    (0x0B55, 0x0B56),
    (0x0B62, 0x0B63),
    (0x0B82, 0x0B82),
    (0x0BC0, 0x0BC0),
    (0x0BCD, 0x0BCD),
    (0x0C00, 0x0C00),
    (0x0C04, 0x0C04),
    (0x0C3C, 0x0C3C),
    (0x0C3E, 0x0C40),
    (0x0C46, 0x0C48),
    (0x0C4A, 0x0C4D),
    (0x0C55, 0x0C56),
    (0x0C62, 0x0C63),
    (0x0C81, 0x0C81),
    (0x0CBC, 0x0CBC),
    (0x0CBF, 0x0CBF),
    (0x0CC6, 0x0CC6),
    (0x0CCC, 0x0CCD),
    (0x0CE2, 0x0CE3),
    (0x0D00, 0x0D01),
    (0x0D3B, 0x0D3C),
    (0x0D41, 0x0D44),
    (0x0D4D, 0x0D4D),
    (0x0D62, 0x0D63),
    (0x0D81, 0x0D81),
    (0x0DCA, 0x0DCA),
    (0x0DD2, 0x0DD4),
    (0x0DD6, 0x0DD6),
    (0x0E31, 0x0E31),
    (0x0E34, 0x0E3A),
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EB1),
    (0x0EB4, 0x0EBC),
    (0x0EC8, 0x0ECE),
    (0x0F18, 0x0F19),
    (0x0F35, 0x0F35),
    (0x0F37, 0x0F37),
    (0x0F39, 0x0F39),
    (0x0F71, 0x0F7E),
    (0x0F80, 0x0F84),
    (0x0F86, 0x0F87),
    (0x0F8D, 0x0F97),
    (0x0F99, 0x0FBC),
    (0x0FC6, 0x0FC6),
    (0x102D, 0x1030),
    (0x1032, 0x1037),
    (0x1039, 0x103A),
    (0x103D, 0x103E),
    (0x1058, 0x1059),
    (0x105E, 0x1060),
    (0x1071, 0x1074),
    (0x1082, 0x1082),
    (0x1085, 0x1086),
    (0x108D, 0x108D),
    (0x109D, 0x109D),
    (0x135D, 0x135F),
    (0x1712, 0x1714),
    (0x1732, 0x1733),
    (0x1752, 0x1753),
    (0x1772, 0x1773),
    (0x17B4, 0x17B5),
    (0x17B7, 0x17BD),
    (0x17C6, 0x17C6),
    (0x17C9, 0x17D3),
    (0x17DD, 0x17DD),
    (0x180B, 0x180D),
    (0x180F, 0x180F),
    (0x1885, 0x1886),
    (0x18A9, 0x18A9),
    (0x1920, 0x1922),
    (0x1927, 0x1928),
    (0x1932, 0x1932),
    (0x1939, 0x193B),
    (0x1A17, 0x1A18),
    (0x1A1B, 0x1A1B),
    (0x1A56, 0x1A56),
    (0x1A58, 0x1A5E),
    (0x1A60, 0x1A60),
    (0x1A62, 0x1A62),
    (0x1A65, 0x1A6C),
    (0x1A73, 0x1A7C),
    (0x1A7F, 0x1A7F),
    (0x1AB0, 0x1ABD),
    (0x1ABF, 0x1ACE),
    (0x1B00, 0x1B03),
    (0x1B34, 0x1B34),
    (0x1B36, 0x1B3A),
    (0x1B3C, 0x1B3C),
    (0x1B42, 0x1B42),
    (0x1B6B, 0x1B73),
    (0x1B80, 0x1B81),
    (0x1BA2, 0x1BA5),
    (0x1BA8, 0x1BA9),
    (0x1BAB, 0x1BAD),
    (0x1BE6, 0x1BE6),
    (0x1BE8, 0x1BE9),
    (0x1BED, 0x1BED),
    (0x1BEF, 0x1BF1),
    (0x1C2C, 0x1C33),
    (0x1C36, 0x1C37),
    (0x1CD0, 0x1CD2),
    (0x1CD4, 0x1CE0),
    (0x1CE2, 0x1CE8),
    (0x1CED, 0x1CED),
    (0x1CF4, 0x1CF4),
    (0x1CF8, 0x1CF9),
    (0x1DC0, 0x1DFF),
    (0x20D0, 0x20DC),
    (0x20E1, 0x20E1),
    (0x20E5, 0x20F0),
    (0x2CEF, 0x2CF1),
    (0x2D7F, 0x2D7F),
    (0x2DE0, 0x2DFF),
    (0x302A, 0x302D),
    (0x3099, 0x309A),
    (0xA66F, 0xA66F),
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA6F0, 0xA6F1),
    (0xA802, 0xA802),
    (0xA806, 0xA806),
    (0xA80B, 0xA80B),
    (0xA825, 0xA826),
    (0xA82C, 0xA82C),
    (0xA8C4, 0xA8C5),
    (0xA8E0, 0xA8F1),
    (0xA8FF, 0xA8FF),
    (0xA926, 0xA92D),
    (0xA947, 0xA951),
    (0xA980, 0xA982),
    (0xA9B3, 0xA9B3),
    (0xA9B6, 0xA9B9),
    (0xA9BC, 0xA9BD),
    (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA2E),
    (0xAA31, 0xAA32),
    (0xAA35, 0xAA36),
    (0xAA43, 0xAA43),
    (0xAA4C, 0xAA4C),
    (0xAA7C, 0xAA7C),
    (0xAAB0, 0xAAB0),
    (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8),
    (0xAABE, 0xAABF),
    (0xAAC1, 0xAAC1),
    (0xAAEC, 0xAAED),
    (0xAAF6, 0xAAF6),
    (0xABE5, 0xABE5),
    (0xABE8, 0xABE8),
    (0xABED, 0xABED),
    (0xFB1E, 0xFB1E),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
    (0x101FD, 0x101FD),
    (0x102E0, 0x102E0),
    (0x10376, 0x1037A),
    (0x10A01, 0x10A03),
    (0x10A05, 0x10A06),
    (0x10A0C, 0x10A0F),
    (0x10A38, 0x10A3A),
    (0x10A3F, 0x10A3F),
    (0x10AE5, 0x10AE6),
    (0x10D24, 0x10D27),
    (0x10D69, 0x10D6D),
    (0x10EAB, 0x10EAC),
    (0x10EFC, 0x10EFF),
    (0x10F46, 0x10F50),
    (0x10F82, 0x10F85),
    (0x11001, 0x11001),
    (0x11038, 0x11046),
    (0x11070, 0x11070),
    (0x11073, 0x11074),
    (0x1107F, 0x11081),
    (0x110B3, 0x110B6),
    (0x110B9, 0x110BA),
    (0x110C2, 0x110C2),
    (0x11100, 0x11102),
    (0x11127, 0x1112B),
    (0x1112D, 0x11134),
    (0x11173, 0x11173),
    (0x11180, 0x11181),
    (0x111B6, 0x111BE),
    (0x111C9, 0x111CC),
    (0x111CF, 0x111CF),
    (0x1122F, 0x11231),
    (0x11234, 0x11234),
    (0x11236, 0x11237),
    (0x1123E, 0x1123E),
    (0x11241, 0x11241),
    (0x112DF, 0x112DF),
    (0x112E3, 0x112EA),
    (0x11300, 0x11301),
    (0x1133B, 0x1133C),
    (0x11340, 0x11340),
    (0x11366, 0x1136C),
    (0x11370, 0x11374),
    (0x113BB, 0x113C0),
    (0x113CE, 0x113CE),
    (0x113D0, 0x113D0),
    (0x113D2, 0x113D2),
    (0x113E1, 0x113E2),
    (0x11438, 0x1143F),
    (0x11442, 0x11444),
    (0x11446, 0x11446),
    (0x1145E, 0x1145E),
    (0x114B3, 0x114B8),
    (0x114BA, 0x114BA),
    (0x114BF, 0x114C0),
    (0x114C2, 0x114C3),
    (0x115B2, 0x115B5),
    (0x115BC, 0x115BD),
    (0x115BF, 0x115C0),
    (0x115DC, 0x115DD),
    (0x11633, 0x1163A),
    (0x1163D, 0x1163D),
    (0x1163F, 0x11640),
    (0x116AB, 0x116AB),
    (0x116AD, 0x116AD),
    (0x116B0, 0x116B5),
    (0x116B7, 0x116B7),
    (0x1171D, 0x1171D),
    (0x1171F, 0x1171F),
    (0x11722, 0x11725),
    (0x11727, 0x1172B),
    (0x1182F, 0x11837),
    (0x11839, 0x1183A),
    (0x1193B, 0x1193C),
    (0x1193E, 0x1193E),
    (0x11943, 0x11943),
    (0x119D4, 0x119D7),
    (0x119DA, 0x119DB),
    (0x119E0, 0x119E0),
    (0x11A01, 0x11A0A),
    (0x11A33, 0x11A38),
    (0x11A3B, 0x11A3E),
    (0x11A47, 0x11A47),
    (0x11A51, 0x11A56),
    (0x11A59, 0x11A5B),
    (0x11A8A, 0x11A96),
    (0x11A98, 0x11A99),
    (0x11C30, 0x11C36),
    (0x11C38, 0x11C3D),
    (0x11C3F, 0x11C3F),
    (0x11C92, 0x11CA7),
    (0x11CAA, 0x11CB0),
    (0x11CB2, 0x11CB3),
    (0x11CB5, 0x11CB6),
    (0x11D31, 0x11D36),
    (0x11D3A, 0x11D3A),
    (0x11D3C, 0x11D3D),
    (0x11D3F, 0x11D45),
    (0x11D47, 0x11D47),
    (0x11D90, 0x11D91),
    (0x11D95, 0x11D95),
    (0x11D97, 0x11D97),
    (0x11EF3, 0x11EF4),
    (0x11F00, 0x11F01),
    (0x11F36, 0x11F3A),
    (0x11F40, 0x11F40),
    (0x11F42, 0x11F42),
    (0x11F5A, 0x11F5A),
    (0x13440, 0x13440),
    (0x13447, 0x13455),
    (0x1611E, 0x16129),
    (0x1612D, 0x1612F),
    (0x16AF0, 0x16AF4),
    (0x16B30, 0x16B36),
    (0x16F4F, 0x16F4F),
    (0x16F8F, 0x16F92),
    (0x16FE4, 0x16FE4),
    (0x1BC9D, 0x1BC9E),
    (0x1CF00, 0x1CF2D),
    (0x1CF30, 0x1CF46),
    (0x1D167, 0x1D169),
    (0x1D17B, 0x1D182),
    (0x1D185, 0x1D18B),
    (0x1D1AA, 0x1D1AD),
    (0x1D242, 0x1D244),
    (0x1DA00, 0x1DA36),
    (0x1DA3B, 0x1DA6C),
    (0x1DA75, 0x1DA75),
    (0x1DA84, 0x1DA84),
    (0x1DA9B, 0x1DA9F),
    (0x1DAA1, 0x1DAAF),
    (0x1E000, 0x1E006),
    (0x1E008, 0x1E018),
    (0x1E01B, 0x1E021),
    (0x1E023, 0x1E024),
    (0x1E026, 0x1E02A),
    (0x1E08F, 0x1E08F),
    (0x1E130, 0x1E136),
    (0x1E2AE, 0x1E2AE),
    (0x1E2EC, 0x1E2EF),
    (0x1E4EC, 0x1E4EF),
    (0x1E5EE, 0x1E5EF),
    (0x1E8D0, 0x1E8D6),
    (0x1E944, 0x1E94A),
    (0xE0100, 0xE01EF),
];

fn is_unicode_mn(ch: char) -> bool {
    let code = ch as u32;
    MN_RANGES
        .binary_search_by(|&(start, end)| {
            if code < start {
                std::cmp::Ordering::Greater
            } else if code > end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

pub fn normalizar(nombre: &str) -> String {
    if nombre.is_empty() {
        return String::new();
    }
    let stripped: String = nombre.nfd().filter(|c| !is_unicode_mn(*c)).collect();
    dataviz_pycompat::strip(&dataviz_pycompat::py_lower(&stripped))
        .replace(['|', '.'], "")
        .replace("  ", " ")
        .replace(' ', "")
}

pub struct FilterOccurrenceInput {
    pub worksheet: String,
    pub field: String,
    pub class_name: String,
}

pub struct SourceInventoryInput {
    pub sha256: String,
    pub worksheet_count: usize,
    pub worksheet_names: Vec<String>,
    pub dashboard_count: usize,
    pub dashboard_names: Vec<String>,
    pub expected_page_count: usize,
    pub expected_page_names: Vec<String>,
    pub calculation_count: usize,
    pub calculation_names: Vec<String>,
    pub calculation_kinds: BTreeMap<String, usize>,
    pub parameter_count: usize,
    pub parameter_names: Vec<String>,
    pub filter_occurrence_count: usize,
    pub filter_occurrences: Vec<FilterOccurrenceInput>,
}

pub struct TextFileInput {
    pub name: String,
    pub readable: bool,
    pub content: String,
}

pub struct PageInput {
    pub folder: String,
    pub page_json_readable: bool,
    pub page_json_content: String,
    pub visuals_dir_exists: bool,
    pub visuals: Vec<TextFileInput>,
}

pub struct ReportCandidateInput {
    pub key: String,
    pub pages_dir_exists: bool,
    pub pages: Vec<PageInput>,
}

pub struct ManifestInput {
    pub readable: bool,
    pub content: String,
}

pub struct AnalyzeCaseInput {
    pub source_file: String,
    pub migration_run: String,
    pub source: SourceInventoryInput,
    pub pbip_files: Vec<TextFileInput>,
    pub resolved_pbip_dirs: BTreeMap<String, String>,
    pub root_report_folders: Vec<String>,
    pub report_candidates: Vec<ReportCandidateInput>,
    pub tmdl_files: Vec<TextFileInput>,
    pub manifest: ManifestInput,
}

pub struct PageTargetOutput {
    pub name: String,
    pub visual_count: usize,
    pub visual_types: Vec<String>,
}

pub struct CalculationStatusOutput {
    pub name: String,
    pub status: Value,
    pub reason: Value,
}

pub struct TargetInventoryOutput {
    pub page_count: usize,
    pub page_names: Vec<String>,
    pub pages: Vec<PageTargetOutput>,
    pub pages_without_visuals: Vec<String>,
    pub visual_count: usize,
    pub visual_types: BTreeMap<String, usize>,
    pub slicer_count: usize,
    pub filter_contract_entry_count: usize,
    pub semantic_object_names: Vec<String>,
    pub calculation_statuses: Vec<CalculationStatusOutput>,
}

pub struct ComparisonOutput {
    pub matched_expected_pages: Vec<String>,
    pub missing_expected_pages: Vec<String>,
    pub extra_target_pages: Vec<String>,
    pub represented_calculations: Vec<String>,
    pub unsupported_calculations: Vec<String>,
    pub unrepresented_calculations: Vec<String>,
    pub parameter_status_traceable: Vec<String>,
}

pub struct OmissionOutput {
    pub category: String,
    pub source_item: String,
    pub reason: String,
    pub evidence: String,
}

pub struct RenderOmissionInput {
    pub category: String,
    pub source_item: String,
    pub reason: String,
    pub evidence: String,
}

pub struct RenderCaseInput {
    pub source_file: String,
    pub worksheet_count: usize,
    pub dashboard_count: usize,
    pub expected_page_count: usize,
    pub calculation_count: usize,
    pub parameter_count: usize,
    pub filter_occurrence_count: usize,
    pub visual_count: usize,
    pub slicer_count: usize,
    pub filter_contract_entry_count: usize,
    pub matched_expected_page_count: usize,
    pub represented_calculation_count: usize,
    pub unsupported_calculation_count: usize,
    pub unrepresented_calculation_count: usize,
    pub parameter_status_traceable_count: usize,
    pub omissions: Vec<RenderOmissionInput>,
}

fn resolve_report_candidate(
    input: &AnalyzeCaseInput,
) -> Result<&ReportCandidateInput, &'static str> {
    let mut by_key: HashMap<&str, &ReportCandidateInput> =
        HashMap::with_capacity(input.report_candidates.len());
    for candidate in &input.report_candidates {
        by_key.insert(candidate.key.as_str(), candidate);
    }

    let mut pbip_sorted: Vec<&TextFileInput> = input.pbip_files.iter().collect();
    pbip_sorted.sort_by(|a, b| a.name.cmp(&b.name));

    for pbip in pbip_sorted {
        if !pbip.readable {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&pbip.content) else {
            continue;
        };
        let Some(artifacts) = parsed.get("artifacts").and_then(Value::as_array) else {
            continue;
        };
        for artifact in artifacts {
            let Some(report_path) = artifact
                .as_object()
                .and_then(|obj| obj.get("report"))
                .and_then(Value::as_object)
                .and_then(|rep| rep.get("path"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if report_path.is_empty() {
                continue;
            }
            if let Some(key) = input.resolved_pbip_dirs.get(report_path)
                && let Some(candidate) = by_key.get(key.as_str())
            {
                return Ok(candidate);
            }
        }
    }

    if input.root_report_folders.len() == 1
        && let Some(candidate) = by_key.get(input.root_report_folders[0].as_str())
    {
        return Ok(candidate);
    }

    Err("unresolved_report_folder")
}

fn target_semantic_object_names(tmdl_files: &[TextFileInput]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for file in tmdl_files {
        if !file.readable {
            continue;
        }
        let normalized = file.content.replace("\r\n", "\n").replace('\r', "\n");
        for caps in TMDL_OBJECT_RE.captures_iter(&normalized) {
            if let Some(matched) = caps.get(1).or_else(|| caps.get(2)).or_else(|| caps.get(3)) {
                let text = matched.as_str();
                if !text.is_empty() {
                    names.insert(text.to_owned());
                }
            }
        }
    }
    names.into_iter().collect()
}

fn parse_manifest(manifest: &ManifestInput) -> Vec<CalculationStatusOutput> {
    if !manifest.readable {
        return Vec::new();
    }
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&manifest.content) else {
        return Vec::new();
    };
    let mut statuses = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        let status = match obj.get("status") {
            None => Value::String("unknown".to_owned()),
            Some(val) => val.clone(),
        };
        let reason = match obj.get("reason") {
            None => Value::String(String::new()),
            Some(val) => val.clone(),
        };
        statuses.push(CalculationStatusOutput {
            name: name.to_owned(),
            status,
            reason,
        });
    }
    statuses
}

fn aggregate_target_inventory(
    input: &AnalyzeCaseInput,
) -> Result<TargetInventoryOutput, &'static str> {
    let candidate = resolve_report_candidate(input)?;
    if !candidate.pages_dir_exists {
        return Err("missing_pages_dir");
    }

    let mut pages_sorted: Vec<&PageInput> = candidate.pages.iter().collect();
    pages_sorted.sort_by(|a, b| a.folder.cmp(&b.folder));

    let mut pages = Vec::new();
    let mut visual_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut filter_entries = 0usize;

    for page_entry in pages_sorted {
        if !page_entry.page_json_readable {
            continue;
        }
        let Ok(page_val) = serde_json::from_str::<Value>(&page_entry.page_json_content) else {
            continue;
        };
        let Some(page_obj) = page_val.as_object() else {
            continue;
        };
        let page_name = match page_obj.get("displayName") {
            None => page_entry.folder.clone(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err("bad_page_display_name"),
        };

        let mut page_visuals = Vec::new();
        if page_entry.visuals_dir_exists {
            let mut visuals_sorted: Vec<&TextFileInput> = page_entry.visuals.iter().collect();
            visuals_sorted.sort_by(|a, b| a.name.cmp(&b.name));

            for visual_entry in visuals_sorted {
                if !visual_entry.readable {
                    continue;
                }
                let Ok(visual_val) = serde_json::from_str::<Value>(&visual_entry.content) else {
                    continue;
                };
                let Some(visual_obj) = visual_val.as_object() else {
                    continue;
                };
                let Some(visual_type) = visual_obj
                    .get("visual")
                    .and_then(Value::as_object)
                    .and_then(|v| v.get("visualType"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                if visual_type.is_empty() {
                    continue;
                }
                page_visuals.push(visual_type.to_owned());
                *visual_types.entry(visual_type.to_owned()).or_insert(0) += 1;
                if let Some(filters) = visual_obj
                    .get("filterConfig")
                    .and_then(Value::as_object)
                    .and_then(|fc| fc.get("filters"))
                    .and_then(Value::as_array)
                {
                    filter_entries += filters.len();
                }
            }
        }

        pages.push(PageTargetOutput {
            name: page_name,
            visual_count: page_visuals.len(),
            visual_types: page_visuals,
        });
    }

    let page_names: Vec<String> = pages.iter().map(|p| p.name.clone()).collect();
    let pages_without_visuals: Vec<String> = pages
        .iter()
        .filter(|p| p.visual_count == 0)
        .map(|p| p.name.clone())
        .collect();
    let visual_count: usize = visual_types.values().sum();
    let slicer_count = visual_types.get("slicer").copied().unwrap_or(0);
    let semantic_object_names = target_semantic_object_names(&input.tmdl_files);
    let calculation_statuses = parse_manifest(&input.manifest);

    Ok(TargetInventoryOutput {
        page_count: pages.len(),
        page_names,
        pages,
        pages_without_visuals,
        visual_count,
        visual_types,
        slicer_count,
        filter_contract_entry_count: filter_entries,
        semantic_object_names,
        calculation_statuses,
    })
}

fn compare(source: &SourceInventoryInput, target: &TargetInventoryOutput) -> ComparisonOutput {
    let mut expected: HashMap<String, &str> = HashMap::new();
    for name in &source.expected_page_names {
        expected.insert(normalizar(name), name.as_str());
    }
    let mut actual: HashMap<String, &str> = HashMap::new();
    for name in &target.page_names {
        actual.insert(normalizar(name), name.as_str());
    }
    let mut statuses: HashMap<&str, &CalculationStatusOutput> = HashMap::new();
    for item in &target.calculation_statuses {
        statuses.insert(item.name.as_str(), item);
    }

    let target_objects: HashSet<&str> = target
        .semantic_object_names
        .iter()
        .map(String::as_str)
        .collect();
    let source_calculations: BTreeSet<&str> = source
        .calculation_names
        .iter()
        .map(String::as_str)
        .collect();

    let mut unsupported = Vec::new();
    let mut represented = Vec::new();
    let mut unrepresented = Vec::new();

    for &name in &source_calculations {
        let status_str = statuses.get(name).and_then(|item| item.status.as_str());
        if status_str == Some("unsupported") {
            unsupported.push(name.to_owned());
        } else if target_objects.contains(name) || status_str == Some("supported") {
            represented.push(name.to_owned());
        } else {
            unrepresented.push(name.to_owned());
        }
    }

    let mut matched_expected_pages: Vec<String> = expected
        .iter()
        .filter(|(key, _)| actual.contains_key(*key))
        .map(|(_, &name)| name.to_owned())
        .collect();
    matched_expected_pages.sort();

    let mut missing_expected_pages: Vec<String> = expected
        .iter()
        .filter(|(key, _)| !actual.contains_key(*key))
        .map(|(_, &name)| name.to_owned())
        .collect();
    missing_expected_pages.sort();

    let mut extra_target_pages: Vec<String> = actual
        .iter()
        .filter(|(key, _)| !expected.contains_key(*key))
        .map(|(_, &name)| name.to_owned())
        .collect();
    extra_target_pages.sort();

    let mut parameter_status_traceable: Vec<String> = source
        .parameter_names
        .iter()
        .filter(|name| statuses.contains_key(name.as_str()))
        .cloned()
        .collect();
    parameter_status_traceable.sort();

    ComparisonOutput {
        matched_expected_pages,
        missing_expected_pages,
        extra_target_pages,
        represented_calculations: represented,
        unsupported_calculations: unsupported,
        unrepresented_calculations: unrepresented,
        parameter_status_traceable,
    }
}

fn format_reason_value(value: &Value) -> String {
    match value {
        Value::Null => "Marcado unsupported".to_owned(),
        Value::String(s) if s.is_empty() => "Marcado unsupported".to_owned(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        other => other.to_string(),
    }
}

fn omissions(
    source: &SourceInventoryInput,
    target: &TargetInventoryOutput,
    comparison: &ComparisonOutput,
) -> Vec<OmissionOutput> {
    let mut statuses: HashMap<&str, &CalculationStatusOutput> = HashMap::new();
    for item in &target.calculation_statuses {
        statuses.insert(item.name.as_str(), item);
    }

    let mut result = Vec::new();
    for name in &comparison.unsupported_calculations {
        let reason = statuses
            .get(name.as_str())
            .map(|item| format_reason_value(&item.reason))
            .unwrap_or_else(|| "Marcado unsupported".to_owned());
        result.push(OmissionOutput {
            category: "calculation".to_owned(),
            source_item: name.clone(),
            reason,
            evidence: "PythonMeasures/measures.manifest.json".to_owned(),
        });
    }
    for name in &comparison.unrepresented_calculations {
        result.push(OmissionOutput {
            category: "calculation".to_owned(),
            source_item: name.clone(),
            reason: "No tiene objeto TMDL ni estado en el manifiesto de cálculos".to_owned(),
            evidence: "SemanticModel/definition/tables + PythonMeasures/measures.manifest.json"
                .to_owned(),
        });
    }
    for name in &comparison.missing_expected_pages {
        result.push(OmissionOutput {
            category: "page".to_owned(),
            source_item: name.clone(),
            reason: "No existe una página PBIR con el mismo nombre normalizado".to_owned(),
            evidence: "Report/definition/pages".to_owned(),
        });
    }

    let expected_normalized: HashSet<String> = source
        .expected_page_names
        .iter()
        .map(|name| normalizar(name))
        .collect();
    for name in &target.pages_without_visuals {
        if expected_normalized.contains(&normalizar(name)) {
            result.push(OmissionOutput {
                category: "page_content".to_owned(),
                source_item: name.clone(),
                reason: "La página PBIR existe pero no contiene visuales inventariables".to_owned(),
                evidence: "Report/definition/pages/*/visuals".to_owned(),
            });
        }
    }
    result
}

pub fn analyze_gate0_case(input: &AnalyzeCaseInput) -> Result<Value, &'static str> {
    let target = aggregate_target_inventory(input)?;
    let comparison = compare(&input.source, &target);
    let omission_list = omissions(&input.source, &target, &comparison);

    let filter_occurrences: Vec<Value> = input
        .source
        .filter_occurrences
        .iter()
        .map(|occ| {
            json!({
                "worksheet": occ.worksheet,
                "field": occ.field,
                "class": occ.class_name,
            })
        })
        .collect();

    let source_value = json!({
        "sha256": input.source.sha256,
        "worksheetCount": input.source.worksheet_count,
        "worksheetNames": input.source.worksheet_names,
        "dashboardCount": input.source.dashboard_count,
        "dashboardNames": input.source.dashboard_names,
        "expectedPageCount": input.source.expected_page_count,
        "expectedPageNames": input.source.expected_page_names,
        "calculationCount": input.source.calculation_count,
        "calculationNames": input.source.calculation_names,
        "calculationKinds": input.source.calculation_kinds,
        "parameterCount": input.source.parameter_count,
        "parameterNames": input.source.parameter_names,
        "filterOccurrenceCount": input.source.filter_occurrence_count,
        "filterOccurrences": filter_occurrences,
    });

    let pages_value: Vec<Value> = target
        .pages
        .iter()
        .map(|page| {
            json!({
                "name": page.name,
                "visualCount": page.visual_count,
                "visualTypes": page.visual_types,
            })
        })
        .collect();

    let calculation_statuses_value: Vec<Value> = target
        .calculation_statuses
        .iter()
        .map(|item| {
            json!({
                "name": item.name,
                "status": item.status,
                "reason": item.reason,
            })
        })
        .collect();

    let target_value = json!({
        "pageCount": target.page_count,
        "pageNames": target.page_names,
        "pages": pages_value,
        "pagesWithoutVisuals": target.pages_without_visuals,
        "visualCount": target.visual_count,
        "visualTypes": target.visual_types,
        "slicerCount": target.slicer_count,
        "filterContractEntryCount": target.filter_contract_entry_count,
        "semanticObjectNames": target.semantic_object_names,
        "calculationStatuses": calculation_statuses_value,
    });

    let comparison_value = json!({
        "matchedExpectedPages": comparison.matched_expected_pages,
        "missingExpectedPages": comparison.missing_expected_pages,
        "extraTargetPages": comparison.extra_target_pages,
        "representedCalculations": comparison.represented_calculations,
        "unsupportedCalculations": comparison.unsupported_calculations,
        "unrepresentedCalculations": comparison.unrepresented_calculations,
        "parameterStatusTraceable": comparison.parameter_status_traceable,
    });

    let omissions_value: Vec<Value> = omission_list
        .iter()
        .map(|item| {
            json!({
                "category": item.category,
                "sourceItem": item.source_item,
                "reason": item.reason,
                "evidence": item.evidence,
            })
        })
        .collect();

    Ok(json!({
        "sourceFile": input.source_file,
        "migrationRun": input.migration_run,
        "source": source_value,
        "target": target_value,
        "comparison": comparison_value,
        "omissions": omissions_value,
        "assurance": {
            "structuralCoverage": "inventoried",
            "numericFidelity": "not_evaluated_by_this_report",
            "semanticFidelity": "not_evaluated_by_this_report",
            "visualFidelity": "not_evaluated",
            "interactionFidelity": "not_evaluated",
        },
    }))
}

fn markdown_cell(value: &str) -> String {
    value.replace('|', "\\|").replace('\n', " ")
}

pub fn render_gate0_markdown(cases: &[RenderCaseInput]) -> String {
    let mut lines: Vec<String> = vec![
        "# Matriz reproducible de cobertura Gate 0".to_owned(),
        String::new(),
        "Este reporte inventaría contratos Tableau y PBIR de forma estática. No evalúa fidelidad visual, resultados DAX ni interacciones; esas capas requieren sus oracles y Power BI Desktop normal.".to_owned(),
        String::new(),
        "| Fuente | Worksheets | Dashboards | Páginas | Visuales | Cálculos representados | Unsupported | Sin representación | Parámetros con estado | Slicers | Filtros src/contratos PBIR |".to_owned(),
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|".to_owned(),
    ];

    for case in cases {
        let cells = [
            markdown_cell(&case.source_file),
            case.worksheet_count.to_string(),
            case.dashboard_count.to_string(),
            format!(
                "{}/{}",
                case.matched_expected_page_count, case.expected_page_count
            ),
            case.visual_count.to_string(),
            format!(
                "{}/{}",
                case.represented_calculation_count, case.calculation_count
            ),
            case.unsupported_calculation_count.to_string(),
            case.unrepresented_calculation_count.to_string(),
            format!(
                "{}/{}",
                case.parameter_status_traceable_count, case.parameter_count
            ),
            case.slicer_count.to_string(),
            format!(
                "{}/{}",
                case.filter_occurrence_count, case.filter_contract_entry_count
            ),
        ];
        lines.push(format!("| {} |", cells.join(" | ")));
    }

    lines.push(String::new());
    lines.push("## Brechas explícitas".to_owned());
    lines.push(String::new());

    for case in cases {
        lines.push(format!("### `{}`", markdown_cell(&case.source_file)));
        lines.push(String::new());
        if case.omissions.is_empty() {
            lines.push("- Sin omisiones explícitas en los artefactos inventariados.".to_owned());
        }
        for omission in &case.omissions {
            lines.push(format!(
                "- `{}` — `{}`: {} (evidencia: `{}`).",
                markdown_cell(&omission.category),
                markdown_cell(&omission.source_item),
                markdown_cell(&omission.reason),
                markdown_cell(&omission.evidence),
            ));
        }
        lines.push(String::new());
    }

    lines.push("## Reproducción".to_owned());
    lines.push(String::new());
    lines.push(
        "Repita `--case` para cada par fuente/salida y escriba ambos formatos en la misma ejecución:"
            .to_owned(),
    );
    lines.push(String::new());
    lines.push("```powershell".to_owned());
    lines.push("# COV-DOC-01: regenera la evidencia humana y machine-readable.".to_owned());
    lines.push(
        "uv run python scripts/generate_gate0_coverage.py --case \"SOURCE.twbx=MIGRATION_ROOT\" --json-output output/validation/gate0_coverage.json --markdown-output Docs/swarm/gate0_coverage_matrix.md"
            .to_owned(),
    );
    lines.push("```".to_owned());
    lines.push(String::new());
    lines.push("## Lectura correcta".to_owned());
    lines.push(String::new());
    lines.push(
        "- Una página coincidente prueba trazabilidad nominal, no equivalencia del lienzo."
            .to_owned(),
    );
    lines.push(
        "- `filterContractEntryCount` cuenta contratos PBIR presentes; no prueba el estado de selección ni el resultado filtrado."
            .to_owned(),
    );
    lines.push(
        "- Un cálculo `supported` o una medida TMDL sólo prueba representación; su resultado debe validarse mediante un oracle semántico."
            .to_owned(),
    );

    let mut joined = lines.join("\n");
    while joined.ends_with([' ', '\t', '\n', '\r']) {
        joined.pop();
    }
    joined.push('\n');
    joined
}
