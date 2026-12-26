use std::collections::HashSet;

use dataviz_motion_compiler::compile::{MotionError, compile};
use dataviz_motion_compiler::request::SpecDto;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::errors::invalid;
use crate::pyjson::{Layout, Node};
use crate::snapshot::{AnalysisSnapshot, MAX_ROWS};
use crate::spec::{MAX_SCENES, MotionSpec, SceneKind};

const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_FONT_CHARACTERS: usize = 256;
const MAX_TEXT_UTF8_BYTES: usize = 1024;

#[derive(Debug)]
pub struct CompiledMotion {
    pub cargo_toml: String,
    pub rust_source: String,
    pub captions_vtt: String,
    pub manifest: Map<String, Value>,
    pub manifest_json: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn snapshot_hash(snapshot: &AnalysisSnapshot) -> String {
    sha256_hex(snapshot.to_json().as_bytes())
}

pub fn spec_hash(spec: &MotionSpec) -> String {
    sha256_hex(spec.to_json().as_bytes())
}

pub fn compile_motion(
    spec: &MotionSpec,
    snapshot: &AnalysisSnapshot,
    font_family: &str,
) -> ServiceResult<CompiledMotion> {
    if spec.snapshot_id != snapshot.snapshot_id || spec.snapshot_hash != snapshot_hash(snapshot) {
        return Err(invalid("snapshot distinto o modificado"));
    }
    check_cells(spec, snapshot)?;
    let characters = font_family.chars().count();
    if characters == 0
        || characters > MAX_FONT_CHARACTERS
        || font_family.len() > MAX_TEXT_UTF8_BYTES
    {
        return Err(ServiceError::internal(
            "Motion compiler font family budget exceeded.",
        ));
    }
    if spec.scenes.len() > MAX_SCENES || snapshot.rows.len() > MAX_ROWS {
        return Err(ServiceError::internal(
            "Motion compiler input budget exceeded.",
        ));
    }
    let snapshot_json = snapshot.to_json();
    let spec_value = spec.to_value();
    let request = Node::Object(vec![
        ("protocol".to_owned(), Node::int(1)),
        ("font_family".to_owned(), Node::text(font_family)),
        (
            "spec".to_owned(),
            Node::from_value(&spec_value)
                .ok_or_else(|| ServiceError::internal("Motion compiler input is unsupported."))?,
        ),
        (
            "snapshot_json".to_owned(),
            Node::text(snapshot_json.clone()),
        ),
    ]);
    if request.render(Layout::CANONICAL).len() > MAX_INPUT_BYTES {
        return Err(ServiceError::internal(
            "Motion compiler input byte budget exceeded.",
        ));
    }
    let request_spec = serde_json::from_value::<SpecDto>(spec_value)
        .map_err(|_| ServiceError::internal("Motion compiler input is unsupported."))?;
    let native = match compile(&request_spec, &snapshot_json, font_family) {
        Ok(native) => native,
        Err(MotionError::Invalid) => {
            return Err(invalid("Rust motion compiler rejected the request."));
        }
        Err(MotionError::Unsupported | MotionError::Bounds) => {
            return Err(ServiceError::internal(
                "Rust motion compiler does not support this motion.",
            ));
        }
    };
    let texts = [
        native.cargo_toml.as_str(),
        native.rust_source.as_str(),
        native.captions_vtt.as_str(),
    ];
    if texts.iter().map(|text| text.len()).sum::<usize>() > MAX_OUTPUT_BYTES {
        return Err(ServiceError::internal(
            "Motion compiler output byte budget exceeded.",
        ));
    }
    let manifest_json = Node::from_map(&native.manifest)
        .ok_or_else(|| ServiceError::internal("Motion compiler manifest is not closed."))?
        .render(Layout::MANIFEST);
    if manifest_json.len() > MAX_OUTPUT_BYTES {
        return Err(ServiceError::internal(
            "Motion compiler output byte budget exceeded.",
        ));
    }
    Ok(CompiledMotion {
        cargo_toml: native.cargo_toml,
        rust_source: native.rust_source,
        captions_vtt: native.captions_vtt,
        manifest: native.manifest,
        manifest_json,
    })
}

fn check_cells(spec: &MotionSpec, snapshot: &AnalysisSnapshot) -> ServiceResult<()> {
    let evidence: HashSet<&str> = snapshot
        .evidence
        .iter()
        .map(|item| item.evidence_id.as_str())
        .collect();
    for scene in &spec.scenes {
        let binding = &scene.binding;
        if !evidence.contains(binding.evidence_id.as_str()) {
            return Err(invalid("la escena referencia evidencia inexistente"));
        }
        let row = usize::try_from(binding.row).unwrap_or(usize::MAX);
        let cell = snapshot.rows.get(row).and_then(|row| {
            row.iter()
                .find(|(key, _)| *key == binding.column)
                .map(|(_, value)| value)
        });
        if !snapshot.columns.contains(&binding.column) || cell.is_none() {
            return Err(invalid("la escena referencia una celda inexistente"));
        }
        let value = cell
            .and_then(|cell| cell.as_f64())
            .ok_or_else(|| invalid("la composición requiere una celda numérica"))?;
        if scene.kind == SceneKind::Bar {
            let maximum = scene.bar_maximum.unwrap_or(0.0);
            if maximum <= 0.0 || value < 0.0 || value > maximum {
                return Err(invalid("el valor de la barra queda fuera de su escala"));
            }
        }
    }
    Ok(())
}
