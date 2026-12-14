use crate::json::JVal;
use crate::model::{Region, Request};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Passed,
    Warning,
    Failed,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Warning => "warning",
            Self::Failed => "failed",
        }
    }
}

struct Measured {
    status: Status,
    mean_difference: f64,
    changed_ratio: f64,
    ink_loss: f64,
}

fn measure(request: &Request, region: &Region) -> Measured {
    let mut difference = 0u64;
    let mut changed = 0u64;
    let mut reference_ink = 0u64;
    let mut actual_ink = 0u64;
    for y in region.y..region.y + region.height {
        for x in region.x..region.x + region.width {
            let offset = (y * request.width + x) * request.channels;
            let left = &request.reference[offset..offset + 3];
            let right = &request.actual[offset..offset + 3];
            let deltas = [
                left[0].abs_diff(right[0]),
                left[1].abs_diff(right[1]),
                left[2].abs_diff(right[2]),
            ];
            difference += deltas.iter().map(|delta| u64::from(*delta)).sum::<u64>();
            if deltas.iter().max().copied().unwrap_or(0) > request.changed_channel_delta {
                changed += 1;
            }
            let left_sum: u32 = left.iter().map(|value| u32::from(*value)).sum();
            let right_sum: u32 = right.iter().map(|value| u32::from(*value)).sum();
            if f64::from(left_sum) / 3.0 < request.background_floor {
                reference_ink += 1;
            }
            if f64::from(right_sum) / 3.0 < request.background_floor {
                actual_ink += 1;
            }
        }
    }
    let pixels = (region.width * region.height) as u64;
    let mean_difference = difference as f64 / (pixels * 3 * 255) as f64;
    let changed_ratio = changed as f64 / pixels as f64;
    let ink_loss = if reference_ink > 0 {
        ((reference_ink as i64 - actual_ink as i64) as f64 / reference_ink as f64).max(0.0)
    } else {
        0.0
    };
    let failed = mean_difference > region.max_mean_difference
        || changed_ratio > region.max_changed_ratio
        || ink_loss > region.max_ink_loss;
    let warning = mean_difference > region.max_mean_difference / 2.0
        || changed_ratio > region.max_changed_ratio / 2.0
        || ink_loss > region.max_ink_loss / 2.0;
    let status = if failed {
        Status::Failed
    } else if warning {
        Status::Warning
    } else {
        Status::Passed
    };
    Measured {
        status,
        mean_difference,
        changed_ratio,
        ink_loss,
    }
}

pub fn compare(request: &Request) -> JVal {
    let measured: Vec<Measured> = request
        .regions
        .iter()
        .map(|region| measure(request, region))
        .collect();
    let page = if measured.iter().any(|item| item.status == Status::Failed) {
        Status::Failed
    } else if measured.iter().any(|item| item.status == Status::Warning) {
        Status::Warning
    } else {
        Status::Passed
    };
    let regions = request
        .regions
        .iter()
        .zip(&measured)
        .map(|(region, item)| {
            JVal::Object(vec![
                ("name".to_owned(), JVal::Str(region.name.clone())),
                (
                    "status".to_owned(),
                    JVal::Str(item.status.as_str().to_owned()),
                ),
                (
                    "mean_difference".to_owned(),
                    JVal::Float(item.mean_difference),
                ),
                ("changed_ratio".to_owned(), JVal::Float(item.changed_ratio)),
                ("ink_loss".to_owned(), JVal::Float(item.ink_loss)),
            ])
        })
        .collect();
    JVal::Object(vec![
        ("page_id".to_owned(), JVal::Str(request.page_id.clone())),
        ("status".to_owned(), JVal::Str(page.as_str().to_owned())),
        ("regions".to_owned(), JVal::Array(regions)),
    ])
}
