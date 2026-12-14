use crate::json::JVal;
use crate::model::{NumVal, OracleItem, QueryItem, Res, Work, reject};
use std::collections::HashMap;

pub struct ComparisonResult {
    pub visual_id: String,
    pub measure: String,
    pub status: &'static str,
    pub detail: String,
}

impl ComparisonResult {
    pub fn to_jval(&self) -> JVal {
        JVal::Object(vec![
            ("visual_id".to_owned(), JVal::Str(self.visual_id.clone())),
            ("measure".to_owned(), JVal::Str(self.measure.clone())),
            ("status".to_owned(), JVal::Str(self.status.to_owned())),
            ("detail".to_owned(), JVal::Str(self.detail.clone())),
        ])
    }
}

#[derive(Clone, Copy)]
enum Arith {
    Int(i128),
    Float(f64),
}

impl Arith {
    fn from_num(val: &NumVal) -> Self {
        match val {
            NumVal::Bool(b) => Self::Int(if *b { 1 } else { 0 }),
            NumVal::Int(_, n) => Self::Int(*n),
            NumVal::Float(f) => Self::Float(*f),
        }
    }

    fn to_f64(self) -> f64 {
        match self {
            Self::Int(n) => n as f64,
            Self::Float(f) => f,
        }
    }

    fn abs_diff(self, other: Self) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Self::Int((a - b).abs()),
            (a, b) => Self::Float((a.to_f64() - b.to_f64()).abs()),
        }
    }

    fn max_with_one(self) -> Self {
        match self {
            Self::Int(n) => {
                let abs_n = n.abs();
                if abs_n > 1 {
                    Self::Int(abs_n)
                } else {
                    Self::Float(1.0)
                }
            }
            Self::Float(f) => {
                let abs_f = f.abs();
                Self::Float(if abs_f > 1.0 { abs_f } else { 1.0 })
            }
        }
    }

    fn mul(self, other: Self) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Self::Int(a * b),
            (a, b) => Self::Float(a.to_f64() * b.to_f64()),
        }
    }

    fn le(self, other: Self) -> bool {
        match (self, other) {
            (Self::Int(l), Self::Int(r)) => l <= r,
            (Self::Float(l), Self::Float(r)) => l <= r,
            (Self::Int(l), Self::Float(r)) => {
                if !r.is_finite() {
                    r.is_sign_positive()
                } else if r < 0.0 {
                    false
                } else if r >= (1u128 << 126) as f64 {
                    true
                } else {
                    l <= (r.floor() as i128)
                }
            }
            (Self::Float(l), Self::Int(r)) => {
                if !l.is_finite() {
                    l.is_sign_negative()
                } else if r < 0 || l >= (1u128 << 126) as f64 {
                    false
                } else {
                    (l.ceil() as i128) <= r
                }
            }
        }
    }
}

pub fn compare_visual(
    visual_id: &str,
    measure: &str,
    expected_value: Option<&NumVal>,
    tolerance: Option<&NumVal>,
    dax_value: Option<&NumVal>,
) -> Res<ComparisonResult> {
    let Some(exp) = expected_value else {
        return Ok(ComparisonResult {
            visual_id: visual_id.to_owned(),
            measure: measure.to_owned(),
            status: "not_evaluable",
            detail: "missing expected_value".to_owned(),
        });
    };
    let Some(dax) = dax_value else {
        return Ok(ComparisonResult {
            visual_id: visual_id.to_owned(),
            measure: measure.to_owned(),
            status: "not_evaluable",
            detail: "missing dax_value".to_owned(),
        });
    };
    let Some(tol) = tolerance else {
        return reject("invalid_tolerance");
    };
    let exp_arith = Arith::from_num(exp);
    let dax_arith = Arith::from_num(dax);
    let tol_arith = Arith::from_num(tol);
    let lhs = dax_arith.abs_diff(exp_arith);
    let rhs = tol_arith.mul(exp_arith.max_with_one());
    if lhs.le(rhs) {
        Ok(ComparisonResult {
            visual_id: visual_id.to_owned(),
            measure: measure.to_owned(),
            status: "match",
            detail: String::new(),
        })
    } else {
        Ok(ComparisonResult {
            visual_id: visual_id.to_owned(),
            measure: measure.to_owned(),
            status: "mismatch",
            detail: format!("expected={} dax={}", exp.py_str(), dax.py_str()),
        })
    }
}

pub fn compare_corpus(
    oracles: &[OracleItem],
    queries: &[QueryItem],
    results: &HashMap<String, Option<NumVal>>,
    work: &mut Work,
) -> Res<Vec<ComparisonResult>> {
    let mut query_measures: HashMap<&str, Option<&str>> = HashMap::with_capacity(queries.len());
    for q in queries {
        work.tick()?;
        query_measures.insert(q.visual_id.as_str(), q.measure.as_deref());
    }
    let mut out = Vec::with_capacity(oracles.len());
    for oracle in oracles {
        work.tick()?;
        let measure = match oracle.measure.as_deref() {
            Some(m) if !m.is_empty() => m,
            _ => match query_measures.get(oracle.visual_id.as_str()).copied() {
                None => "",
                Some(Some(qm)) => qm,
                Some(None) => return reject("invalid_query_measure"),
            },
        };
        let dax_value = results
            .get(oracle.visual_id.as_str())
            .and_then(Option::as_ref);
        out.push(compare_visual(
            &oracle.visual_id,
            measure,
            oracle.expected_value.as_ref(),
            oracle.tolerance.as_ref(),
            dax_value,
        )?);
    }
    Ok(out)
}
