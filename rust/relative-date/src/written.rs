pub struct Pattern {
    pub tableau: &'static str,
    pub format: &'static str,
    pub order: &'static str,
    pub separator: &'static str,
    pub last: &'static str,
}

const fn pattern(
    tableau: &'static str,
    format: &'static str,
    order: &'static str,
    separator: &'static str,
    last: &'static str,
) -> Pattern {
    Pattern {
        tableau,
        format,
        order,
        separator,
        last,
    }
}

const COMMON: &[Pattern] = &[
    pattern("yyyy-MM-dd", "%Y-%m-%d", "ymd", "-", "-"),
    pattern("yyyy-MM-dd HH:mm:ss", "%Y-%m-%d %H:%M:%S", "ymd", "-", "-"),
    pattern("d-MMM, yyyy", "%-d-%b, %Y", "dmy", "-", ", "),
    pattern("dd-MMM, yyyy", "%d-%b, %Y", "dmy", "-", ", "),
    pattern("d-MMM-yyyy", "%-d-%b-%Y", "dmy", "-", "-"),
    pattern("dd-MMM-yyyy", "%d-%b-%Y", "dmy", "-", "-"),
    pattern("d MMM yyyy", "%-d %b %Y", "dmy", " ", " "),
    pattern("dd MMM yyyy", "%d %b %Y", "dmy", " ", " "),
    pattern("d MMMM yyyy", "%-d %B %Y", "dmy", " ", " "),
    pattern("dd MMMM yyyy", "%d %B %Y", "dmy", " ", " "),
    pattern("MMM d, yyyy", "%b %-d, %Y", "mdy", " ", ", "),
    pattern("MMM dd, yyyy", "%b %d, %Y", "mdy", " ", ", "),
    pattern("MMMM d, yyyy", "%B %-d, %Y", "mdy", " ", ", "),
    pattern("MMMM dd, yyyy", "%B %d, %Y", "mdy", " ", ", "),
];
const US: &[Pattern] = &[
    pattern("M/d/yyyy", "%-m/%-d/%Y", "mdy", "/", "/"),
    pattern("MM/d/yyyy", "%m/%-d/%Y", "mdy", "/", "/"),
    pattern("M/dd/yyyy", "%-m/%d/%Y", "mdy", "/", "/"),
    pattern("MM/dd/yyyy", "%m/%d/%Y", "mdy", "/", "/"),
];
const EU: &[Pattern] = &[
    pattern("d/M/yyyy", "%-d/%-m/%Y", "dmy", "/", "/"),
    pattern("dd/M/yyyy", "%d/%-m/%Y", "dmy", "/", "/"),
    pattern("d/MM/yyyy", "%-d/%m/%Y", "dmy", "/", "/"),
    pattern("dd/MM/yyyy", "%d/%m/%Y", "dmy", "/", "/"),
];

pub fn automatic(locale: &str) -> &'static str {
    match locale.replace('-', "_").to_ascii_lowercase().as_str() {
        "en_us" => "auto_mdy",
        "en_gb" | "en_au" | "en_nz" | "en_ie" | "es_es" | "es_ar" | "es_cl" | "fr_fr" | "de_de"
        | "it_it" | "pt_br" => "auto_dmy",
        _ => "auto",
    }
}

pub fn patterns(mode: &str) -> Vec<&'static Pattern> {
    let extra = match mode {
        "auto" => return COMMON.iter().chain(US).chain(EU).collect(),
        "auto_mdy" => US,
        "auto_dmy" => EU,
        _ => {
            return COMMON
                .iter()
                .chain(US)
                .chain(EU)
                .filter(|p| p.tableau == mode)
                .collect();
        }
    };
    COMMON.iter().chain(extra).collect()
}
