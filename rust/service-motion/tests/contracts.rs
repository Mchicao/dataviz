use dataviz_service_motion::{
    AnalysisSnapshot, Format, MotionBinding, MotionScene, MotionSpec, SceneKind, compile_motion,
    snapshot_hash, spec_hash,
};
use serde_json::json;
use sha2::{Digest, Sha256};

fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn snapshot_value() -> serde_json::Value {
    json!({
        "snapshot_id": "snapshot-a", "tenant_id": "tenant-a", "project_id": "project-a",
        "query_hash": "a".repeat(64), "version_ref": "v1",
        "created_at": "2026-10-08T00:00:00Z", "expires_at": "2026-10-08T00:30:00Z",
        "source_refs": ["dataset-a"], "policy_ref": "policy-1", "columns": ["revenue", "margin"],
        "rows": [{"revenue": 42, "margin": 0.5}],
        "evidence": [{
            "evidence_id": "evidence-a", "source_ref": "dataset-a",
            "observed_at": "2026-10-08T00:00:00Z", "content_hash": "b".repeat(64)
        }],
        "freshness": "fresh"
    })
}

fn snapshot() -> AnalysisSnapshot {
    AnalysisSnapshot::from_value(&snapshot_value()).unwrap()
}

fn binding(column: &str) -> MotionBinding {
    MotionBinding {
        row: 0,
        column: column.to_owned(),
        evidence_id: "evidence-a".to_owned(),
    }
}

fn spec(snapshot: &AnalysisSnapshot) -> MotionSpec {
    MotionSpec::from_value(&json!({
        "motion_id": "revenue_video", "snapshot_id": "snapshot-a",
        "snapshot_hash": snapshot_hash(snapshot), "title": "Resumen",
        "scenes": [{
            "scene_id": "revenue", "title": "Ingresos", "annotation": "Periodo observado",
            "binding": {"row": 0, "column": "revenue", "evidence_id": "evidence-a"}
        }]
    }))
    .unwrap()
}

#[test]
fn snapshot_text_and_hash_match_pydantic_model_dump_json() {
    let snapshot = snapshot();
    let text = format!(
        concat!(
            r#"{{"schema_version":"1.0.0","snapshot_id":"snapshot-a","tenant_id":"tenant-a","project_id":"project-a","query_hash":"{}","#,
            r#""version_ref":"v1","created_at":"2026-10-08T00:00:00Z","expires_at":"2026-10-08T00:30:00Z","source_refs":["dataset-a"],"#,
            r#""policy_ref":"policy-1","columns":["revenue","margin"],"rows":[{{"revenue":42,"margin":0.5}}],"evidence":[{{"evidence_id":"evidence-a","#,
            r#""source_ref":"dataset-a","observed_at":"2026-10-08T00:00:00Z","content_hash":"{}","query_ref":null}}],"freshness":"fresh","#,
            r#""source_checked_at":null,"source_valid_until":null,"lineage_refs":[],"policy_decisions":[]}}"#
        ),
        "a".repeat(64),
        "b".repeat(64)
    );
    assert_eq!(snapshot.to_json(), text);
    assert_eq!(
        snapshot_hash(&snapshot),
        "9161ef0754276bb5fb0fee1151a545b3b9081bd79d00a48792cd6ed0cb550941"
    );
    assert_eq!(
        AnalysisSnapshot::from_value(&snapshot.to_value()).unwrap(),
        snapshot
    );
}

#[test]
fn compiled_bundle_matches_the_python_templates() {
    let single = AnalysisSnapshot::from_value(&{
        let mut value = snapshot_value();
        value["columns"] = json!(["revenue"]);
        value["rows"] = json!([{"revenue": 42}]);
        value
    })
    .unwrap();
    let spec = MotionSpec {
        motion_id: "revenue_video".to_owned(),
        snapshot_id: "snapshot-a".to_owned(),
        snapshot_hash: snapshot_hash(&single),
        title: "Resumen".to_owned(),
        format: Format::Landscape,
        fps: 30,
        background: "#111827".to_owned(),
        foreground: "#f8fafc".to_owned(),
        accent: "#38bdf8".to_owned(),
        scenes: vec![MotionScene {
            scene_id: "revenue".to_owned(),
            kind: SceneKind::Metric,
            title: "Ingresos".to_owned(),
            annotation: "Periodo observado".to_owned(),
            duration_seconds: 4.0,
            binding: binding("revenue"),
            bar_maximum: None,
        }],
    };
    assert_eq!(
        snapshot_hash(&single),
        "218b3dd0378c9f1035fb07cc3c5c9d6a798979b2a9baa0ecda8e78e26d095b2d"
    );
    assert_eq!(
        spec_hash(&spec),
        "b70c3d4d6cef43acadc27e0b3a11abd0a6b599ff562fea526cdba579648556fd"
    );
    assert_eq!(
        digest(&spec.to_json_pretty()),
        "9ba9cc63c3cd445b4f3c5f72583453f3647fb1192616f6299dd54de2954a0919"
    );
    let compiled = compile_motion(&spec, &single, "Inter").unwrap();
    assert_eq!(
        digest(&compiled.cargo_toml),
        "d77f48330e2f6b1686e86952e8a067c9f727df6f91e9a9387caadc8d01baff2d"
    );
    assert_eq!(
        digest(&compiled.rust_source),
        "c1e840de09c4c194fe0287e83713fbb900a02494b95e3736df379b771f20368e"
    );
    assert_eq!(
        digest(&compiled.captions_vtt),
        "fa08f2951bea72a97e527048a5145c990498807673889ae6bb91b6c73d2b5692"
    );
    assert_eq!(
        digest(&compiled.manifest_json),
        "29029aa3373cc4544aab0c6e8b800e22431381296733e5346e86e1dfd7136e64"
    );
    assert_eq!(
        compiled.captions_vtt,
        "WEBVTT\n\nrevenue\n00:00:00.000 --> 00:00:04.000\nIngresos: 42. Periodo observado\n"
    );
    assert!(
        compiled
            .manifest_json
            .starts_with("{\n  \"schema_version\": \"1.0.0\",\n  \"engine\": \"fframes\",\n")
    );
    assert!(
        compiled
            .manifest_json
            .contains("\n  \"source_refs\": [\n    \"dataset-a\"\n  ],\n")
    );
}

#[test]
fn bars_and_formats_match_the_python_templates() {
    let snapshot = snapshot();
    let spec = MotionSpec {
        motion_id: "revenue_video".to_owned(),
        snapshot_id: "snapshot-a".to_owned(),
        snapshot_hash: snapshot_hash(&snapshot),
        title: "Resumen".to_owned(),
        format: Format::Portrait,
        fps: 60,
        background: "#111827".to_owned(),
        foreground: "#f8fafc".to_owned(),
        accent: "#38bdf8".to_owned(),
        scenes: vec![
            MotionScene {
                scene_id: "revenue".to_owned(),
                kind: SceneKind::Bar,
                title: "Ingresos".to_owned(),
                annotation: "Periodo".to_owned(),
                duration_seconds: 4.0,
                binding: binding("revenue"),
                bar_maximum: Some(100.0),
            },
            MotionScene {
                scene_id: "margin".to_owned(),
                kind: SceneKind::Metric,
                title: "Margen".to_owned(),
                annotation: String::new(),
                duration_seconds: 2.5,
                binding: binding("margin"),
                bar_maximum: None,
            },
        ],
    };
    assert_eq!(
        spec_hash(&spec),
        "15769456f4200532a49cce575552bac43789111f94e77361d8fa2aee46b9734b"
    );
    assert_eq!(
        digest(&spec.to_json_pretty()),
        "b829b7f8ba1af8a74ca77a455727767206558ff3666bf97d05b787f244768a6c"
    );
    let compiled = compile_motion(&spec, &snapshot, "Inter").unwrap();
    assert_eq!(
        digest(&compiled.rust_source),
        "63053d6da1a0c8484e61752b446c069407c02bfff7719dc0a176e1148b68e0ef"
    );
    assert_eq!(
        digest(&compiled.captions_vtt),
        "12724a7f049d34a629ea3c99a0fcbc1c7f16e5298ec5e0b925e943e29c53b196"
    );
    assert_eq!(
        digest(&compiled.manifest_json),
        "d10f21bdbd6bb81ff154586d173c95e2ad30af134591330077645f2316d63a2d"
    );
    assert_eq!(
        compiled.captions_vtt,
        "WEBVTT\n\nrevenue\n00:00:00.000 --> 00:00:04.000\nIngresos: 42. Periodo\n\nmargin\n00:00:04.000 --> 00:00:06.500\nMargen: 0.5\n"
    );
    assert_eq!(compiled.manifest["width"].as_u64(), Some(1080));
    assert_eq!(compiled.manifest["height"].as_u64(), Some(1920));
    assert_eq!(compiled.manifest["duration_seconds"].as_f64(), Some(6.5));
    assert_eq!(compiled.manifest["audio_expected"], false);
    assert_eq!(compiled.manifest["render_verified"], false);
}

#[test]
fn text_edges_and_font_injection_stay_escaped() {
    let snapshot = snapshot();
    let font = "Inter\"; let evil = code(); // café ñ";
    let spec = MotionSpec::from_value(&json!({
        "motion_id": "revenue_video", "snapshot_id": "snapshot-a",
        "snapshot_hash": snapshot_hash(&snapshot), "title": "Resumen",
        "scenes": [{
            "scene_id": "revenue",
            "title": "Ingresos \"Q4\"\nlínea 2\t❤ \\ backslash",
            "annotation": "nota --> con <tags> & \r cr \u{0} nul \u{7f}",
            "binding": {"row": 0, "column": "revenue", "evidence_id": "evidence-a"}
        }]
    }))
    .unwrap();
    assert_eq!(
        spec_hash(&spec),
        "a357073e06215a0a2f704bc0979ca7d684c799b2b399bf22092d35ee6b4b2e46"
    );
    assert_eq!(
        digest(&spec.to_json_pretty()),
        "850e5bcee7b2bc3e7d32b886c8deec7d4104695f077af9e8ccb495d06f190e61"
    );
    let compiled = compile_motion(&spec, &snapshot, font).unwrap();
    assert_eq!(
        digest(&compiled.rust_source),
        "d32e805c38e4f33583644b38f2d4b73e955a61e4b5c087ce159f2316410cc9a5"
    );
    assert_eq!(
        digest(&compiled.captions_vtt),
        "b14ca0f59feed30fe18dcfca017f1ba149c86a4e452550a12883c6a36dc98266"
    );
    assert_eq!(
        digest(&compiled.manifest_json),
        "62cf99f286d19f8013a41f7b2057f8c6d34d35e400bd5f8d1431cefbbc97a3bc"
    );
    assert!(
        !compiled
            .rust_source
            .replace("\\\"; let evil", "")
            .contains("; let evil")
    );
    assert!(compiled.rust_source.contains("\\u{0}"));
}

#[test]
fn incoherent_requests_fail_closed() {
    let snapshot = snapshot();
    let spec = spec(&snapshot);
    let code = |spec: &MotionSpec, snapshot: &AnalysisSnapshot| {
        compile_motion(spec, snapshot, "Inter").unwrap_err().code
    };
    let stale = MotionSpec {
        snapshot_hash: "0".repeat(64),
        ..spec.clone()
    };
    assert_eq!(code(&stale, &snapshot), "INVALID_MOTION_REQUEST");
    for (column, evidence) in [("missing", "evidence-a"), ("revenue", "missing")] {
        let bound = MotionSpec {
            scenes: vec![MotionScene {
                binding: MotionBinding {
                    column: column.to_owned(),
                    evidence_id: evidence.to_owned(),
                    ..binding("revenue")
                },
                ..spec.scenes[0].clone()
            }],
            ..spec.clone()
        };
        assert_eq!(code(&bound, &snapshot), "INVALID_MOTION_REQUEST");
    }
    for cells in [
        json!([{"revenue": "42", "margin": 0.5}]),
        json!([{"revenue": true, "margin": 0.5}]),
    ] {
        let mut value = snapshot_value();
        value["rows"] = cells;
        let other = AnalysisSnapshot::from_value(&value).unwrap();
        let bound = MotionSpec {
            snapshot_hash: snapshot_hash(&other),
            ..spec.clone()
        };
        assert_eq!(code(&bound, &other), "INVALID_MOTION_REQUEST");
    }
    assert_eq!(
        compile_motion(&spec, &snapshot, "").unwrap_err().status,
        500
    );
}
