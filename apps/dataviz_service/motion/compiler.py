from __future__ import annotations

import hashlib
import math
from dataclasses import dataclass

from core.contracts.analysis import AnalysisSnapshot
from core.contracts.motion import MotionSpec

FFRAMES_VERSION = "1.2.0"
_FORMATS = {"landscape": (1920, 1080), "portrait": (1080, 1920), "square": (1080, 1080)}


def snapshot_hash(snapshot: AnalysisSnapshot) -> str:
    return hashlib.sha256(snapshot.model_dump_json().encode("utf-8")).hexdigest()


def rust_string(text: str) -> str:
    escaped = "".join(
        "\\\\"
        if char == "\\"
        else '\\"'
        if char == '"'
        else f"\\u{{{ord(char):x}}}"
        if ord(char) < 32 or ord(char) == 127
        else char
        for char in text
    )
    return f'"{escaped}"'


@dataclass(frozen=True)
class CompiledMotion:
    cargo_toml: str
    rust_source: str
    captions_vtt: str
    manifest: dict[str, object]


def _vtt_time(seconds: float) -> str:
    milliseconds = round(seconds * 1000)
    hours, milliseconds = divmod(milliseconds, 3_600_000)
    minutes, milliseconds = divmod(milliseconds, 60_000)
    seconds_int, milliseconds = divmod(milliseconds, 1000)
    return f"{hours:02}:{minutes:02}:{seconds_int:02}.{milliseconds:03}"


def compile_motion_python(
    spec: MotionSpec, snapshot: AnalysisSnapshot, *, font_family: str
) -> CompiledMotion:
    spec = MotionSpec.model_validate(spec.model_dump())
    snapshot = AnalysisSnapshot.model_validate(snapshot.model_dump())
    if spec.snapshot_id != snapshot.snapshot_id or spec.snapshot_hash != snapshot_hash(snapshot):
        raise ValueError("snapshot distinto o modificado")
    return _render_templates(spec, snapshot, font_family=font_family)


def _render_templates(
    spec: MotionSpec, snapshot: AnalysisSnapshot, *, font_family: str
) -> CompiledMotion:
    evidence_ids = {evidence.evidence_id for evidence in snapshot.evidence}
    width, height = _FORMATS[spec.format]
    blocks: list[str] = []
    captions = ["WEBVTT", ""]
    start = 0.0
    binding_manifest: list[dict[str, object]] = []
    for scene in spec.scenes:
        binding = scene.binding
        if binding.evidence_id not in evidence_ids:
            raise ValueError("la escena referencia evidencia inexistente")
        if binding.row >= len(snapshot.rows) or binding.column not in snapshot.columns:
            raise ValueError("la escena referencia una celda inexistente")
        value = snapshot.rows[binding.row][binding.column]
        if not isinstance(value, (int, float)) or isinstance(value, bool):
            raise ValueError("la composición requiere una celda numérica")
        if scene.kind == "bar":
            maximum = scene.bar_maximum
            if maximum is None or maximum <= 0 or value < 0 or value > maximum:
                raise ValueError("el valor de la barra queda fuera de su escala")
        end = start + scene.duration_seconds
        bar = ""
        if scene.kind == "bar":
            maximum = scene.bar_maximum
            if maximum is None or maximum <= 0:
                raise ValueError("una barra requiere escala positiva explícita")
            target = width * 0.8 * (value / maximum)
            if not math.isfinite(target):
                raise ValueError("la barra genera geometría inválida")
            target = max(0.5, target)
            bar = f"""<rect x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.61}}
                height="32" rx="8" fill={rust_string(spec.accent)}
                width={{frame.animate(fframes::timeline!(
                    at {start + 0.2:.6f} => {start + 1.2:.6f}, animate 0.5_f32 => {target:.6f}_f32, Easing::EaseInOut,
                ))}} />"""
        blocks.append(f"""
        if frame.seconds() >= {start:.6f} && frame.seconds() < {end:.6f} {{
            let title = frame.text_fit(ctx, FontQuery {{ family: {rust_string(font_family)}, size: 64, weight: 500, ..Default::default() }},
                {rust_string(scene.title)}, (Self::WIDTH as f32 * 0.8) as usize, TextOverflow::Ellipsis)
                .map(|text| text.into_owned()).unwrap_or_else(|| {rust_string(scene.title)}.to_owned());
            let number = frame.text_fit(ctx, FontQuery {{ family: {rust_string(font_family)}, size: 112, weight: 500, ..Default::default() }},
                {rust_string(str(value))}, (Self::WIDTH as f32 * 0.8) as usize, TextOverflow::Ellipsis)
                .map(|text| text.into_owned()).unwrap_or_else(|| {rust_string(str(value))}.to_owned());
            let annotation = frame.text_fit(ctx, FontQuery {{ family: {rust_string(font_family)}, size: 32, weight: 500, ..Default::default() }},
                {rust_string(scene.annotation)}, (Self::WIDTH as f32 * 0.8) as usize, TextOverflow::Ellipsis)
                .map(|text| text.into_owned()).unwrap_or_else(|| {rust_string(scene.annotation)}.to_owned());
            return fframes::svgr!(
                <svg xmlns="http://www.w3.org/2000/svg" width={{Self::WIDTH}} height={{Self::HEIGHT}}>
                    <rect width={{Self::WIDTH}} height={{Self::HEIGHT}} fill={rust_string(spec.background)} />
                    <g opacity={{frame.animate(fframes::timeline!(
                        at {start:.6f} => {start + 0.4:.6f}, animate 0.25_f32 => 1.0_f32, Easing::EaseOut,
                    ))}}>
                        <text x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.28}}
                            font-family={rust_string(font_family)} font-weight="500" font-size="64" fill={rust_string(spec.foreground)}>
                            {{title}}
                        </text>
                        <text x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.50}}
                            font-family={rust_string(font_family)} font-weight="500" font-size="112" fill={rust_string(spec.accent)}>
                            {{number}}
                        </text>
                        {bar}
                        <text x={{Self::WIDTH as f32 * 0.1}} y={{Self::HEIGHT as f32 * 0.78}}
                            font-family={rust_string(font_family)} font-weight="500" font-size="32" fill={rust_string(spec.foreground)}>
                            {{annotation}}
                        </text>
                    </g>
                </svg>
            );
        }}""")
        cue = f"{scene.title}: {value}"
        if scene.annotation:
            cue += f". {scene.annotation}"
        cue = (
            cue.replace("\r", " ")
            .replace("\n", " ")
            .replace("-->", "→")
            .replace("<", "&lt;")
            .replace(">", "&gt;")
        )
        captions.extend([scene.scene_id, f"{_vtt_time(start)} --> {_vtt_time(end)}", cue, ""])
        binding_manifest.append(
            {
                "scene_id": scene.scene_id,
                "row": binding.row,
                "column": binding.column,
                "evidence_id": binding.evidence_id,
            }
        )
        start = end
    cargo = f"""[package]
name = "dataviz-motion"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
fframes = {{ version = "={FFRAMES_VERSION}", features = ["compile-time-svgtree", "cli"] }}
fframes_skia_renderer = {{ version = "={FFRAMES_VERSION}", features = ["vulkan"] }}
fframes_native_player = {{ version = "={FFRAMES_VERSION}", default-features = false, features = ["vulkan", "audio"] }}

[target.'cfg(not(windows))'.dependencies]
fframes = {{ version = "={FFRAMES_VERSION}", features = ["h264", "libav-agree-gpl"] }}

[workspace]
"""
    audio = "AudioMap::none()"
    if spec.audio:
        audio = f'AudioMap::from([AudioTrack::new("soundtrack.wav", AudioTimestamp::Second(0.0)..AudioTimestamp::Second({start:.6f})).gain_db({spec.audio.gain_db:.6f}).fade_in({spec.audio.fade_in_seconds:.6f}).fade_out({spec.audio.fade_out_seconds:.6f})])'
    source = f"""use fframes::{{AudioMap, AudioTrack, AudioTimestamp, Color, Duration, FFramesContext, FontQuery, Frame, Svgr, Video, RenderOptions, StaticMediaProvider, TextOverflow, include_media_dir, animation::Easing}};
use fframes_skia_renderer::{{SkiaFFramesRenderer, SkiaPipelineConfig, vulkan::SkiaVulkanCtx}};
include_media_dir!(pub struct MotionMedia, "media");
#[derive(Debug)]
struct MotionVideo;
impl Video for MotionVideo {{
    const FPS: usize = {spec.fps};
    const WIDTH: usize = {width};
    const HEIGHT: usize = {height};
    const BACKGROUND_COLOR: Color = Color::BLACK;
    fn duration(&self) -> Duration<'_> {{ Duration::Seconds({start:.6f}) }}
    fn audio(&self) -> AudioMap<'_> {{ {audio} }}
    fn render_frame<'a>(&'a self, mut frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {{
        {"".join(blocks)}
        Svgr::empty()
    }}
}}
fn main() -> std::process::ExitCode {{
    let media = match MotionMedia::prepare() {{ Ok(media) => media, Err(error) => {{ eprintln!("{{error}}"); return std::process::ExitCode::FAILURE; }} }};
    let gpu = match SkiaVulkanCtx::new({width}, {height}) {{ Ok(gpu) => gpu, Err(error) => {{ eprintln!("{{error}}"); return std::process::ExitCode::FAILURE; }} }};
    let backend = match SkiaFFramesRenderer::new_vulkan(&gpu, SkiaPipelineConfig::default()) {{ Ok(backend) => backend, Err(error) => {{ eprintln!("{{error}}"); return std::process::ExitCode::FAILURE; }} }};
    fframes::cli::new(&MotionVideo, RenderOptions {{ media: Some(&media), ..Default::default() }})
        .backend(backend).preview(fframes_native_player::cli_preview).run()
}}
"""
    return CompiledMotion(
        cargo,
        source,
        "\n".join(captions),
        {
            "schema_version": "1.0.0",
            "engine": "fframes",
            "engine_version": FFRAMES_VERSION,
            "motion_id": spec.motion_id,
            "snapshot_id": snapshot.snapshot_id,
            "snapshot_hash": spec.snapshot_hash,
            "tenant_id": snapshot.tenant_id,
            "project_id": snapshot.project_id,
            "query_hash": snapshot.query_hash,
            "version_ref": snapshot.version_ref,
            "policy_ref": snapshot.policy_ref,
            "source_refs": list(snapshot.source_refs),
            "freshness": snapshot.freshness,
            "observed_at": [item.observed_at.isoformat() for item in snapshot.evidence],
            "expires_at": snapshot.expires_at.isoformat(),
            "bindings": binding_manifest,
            "duration_seconds": start,
            "width": width,
            "height": height,
            "fps": spec.fps,
            "render_verified": False,
            "audio_expected": spec.audio is not None,
            "audio": spec.audio.model_dump() if spec.audio else None,
            "annotation_semantics": "user-authored; not independently verified",
        },
    )


def compile_motion(
    spec: MotionSpec, snapshot: AnalysisSnapshot, *, font_family: str, config: object | None = None
) -> CompiledMotion:
    from apps.dataviz_service.motion.rust_engine import (
        MotionCompileConfig,
        compile_motion_native,
        shadow_compile_status,
    )

    config = (
        config
        if isinstance(config, MotionCompileConfig)
        else MotionCompileConfig.from_environment()
    )
    spec = MotionSpec.model_validate(spec.model_dump())
    snapshot = AnalysisSnapshot.model_validate(snapshot.model_dump())
    if spec.snapshot_id != snapshot.snapshot_id or spec.snapshot_hash != snapshot_hash(snapshot):
        raise ValueError("snapshot distinto o modificado")
    if config.mode == "python":
        return compile_motion_python(spec, snapshot, font_family=font_family)
    if config.mode == "shadow":
        compiled = compile_motion_python(spec, snapshot, font_family=font_family)
        shadow_compile_status(
            spec, snapshot, font_family=font_family, config=config, oracle=compiled
        )
        return compiled
    return compile_motion_native(spec, snapshot, font_family=font_family, config=config)
