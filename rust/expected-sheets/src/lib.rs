use std::collections::{HashMap, HashSet};

use roxmltree::Document;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

pub const PROTOCOL: &str = "dataviz.expected_sheets.v1";
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 500_000;
pub const MAX_XML_DEPTH: usize = 256;
pub const MAX_XML_NODES: usize = 250_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

pub const HOJAS_GENERICAS: &[&str] = &[];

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

pub fn default_hojas_genericas() -> Vec<String> {
    HOJAS_GENERICAS.iter().map(|&s| s.to_owned()).collect()
}

pub fn cargar_hojas(
    override_exists: bool,
    override_readable: bool,
    override_text: &str,
    default_sheets: Option<Vec<String>>,
) -> Vec<String> {
    let fallback = default_sheets.unwrap_or_else(default_hojas_genericas);
    if !override_exists || !override_readable {
        return fallback;
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let Ok(Value::Array(items)) = dataviz_json::parse(override_text.as_bytes(), &limits) else {
        return fallback;
    };
    if items.is_empty() || items.len() > MAX_ITEMS {
        return fallback;
    }
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let Value::String(s) = item else {
            return fallback;
        };
        parsed.push(s);
    }
    parsed
}

pub fn obtener_hojas_faltantes(
    hojas_creadas: &[Option<String>],
    hojas_esperadas: &[String],
) -> Vec<String> {
    let creadas_norm: HashSet<String> = hojas_creadas
        .iter()
        .filter_map(|item| item.as_deref())
        .filter(|h| !h.is_empty())
        .map(normalizar)
        .collect();
    let mut faltantes = Vec::new();
    for hoja_esperada in hojas_esperadas {
        let hoja_norm = normalizar(hoja_esperada);
        if !creadas_norm.contains(&hoja_norm) {
            faltantes.push(hoja_esperada.clone());
        }
    }
    faltantes
}

pub fn obtener_hojas_extras(
    hojas_creadas: &[Option<String>],
    hojas_esperadas: &[String],
) -> Vec<String> {
    let esperadas_norm: HashSet<String> = hojas_esperadas.iter().map(|h| normalizar(h)).collect();
    let mut extras = Vec::new();
    for item in hojas_creadas {
        if let Some(hoja) = item.as_deref()
            && !hoja.is_empty()
            && !esperadas_norm.contains(&normalizar(hoja))
        {
            extras.push(hoja.to_owned());
        }
    }
    extras
}

fn contains_dtd(xml: &str) -> bool {
    let bytes = xml.as_bytes();
    bytes
        .windows(9)
        .any(|w| w.eq_ignore_ascii_case(b"<!doctype") || w[..8].eq_ignore_ascii_case(b"<!entity"))
        || bytes
            .windows(8)
            .any(|w| w.eq_ignore_ascii_case(b"<!entity"))
}

pub fn extraer_hojas_esperadas(xml: &str) -> Result<Vec<String>, &'static str> {
    if xml.len() > MAX_XML_BYTES {
        return Err("xml_budget");
    }
    if contains_dtd(xml) {
        return Err("xml_dtd_forbidden");
    }
    let doc = Document::parse(xml).map_err(|_| "invalid_xml")?;
    let root = doc.root_element();
    if root.tag_name().name() != "workbook" {
        return Err("not_workbook");
    }

    let mut node_count = 0usize;
    for node in doc.descendants() {
        node_count += 1;
        if node_count > MAX_XML_NODES {
            return Err("xml_budget");
        }
        if node.is_element() {
            let depth = node.ancestors().count();
            if depth > MAX_XML_DEPTH {
                return Err("xml_budget");
            }
        }
    }

    let worksheet_nodes: Vec<_> = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "worksheet")
        .collect();
    let worksheet_names: HashSet<&str> = worksheet_nodes
        .iter()
        .filter_map(|n| n.attribute("name"))
        .filter(|s| !s.is_empty())
        .collect();

    let mut dashboard_order: HashMap<&str, usize> = HashMap::new();
    let mut hidden_dashboards: HashSet<&str> = HashSet::new();
    let mut hidden_worksheets: HashSet<&str> = HashSet::new();

    for (index, window) in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "window")
        .enumerate()
    {
        let w_class = window
            .attribute("class")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let w_name = window.attribute("name").unwrap_or("");
        let w_hidden = window
            .attribute("hidden")
            .is_some_and(|h| h.trim().eq_ignore_ascii_case("true"));
        if w_class == "dashboard" && !w_name.is_empty() {
            dashboard_order.insert(w_name, index);
        }
        if w_hidden && !w_name.is_empty() {
            if w_class == "dashboard" {
                hidden_dashboards.insert(w_name);
            } else if w_class.is_empty() || w_class == "worksheet" {
                hidden_worksheets.insert(w_name);
            }
        }
    }

    let mut used_worksheets: HashSet<&str> = HashSet::new();
    let mut dashboards: Vec<&str> = Vec::new();

    for dashboard in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "dashboard")
    {
        let Some(zones_root) = dashboard
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "zones")
        else {
            continue;
        };
        for zone in zones_root
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "zone")
        {
            let Some(ws_name) = zone.attribute("name") else {
                continue;
            };
            if ws_name.is_empty() || !worksheet_names.contains(ws_name) {
                continue;
            }
            let zone_type = zone.attribute("type");
            let zone_type_v2 = zone.attribute("type-v2").unwrap_or("");
            if matches!(zone_type_v2, "filter" | "paramctrl" | "legend" | "title") {
                continue;
            }
            if !matches!(zone_type, None | Some("") | Some("worksheet")) {
                continue;
            }
            used_worksheets.insert(ws_name);
        }
        let dash_name = dashboard
            .attribute("name")
            .filter(|s| !s.is_empty())
            .unwrap_or("Dashboard Sin Nombre");
        let dash_hidden = dashboard
            .attribute("hidden")
            .is_some_and(|h| h.trim().eq_ignore_ascii_case("true"))
            || hidden_dashboards.contains(dash_name);
        if !dash_hidden {
            dashboards.push(dash_name);
        }
    }

    let fallback_order = dashboard_order.len();
    dashboards.sort_by_key(|name| dashboard_order.get(name).copied().unwrap_or(fallback_order));

    let mut expected = Vec::new();
    let mut seen = HashSet::new();
    for dash_name in dashboards {
        if seen.insert(dash_name) {
            expected.push(dash_name.to_owned());
        }
    }

    for worksheet in worksheet_nodes {
        let Some(name) = worksheet.attribute("name") else {
            continue;
        };
        if name.is_empty() || used_worksheets.contains(name) {
            continue;
        }
        let ws_hidden = worksheet
            .attribute("hidden")
            .is_some_and(|h| h.trim().eq_ignore_ascii_case("true"))
            || hidden_worksheets.contains(name);
        if ws_hidden {
            continue;
        }
        if name.starts_with("tooltip")
            || name.starts_with("Tooltip")
            || name.starts_with("__")
            || name.starts_with("TOOLTIP")
        {
            continue;
        }
        if seen.insert(name) {
            expected.push(name.to_owned());
        }
    }

    Ok(expected)
}

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if val.len() > max_len {
        return Err("string_budget");
    }
    Ok(val)
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    Ok(items)
}

fn req_str_vec(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let items = req_array(obj, key)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_string_field");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn req_opt_str_vec(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Vec<Option<String>>, &'static str> {
    let items = req_array(obj, key)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::Null => out.push(None),
            Value::String(s) => {
                if s.len() > MAX_STRING {
                    return Err("string_budget");
                }
                out.push(Some(s.clone()));
            }
            _ => return Err("bad_string_field"),
        }
    }
    Ok(out)
}

fn dispatch(input: &[u8]) -> Result<Value, &'static str> {
    if input.is_empty() || input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let root = dataviz_json::parse(input, &limits)?;
    let Some(obj) = root.as_object() else {
        return Err("request_not_object");
    };
    if req_str(obj, "protocol", 64)? != PROTOCOL {
        return Err("bad_protocol");
    }
    match req_str(obj, "op", 64)? {
        "cargar_hojas" => {
            let defaults = if obj.contains_key("default_sheets") {
                require_keys(
                    obj,
                    &[
                        "protocol",
                        "op",
                        "override_exists",
                        "override_readable",
                        "override_text",
                        "default_sheets",
                    ],
                )?;
                Some(req_str_vec(obj, "default_sheets")?)
            } else {
                require_keys(
                    obj,
                    &[
                        "protocol",
                        "op",
                        "override_exists",
                        "override_readable",
                        "override_text",
                    ],
                )?;
                None
            };
            let override_exists = req_bool(obj, "override_exists")?;
            let override_readable = req_bool(obj, "override_readable")?;
            let override_text = req_str(obj, "override_text", MAX_STRING)?;
            let hojas = cargar_hojas(override_exists, override_readable, override_text, defaults);
            Ok(envelope("ok", json!({ "hojas": hojas })))
        }
        "normalizar" => {
            require_keys(obj, &["protocol", "op", "nombre"])?;
            let nombre = req_str(obj, "nombre", MAX_STRING)?;
            Ok(envelope("ok", json!({ "normalizado": normalizar(nombre) })))
        }
        "obtener_hojas_faltantes" => {
            let esperadas = if obj.contains_key("hojas_esperadas") {
                require_keys(obj, &["protocol", "op", "hojas_creadas", "hojas_esperadas"])?;
                req_str_vec(obj, "hojas_esperadas")?
            } else {
                require_keys(obj, &["protocol", "op", "hojas_creadas"])?;
                default_hojas_genericas()
            };
            let creadas = req_opt_str_vec(obj, "hojas_creadas")?;
            let faltantes = obtener_hojas_faltantes(&creadas, &esperadas);
            Ok(envelope("ok", json!({ "faltantes": faltantes })))
        }
        "obtener_hojas_extras" => {
            let esperadas = if obj.contains_key("hojas_esperadas") {
                require_keys(obj, &["protocol", "op", "hojas_creadas", "hojas_esperadas"])?;
                req_str_vec(obj, "hojas_esperadas")?
            } else {
                require_keys(obj, &["protocol", "op", "hojas_creadas"])?;
                default_hojas_genericas()
            };
            let creadas = req_opt_str_vec(obj, "hojas_creadas")?;
            let extras = obtener_hojas_extras(&creadas, &esperadas);
            Ok(envelope("ok", json!({ "extras": extras })))
        }
        "extraer_hojas_esperadas" => {
            require_keys(obj, &["protocol", "op", "xml"])?;
            let xml = req_str(obj, "xml", MAX_XML_BYTES)?;
            let hojas = extraer_hojas_esperadas(xml)?;
            Ok(envelope("ok", json!({ "hojas": hojas })))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({ "reason": reason })),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
