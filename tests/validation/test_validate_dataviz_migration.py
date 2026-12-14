
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

PROJECT_ROOT = Path(__file__).resolve().parents[2]
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))

from scripts.validate_dataviz_migration import (
    canal_numerica,
    canal_structural,
    cargar_clasificaciones,
    decidir_veredicto,
    nombre_demo,
    validar_corpus,
)


class TestNombreDemo:
    def test_quita_sufijo_hash(self) -> None:
        assert nombre_demo("kpi-disponibilidad-cba99b656a") == "kpi-disponibilidad"


class TestCanalNumerica:
    def test_reporte_ausente_es_not_evaluable_con_causa(self, tmp_path: Path) -> None:
        canal = canal_numerica("demo-a", None)
        assert canal["estado"] == "not_evaluable"
        assert "ausente" in canal["causa"]

    def test_reporte_con_diferencias(self, tmp_path: Path) -> None:
        reporte = tmp_path / "dax.json"
        reporte.write_text(
            json.dumps({"demos": [{"demo": "demo-a", "total": 10, "diferencias": 3}]}),
            encoding="utf-8",
        )
        canal = canal_numerica("demo-a", reporte)
        assert canal["estado"] == "evaluada_con_diferencias"
        assert canal["diferencias"] == 3

    def test_reporte_sin_entrada_para_demo(self, tmp_path: Path) -> None:
        reporte = tmp_path / "dax.json"
        reporte.write_text(
            json.dumps({"demos": {"otra": {"total": 5, "diferencias": 0}}}), encoding="utf-8"
        )
        canal = canal_numerica("demo-a", reporte)
        assert canal["estado"] == "not_evaluable"
        assert "demo-a" in canal["causa"]


class TestDecidirVeredicto:
    def test_failed_cuando_structural_falla(self) -> None:
        veredicto, causas = decidir_veredicto(
            {"estado": "fallo", "causa": "errores"}, {"estado": "evaluada_ok"}, {}
        )
        assert veredicto == "failed"
        assert causas

    def test_not_evaluable_sin_evidencia(self) -> None:
        veredicto, _ = decidir_veredicto(
            {"estado": "not_evaluable", "causa": "sin pbip"},
            {"estado": "not_evaluable", "causa": "sin reporte"},
            {},
        )
        assert veredicto == "not_evaluable"

    def test_migrated_full(self) -> None:
        veredicto, causas = decidir_veredicto(
            {"estado": "ok"},
            {"estado": "evaluada_ok"},
            {"recomendacion": "aceptar"},
        )
        assert veredicto == "migrated_full"
        assert causas == []

    def test_migrated_partial_por_web_mejorar(self) -> None:
        veredicto, causas = decidir_veredicto(
            {"estado": "ok"},
            {"estado": "evaluada_ok"},
            {"recomendacion": "mejorar"},
        )
        assert veredicto == "migrated_partial"
        assert any("mejorar" in c for c in causas)

    def test_migrated_partial_por_numerica_no_evaluada(self) -> None:
        veredicto, causas = decidir_veredicto(
            {"estado": "ok"},
            {"estado": "not_evaluable", "causa": "sin reporte"},
            {"recomendacion": "aceptar"},
        )
        assert veredicto == "migrated_partial"
        assert any("Numérica" in c for c in causas)


@pytest.fixture(scope="module")
def fixture_corpus(tmp_path_factory: pytest.TempPathFactory) -> dict[str, Path]:
    tmp_path = tmp_path_factory.mktemp("migration")
    corpus = tmp_path / "corpus"
    neutral = tmp_path / "neutral"
    for demo in ("full-aaaa1111", "partial-bbbb2222", "failed-cccc3333", "sinpbip-dddd4444"):
        (corpus / demo).mkdir(parents=True)
    for demo, exito in (("full", True), ("partial", True), ("failed", False)):
        pbip_dir = neutral / f"{demo}-20260801"
        report = pbip_dir / f"{demo}.Report" / "definition" / "pages" / "p1" / "visuals" / "v1"
        report.mkdir(parents=True)
        (pbip_dir / f"{demo}.SemanticModel" / "definition" / "tables").mkdir(parents=True)
        (pbip_dir / f"{demo}.SemanticModel" / "definition" / "tables" / "t.tmdl").write_text(
            "table t", encoding="utf-8"
        )
        (pbip_dir / f"{demo}.pbip").write_text("{}", encoding="utf-8")
        (pbip_dir / f"{demo}.Report" / "definition" / "pages" / "pages.json").write_text(
            "[]", encoding="utf-8"
        )
        if exito:
            (pbip_dir / f"{demo}.Report" / "definition" / "pages" / "p1" / "page.json").write_text(
                json.dumps({"displayName": "P1"}), encoding="utf-8"
            )
            (report / "visual.json").write_text(
                json.dumps({"visual": {"visualType": "barChart"}}), encoding="utf-8"
            )
    clasif = tmp_path / "classification.jsonl"
    filas = [
        {"demo": "full", "estado": "observado", "estetica": "alta",
         "parecido_dashboard_original": "alta", "recomendacion": "aceptar"},
        {"demo": "partial", "estado": "observado", "estetica": "baja",
         "parecido_dashboard_original": "baja", "recomendacion": "mejorar"},
    ]
    clasif.write_text(
        "\n".join(json.dumps(f, ensure_ascii=False) for f in filas), encoding="utf-8"
    )
    dax = tmp_path / "dax.json"
    dax.write_text(
        json.dumps({"demos": {"full": {"total": 5, "diferencias": 0}}}), encoding="utf-8"
    )
    return {"corpus": corpus, "neutral": neutral, "clasif": clasif, "dax": dax}


class TestValidarCorpus:
    def test_cuatro_veredictos(self, fixture_corpus: dict[str, Path]) -> None:
        resultado = validar_corpus(
            corpus_dir=fixture_corpus["corpus"],
            neutral_dir=fixture_corpus["neutral"],
            dax_report=fixture_corpus["dax"],
            clasificaciones=cargar_clasificaciones(fixture_corpus["clasif"]),
        )
        por_demo = {e["demo"]: e["veredicto"] for e in resultado["demos"]}
        assert por_demo == {
            "full": "migrated_full",
            "partial": "migrated_partial",
            "failed": "failed",
            "sinpbip": "not_evaluable",
        }
        assert resultado["summary"] == {
            "migrated_full": 1,
            "migrated_partial": 1,
            "failed": 1,
            "not_evaluable": 1,
        }

        entrada = next(e for e in resultado["demos"] if e["demo"] == "sinpbip")
        assert entrada["causas"], "not_evaluable debe llevar causas"
        assert all(c.strip() for c in entrada["causas"])

    def test_reporte_dax_ausente_degrada_a_partial(self, fixture_corpus: dict[str, Path]) -> None:
        resultado = validar_corpus(
            corpus_dir=fixture_corpus["corpus"],
            neutral_dir=fixture_corpus["neutral"],
            dax_report=None,
            clasificaciones=cargar_clasificaciones(fixture_corpus["clasif"]),
        )
        full = next(e for e in resultado["demos"] if e["demo"] == "full")
        assert full["veredicto"] == "migrated_partial"
        assert any("Numérica" in c for c in full["causas"])


class TestCanalStructural:
    def test_pbip_ok(self, fixture_corpus: dict[str, Path]) -> None:
        canal = canal_structural("full", fixture_corpus["neutral"])
        assert canal["estado"] == "ok"
        assert canal["visuales"] >= 1

    def test_sin_pbip_not_evaluable(self, fixture_corpus: dict[str, Path]) -> None:
        canal = canal_structural("sinpbip", fixture_corpus["neutral"])
        assert canal["estado"] == "not_evaluable"
        assert "causa" in canal
