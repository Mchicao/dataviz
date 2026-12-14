use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

use crate::numeric::{
    FFRAMES_VERSION, MAX_REFERENCE_BYTES, MAX_ROW_COUNT, MAX_SCENE_COUNT, fmt6, int_exact_f64,
    int_token_is_bounded, is_int_token, python_repr_f64, rust_string, vtt_cue, vtt_time,
};
use crate::request::{AudioDto, RowPairs, SceneDto, SnapshotDto, SpecDto};

#[derive(Debug)]
pub enum MotionError {
    Invalid,
    Unsupported,
    Bounds,
}

type CompileResult<T> = Result<T, MotionError>;

const FORMATS: [(&str, i64, i64); 3] = [
    ("landscape", 1920, 1080),
    ("portrait", 1080, 1920),
    ("square", 1080, 1080),
];

struct Scene {
    scene_id: String,
    kind: String,
    title: String,
    annotation: String,
    duration: f64,
    row: i64,
    column: String,
    evidence_id: String,
    bar_maximum: Option<f64>,
}

struct Audio {
    asset_id: String,
    sha256: String,
    gain_token: Number,
    fade_in_token: Number,
    fade_out_token: Number,
    gain: f64,
    fade_in: f64,
    fade_out: f64,
}

struct Spec {
    motion_id: String,
    snapshot_id: String,
    snapshot_hash: String,
    format: String,
    fps: i64,
    background: String,
    foreground: String,
    accent: String,
    audio: Option<Audio>,
    scenes: Vec<Scene>,
}

fn reference(text: &str) -> CompileResult<()> {
    let characters = text.chars().count();
    if characters == 0 || characters > 256 || text.len() > MAX_REFERENCE_BYTES {
        return Err(MotionError::Invalid);
    }
    Ok(())
}

fn slug(text: &str) -> CompileResult<()> {
    let mut characters = text.chars();
    let first = characters.next().ok_or(MotionError::Invalid)?;
    if !first.is_ascii_lowercase() || text.len() > 64 {
        return Err(MotionError::Invalid);
    }
    for character in characters {
        if !(character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_') {
            return Err(MotionError::Invalid);
        }
    }
    Ok(())
}

fn sha256_hex(text: &str) -> CompileResult<()> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(MotionError::Invalid);
    }
    Ok(())
}

fn color(text: &str) -> CompileResult<()> {
    let hex = text.strip_prefix('#').ok_or(MotionError::Invalid)?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(MotionError::Invalid);
    }
    Ok(())
}

fn bounded_text(text: &str, max: usize) -> CompileResult<()> {
    if text.is_empty() || text.chars().count() > max {
        return Err(MotionError::Invalid);
    }
    Ok(())
}

fn optional_text(text: &str, max: usize) -> CompileResult<()> {
    if text.chars().count() > max {
        return Err(MotionError::Invalid);
    }
    Ok(())
}

fn number_f64(number: &Number) -> CompileResult<f64> {
    let token = number.to_string();
    let value: f64 = token.parse().map_err(|_| MotionError::Invalid)?;
    if !value.is_finite() {
        return Err(MotionError::Invalid);
    }
    Ok(value)
}

fn parse_audio(value: &AudioDto) -> CompileResult<Audio> {
    reference(&value.asset_id)?;
    sha256_hex(&value.sha256)?;
    let gain = number_f64(&value.gain_db)?;
    let fade_in = number_f64(&value.fade_in_seconds)?;
    let fade_out = number_f64(&value.fade_out_seconds)?;
    if !(-60.0..=0.0).contains(&gain)
        || !(0.0..=5.0).contains(&fade_in)
        || !(0.0..=5.0).contains(&fade_out)
    {
        return Err(MotionError::Invalid);
    }
    Ok(Audio {
        asset_id: value.asset_id.clone(),
        sha256: value.sha256.clone(),
        gain_token: value.gain_db.clone(),
        fade_in_token: value.fade_in_seconds.clone(),
        fade_out_token: value.fade_out_seconds.clone(),
        gain,
        fade_in,
        fade_out,
    })
}

fn parse_scene(value: &SceneDto) -> CompileResult<Scene> {
    slug(&value.scene_id)?;
    if value.kind != "metric" && value.kind != "bar" {
        return Err(MotionError::Invalid);
    }
    bounded_text(&value.title, 80)?;
    optional_text(&value.annotation, 160)?;
    let duration = number_f64(&value.duration_seconds)?;
    if !(2.0..=12.0).contains(&duration) {
        return Err(MotionError::Invalid);
    }
    let row_token = value.binding.row.to_string();
    if !is_int_token(&row_token) {
        return Err(MotionError::Invalid);
    }
    let row = number_f64(&value.binding.row)?;
    if !(0.0..=9999.0).contains(&row) || row.fract() != 0.0 {
        return Err(MotionError::Invalid);
    }
    reference(&value.binding.column)?;
    reference(&value.binding.evidence_id)?;
    let bar_maximum = match &value.bar_maximum {
        None => None,
        Some(token) => {
            let maximum = number_f64(token)?;
            if maximum <= 0.0 {
                return Err(MotionError::Invalid);
            }
            Some(maximum)
        }
    };
    match (value.kind.as_str(), bar_maximum) {
        ("bar", None) | ("metric", Some(_)) => return Err(MotionError::Invalid),
        _ => {}
    }
    Ok(Scene {
        scene_id: value.scene_id.clone(),
        kind: value.kind.clone(),
        title: value.title.clone(),
        annotation: value.annotation.clone(),
        duration,
        row: row as i64,
        column: value.binding.column.clone(),
        evidence_id: value.binding.evidence_id.clone(),
        bar_maximum,
    })
}

fn parse_spec(value: &SpecDto) -> CompileResult<Spec> {
    if value.schema_version != "1.0.0" {
        return Err(MotionError::Invalid);
    }
    slug(&value.motion_id)?;
    reference(&value.snapshot_id)?;
    sha256_hex(&value.snapshot_hash)?;
    bounded_text(&value.title, 80)?;
    if !FORMATS.iter().any(|(name, _, _)| *name == value.format) {
        return Err(MotionError::Invalid);
    }
    let fps_token = value.fps.to_string();
    if !is_int_token(&fps_token) {
        return Err(MotionError::Invalid);
    }
    let fps = number_f64(&value.fps)?;
    if fps.fract() != 0.0 || ![24.0, 30.0, 60.0].contains(&fps) {
        return Err(MotionError::Invalid);
    }
    for key in [&value.background, &value.foreground, &value.accent] {
        color(key)?;
    }
    let audio = match &value.audio {
        None => None,
        Some(audio) => Some(parse_audio(audio)?),
    };
    if value.scenes.is_empty() || value.scenes.len() > MAX_SCENE_COUNT {
        return Err(MotionError::Bounds);
    }
    let scenes: Vec<Scene> = value
        .scenes
        .iter()
        .map(parse_scene)
        .collect::<Result<_, _>>()?;
    let mut seen: Vec<&str> = Vec::with_capacity(scenes.len());
    let mut total = 0.0f64;
    for scene in &scenes {
        if seen.contains(&scene.scene_id.as_str()) {
            return Err(MotionError::Invalid);
        }
        seen.push(&scene.scene_id);
        total += scene.duration;
    }
    if total > 180.0 {
        return Err(MotionError::Invalid);
    }
    Ok(Spec {
        motion_id: value.motion_id.clone(),
        snapshot_id: value.snapshot_id.clone(),
        snapshot_hash: value.snapshot_hash.clone(),
        format: value.format.clone(),
        fps: fps as i64,
        background: value.background.clone(),
        foreground: value.foreground.clone(),
        accent: value.accent.clone(),
        audio,
        scenes,
    })
}

struct Snapshot {
    snapshot_id: String,
    tenant_id: String,
    project_id: String,
    query_hash: String,
    version_ref: String,
    policy_ref: String,
    source_refs: Vec<String>,
    freshness: String,
    expires_at: String,
    columns: Vec<String>,
    rows: Vec<RowPairs>,
    evidence_ids: Vec<String>,
    observed_at: Vec<String>,
}

fn parse_reference_array(items: Vec<String>) -> CompileResult<Vec<String>> {
    for item in &items {
        reference(item)?;
    }
    Ok(items)
}

fn parse_snapshot(value: SnapshotDto) -> CompileResult<Snapshot> {
    if value.schema_version != "1.0.0" {
        return Err(MotionError::Invalid);
    }
    let columns = parse_reference_array(value.columns)?;
    if columns.iter().collect::<HashSet<_>>().len() != columns.len() {
        return Err(MotionError::Invalid);
    }
    if value.rows.len() > MAX_ROW_COUNT {
        return Err(MotionError::Bounds);
    }
    for row in &value.rows {
        let mut seen = HashSet::with_capacity(row.0.len());
        for (key, _) in &row.0 {
            if !seen.insert(key.as_str()) {
                return Err(MotionError::Invalid);
            }
        }
    }
    if value.evidence.is_empty() {
        return Err(MotionError::Invalid);
    }
    let mut evidence_ids = Vec::with_capacity(value.evidence.len());
    let mut observed_at = Vec::with_capacity(value.evidence.len());
    for item in value.evidence {
        evidence_ids.push(item.evidence_id);
        observed_at.push(item.observed_at);
    }
    Ok(Snapshot {
        snapshot_id: value.snapshot_id,
        tenant_id: value.tenant_id,
        project_id: value.project_id,
        query_hash: value.query_hash,
        version_ref: value.version_ref,
        policy_ref: value.policy_ref,
        source_refs: parse_reference_array(value.source_refs)?,
        freshness: value.freshness,
        expires_at: value.expires_at,
        columns,
        rows: value.rows,
        evidence_ids,
        observed_at,
    })
}

fn number_text(value: &Value) -> CompileResult<String> {
    let number = value.as_number().ok_or(MotionError::Invalid)?;
    let token = number.to_string();
    if is_int_token(&token) {
        if !int_token_is_bounded(&token) {
            return Err(MotionError::Unsupported);
        }
        return Ok(token);
    }
    Ok(python_repr_f64(number_f64(number)?))
}

struct CellValue {
    text: String,
    float: f64,
}

fn cell_value(snapshot: &Snapshot, scene: &Scene) -> CompileResult<CellValue> {
    let row = snapshot
        .rows
        .get(scene.row as usize)
        .ok_or(MotionError::Invalid)?;
    if !snapshot.columns.contains(&scene.column) {
        return Err(MotionError::Invalid);
    }
    if !snapshot.evidence_ids.contains(&scene.evidence_id) {
        return Err(MotionError::Invalid);
    }
    let mut cell = None;
    for (key, value) in &row.0 {
        if key == &scene.column {
            cell = Some(value);
            break;
        }
    }
    let value = cell.ok_or(MotionError::Invalid)?;
    if !value.is_number() {
        return Err(MotionError::Invalid);
    }
    let text = number_text(value)?;
    let token = value.as_number().ok_or(MotionError::Invalid)?.to_string();
    if is_int_token(&token) {
        let float = if scene.kind == "bar" {
            int_exact_f64(&token).map_err(|_| MotionError::Unsupported)?
        } else {
            0.0
        };
        return Ok(CellValue { text, float });
    }
    let float = number_f64(value.as_number().ok_or(MotionError::Invalid)?)?;
    Ok(CellValue { text, float })
}

fn bar_element(
    start: f64,
    accent: &str,
    width: i64,
    value: f64,
    maximum: f64,
) -> CompileResult<String> {
    let scaled = width as f64 * 0.8 * (value / maximum);
    if !scaled.is_finite() {
        return Err(MotionError::Unsupported);
    }
    let target = f64::max(0.5, scaled);
    Ok(format!(
        "<rect x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.61}}\n                height=\"32\" rx=\"8\" fill={accent}\n                width={{frame.animate(fframes::timeline!(\n                    at {a} => {b}, animate 0.5_f32 => {target}_f32, Easing::EaseInOut,\n                ))}} />",
        a = fmt6(start + 0.2),
        b = fmt6(start + 1.2),
        target = fmt6(target),
        accent = rust_string(accent),
    ))
}

fn scene_block(
    scene: &Scene,
    cell: &CellValue,
    start: f64,
    end: f64,
    font: &str,
    spec: &Spec,
    width: i64,
) -> CompileResult<String> {
    let mut out = String::new();
    out.push_str("\n        if frame.seconds() >= ");
    out.push_str(&fmt6(start));
    out.push_str(" && frame.seconds() < ");
    out.push_str(&fmt6(end));
    out.push_str(" {\n");
    let font_literal = rust_string(font);
    for (name, text, size) in [
        ("title", &scene.title, "64"),
        ("number", &cell.text, "112"),
        ("annotation", &scene.annotation, "32"),
    ] {
        let literal = rust_string(text);
        out.push_str(&format!(
            "            let {name} = frame.text_fit(ctx, FontQuery {{ family: {font_literal}, size: {size}, weight: 500, ..Default::default() }},\n                {literal}, (Self::WIDTH as f32 * 0.8) as usize, TextOverflow::Ellipsis)\n                .map(|text| text.into_owned()).unwrap_or_else(|| {literal}.to_owned());\n"
        ));
    }
    out.push_str("            return fframes::svgr!(\n");
    out.push_str(&format!(
        "                <svg xmlns=\"http://www.w3.org/2000/svg\" width={{Self::WIDTH}} height={{Self::HEIGHT}}>\n                    <rect width={{Self::WIDTH}} height={{Self::HEIGHT}} fill={} />\n",
        rust_string(&spec.background)
    ));
    out.push_str(&format!(
        "                    <g opacity={{frame.animate(fframes::timeline!(\n                        at {} => {}, animate 0.25_f32 => 1.0_f32, Easing::EaseOut,\n                    ))}}>\n",
        fmt6(start),
        fmt6(start + 0.4)
    ));
    out.push_str(&format!(
        "                        <text x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.28}}\n                            font-family={font_literal} font-weight=\"500\" font-size=\"64\" fill={}>\n                            {{title}}\n                        </text>\n",
        rust_string(&spec.foreground)
    ));
    out.push_str(&format!(
        "                        <text x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.50}}\n                            font-family={font_literal} font-weight=\"500\" font-size=\"112\" fill={}>\n                            {{number}}\n                        </text>\n",
        rust_string(&spec.accent)
    ));
    let bar = if scene.kind == "bar" {
        bar_element(
            start,
            &spec.accent,
            width,
            cell.float,
            scene.bar_maximum.unwrap_or(1.0),
        )?
    } else {
        String::new()
    };
    out.push_str(&format!("                        {bar}\n"));
    out.push_str(&format!(
        "                        <text x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.78}}\n                            font-family={font_literal} font-weight=\"500\" font-size=\"32\" fill={}>\n                            {{annotation}}\n                        </text>\n",
        rust_string(&spec.foreground)
    ));
    out.push_str("                    </g>\n                </svg>\n            );\n        }");
    Ok(out)
}

fn cargo_toml() -> String {
    format!(
        "[package]\nname = \"dataviz-motion\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\nfframes = {{ version = \"={FFRAMES_VERSION}\", features = [\"compile-time-svgtree\", \"cli\"] }}\nfframes_skia_renderer = {{ version = \"={FFRAMES_VERSION}\", features = [\"vulkan\"] }}\nfframes_native_player = {{ version = \"={FFRAMES_VERSION}\", default-features = false, features = [\"vulkan\", \"audio\"] }}\n\n[target.'cfg(not(windows))'.dependencies]\nfframes = {{ version = \"={FFRAMES_VERSION}\", features = [\"h264\", \"libav-agree-gpl\"] }}\n\n[workspace]\n"
    )
}

fn audio_expression(spec: &Spec, duration: f64) -> String {
    match &spec.audio {
        None => "AudioMap::none()".to_owned(),
        Some(audio) => format!(
            "AudioMap::from([AudioTrack::new(\"soundtrack.wav\", AudioTimestamp::Second(0.0)..AudioTimestamp::Second({duration})).gain_db({gain}).fade_in({fade_in}).fade_out({fade_out})])",
            duration = fmt6(duration),
            gain = fmt6(audio.gain),
            fade_in = fmt6(audio.fade_in),
            fade_out = fmt6(audio.fade_out),
        ),
    }
}

fn build_manifest(
    spec: &Spec,
    snapshot: &Snapshot,
    bindings: Vec<Map<String, Value>>,
    duration: f64,
    width: i64,
    height: i64,
) -> Map<String, Value> {
    let mut manifest = Map::new();
    manifest.insert("schema_version".into(), Value::String("1.0.0".into()));
    manifest.insert("engine".into(), Value::String("fframes".into()));
    manifest.insert(
        "engine_version".into(),
        Value::String(FFRAMES_VERSION.into()),
    );
    manifest.insert("motion_id".into(), Value::String(spec.motion_id.clone()));
    manifest.insert(
        "snapshot_id".into(),
        Value::String(snapshot.snapshot_id.clone()),
    );
    manifest.insert(
        "snapshot_hash".into(),
        Value::String(spec.snapshot_hash.clone()),
    );
    manifest.insert(
        "tenant_id".into(),
        Value::String(snapshot.tenant_id.clone()),
    );
    manifest.insert(
        "project_id".into(),
        Value::String(snapshot.project_id.clone()),
    );
    manifest.insert(
        "query_hash".into(),
        Value::String(snapshot.query_hash.clone()),
    );
    manifest.insert(
        "version_ref".into(),
        Value::String(snapshot.version_ref.clone()),
    );
    manifest.insert(
        "policy_ref".into(),
        Value::String(snapshot.policy_ref.clone()),
    );
    manifest.insert(
        "source_refs".into(),
        Value::Array(
            snapshot
                .source_refs
                .iter()
                .map(|item| Value::String(item.clone()))
                .collect(),
        ),
    );
    manifest.insert(
        "freshness".into(),
        Value::String(snapshot.freshness.clone()),
    );
    manifest.insert(
        "observed_at".into(),
        Value::Array(
            snapshot
                .observed_at
                .iter()
                .map(|item| iso_timestamp(item))
                .collect(),
        ),
    );
    manifest.insert("expires_at".into(), iso_timestamp(&snapshot.expires_at));
    manifest.insert(
        "bindings".into(),
        Value::Array(bindings.into_iter().map(Value::Object).collect()),
    );
    manifest.insert("duration_seconds".into(), number_f64_value(duration));
    manifest.insert("width".into(), Value::from(width));
    manifest.insert("height".into(), Value::from(height));
    manifest.insert("fps".into(), Value::from(spec.fps));
    manifest.insert("render_verified".into(), Value::Bool(false));
    manifest.insert("audio_expected".into(), Value::Bool(spec.audio.is_some()));
    manifest.insert(
        "audio".into(),
        match &spec.audio {
            None => Value::Null,
            Some(audio) => {
                let mut object = Map::new();
                object.insert("asset_id".into(), Value::String(audio.asset_id.clone()));
                object.insert("sha256".into(), Value::String(audio.sha256.clone()));
                object.insert("gain_db".into(), Value::Number(audio.gain_token.clone()));
                object.insert(
                    "fade_in_seconds".into(),
                    Value::Number(audio.fade_in_token.clone()),
                );
                object.insert(
                    "fade_out_seconds".into(),
                    Value::Number(audio.fade_out_token.clone()),
                );
                Value::Object(object)
            }
        },
    );
    manifest.insert(
        "annotation_semantics".into(),
        Value::String("user-authored; not independently verified".into()),
    );
    manifest
}

fn number_f64_value(value: f64) -> Value {
    Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn iso_timestamp(raw: &str) -> Value {
    match raw.strip_suffix('Z') {
        Some(prefix) => Value::String(format!("{prefix}+00:00")),
        None => Value::String(raw.to_owned()),
    }
}

pub struct CompiledMotion {
    pub cargo_toml: String,
    pub rust_source: String,
    pub captions_vtt: String,
    pub manifest: Map<String, Value>,
}

pub fn compile(
    spec_value: &SpecDto,
    snapshot_json: &str,
    font_family: &str,
) -> CompileResult<CompiledMotion> {
    let font_characters = font_family.chars().count();
    if font_characters == 0 || font_characters > 256 || font_family.len() > MAX_REFERENCE_BYTES {
        return Err(MotionError::Invalid);
    }
    let spec = parse_spec(spec_value)?;
    let mut hasher = Sha256::new();
    hasher.update(snapshot_json.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    if hex != spec.snapshot_hash {
        return Err(MotionError::Invalid);
    }
    let snapshot_dto = crate::request::parse_snapshot(snapshot_json).ok_or(MotionError::Invalid)?;
    let snapshot = parse_snapshot(snapshot_dto)?;
    if snapshot.snapshot_id != spec.snapshot_id {
        return Err(MotionError::Invalid);
    }
    let (_, width, height) = FORMATS
        .iter()
        .find(|(name, _, _)| *name == spec.format)
        .ok_or(MotionError::Invalid)?;
    let (width, height) = (*width, *height);
    let mut blocks: Vec<String> = Vec::with_capacity(spec.scenes.len());
    let mut captions: Vec<String> = vec!["WEBVTT".into(), String::new()];
    let mut start = 0.0f64;
    let mut bindings: Vec<Map<String, Value>> = Vec::with_capacity(spec.scenes.len());
    for scene in &spec.scenes {
        let cell = cell_value(&snapshot, scene)?;
        if scene.kind == "bar"
            && (cell.float < 0.0 || cell.float > scene.bar_maximum.unwrap_or(1.0))
        {
            return Err(MotionError::Invalid);
        }
        let end = start + scene.duration;
        blocks.push(scene_block(
            scene,
            &cell,
            start,
            end,
            font_family,
            &spec,
            width,
        )?);
        let cue = vtt_cue(&scene.title, &cell.text, &scene.annotation);
        captions.push(scene.scene_id.clone());
        captions.push(format!(
            "{} --> {}",
            vtt_time(start).map_err(|_| MotionError::Invalid)?,
            vtt_time(end).map_err(|_| MotionError::Invalid)?
        ));
        captions.push(cue);
        captions.push(String::new());
        let mut binding = Map::new();
        binding.insert("scene_id".into(), Value::String(scene.scene_id.clone()));
        binding.insert("row".into(), Value::from(scene.row));
        binding.insert("column".into(), Value::String(scene.column.clone()));
        binding.insert(
            "evidence_id".into(),
            Value::String(scene.evidence_id.clone()),
        );
        bindings.push(binding);
        start = end;
    }
    let audio = audio_expression(&spec, start);
    let mut source = String::new();
    source.push_str("use fframes::{AudioMap, AudioTrack, AudioTimestamp, Color, Duration, FFramesContext, FontQuery, Frame, Svgr, Video, RenderOptions, StaticMediaProvider, TextOverflow, include_media_dir, animation::Easing};\n");
    source.push_str("use fframes_skia_renderer::{SkiaFFramesRenderer, SkiaPipelineConfig, vulkan::SkiaVulkanCtx};\n");
    source.push_str("include_media_dir!(pub struct MotionMedia, \"media\");\n");
    source.push_str("#[derive(Debug)]\nstruct MotionVideo;\nimpl Video for MotionVideo {\n");
    source.push_str(&format!("    const FPS: usize = {};\n", spec.fps));
    source.push_str(&format!("    const WIDTH: usize = {width};\n"));
    source.push_str(&format!("    const HEIGHT: usize = {height};\n"));
    source.push_str("    const BACKGROUND_COLOR: Color = Color::BLACK;\n");
    source.push_str(&format!(
        "    fn duration(&self) -> Duration<'_> {{ Duration::Seconds({}) }}\n",
        fmt6(start)
    ));
    source.push_str(&format!(
        "    fn audio(&self) -> AudioMap<'_> {{ {audio} }}\n"
    ));
    source.push_str("    fn render_frame<'a>(&'a self, mut frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {\n        ");
    source.push_str(&blocks.join(""));
    source.push_str("\n        Svgr::empty()\n    }\n}\n");
    source.push_str("fn main() -> std::process::ExitCode {\n");
    source.push_str("    let media = match MotionMedia::prepare() { Ok(media) => media, Err(error) => { eprintln!(\"{error}\"); return std::process::ExitCode::FAILURE; } };\n");
    source.push_str(&format!(
        "    let gpu = match SkiaVulkanCtx::new({width}, {height}) {{ Ok(gpu) => gpu, Err(error) => {{ eprintln!(\"{{error}}\"); return std::process::ExitCode::FAILURE; }} }};\n"
    ));
    source.push_str("    let backend = match SkiaFFramesRenderer::new_vulkan(&gpu, SkiaPipelineConfig::default()) { Ok(backend) => backend, Err(error) => { eprintln!(\"{error}\"); return std::process::ExitCode::FAILURE; } };\n");
    source.push_str("    fframes::cli::new(&MotionVideo, RenderOptions { media: Some(&media), ..Default::default() })\n        .backend(backend).preview(fframes_native_player::cli_preview).run()\n}\n");
    let manifest = build_manifest(&spec, &snapshot, bindings, start, width, height);
    Ok(CompiledMotion {
        cargo_toml: cargo_toml(),
        rust_source: source,
        captions_vtt: captions.join("\n"),
        manifest,
    })
}
