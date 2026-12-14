use crate::json::JVal;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

pub const PROTOCOL: &str = "dataviz.visual_similarity.v1";
pub const MAX_BUFFER_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REGIONS: usize = 4096;
pub const MAX_JSON_DEPTH: usize = 4;
pub const MAX_JSON_NODES: usize = MAX_REGIONS * 10 + 32;
pub const MAX_JSON_STRING: usize = MAX_BUFFER_BYTES.div_ceil(3) * 4;
pub const MAX_INT_DIGITS: usize = 20;
const MAX_PIXEL_WORK: usize = 512 * 1024 * 1024;

type Reject = &'static str;

pub struct Region {
    pub name: String,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub max_mean_difference: f64,
    pub max_changed_ratio: f64,
    pub max_ink_loss: f64,
}

pub struct Request {
    pub page_id: String,
    pub width: usize,
    pub channels: usize,
    pub changed_channel_delta: u8,
    pub background_floor: f64,
    pub reference: Vec<u8>,
    pub actual: Vec<u8>,
    pub regions: Vec<Region>,
}

fn exact_keys(value: &JVal, keys: &[&str]) -> Result<(), Reject> {
    let pairs = value.as_object().ok_or("schema")?;
    if pairs.len() == keys.len() && keys.iter().all(|key| value.get(key).is_some()) {
        Ok(())
    } else {
        Err("schema")
    }
}

fn field<'a>(value: &'a JVal, key: &str) -> Result<&'a JVal, Reject> {
    value.get(key).ok_or("schema")
}

fn uint(value: &JVal) -> Result<usize, Reject> {
    match value {
        JVal::Int(raw) => raw.parse::<usize>().map_err(|_| "integer_range"),
        _ => Err("schema"),
    }
}

fn byte(value: &JVal, reason: Reject) -> Result<u8, Reject> {
    u8::try_from(uint(value)?).map_err(|_| reason)
}

fn ratio(value: &JVal) -> Result<f64, Reject> {
    let number = match value {
        JVal::Float(number) => *number,
        JVal::Int(raw) => raw.parse::<i64>().map_err(|_| "invalid_threshold")? as f64,
        _ => return Err("schema"),
    };
    if (0.0..=1.0).contains(&number) {
        Ok(number)
    } else {
        Err("invalid_threshold")
    }
}

fn text(value: &JVal) -> Result<String, Reject> {
    value.as_str().map(str::to_owned).ok_or("schema")
}

fn buffer(value: &JVal) -> Result<Vec<u8>, Reject> {
    let encoded = value.as_str().ok_or("schema")?;
    STANDARD.decode(encoded).map_err(|_| "buffer_encoding")
}

fn region(value: &JVal, width: usize, height: usize) -> Result<Region, Reject> {
    exact_keys(
        value,
        &[
            "name",
            "x",
            "y",
            "width",
            "height",
            "max_mean_difference",
            "max_changed_ratio",
            "max_ink_loss",
        ],
    )?;
    let parsed = Region {
        name: text(field(value, "name")?)?,
        x: uint(field(value, "x")?)?,
        y: uint(field(value, "y")?)?,
        width: uint(field(value, "width")?)?,
        height: uint(field(value, "height")?)?,
        max_mean_difference: ratio(field(value, "max_mean_difference")?)?,
        max_changed_ratio: ratio(field(value, "max_changed_ratio")?)?,
        max_ink_loss: ratio(field(value, "max_ink_loss")?)?,
    };
    if dataviz_pycompat::strip(&parsed.name).is_empty() || parsed.width == 0 || parsed.height == 0 {
        return Err("invalid_region");
    }
    let right = parsed.x.checked_add(parsed.width).ok_or("region_bounds")?;
    let bottom = parsed.y.checked_add(parsed.height).ok_or("region_bounds")?;
    if right > width || bottom > height {
        return Err("region_bounds");
    }
    Ok(parsed)
}

pub fn parse_request(value: &JVal) -> Result<Request, Reject> {
    if value.get("protocol").and_then(JVal::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    exact_keys(
        value,
        &[
            "protocol",
            "page_id",
            "width",
            "height",
            "channels",
            "changed_channel_delta",
            "background_floor",
            "reference",
            "actual",
            "regions",
        ],
    )?;
    let width = uint(field(value, "width")?)?;
    let height = uint(field(value, "height")?)?;
    let channels = uint(field(value, "channels")?)?;
    if width == 0 || height == 0 || !matches!(channels, 3 | 4) {
        return Err("invalid_geometry");
    }
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(channels))
        .filter(|bytes| *bytes <= MAX_BUFFER_BYTES)
        .ok_or("buffer_budget")?;
    let reference = buffer(field(value, "reference")?)?;
    let actual = buffer(field(value, "actual")?)?;
    if reference.len() != expected || actual.len() != expected {
        return Err("buffer_length");
    }
    let changed_channel_delta = byte(field(value, "changed_channel_delta")?, "invalid_delta")?;
    let background_floor = f64::from(byte(field(value, "background_floor")?, "invalid_floor")?);
    let items = field(value, "regions")?.as_array().ok_or("schema")?;
    if items.is_empty() {
        return Err("no_regions");
    }
    if items.len() > MAX_REGIONS {
        return Err("region_budget");
    }
    let mut regions = Vec::with_capacity(items.len());
    let mut work = 0usize;
    for item in items {
        let parsed = region(item, width, height)?;
        work = work.saturating_add(parsed.width * parsed.height);
        regions.push(parsed);
    }
    if work > MAX_PIXEL_WORK {
        return Err("work_budget");
    }
    Ok(Request {
        page_id: text(field(value, "page_id")?)?,
        width,
        channels,
        changed_channel_delta,
        background_floor,
        reference,
        actual,
        regions,
    })
}
