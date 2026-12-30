use crate::json::JVal;
use dataviz_pycompat::casefold as casefold_str;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.visual_rubric.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_ITEMS: usize = 262_144;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const WORK_BUDGET: u64 = 20_000_000;

pub const DESIGN_EQUIVALENCE_THRESHOLD: f64 = 95.0;
pub const P0_GEOMETRY_IOU_THRESHOLD: f64 = 0.5;
pub const HIGH_MARK_COUNT: usize = 5000;

const DIMENSION_ORDER: [&str; 6] = [
    "layout",
    "densidad",
    "color",
    "titulos",
    "interaccion",
    "fidelidad_al_origen",
];

const INTRINSIC_DIMENSIONS: [&str; 4] = ["layout", "densidad", "titulos", "interaccion"];

const FIDELITY_WEIGHTS: [(&str, f64); 6] = [
    ("visual_coverage_ratio", 0.3),
    ("kind_match_ratio", 0.15),
    ("geometry_iou_mean", 0.15),
    ("marks_ratio_median", 0.1),
    ("title_match_ratio", 0.2),
    ("color_role_match_ratio", 0.1),
];

#[derive(Debug)]
pub enum Fail {
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

pub fn reject<T>(code: &'static str) -> Res<T> {
    Err(Fail::Reject(code))
}

pub struct Work {
    remaining: u64,
    deadline: Instant,
    ticks: u32,
}

impl Work {
    pub fn new(budget: u64, deadline: Instant) -> Self {
        Self {
            remaining: budget,
            deadline,
            ticks: 0,
        }
    }

    pub fn tick(&mut self) -> Res<()> {
        if self.remaining == 0 {
            return reject("work_budget");
        }
        self.remaining -= 1;
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(256) && Instant::now() > self.deadline {
            return reject("deadline");
        }
        Ok(())
    }
}

pub struct DimensionScore {
    pub dimension: &'static str,
    pub status: &'static str,
    pub score: Option<f64>,
    pub cause: Option<String>,
    pub observations: Vec<(String, JVal)>,
}

impl DimensionScore {
    pub fn to_jval(&self) -> JVal {
        JVal::Object(vec![
            ("dimension".to_owned(), JVal::Str(self.dimension.to_owned())),
            ("status".to_owned(), JVal::Str(self.status.to_owned())),
            (
                "score".to_owned(),
                match self.score {
                    Some(v) => JVal::Float(v),
                    None => JVal::Null,
                },
            ),
            (
                "cause".to_owned(),
                match &self.cause {
                    Some(c) => JVal::Str(c.clone()),
                    None => JVal::Null,
                },
            ),
            (
                "observations".to_owned(),
                JVal::Object(self.observations.clone()),
            ),
        ])
    }

    fn get_obs(&self, key: &str) -> Option<&JVal> {
        self.observations
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

pub fn py_round(value: f64, digits: u32) -> Res<f64> {
    if !value.is_finite() {
        return reject("nonfinite_float");
    }
    if value == 0.0 {
        return Ok(value);
    }
    let negative = value.is_sign_negative();
    let abs = value.abs();
    if abs >= 9_007_199_254_740_992.0 {
        return Ok(value);
    }
    let bits = abs.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mant, exp2) = if exp_bits == 0 {
        (frac, -1074i32)
    } else {
        ((1u64 << 52) | frac, exp_bits - 1075)
    };
    let scale = 10u128.pow(digits);
    let num = (mant as u128) * scale;
    let shift = (-exp2) as u32;
    let q = if shift == 0 {
        num
    } else if shift > 113 {
        0
    } else {
        let mask = (1u128 << shift) - 1;
        let rem = num & mask;
        let half = 1u128 << (shift - 1);
        let mut q = num >> shift;
        if rem > half || (rem == half && (q & 1) == 1) {
            q += 1;
        }
        q
    };
    if q == 0 {
        return Ok(if negative { -0.0 } else { 0.0 });
    }
    let text = if digits == 0 {
        if negative {
            format!("-{q}")
        } else {
            format!("{q}")
        }
    } else if negative {
        format!("-{q}e-{digits}")
    } else {
        format!("{q}e-{digits}")
    };
    let rounded: f64 = text.parse().map_err(|_| Fail::Reject("round_parse"))?;
    if !rounded.is_finite() {
        return reject("nonfinite_float");
    }
    Ok(rounded)
}

pub fn py_str_f64(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".to_owned()
        } else {
            "0.0".to_owned()
        };
    }
    let negative = value < 0.0;
    let science = format!("{:e}", value.abs());
    let split = science.split_once('e').unwrap_or(("0", "0"));
    let mantissa = split.0;
    let exponent: i32 = split.1.parse().unwrap_or(0);
    let mut digits = String::with_capacity(mantissa.len());
    for character in mantissa.chars() {
        if character != '.' && character != '-' {
            digits.push(character);
        }
    }
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if (-4..16).contains(&exponent) {
        let count = digits.len() as i32;
        if exponent < 0 {
            out.push_str("0.");
            for _ in 0..(-exponent - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if exponent + 1 >= count {
            out.push_str(&digits);
            for _ in 0..(exponent + 1 - count) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            let cut = (exponent + 1) as usize;
            out.push_str(&digits[..cut]);
            out.push('.');
            out.push_str(&digits[cut..]);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exponent < 0 {
            out.push('-');
        } else {
            out.push('+');
        }
        let magnitude = exponent.abs();
        if magnitude < 10 {
            out.push('0');
        }
        out.push_str(&magnitude.to_string());
    }
    out
}

fn is_py_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\x1c'..='\x1f')
}

fn py_truthy(val: &JVal) -> bool {
    match val {
        JVal::Null => false,
        JVal::Bool(b) => *b,
        JVal::Int(s) => s != "0",
        JVal::Float(f) => *f != 0.0,
        JVal::Str(s) => !s.is_empty(),
        JVal::Array(a) => !a.is_empty(),
        JVal::Object(o) => !o.is_empty(),
    }
}

fn py_or_empty_str(val: Option<&JVal>) -> Res<String> {
    let Some(v) = val else {
        return Ok(String::new());
    };
    if !py_truthy(v) {
        return Ok(String::new());
    }
    match v {
        JVal::Bool(true) => Ok("True".to_owned()),
        JVal::Int(s) => Ok(s.clone()),
        JVal::Float(f) => Ok(py_str_f64(*f)),
        JVal::Str(s) => Ok(s.clone()),
        JVal::Null | JVal::Bool(false) => Ok(String::new()),
        JVal::Array(_) | JVal::Object(_) => reject("non_scalar_text"),
    }
}

fn py_text(val: Option<&JVal>) -> Res<String> {
    let raw = py_or_empty_str(val)?;
    Ok(raw.trim_matches(is_py_whitespace).to_owned())
}

fn py_render_text(raw: &str) -> String {
    let mut out = String::new();
    for part in raw.split(is_py_whitespace) {
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

fn is_exempt_kind(kind: &str) -> bool {
    kind == "slicer" || kind == "text_box"
}

fn parse_py_float_str(raw: &str) -> Option<f64> {
    let trimmed = raw.trim_matches(is_py_whitespace);
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = if trimmed.contains('_') {
        let mut s = String::with_capacity(trimmed.len());
        let bytes = trimmed.as_bytes();
        let mut prev_digit = false;
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'_' {
                let next_digit = bytes.get(idx + 1).is_some_and(|c| c.is_ascii_digit());
                if !prev_digit || !next_digit {
                    return None;
                }
            } else {
                prev_digit = b.is_ascii_digit();
                s.push(b as char);
            }
        }
        s
    } else {
        trimmed.to_owned()
    };
    let lower = clean.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return None;
    }
    clean.parse::<f64>().ok()
}

fn py_float_field(val: &JVal) -> Res<Option<f64>> {
    match val {
        JVal::Bool(b) => Ok(Some(if *b { 1.0 } else { 0.0 })),
        JVal::Float(f) => {
            if !f.is_finite() {
                return reject("nonfinite_float");
            }
            Ok(Some(*f))
        }
        JVal::Int(s) => {
            let f: f64 = s.parse().map_err(|_| Fail::Reject("float_overflow"))?;
            if !f.is_finite() {
                return reject("float_overflow");
            }
            Ok(Some(f))
        }
        JVal::Str(s) => match parse_py_float_str(s) {
            Some(f) if f.is_finite() => Ok(Some(f)),
            Some(_) => reject("nonfinite_float"),
            None => Ok(None),
        },
        JVal::Null | JVal::Array(_) | JVal::Object(_) => Ok(None),
    }
}

type Rect = (f64, f64, f64, f64);

fn rect_of(visual: &[(String, JVal)]) -> Res<Option<Rect>> {
    let Some((_, geom_val)) = visual.iter().find(|(k, _)| k == "geometry") else {
        return Ok(None);
    };
    let Some(geom) = geom_val.as_object() else {
        return Ok(None);
    };
    let Some(xv) = geom.iter().find(|(k, _)| k == "x").map(|(_, v)| v) else {
        return Ok(None);
    };
    let Some(yv) = geom.iter().find(|(k, _)| k == "y").map(|(_, v)| v) else {
        return Ok(None);
    };
    let Some(wv) = geom.iter().find(|(k, _)| k == "width").map(|(_, v)| v) else {
        return Ok(None);
    };
    let Some(hv) = geom.iter().find(|(k, _)| k == "height").map(|(_, v)| v) else {
        return Ok(None);
    };
    let Some(x) = py_float_field(xv)? else {
        return Ok(None);
    };
    let Some(y) = py_float_field(yv)? else {
        return Ok(None);
    };
    let Some(w) = py_float_field(wv)? else {
        return Ok(None);
    };
    let Some(h) = py_float_field(hv)? else {
        return Ok(None);
    };
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    Ok(Some((x, y, w, h)))
}

fn intersection(a: Rect, b: Rect) -> f64 {
    let x1 = a.0.max(b.0);
    let y1 = a.1.max(b.1);
    let x2 = (a.0 + a.2).min(b.0 + b.2);
    let y2 = (a.1 + a.3).min(b.1 + b.3);
    (x2 - x1).max(0.0) * (y2 - y1).max(0.0)
}

fn iou(a: Rect, b: Rect) -> f64 {
    let inter = intersection(a, b);
    let union = a.2 * a.3 + b.2 * b.3 - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

fn marks_by_name<'a>(
    results_visuals: &'a [(String, JVal)],
    work: &mut Work,
) -> Res<HashMap<&'a str, usize>> {
    let mut marks = HashMap::new();
    for (name, columns) in results_visuals {
        work.tick()?;
        let mut best = 0;
        for (_, values) in columns.as_object().unwrap_or_default() {
            work.tick()?;
            best = best.max(values.as_array().map_or(0, <[JVal]>::len));
        }
        marks.entry(name.as_str()).or_insert(best);
    }
    Ok(marks)
}

fn get_visual_obj<'a>(val: &'a JVal, err: &'static str) -> Res<&'a [(String, JVal)]> {
    val.as_object().ok_or(Fail::Reject(err))
}

fn obj_get<'a>(pairs: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn visual_name_direct(visual: &[(String, JVal)]) -> Res<String> {
    match obj_get(visual, "name") {
        None => Ok(String::new()),
        Some(JVal::Str(s)) => Ok(s.clone()),
        Some(_) => reject("invalid_visual_name"),
    }
}

pub fn score_layout(visuals: &[JVal], work: &mut Work) -> Res<DimensionScore> {
    if visuals.is_empty() {
        return Ok(DimensionScore {
            dimension: "layout",
            status: "not_evaluable",
            score: None,
            cause: Some("payload sin visuales: no hay geometría que evaluar".to_owned()),
            observations: Vec::new(),
        });
    }
    let mut valid = Vec::new();
    for visual in visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        if let Some(rect) = rect_of(obj)? {
            valid.push(rect);
        }
    }
    let valid_ratio = (valid.len() as f64) / (visuals.len() as f64);
    if valid.is_empty() {
        return Ok(DimensionScore {
            dimension: "layout",
            status: "not_evaluable",
            score: None,
            cause: Some(
                "ningún visual declara geometría válida (x, y, width, height positivos)".to_owned(),
            ),
            observations: vec![("valid_geometry_ratio".to_owned(), JVal::Float(0.0))],
        });
    }
    let mut total_area = 0.0f64;
    for (_, _, w, h) in &valid {
        total_area += w * h;
    }
    let mut overlap_area = 0.0f64;
    for i in 0..valid.len() {
        for j in (i + 1)..valid.len() {
            work.tick()?;
            overlap_area += intersection(valid[i], valid[j]);
        }
    }
    let overlap_index = if total_area > 0.0 {
        (overlap_area / total_area).min(1.0)
    } else {
        0.0
    };
    let score = 100.0 * valid_ratio * (1.0 - overlap_index);
    Ok(DimensionScore {
        dimension: "layout",
        status: "scored",
        score: Some(py_round(score, 2)?),
        cause: None,
        observations: vec![
            (
                "valid_geometry_ratio".to_owned(),
                JVal::Float(py_round(valid_ratio, 4)?),
            ),
            (
                "overlap_index".to_owned(),
                JVal::Float(py_round(overlap_index, 4)?),
            ),
            (
                "visuals_total".to_owned(),
                JVal::Int(visuals.len().to_string()),
            ),
        ],
    })
}

pub fn score_density(
    visuals: &[JVal],
    results_visuals: Option<&[(String, JVal)]>,
    work: &mut Work,
) -> Res<DimensionScore> {
    let Some(res_vis) = results_visuals else {
        return Ok(DimensionScore {
            dimension: "densidad",
            status: "not_evaluable",
            score: None,
            cause: Some(
                "payload sin results.visuals: no hay conteo de marcas disponible".to_owned(),
            ),
            observations: Vec::new(),
        });
    };
    let mut bearing = Vec::new();
    for visual in visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        let kind = py_text(obj_get(obj, "kind"))?;
        if !is_exempt_kind(&kind) {
            bearing.push(obj);
        }
    }
    if bearing.is_empty() {
        return Ok(DimensionScore {
            dimension: "densidad",
            status: "not_evaluable",
            score: None,
            cause: Some(
                "sin visuales portadores de marcas (sólo slicers/text_box): densidad no aplicable"
                    .to_owned(),
            ),
            observations: Vec::new(),
        });
    }
    let marks = marks_by_name(res_vis, work)?;
    let mut marks_by_visual: BTreeMap<String, usize> = BTreeMap::new();
    let mut empty_names = Vec::new();
    for obj in &bearing {
        work.tick()?;
        let name = visual_name_direct(obj)?;
        let count = marks.get(name.as_str()).copied().unwrap_or(0);
        if count == 0 {
            empty_names.push(name.clone());
        }
        marks_by_visual.insert(name, count);
    }
    empty_names.sort();
    let mut dense_pairs = Vec::new();
    let mut marks_pairs = Vec::new();
    let mut max_marks = 0usize;
    for (name, count) in &marks_by_visual {
        if *count > HIGH_MARK_COUNT {
            dense_pairs.push((name.clone(), JVal::Int(count.to_string())));
        }
        if *count > max_marks {
            max_marks = *count;
        }
        marks_pairs.push((name.clone(), JVal::Int(count.to_string())));
    }
    let empty_count = empty_names.len();
    let score = 100.0 * (1.0 - (empty_count as f64) / (bearing.len() as f64));
    Ok(DimensionScore {
        dimension: "densidad",
        status: "scored",
        score: Some(py_round(score, 2)?),
        cause: None,
        observations: vec![
            (
                "mark_bearing_visuals".to_owned(),
                JVal::Int(bearing.len().to_string()),
            ),
            (
                "empty_mark_visuals".to_owned(),
                JVal::Int(empty_count.to_string()),
            ),
            (
                "empty_visual_names".to_owned(),
                JVal::Array(empty_names.into_iter().map(JVal::Str).collect()),
            ),
            ("marks_por_visual".to_owned(), JVal::Object(marks_pairs)),
            ("max_marks".to_owned(), JVal::Int(max_marks.to_string())),
            ("high_density_visuals".to_owned(), JVal::Object(dense_pairs)),
            (
                "high_density_threshold".to_owned(),
                JVal::Int(HIGH_MARK_COUNT.to_string()),
            ),
        ],
    })
}

pub fn score_titles(visuals: &[JVal], work: &mut Work) -> Res<DimensionScore> {
    let mut required = Vec::new();
    for visual in visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        let kind = py_text(obj_get(obj, "kind"))?;
        if !is_exempt_kind(&kind) {
            required.push(obj);
        }
    }
    if required.is_empty() {
        return Ok(DimensionScore {
            dimension: "titulos",
            status: "not_evaluable",
            score: None,
            cause: Some("sin visuales que exijan título (sólo slicers/text_box)".to_owned()),
            observations: Vec::new(),
        });
    }
    let mut untitled = Vec::new();
    for obj in &required {
        work.tick()?;
        let title = py_text(obj_get(obj, "title"))?;
        if title.is_empty() {
            untitled.push(visual_name_direct(obj)?);
        }
    }
    let score = 100.0 * (1.0 - (untitled.len() as f64) / (required.len() as f64));
    untitled.sort();
    let untitled_vals = untitled.into_iter().map(JVal::Str).collect();
    Ok(DimensionScore {
        dimension: "titulos",
        status: "scored",
        score: Some(py_round(score, 2)?),
        cause: None,
        observations: vec![
            (
                "required_visuals".to_owned(),
                JVal::Int(required.len().to_string()),
            ),
            ("untitled_visuals".to_owned(), JVal::Array(untitled_vals)),
        ],
    })
}

pub fn score_color(visuals: &[JVal], work: &mut Work) -> Res<DimensionScore> {
    let mut required = Vec::new();
    for visual in visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        let kind = py_text(obj_get(obj, "kind"))?;
        if !is_exempt_kind(&kind) {
            required.push(obj);
        }
    }
    if required.is_empty() {
        return Ok(DimensionScore {
            dimension: "color",
            status: "not_evaluable",
            score: None,
            cause: Some("sin visuales que porten color (sólo slicers/text_box)".to_owned()),
            observations: Vec::new(),
        });
    }
    let mut with_role = 0usize;
    for obj in &required {
        work.tick()?;
        if let Some(roles_val) = obj_get(obj, "data_roles")
            && let Some(roles) = roles_val.as_object()
        {
            let has_color = obj_get(roles, "color").is_some_and(py_truthy);
            let has_series = obj_get(roles, "series").is_some_and(py_truthy);
            if has_color || has_series {
                with_role += 1;
            }
        }
    }
    let coverage = (with_role as f64) / (required.len() as f64);
    Ok(DimensionScore {
        dimension: "color",
        status: "requires_manual_review",
        score: None,
        cause: Some(
            "la paleta efectiva requiere captura renderizada contra el oráculo (operador Luna); desde metadatos sólo es computable la cobertura de roles color/series, que no mide calidad cromática".to_owned(),
        ),
        observations: vec![
            (
                "color_role_coverage".to_owned(),
                JVal::Float(py_round(coverage, 4)?),
            ),
            (
                "visuals_with_color_role".to_owned(),
                JVal::Int(with_role.to_string()),
            ),
            (
                "required_visuals".to_owned(),
                JVal::Int(required.len().to_string()),
            ),
        ],
    })
}

pub fn score_interaction(
    visuals: &[JVal],
    interactions: Option<&[JVal]>,
    work: &mut Work,
) -> Res<DimensionScore> {
    let mut names = HashSet::new();
    let mut slicers = 0usize;
    for visual in visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        names.insert(py_text(obj_get(obj, "name"))?);
        if py_text(obj_get(obj, "kind"))? == "slicer" {
            slicers += 1;
        }
    }
    let declared = interactions.unwrap_or(&[]);
    if declared.is_empty() && slicers == 0 {
        return Ok(DimensionScore {
            dimension: "interaccion",
            status: "not_evaluable",
            score: None,
            cause: Some(
                "payload sin interacciones ni slicers declarados: no distinguible entre ausencia legítima y pérdida".to_owned(),
            ),
            observations: Vec::new(),
        });
    }
    if declared.is_empty() {
        return Ok(DimensionScore {
            dimension: "interaccion",
            status: "scored",
            score: Some(100.0),
            cause: None,
            observations: vec![
                (
                    "declared_interactions".to_owned(),
                    JVal::Int("0".to_owned()),
                ),
                ("slicers".to_owned(), JVal::Int(slicers.to_string())),
                (
                    "unresolved_interactions".to_owned(),
                    JVal::Int("0".to_owned()),
                ),
            ],
        });
    }
    let mut unresolved = Vec::new();
    for (index, item) in declared.iter().enumerate() {
        work.tick()?;
        let obj = get_visual_obj(item, "invalid_interaction")?;
        let source = py_text(obj_get(obj, "source"))?;
        let target = py_text(obj_get(obj, "target"))?;
        if !names.contains(&source) || !names.contains(&target) {
            let name = py_text(obj_get(obj, "name"))?;
            if name.is_empty() {
                unresolved.push(format!("index_{index}"));
            } else {
                unresolved.push(name);
            }
        }
    }
    let score = 100.0 * (1.0 - (unresolved.len() as f64) / (declared.len() as f64));
    unresolved.sort();
    let unresolved_count = unresolved.len();
    let unresolved_vals = unresolved.into_iter().map(JVal::Str).collect();
    Ok(DimensionScore {
        dimension: "interaccion",
        status: "scored",
        score: Some(py_round(score, 2)?),
        cause: None,
        observations: vec![
            (
                "declared_interactions".to_owned(),
                JVal::Int(declared.len().to_string()),
            ),
            ("slicers".to_owned(), JVal::Int(slicers.to_string())),
            (
                "unresolved_interactions".to_owned(),
                JVal::Int(unresolved_count.to_string()),
            ),
            ("unresolved_names".to_owned(), JVal::Array(unresolved_vals)),
        ],
    })
}

fn color_role(visual: &[(String, JVal)]) -> Res<Option<String>> {
    let Some(roles_val) = obj_get(visual, "data_roles") else {
        return Ok(None);
    };
    let Some(roles) = roles_val.as_object() else {
        return Ok(None);
    };
    for key in ["color", "series"] {
        let value = py_text(obj_get(roles, key))?;
        if !value.is_empty() {
            return Ok(Some(format!("{key}:{value}")));
        }
    }
    Ok(None)
}

fn extract_plan_visuals(payload: &[(String, JVal)]) -> Res<&[JVal]> {
    let Some(plan_val) = obj_get(payload, "plan") else {
        return Ok(&[]);
    };
    if matches!(plan_val, JVal::Null) {
        return Ok(&[]);
    }
    let Some(plan) = plan_val.as_object() else {
        return reject("invalid_plan");
    };
    let Some(vis_val) = obj_get(plan, "visuals") else {
        return Ok(&[]);
    };
    if matches!(vis_val, JVal::Null) {
        return Ok(&[]);
    }
    vis_val.as_array().ok_or(Fail::Reject("invalid_visuals"))
}

fn extract_results_visuals_nonempty(payload: &[(String, JVal)]) -> Res<Option<&[(String, JVal)]>> {
    let Some(res_val) = obj_get(payload, "results") else {
        return Ok(None);
    };
    if matches!(res_val, JVal::Null) {
        return Ok(None);
    }
    let Some(res) = res_val.as_object() else {
        return reject("invalid_results");
    };
    let Some(vis_val) = obj_get(res, "visuals") else {
        return Ok(None);
    };
    if matches!(vis_val, JVal::Null) {
        return Ok(None);
    }
    let Some(vis) = vis_val.as_object() else {
        return reject("invalid_results_visuals");
    };
    if vis.is_empty() {
        Ok(None)
    } else {
        Ok(Some(vis))
    }
}

struct Pair<'a> {
    name: String,
    reference: &'a [(String, JVal)],
    reference_rect: Option<Rect>,
    actual: &'a [(String, JVal)],
}

pub fn score_fidelity(
    reference_payload: Option<&[(String, JVal)]>,
    actual_payload: Option<&[(String, JVal)]>,
    work: &mut Work,
) -> Res<DimensionScore> {
    let Some(ref_payload) = reference_payload else {
        return Ok(DimensionScore {
            dimension: "fidelidad_al_origen",
            status: "requires_manual_review",
            score: None,
            cause: Some(
                "sin oráculo del origen (metadatos Tableau/Power BI o captura del operador) comparable: la fidelidad no se infiere ni se da por buena".to_owned(),
            ),
            observations: Vec::new(),
        });
    };
    let reference_visuals = extract_plan_visuals(ref_payload)?;
    let actual_visuals = match actual_payload {
        Some(p) => extract_plan_visuals(p)?,
        None => &[],
    };
    if reference_visuals.is_empty() {
        return Ok(DimensionScore {
            dimension: "fidelidad_al_origen",
            status: "not_evaluable",
            score: None,
            cause: Some("el oráculo de referencia no declara visuales".to_owned()),
            observations: Vec::new(),
        });
    }

    let mut actual_by_name: HashMap<String, Vec<&[(String, JVal)]>> = HashMap::new();
    for visual in actual_visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        let name = py_text(obj_get(obj, "name"))?;
        actual_by_name.entry(name).or_default().push(obj);
    }

    let mut reference_by_name: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for visual in reference_visuals {
        work.tick()?;
        let obj = get_visual_obj(visual, "invalid_visual")?;
        let name = py_text(obj_get(obj, "name"))?;
        let rect = rect_of(obj)?;
        reference_by_name.entry(name).or_default().push((obj, rect));
    }

    let mut matched: Vec<Pair<'_>> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for (name, references) in reference_by_name {
        let mut candidates = actual_by_name.remove(&name).unwrap_or_default().into_iter();
        for (reference, reference_rect) in references {
            match candidates.next() {
                Some(actual) => matched.push(Pair {
                    name: name.clone(),
                    reference,
                    reference_rect,
                    actual,
                }),
                None => missing.push(name.clone()),
            }
        }
    }
    let extra_visuals = actual_visuals.len() - matched.len();

    let coverage = (matched.len() as f64) / (reference_visuals.len() as f64);

    let mut kind_paired = 0usize;
    let mut kind_matches = 0usize;
    for pair in &matched {
        work.tick()?;
        let ref_kind = py_text(obj_get(pair.reference, "kind"))?;
        if !ref_kind.is_empty() {
            kind_paired += 1;
            let act_kind = py_text(obj_get(pair.actual, "kind"))?;
            if act_kind == ref_kind {
                kind_matches += 1;
            }
        }
    }
    let kind_ratio = if kind_paired == 0 {
        None
    } else {
        Some((kind_matches as f64) / (kind_paired as f64))
    };

    let mut ious: Vec<f64> = Vec::new();
    for pair in &matched {
        work.tick()?;
        if let Some(ref_rect) = pair.reference_rect
            && let Some(act_rect) = rect_of(pair.actual)?
        {
            ious.push(iou(ref_rect, act_rect));
        }
    }
    let iou_mean = if ious.is_empty() {
        None
    } else {
        let sum: f64 = ious.iter().copied().sum();
        Some(sum / (ious.len() as f64))
    };

    let reference_results = extract_results_visuals_nonempty(ref_payload)?;
    let actual_results = match actual_payload {
        Some(p) => extract_results_visuals_nonempty(p)?,
        None => None,
    };

    let mut mark_density_by_visual: Vec<JVal> = Vec::new();
    let mut mark_density_reductions: Vec<JVal> = Vec::new();
    let mut mark_ratios: Vec<f64> = Vec::new();

    if let (Some(ref_res), Some(act_res)) = (reference_results, actual_results) {
        let reference_counts = marks_by_name(ref_res, work)?;
        let actual_counts = marks_by_name(act_res, work)?;
        for pair in &matched {
            work.tick()?;
            let name = pair.name.as_str();
            let reference_marks = reference_counts.get(name).copied().unwrap_or(0);
            let actual_marks = actual_counts.get(name).copied().unwrap_or(0);
            if reference_marks > 0 {
                let ratio = ((actual_marks as f64) / (reference_marks as f64)).min(1.0);
                let rounded_ratio = py_round(ratio, 4)?;
                let reduced = actual_marks < reference_marks;
                let item = JVal::Object(vec![
                    ("visual".to_owned(), JVal::Str(pair.name.clone())),
                    (
                        "source_mark_count".to_owned(),
                        JVal::Int(reference_marks.to_string()),
                    ),
                    (
                        "rendered_mark_count".to_owned(),
                        JVal::Int(actual_marks.to_string()),
                    ),
                    ("ratio".to_owned(), JVal::Float(rounded_ratio)),
                    (
                        "classification".to_owned(),
                        JVal::Str(if reduced {
                            "approximation".to_owned()
                        } else {
                            "scored".to_owned()
                        }),
                    ),
                    (
                        "review_status".to_owned(),
                        if reduced {
                            JVal::Str("requires_manual_review".to_owned())
                        } else {
                            JVal::Null
                        },
                    ),
                ]);
                mark_ratios.push(rounded_ratio);
                if reduced {
                    mark_density_reductions.push(item.clone());
                }
                mark_density_by_visual.push(item);
            }
        }
    }

    let marks_median = if mark_ratios.is_empty() {
        None
    } else {
        let mut sorted = mark_ratios.clone();
        sorted.sort_by(f64::total_cmp);
        Some(sorted[sorted.len() / 2])
    };

    let mut title_pairs = 0usize;
    let mut title_matches = 0usize;
    let mut title_mismatches: Vec<(String, String, String)> = Vec::new();
    for pair in &matched {
        work.tick()?;
        let ref_title_raw = py_text(obj_get(pair.reference, "title"))?;
        if ref_title_raw.is_empty() {
            continue;
        }
        title_pairs += 1;
        let act_title_raw = py_text(obj_get(pair.actual, "title"))?;
        let ref_title = py_render_text(&ref_title_raw);
        let act_title = py_render_text(&act_title_raw);
        if casefold_str(&act_title) == casefold_str(&ref_title) {
            title_matches += 1;
        } else {
            title_mismatches.push((pair.name.clone(), ref_title_raw, act_title_raw));
        }
    }
    let title_ratio = if title_pairs > 0 {
        Some((title_matches as f64) / (title_pairs as f64))
    } else {
        None
    };

    let mut color_pairs = 0usize;
    let mut color_matches = 0usize;
    let mut color_mismatches: Vec<JVal> = Vec::new();
    for pair in &matched {
        work.tick()?;
        let Some(ref_role) = color_role(pair.reference)? else {
            continue;
        };
        color_pairs += 1;
        let act_role = color_role(pair.actual)?;
        if act_role.as_deref() == Some(ref_role.as_str()) {
            color_matches += 1;
        } else {
            color_mismatches.push(JVal::Object(vec![
                ("visual".to_owned(), JVal::Str(pair.name.clone())),
                ("reference".to_owned(), JVal::Str(ref_role)),
                ("actual".to_owned(), JVal::Str(act_role.unwrap_or_default())),
            ]));
        }
    }
    let color_ratio = if color_pairs > 0 {
        Some((color_matches as f64) / (color_pairs as f64))
    } else {
        None
    };

    let mut p0_breaches: Vec<JVal> = Vec::new();
    for name in &missing {
        p0_breaches.push(JVal::Object(vec![
            ("type".to_owned(), JVal::Str("missing_visual".to_owned())),
            ("visual".to_owned(), JVal::Str(name.clone())),
        ]));
    }
    for pair in &matched {
        work.tick()?;
        let ref_kind = py_text(obj_get(pair.reference, "kind"))?;
        let act_kind = py_text(obj_get(pair.actual, "kind"))?;
        if !ref_kind.is_empty() && ref_kind != act_kind {
            p0_breaches.push(JVal::Object(vec![
                ("type".to_owned(), JVal::Str("kind_mismatch".to_owned())),
                ("visual".to_owned(), JVal::Str(pair.name.clone())),
                ("reference".to_owned(), JVal::Str(ref_kind)),
                ("actual".to_owned(), JVal::Str(act_kind)),
            ]));
        }
        let Some(ref_rect) = pair.reference_rect else {
            continue;
        };
        let act_rect = rect_of(pair.actual)?;
        let visual_iou = match act_rect {
            Some(r) => iou(ref_rect, r),
            None => 0.0,
        };
        if visual_iou < P0_GEOMETRY_IOU_THRESHOLD {
            p0_breaches.push(JVal::Object(vec![
                (
                    "type".to_owned(),
                    JVal::Str("geometry_iou_below_threshold".to_owned()),
                ),
                ("visual".to_owned(), JVal::Str(pair.name.clone())),
                ("iou".to_owned(), JVal::Float(py_round(visual_iou, 4)?)),
                (
                    "threshold".to_owned(),
                    JVal::Float(P0_GEOMETRY_IOU_THRESHOLD),
                ),
            ]));
        }
    }
    let mut title_mismatch_jvals: Vec<JVal> = Vec::with_capacity(title_mismatches.len());
    for (name, ref_t, act_t) in &title_mismatches {
        title_mismatch_jvals.push(JVal::Object(vec![
            ("visual".to_owned(), JVal::Str(name.clone())),
            ("reference".to_owned(), JVal::Str(ref_t.clone())),
            ("actual".to_owned(), JVal::Str(act_t.clone())),
        ]));
        p0_breaches.push(JVal::Object(vec![
            ("type".to_owned(), JVal::Str("title_mismatch".to_owned())),
            ("visual".to_owned(), JVal::Str(name.clone())),
            ("reference".to_owned(), JVal::Str(ref_t.clone())),
            ("actual".to_owned(), JVal::Str(act_t.clone())),
        ]));
    }

    let available_values = [
        Some(coverage),
        kind_ratio,
        iou_mean,
        marks_median,
        title_ratio,
        color_ratio,
    ];
    let mut total_weight = 0.0f64;
    let mut weighted_sum = 0.0f64;
    for ((_, weight), val_opt) in FIDELITY_WEIGHTS.iter().zip(available_values.iter()) {
        if let Some(val) = val_opt {
            total_weight += *weight;
            weighted_sum += (*weight) * (*val);
        }
    }
    let weighted = weighted_sum / total_weight;

    let missing_vals: Vec<JVal> = missing.iter().cloned().map(JVal::Str).collect();
    let mut observations = vec![
        (
            "reference_visuals".to_owned(),
            JVal::Int(reference_visuals.len().to_string()),
        ),
        (
            "actual_visuals".to_owned(),
            JVal::Int(actual_visuals.len().to_string()),
        ),
        (
            "matched_visuals".to_owned(),
            JVal::Int(matched.len().to_string()),
        ),
        (
            "missing_visuals".to_owned(),
            JVal::Int(missing.len().to_string()),
        ),
        ("missing_visual_names".to_owned(), JVal::Array(missing_vals)),
        (
            "extra_visuals".to_owned(),
            JVal::Int(extra_visuals.to_string()),
        ),
        (
            "visual_coverage_ratio".to_owned(),
            JVal::Float(py_round(coverage, 4)?),
        ),
        (
            "kind_match_ratio".to_owned(),
            match kind_ratio {
                Some(v) => JVal::Float(py_round(v, 4)?),
                None => JVal::Null,
            },
        ),
        (
            "kind_paired_visuals".to_owned(),
            JVal::Int(kind_paired.to_string()),
        ),
        (
            "geometry_iou_mean".to_owned(),
            match iou_mean {
                Some(v) => JVal::Float(py_round(v, 4)?),
                None => JVal::Null,
            },
        ),
        (
            "geometry_paired_visuals".to_owned(),
            JVal::Int(ious.len().to_string()),
        ),
        (
            "marks_ratio_median".to_owned(),
            match marks_median {
                Some(v) => JVal::Float(py_round(v, 4)?),
                None => JVal::Null,
            },
        ),
        (
            "marks_paired_visuals".to_owned(),
            JVal::Int(mark_ratios.len().to_string()),
        ),
        (
            "mark_density_by_visual".to_owned(),
            JVal::Array(mark_density_by_visual),
        ),
        (
            "mark_density_reductions".to_owned(),
            JVal::Array(mark_density_reductions.clone()),
        ),
        (
            "mark_density_reduction_count".to_owned(),
            JVal::Int(mark_density_reductions.len().to_string()),
        ),
        (
            "title_match_ratio".to_owned(),
            match title_ratio {
                Some(v) => JVal::Float(py_round(v, 4)?),
                None => JVal::Null,
            },
        ),
        (
            "title_paired_visuals".to_owned(),
            JVal::Int(title_pairs.to_string()),
        ),
        (
            "title_mismatches".to_owned(),
            JVal::Array(title_mismatch_jvals),
        ),
        (
            "color_role_match_ratio".to_owned(),
            match color_ratio {
                Some(v) => JVal::Float(py_round(v, 4)?),
                None => JVal::Null,
            },
        ),
        (
            "color_role_paired_visuals".to_owned(),
            JVal::Int(color_pairs.to_string()),
        ),
        (
            "color_role_mismatches".to_owned(),
            JVal::Array(color_mismatches),
        ),
        (
            "p0_geometry_iou_threshold".to_owned(),
            JVal::Float(P0_GEOMETRY_IOU_THRESHOLD),
        ),
        ("p0_breaches".to_owned(), JVal::Array(p0_breaches.clone())),
        (
            "p0_breach_count".to_owned(),
            JVal::Int(p0_breaches.len().to_string()),
        ),
    ];
    if title_ratio.is_none() {
        observations.push((
            "title_not_evaluable_cause".to_owned(),
            JVal::Str(
                "el oráculo del origen no declara títulos comparables: el componente de diseño de títulos queda not_evaluable".to_owned(),
            ),
        ));
    }
    if color_ratio.is_none() {
        observations.push((
            "color_role_not_evaluable_cause".to_owned(),
            JVal::Str(
                "el oráculo del origen no declara roles color/series: el componente de diseño de codificación cromática queda not_evaluable".to_owned(),
            ),
        ));
    }
    Ok(DimensionScore {
        dimension: "fidelidad_al_origen",
        status: "scored",
        score: Some(py_round(100.0 * weighted, 2)?),
        cause: None,
        observations,
    })
}

fn obs_scalar_str(val: Option<&JVal>) -> String {
    match val {
        None | Some(JVal::Null) => "None".to_owned(),
        Some(JVal::Float(f)) => py_str_f64(*f),
        Some(JVal::Int(s)) => s.clone(),
        Some(JVal::Bool(true)) => "True".to_owned(),
        Some(JVal::Bool(false)) => "False".to_owned(),
        Some(JVal::Str(s)) => s.clone(),
        Some(_) => String::new(),
    }
}

pub fn evaluate_case(
    case_id: &str,
    payload: Option<&[(String, JVal)]>,
    reference_payload: Option<&[(String, JVal)]>,
    work: &mut Work,
) -> Res<JVal> {
    let blocked = match payload {
        None => true,
        Some(p) => {
            if p.is_empty() {
                true
            } else {
                if let Some(plan_val) = obj_get(p, "plan")
                    && !matches!(plan_val, JVal::Null)
                    && plan_val.as_object().is_none()
                {
                    return reject("invalid_plan");
                }
                false
            }
        }
    };

    if blocked {
        let causa = "sin payload ejecutable (caso blocked en el corpus)";
        let dim_pairs: Vec<(String, JVal)> = DIMENSION_ORDER
            .iter()
            .map(|&name| {
                (
                    name.to_owned(),
                    DimensionScore {
                        dimension: name,
                        status: "not_evaluable",
                        score: None,
                        cause: Some(causa.to_owned()),
                        observations: Vec::new(),
                    }
                    .to_jval(),
                )
            })
            .collect();
        return Ok(JVal::Object(vec![
            ("case_id".to_owned(), JVal::Str(case_id.to_owned())),
            ("dimensions".to_owned(), JVal::Object(dim_pairs)),
            ("score_intrinseco".to_owned(), JVal::Null),
            ("score_fidelidad".to_owned(), JVal::Null),
            ("verdict".to_owned(), JVal::Str("blocked".to_owned())),
            (
                "causes".to_owned(),
                JVal::Array(vec![JVal::Str(causa.to_owned())]),
            ),
            ("p0_breaches".to_owned(), JVal::Array(Vec::new())),
        ]));
    }

    let payload_obj = payload.unwrap_or(&[]);
    let plan_obj: &[(String, JVal)] = match obj_get(payload_obj, "plan") {
        Some(JVal::Object(p)) => p,
        _ => &[],
    };
    let visuals: &[JVal] = match obj_get(plan_obj, "visuals") {
        None | Some(JVal::Null) => &[],
        Some(JVal::Array(items)) => items,
        Some(_) => return reject("invalid_visuals"),
    };
    let interactions: Option<&[JVal]> = match obj_get(plan_obj, "interactions") {
        None | Some(JVal::Null) => None,
        Some(JVal::Array(items)) => Some(items),
        Some(_) => return reject("invalid_interactions"),
    };
    let results_visuals: Option<&[(String, JVal)]> = match obj_get(payload_obj, "results") {
        None | Some(JVal::Null) => None,
        Some(JVal::Object(res)) => match obj_get(res, "visuals") {
            None | Some(JVal::Null) => None,
            Some(JVal::Object(rv)) => Some(rv),
            Some(_) => return reject("invalid_results_visuals"),
        },
        Some(_) => return reject("invalid_results"),
    };

    let d_layout = score_layout(visuals, work)?;
    let d_densidad = score_density(visuals, results_visuals, work)?;
    let d_color = score_color(visuals, work)?;
    let d_titulos = score_titles(visuals, work)?;
    let d_interaccion = score_interaction(visuals, interactions, work)?;
    let d_fidelidad = score_fidelity(reference_payload, payload, work)?;

    let dim_list = [
        &d_layout,
        &d_densidad,
        &d_color,
        &d_titulos,
        &d_interaccion,
        &d_fidelidad,
    ];

    let mut intrinsic_scores = Vec::new();
    for name in INTRINSIC_DIMENSIONS {
        let dim = dim_list.iter().find(|d| d.dimension == name).unwrap();
        if dim.status == "scored"
            && let Some(s) = dim.score
        {
            intrinsic_scores.push(s);
        }
    }
    let score_intrinseco = if intrinsic_scores.is_empty() {
        None
    } else {
        let sum: f64 = intrinsic_scores.iter().copied().sum();
        Some(py_round(sum / (intrinsic_scores.len() as f64), 2)?)
    };

    let score_fidelidad = if d_fidelidad.status == "scored" {
        d_fidelidad.score
    } else {
        None
    };

    let mut causes: Vec<String> = Vec::new();
    let mut p0_breaches: Vec<JVal> = Vec::new();
    let verdict: &'static str;

    if d_fidelidad.status != "scored" {
        verdict = "requires_manual_review";
        causes.push(
            d_fidelidad
                .cause
                .clone()
                .unwrap_or_else(|| "fidelidad no evaluable".to_owned()),
        );
    } else {
        if let Some(JVal::Array(breaches)) = d_fidelidad.get_obs("p0_breaches") {
            p0_breaches = breaches.clone();
        }
        let mark_density_reductions: &[JVal] = match d_fidelidad.get_obs("mark_density_reductions")
        {
            Some(JVal::Array(items)) => items,
            _ => &[],
        };
        let mut debiles: Vec<String> = Vec::new();
        for (key, _) in &FIDELITY_WEIGHTS {
            if let Some(JVal::Float(v)) = d_fidelidad.get_obs(key)
                && *v < 1.0
            {
                debiles.push(format!("{key}={}", py_str_f64(*v)));
            }
        }
        if !p0_breaches.is_empty() {
            verdict = "partial";
            let mut breach_types: BTreeSet<String> = BTreeSet::new();
            for breach in &p0_breaches {
                if let Some(t) = breach.get("type").and_then(JVal::as_str) {
                    breach_types.insert(t.to_owned());
                }
            }
            let joined: Vec<String> = breach_types.into_iter().collect();
            causes.push(format!(
                "brechas P0 ({}) que impiden la equivalencia de diseño: {}; sólo el usuario puede aceptarlas por demo (D040)",
                p0_breaches.len(),
                joined.join(", ")
            ));
        } else if !mark_density_reductions.is_empty() {
            verdict = "partial";
            let mut red_parts = Vec::with_capacity(mark_density_reductions.len());
            for item in mark_density_reductions {
                let vis = item.get("visual").and_then(JVal::as_str).unwrap_or("");
                let rat = obs_scalar_str(item.get("ratio"));
                red_parts.push(format!("{vis}={rat}"));
            }
            let median_str = obs_scalar_str(d_fidelidad.get_obs("marks_ratio_median"));
            causes.push(format!(
                "marks_ratio_median={}; reducciones de marcas clasificadas como approximation ({}) requieren revisión manual o aceptación explícita por demo (D040)",
                median_str,
                red_parts.join(", ")
            ));
        } else if score_fidelidad.is_some_and(|s| s >= DESIGN_EQUIVALENCE_THRESHOLD) {
            verdict = "design_equivalence";
        } else {
            verdict = "partial";
            let debiles_str = if debiles.is_empty() {
                "ninguno identificado".to_owned()
            } else {
                debiles.join(", ")
            };
            let fid_str = match score_fidelidad {
                Some(s) => py_str_f64(s),
                None => "None".to_owned(),
            };
            causes.push(format!(
                "fidelidad {} por debajo del umbral de equivalencia de diseño {}; componentes débiles: {}; sólo el usuario puede aceptar la brecha por demo (D040)",
                fid_str,
                py_str_f64(DESIGN_EQUIVALENCE_THRESHOLD),
                debiles_str
            ));
        }
    }

    for name in INTRINSIC_DIMENSIONS {
        let dim = dim_list.iter().find(|d| d.dimension == name).unwrap();
        if dim.status == "not_evaluable" {
            let cause = dim.cause.as_deref().unwrap_or("");
            causes.push(format!("{name}: {cause}"));
        }
    }

    let dim_pairs: Vec<(String, JVal)> = dim_list
        .iter()
        .map(|d| (d.dimension.to_owned(), d.to_jval()))
        .collect();
    let cause_vals: Vec<JVal> = causes.into_iter().map(JVal::Str).collect();

    Ok(JVal::Object(vec![
        ("case_id".to_owned(), JVal::Str(case_id.to_owned())),
        ("dimensions".to_owned(), JVal::Object(dim_pairs)),
        (
            "score_intrinseco".to_owned(),
            match score_intrinseco {
                Some(v) => JVal::Float(v),
                None => JVal::Null,
            },
        ),
        (
            "score_fidelidad".to_owned(),
            match score_fidelidad {
                Some(v) => JVal::Float(v),
                None => JVal::Null,
            },
        ),
        ("verdict".to_owned(), JVal::Str(verdict.to_owned())),
        ("causes".to_owned(), JVal::Array(cause_vals)),
        ("p0_breaches".to_owned(), JVal::Array(p0_breaches)),
    ]))
}
