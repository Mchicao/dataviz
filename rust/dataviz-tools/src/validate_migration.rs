use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{decode_utf8_strip_bom, json_pretty, read_bounded_bytes, write_text_file};
use crate::validate_pbip::validate_project;

const MAX_REPORT_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_CORPUS_DIR: &str = "output/dataviz_demo/corpus";
const DEFAULT_NEUTRAL_DIR: &str = "output/neutral_validation";
const DEFAULT_DAX_REPORT: &str =
    "output/validation/dataviz_sprints_01_09/dax_numeric_report_20260823.json";
const DEFAULT_CLASSIFICATIONS: &str =
    "output/validation/dataviz_sprints_01_09/captures_web_20260823/classification_20260823.jsonl";

const ARGS: &[Arg] = &[
    Arg::value(
        &["--corpus"],
        "Corpus directory containing migrated demo folders.",
    ),
    Arg::value(
        &["--neutral-dir"],
        "Directory containing neutral PBIP validation projects.",
    ),
    Arg::value(
        &["--dax-report"],
        "Optional DAX numeric validation report JSON.",
    ),
    Arg::value(
        &["--classifications"],
        "Optional web visual classification JSONL path.",
    ),
    Arg::value(&["--out"], "Output migration validation JSON path.").required(),
];

fn hash_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-[0-9a-f]{8,}$").expect("valid regex"))
}

fn date_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-20\d{6}(-r\d+)?$").expect("valid regex"))
}

pub fn reglas_veredicto() -> Value {
    json!([
        {
            "regla": "failed",
            "condicion": "structural.estado == 'fallo' (validar_proyecto exito=False)",
        },
        {
            "regla": "not_evaluable",
            "condicion": "structural.estado == 'not_evaluable' y numerica.estado == 'not_evaluable' (ningún canal aporta evidencia)",
        },
        {
            "regla": "migrated_full",
            "condicion": "structural.estado == 'ok' y numerica.estado == 'evaluada_ok' y web.recomendacion != 'mejorar'",
        },
        {
            "regla": "migrated_partial",
            "condicion": "evidencia estructural u otra disponible, pero web.recomendacion == 'mejorar' o numerica.estado != 'evaluada_ok' (no evaluada o con diferencias)",
        },
    ])
}

pub fn nombre_demo(directorio: &str) -> String {
    hash_suffix_re().replace(directorio, "").into_owned()
}

fn first_pbip_file(dir: &Path) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext == "pbip")
        })
        .collect();
    files.sort();
    files.into_iter().next()
}

pub fn pbip_mas_reciente(demo: &str, neutral_dir: &Path) -> Option<PathBuf> {
    if !neutral_dir.is_dir() {
        return None;
    }
    let demo = nombre_demo(demo);
    let mut mejor: Option<(SystemTime, PathBuf)> = None;
    let Ok(entries) = fs::read_dir(neutral_dir) else {
        return None;
    };
    for entry in entries.filter_map(Result::ok) {
        let ruta = entry.path();
        if !ruta.is_dir() || first_pbip_file(&ruta).is_none() {
            continue;
        }
        let Some(name) = ruta.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if date_suffix_re().replace(name, "") != demo {
            continue;
        }
        let mtime = fs::metadata(&ruta)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if mejor.as_ref().is_none_or(|(best, _)| mtime > *best) {
            mejor = Some((mtime, ruta));
        }
    }
    mejor.map(|(_, path)| path)
}

pub fn canal_structural(demo: &str, neutral_dir: &Path) -> Value {
    let Some(pbip_dir) = pbip_mas_reciente(demo, neutral_dir) else {
        return json!({
            "estado": "not_evaluable",
            "causa": format!("No hay PBIP neutral bajo {} que corresponda a la demo", neutral_dir.display()),
            "pbip": null,
        });
    };
    let Some(pbip_file) = first_pbip_file(&pbip_dir) else {
        return json!({
            "estado": "not_evaluable",
            "causa": format!("No hay PBIP neutral bajo {} que corresponda a la demo", neutral_dir.display()),
            "pbip": null,
        });
    };
    let pbip_str = pbip_file.to_string_lossy().into_owned();
    let resultado = match validate_project(&pbip_str, None, None) {
        Ok(res) => res,
        Err(exc) => {
            return json!({
                "estado": "not_evaluable",
                "causa": format!("validar_proyecto lanzó excepción: {exc:?}"),
                "pbip": pbip_dir.to_string_lossy(),
            });
        }
    };
    let exito = resultado
        .get("exito")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let estado = if exito { "ok" } else { "fallo" };
    let mut canal = Map::new();
    canal.insert("estado".to_owned(), Value::String(estado.to_owned()));
    canal.insert(
        "pbip".to_owned(),
        Value::String(pbip_dir.to_string_lossy().into_owned()),
    );
    canal.insert(
        "paginas".to_owned(),
        json!(
            resultado
                .get("total_creadas")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
    );
    canal.insert(
        "visuales".to_owned(),
        json!(
            resultado
                .get("total_visuales")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
    );
    if estado == "fallo" {
        let errores = resultado
            .get("errores")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mensaje = resultado
            .get("mensaje")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                errores
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            });
        canal.insert("causa".to_owned(), Value::String(mensaje));
        canal.insert("errores".to_owned(), Value::Array(errores));
    }
    Value::Object(canal)
}

fn entrada_demo<'a>(data: &'a Value, demo: &str) -> Option<&'a Map<String, Value>> {
    if let Some(demos) = data.get("demos").and_then(Value::as_object) {
        return demos.get(demo).and_then(Value::as_object);
    }
    let named = |entry: &'a Value| {
        entry
            .as_object()
            .filter(|obj| obj.get("demo").and_then(Value::as_str) == Some(demo))
    };
    ["demos", "resultados"]
        .into_iter()
        .filter_map(|key| data.get(key).and_then(Value::as_array))
        .flatten()
        .find_map(named)
        .or_else(|| {
            named(data).filter(|obj| obj.contains_key("total") || obj.contains_key("checks"))
        })
}

pub fn canal_numerica(demo: &str, reporte: Option<&Path>) -> Value {
    let Some(path) = reporte.filter(|p| p.is_file()) else {
        return json!({
            "estado": "not_evaluable",
            "causa": "Reporte DAX numérico ausente (dax_numeric_report no encontrado)",
        });
    };
    let data: Value = match read_bounded_bytes(path, MAX_REPORT_BYTES, "DAX numeric report")
        .and_then(|raw| decode_utf8_strip_bom(&raw, "DAX numeric report"))
        .and_then(|text| {
            serde_json::from_str(&text)
                .map_err(|error| Failure::new(format!("JSON error: {error}")))
        }) {
        Ok(value) => value,
        Err(exc) => {
            return json!({
                "estado": "not_evaluable",
                "causa": format!("Reporte DAX ilegible: {exc:?}"),
            });
        }
    };
    let Some(entrada) = entrada_demo(&data, demo) else {
        return json!({
            "estado": "not_evaluable",
            "causa": format!("El reporte DAX no contiene entradas para la demo '{demo}'"),
        });
    };
    let total = entrada
        .get("total")
        .or_else(|| entrada.get("checks"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let diferencias = entrada
        .get("diferencias")
        .or_else(|| entrada.get("mismatches"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if total == 0 {
        return json!({
            "estado": "not_evaluable",
            "causa": "Reporte DAX presente pero sin checks numéricos registrados",
        });
    }
    json!({
        "estado": if diferencias == 0 { "evaluada_ok" } else { "evaluada_con_diferencias" },
        "total_checks": total,
        "diferencias": diferencias,
    })
}

pub fn canal_web(demo: &str, clasificaciones: Option<&HashMap<String, Value>>) -> Value {
    let Some(map) = clasificaciones else {
        return json!({
            "estado": "not_evaluable",
            "causa": "Clasificación web ausente (classification jsonl no encontrado)",
        });
    };
    let Some(entrada) = map.get(demo) else {
        return json!({
            "estado": "not_evaluable",
            "causa": format!("La demo '{demo}' no aparece en la clasificación web"),
        });
    };
    json!({
        "estado": entrada.get("estado").cloned().unwrap_or(Value::Null),
        "estetica": entrada.get("estetica").cloned().unwrap_or(Value::Null),
        "parecido": entrada.get("parecido_dashboard_original").cloned().unwrap_or(Value::Null),
        "recomendacion": entrada.get("recomendacion").cloned().unwrap_or(Value::Null),
    })
}

pub fn decidir_veredicto(
    structural: &Value,
    numerica: &Value,
    web: &Value,
) -> (&'static str, Vec<String>) {
    let mut causas = Vec::new();
    let s_estado = structural
        .get("estado")
        .and_then(Value::as_str)
        .unwrap_or("");
    let n_estado = numerica.get("estado").and_then(Value::as_str).unwrap_or("");
    if s_estado == "fallo" {
        let causa = structural
            .get("causa")
            .and_then(Value::as_str)
            .unwrap_or("");
        causas.push(
            format!("Validación estructural falló: {causa}")
                .trim_end()
                .to_owned(),
        );
        return ("failed", causas);
    }
    if s_estado == "not_evaluable" && n_estado == "not_evaluable" {
        let s_causa = structural
            .get("causa")
            .and_then(Value::as_str)
            .unwrap_or("");
        let n_causa = numerica.get("causa").and_then(Value::as_str).unwrap_or("");
        causas.push(format!("Estructural: {s_causa}").trim_end().to_owned());
        causas.push(format!("Numérica: {n_causa}").trim_end().to_owned());
        return ("not_evaluable", causas);
    }
    let web_mejorar = web.get("recomendacion").and_then(Value::as_str) == Some("mejorar");
    let numerica_ok = n_estado == "evaluada_ok";
    if s_estado == "ok" && numerica_ok && !web_mejorar {
        return ("migrated_full", causas);
    }
    if s_estado == "not_evaluable" {
        let s_causa = structural
            .get("causa")
            .and_then(Value::as_str)
            .unwrap_or("");
        causas.push(format!("Estructural: {s_causa}").trim_end().to_owned());
    }
    if n_estado == "not_evaluable" {
        let n_causa = numerica.get("causa").and_then(Value::as_str).unwrap_or("");
        causas.push(format!("Numérica: {n_causa}").trim_end().to_owned());
    } else if !numerica_ok {
        let dif = numerica
            .get("diferencias")
            .map(Value::to_string)
            .unwrap_or_else(|| "?".to_owned());
        let tot = numerica
            .get("total_checks")
            .map(Value::to_string)
            .unwrap_or_else(|| "?".to_owned());
        causas.push(format!("Numérica con diferencias: {dif} de {tot} checks"));
    }
    if web_mejorar {
        causas.push("Web recomienda 'mejorar'".to_owned());
    }
    ("migrated_partial", causas)
}

pub fn cargar_clasificaciones(ruta: &Path) -> Outcome<Option<HashMap<String, Value>>> {
    if !ruta.is_file() {
        return Ok(None);
    }
    let raw = read_bounded_bytes(ruta, MAX_REPORT_BYTES, "Classifications JSONL")?;
    let text = decode_utf8_strip_bom(&raw, "Classifications JSONL")?;
    let mut indice = HashMap::new();
    for linea in text.lines() {
        if linea.trim().is_empty() {
            continue;
        }
        let entrada: Value = serde_json::from_str(linea).map_err(|error| {
            Failure::new(format!("Invalid JSONL in {}: {error}", ruta.display()))
        })?;
        let demo = entrada
            .get("demo")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new("Classification entry missing demo field."))?
            .to_owned();
        indice.insert(demo, entrada);
    }
    Ok(Some(indice))
}

pub fn validar_corpus(
    corpus_dir: &Path,
    neutral_dir: &Path,
    dax_report: Option<&Path>,
    clasificaciones: Option<&HashMap<String, Value>>,
) -> Value {
    let mut demos = Vec::new();
    if corpus_dir.is_dir()
        && let Ok(entries) = fs::read_dir(corpus_dir)
    {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir()
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
            {
                demos.push(name.to_owned());
            }
        }
    }
    demos.sort();

    let mut entradas = Vec::with_capacity(demos.len());
    let mut count_full = 0usize;
    let mut count_partial = 0usize;
    let mut count_failed = 0usize;
    let mut count_not_evaluable = 0usize;

    for directorio in demos {
        let demo = nombre_demo(&directorio);
        let structural = canal_structural(&demo, neutral_dir);
        let numerica = canal_numerica(&demo, dax_report);
        let web = canal_web(&demo, clasificaciones);
        let (veredicto, causas) = decidir_veredicto(&structural, &numerica, &web);
        match veredicto {
            "migrated_full" => count_full += 1,
            "migrated_partial" => count_partial += 1,
            "failed" => count_failed += 1,
            _ => count_not_evaluable += 1,
        }
        entradas.push(json!({
            "demo": demo,
            "structural": structural,
            "numerica": numerica,
            "web": web,
            "veredicto": veredicto,
            "causas": causas,
        }));
    }

    json!({
        "generated_at": Utc::now().to_rfc3339(),
        "reglas_veredicto": reglas_veredicto(),
        "demos": entradas,
        "summary": {
            "migrated_full": count_full,
            "migrated_partial": count_partial,
            "failed": count_failed,
            "not_evaluable": count_not_evaluable,
        },
    })
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-migration",
        "Validador integral de migracion Tableau->PowerBI->DataVIZ.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let corpus_dir = Path::new(matches.or("--corpus", DEFAULT_CORPUS_DIR));
    let neutral_dir = Path::new(matches.or("--neutral-dir", DEFAULT_NEUTRAL_DIR));
    let dax_report = Path::new(matches.or("--dax-report", DEFAULT_DAX_REPORT));
    let classifications_path = Path::new(matches.or("--classifications", DEFAULT_CLASSIFICATIONS));
    let clasificaciones = cargar_clasificaciones(classifications_path)?;
    let resultado = validar_corpus(
        corpus_dir,
        neutral_dir,
        Some(dax_report),
        clasificaciones.as_ref(),
    );
    let out_path = Path::new(matches.text("--out"));
    write_text_file(out_path, &json_pretty(&resultado)?)?;
    let summary_line = serde_json::to_string(&resultado["summary"])
        .map_err(|error| Failure::new(format!("Failed to serialize summary: {error}")))?;
    writeln!(streams.out, "{summary_line}")?;
    writeln!(streams.out, "Salida: {}", out_path.display())?;
    Ok(0)
}
