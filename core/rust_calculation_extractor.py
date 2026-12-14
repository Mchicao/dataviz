from __future__ import annotations

import logging
import os
import stat
import time
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.calculation_extractor import (
        CalculatedField,
        CalculationType,
        ParameterInfo,
        WorkbookCalculations,
    )

PROTOCOL = "dataviz.calculation_extractor.v1"
MODE_ENV = "DATAVIZ_CALCULATION_EXTRACTOR_MODE"
BINARY_ENV = "DATAVIZ_CALCULATION_EXTRACTOR_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_XML_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 1_500_000
TIMEOUT_SECONDS = 10.0
INT64_MIN = -(2**63)
INT64_MAX = 2**63 - 1

_CALCULATION_KEYS = frozenset(
    {
        "name",
        "caption",
        "formula",
        "datatype",
        "calc_type",
        "referenced_columns",
        "is_used",
        "complexity_score",
        "source_datasource",
        "used_by_worksheets",
        "referenced_parameters",
    }
)
_PARAMETER_KEYS = frozenset(
    {
        "name",
        "caption",
        "datatype",
        "default_value",
        "allowable_values",
        "min_value",
        "max_value",
        "source_datasource",
        "used_by_worksheets",
        "referenced_by",
    }
)
_ANALYSIS_KEYS = frozenset(
    {
        "file_path",
        "calculated_fields",
        "parameters",
        "worksheet_field_usage",
        "unresolved_worksheet_fields",
        "parameter_filter_usage",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustCalculationExtractorError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_calculation_extractor",
    "Calculation extractor",
    RustCalculationExtractorError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-calculation-extractor", BINARY_ENV, RustCalculationExtractorError, "Calculation extractor",
        check_override_parents=False,
    )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    rel = path.relative_to(anchor)
    cur = anchor
    if cur.is_symlink() or _is_junction(cur):
        raise RustCalculationExtractorError("Calculation extractor must not traverse symlinks.")
    for part in rel.parts:
        cur = cur / part
        if cur.is_symlink() or _is_junction(cur):
            raise RustCalculationExtractorError(
                "Calculation extractor must not traverse symlinks."
            )


def _read_regular_xml(path: Path) -> str:
    try:
        st = path.lstat()
    except OSError:
        raise RustCalculationExtractorError(
            "Calculation extractor failed to stat XML file."
        ) from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path) or not stat.S_ISREG(st.st_mode):
        raise RustCalculationExtractorError(
            "Calculation extractor requires a regular non-symlink XML file."
        )
    if st.st_size > MAX_XML_BYTES:
        raise RustCalculationExtractorError("Calculation extractor XML file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_XML_BYTES + 1)
    except OSError:
        raise RustCalculationExtractorError(
            "Calculation extractor failed to read XML file."
        ) from None
    if len(raw_bytes) > MAX_XML_BYTES:
        raise RustCalculationExtractorError("Calculation extractor XML file exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustCalculationExtractorError(
            "Calculation extractor XML must be valid UTF-8."
        ) from None


def _read_bounded_workbook_xml(file_path: str) -> str:
    if not isinstance(file_path, str) or not file_path or "\x00" in file_path:
        raise RustCalculationExtractorError(
            "Calculation extractor file_path must be a valid string."
        )
    path = Path(file_path)
    if path.is_symlink() or _is_junction(path) or any(_is_junction(p) for p in path.parents):
        raise RustCalculationExtractorError(
            "Calculation extractor requires a regular non-symlink workbook file."
        )
    try:
        st = path.lstat()
    except OSError:
        raise RustCalculationExtractorError(
            "Calculation extractor workbook file does not exist."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustCalculationExtractorError(
            "Calculation extractor requires a regular non-symlink workbook file."
        )
    if file_path.lower().endswith(".twbx"):
        from core.twbx_extractor import cleanup_temp_dir, extract_twb_from_twbx

        temp_dir = ""
        try:
            with path.open("rb") as stream:
                twb_path_str, temp_dir = extract_twb_from_twbx(stream)
            twb_path = Path(twb_path_str).resolve()
            temp_root = Path(temp_dir).resolve()
            _check_no_symlink_chain(twb_path, temp_root)
            return _read_regular_xml(twb_path)
        except RustCalculationExtractorError:
            raise
        except (OSError, ValueError, zipfile.BadZipFile):
            raise RustCalculationExtractorError(
                "Calculation extractor failed to extract TWBX workbook."
            ) from None
        finally:
            if temp_dir:
                cleanup_temp_dir(temp_dir)
    return _read_regular_xml(path)


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    if response.get("status") == "ok":
        return response
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustCalculationExtractorError(f"Calculation extractor {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    return _require_str(value, name)


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustCalculationExtractorError(f"Calculation extractor {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int or not INT64_MIN <= value <= INT64_MAX:
        raise RustCalculationExtractorError(f"Calculation extractor {name} must be an int64.")
    return value


def _require_text(value: Any, name: str) -> str:
    text = _require_str(value, name)
    try:
        size = len(text.encode("utf-8"))
    except UnicodeEncodeError:
        raise RustCalculationExtractorError(
            f"Calculation extractor {name} must be valid Unicode."
        ) from None
    if size > MAX_STRING:
        raise RustCalculationExtractorError(f"Calculation extractor {name} budget exceeded.")
    return text


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustCalculationExtractorError(f"Calculation extractor {name} must be a list.")
    return [_require_str(item, name) for item in value]


def _require_usage(value: Any, name: str) -> dict[str, list[str]]:
    if not isinstance(value, dict) or len(value) > MAX_ITEMS:
        raise RustCalculationExtractorError(f"Calculation extractor {name} must be a mapping.")
    return {
        _require_str(key, name): _require_str_list(items, name) for key, items in value.items()
    }


def _require_calc_type(value: Any, name: str) -> CalculationType:
    from core.calculation_extractor import CalculationType

    try:
        return CalculationType(_require_str(value, name))
    except ValueError:
        raise RustCalculationExtractorError(
            f"Calculation extractor {name} value is invalid."
        ) from None


def _reconstruct_calculation(payload: Any) -> CalculatedField:
    from core.calculation_extractor import CalculatedField

    if not isinstance(payload, dict) or set(payload) != _CALCULATION_KEYS:
        raise RustCalculationExtractorError(
            "Calculation extractor calculation payload shape is invalid."
        )
    return CalculatedField(
        name=_require_str(payload["name"], "name"),
        caption=_require_str(payload["caption"], "caption"),
        formula=_require_str(payload["formula"], "formula"),
        datatype=_require_str(payload["datatype"], "datatype"),
        calc_type=_require_calc_type(payload["calc_type"], "calc_type"),
        referenced_columns=_require_str_list(payload["referenced_columns"], "referenced_columns"),
        is_used=_require_bool(payload["is_used"], "is_used"),
        complexity_score=_require_int(payload["complexity_score"], "complexity_score"),
        source_datasource=_require_opt_str(payload["source_datasource"], "source_datasource"),
        used_by_worksheets=_require_str_list(payload["used_by_worksheets"], "used_by_worksheets"),
        referenced_parameters=_require_str_list(
            payload["referenced_parameters"], "referenced_parameters"
        ),
    )


def _reconstruct_parameter(payload: Any) -> ParameterInfo:
    from core.calculation_extractor import ParameterInfo

    if not isinstance(payload, dict) or set(payload) != _PARAMETER_KEYS:
        raise RustCalculationExtractorError(
            "Calculation extractor parameter payload shape is invalid."
        )
    return ParameterInfo(
        name=_require_str(payload["name"], "name"),
        caption=_require_str(payload["caption"], "caption"),
        datatype=_require_str(payload["datatype"], "datatype"),
        default_value=_require_opt_str(payload["default_value"], "default_value"),
        allowable_values=_require_str_list(payload["allowable_values"], "allowable_values"),
        min_value=_require_opt_str(payload["min_value"], "min_value"),
        max_value=_require_opt_str(payload["max_value"], "max_value"),
        source_datasource=_require_opt_str(payload["source_datasource"], "source_datasource"),
        used_by_worksheets=_require_str_list(payload["used_by_worksheets"], "used_by_worksheets"),
        referenced_by=_require_str_list(payload["referenced_by"], "referenced_by"),
    )


def _reconstruct_analysis(payload: Any, expected_file_path: str) -> WorkbookCalculations:
    from core.calculation_extractor import CalculationType, WorkbookCalculations
    from core.dax_converter import suggest_dax

    if not isinstance(payload, dict) or set(payload) != _ANALYSIS_KEYS:
        raise RustCalculationExtractorError(
            "Calculation extractor analysis payload shape is invalid."
        )
    file_path = _require_str(payload["file_path"], "file_path")
    if file_path != expected_file_path:
        raise RustCalculationExtractorError("Calculation extractor file_path mismatch.")
    raw_calculations = payload["calculated_fields"]
    raw_parameters = payload["parameters"]
    if (
        not isinstance(raw_calculations, list)
        or not isinstance(raw_parameters, list)
        or len(raw_calculations) > MAX_ITEMS
        or len(raw_parameters) > MAX_ITEMS
    ):
        raise RustCalculationExtractorError("Calculation extractor analysis lists are invalid.")
    calculations = [_reconstruct_calculation(item) for item in raw_calculations]
    for calculation in calculations:
        if calculation.calc_type != CalculationType.BIN:
            calculation.dax_suggestion = suggest_dax(calculation.formula).get("dax_suggestion")
    return WorkbookCalculations(
        file_path=file_path,
        calculated_fields=calculations,
        parameters=[_reconstruct_parameter(item) for item in raw_parameters],
        worksheet_field_usage=_require_usage(
            payload["worksheet_field_usage"], "worksheet_field_usage"
        ),
        unresolved_worksheet_fields=_require_usage(
            payload["unresolved_worksheet_fields"], "unresolved_worksheet_fields"
        ),
        parameter_filter_usage=_require_usage(
            payload["parameter_filter_usage"], "parameter_filter_usage"
        ),
    )


def _serialize_report_analysis(analysis: WorkbookCalculations) -> dict[str, Any]:
    from core.calculation_extractor import CalculationType

    if not all(
        hasattr(analysis, name) for name in ("file_path", "calculated_fields", "parameters")
    ):
        raise RustCalculationExtractorError(
            "Calculation extractor analysis must be a WorkbookCalculations."
        )
    calculations = analysis.calculated_fields
    parameters = analysis.parameters
    if (
        not isinstance(calculations, list)
        or not isinstance(parameters, list)
        or len(calculations) > MAX_ITEMS
        or len(parameters) > MAX_ITEMS
    ):
        raise RustCalculationExtractorError("Calculation extractor analysis lists are invalid.")
    serialized_calculations: list[dict[str, Any]] = []
    for calculation in calculations:
        if not isinstance(calculation.calc_type, CalculationType):
            raise RustCalculationExtractorError(
                "Calculation extractor calc_type must be a CalculationType."
            )
        serialized_calculations.append(
            {
                "caption": _require_str(calculation.caption, "caption"),
                "formula": _require_str(calculation.formula, "formula"),
                "calc_type": calculation.calc_type.value,
                "referenced_columns": _require_str_list(
                    calculation.referenced_columns, "referenced_columns"
                ),
                "complexity_score": _require_int(calculation.complexity_score, "complexity_score"),
            }
        )
    serialized_parameters = [
        {
            "caption": _require_str(parameter.caption, "caption"),
            "datatype": _require_str(parameter.datatype, "datatype"),
            "default_value": _require_opt_str(parameter.default_value, "default_value"),
            "allowable_values": _require_str_list(parameter.allowable_values, "allowable_values"),
        }
        for parameter in parameters
    ]
    return {
        "file_path": _require_str(analysis.file_path, "file_path"),
        "calculated_fields": serialized_calculations,
        "parameters": serialized_parameters,
    }


def _call(op: str, fields: dict[str, Any], keys: set[str]) -> dict[str, Any]:
    response = _execute({"protocol": PROTOCOL, "op": op, **fields})
    if set(response) != {"protocol", "status", *keys}:
        raise RustCalculationExtractorError(f"Calculation extractor {op} response shape is invalid.")
    return response


def classify_calculation_native(formula: str) -> CalculationType:
    response = _call(
        "classify_calculation", {"formula": _require_text(formula, "formula")}, {"calc_type"}
    )
    return _require_calc_type(response["calc_type"], "calc_type")


def extract_referenced_columns_native(formula: str) -> list[str]:
    response = _call(
        "extract_referenced_columns", {"formula": _require_text(formula, "formula")}, {"columns"}
    )
    return _require_str_list(response["columns"], "columns")


def extract_referenced_parameters_native(text: str) -> list[str]:
    response = _call(
        "extract_referenced_parameters", {"text": _require_text(text, "text")}, {"parameters"}
    )
    return _require_str_list(response["parameters"], "parameters")


def calculate_complexity_native(formula: str, calc_type: CalculationType) -> int:
    from core.calculation_extractor import CalculationType

    if not isinstance(calc_type, CalculationType):
        raise RustCalculationExtractorError(
            "Calculation extractor calc_type must be a CalculationType."
        )
    response = _call(
        "calculate_complexity",
        {"formula": _require_text(formula, "formula"), "calc_type": calc_type.value},
        {"score"},
    )
    return _require_int(response["score"], "score")


def decode_formula_native(formula: str) -> str:
    response = _call("decode_formula", {"formula": _require_text(formula, "formula")}, {"formula"})
    return _require_str(response["formula"], "formula")


def extract_calculations_native(file_path: str) -> WorkbookCalculations:
    xml = _read_bounded_workbook_xml(file_path)
    response = _call("extract_calculations", {"file_path": file_path, "xml": xml}, {"analysis"})
    return _reconstruct_analysis(response["analysis"], file_path)


def generate_calculation_report_native(analysis: WorkbookCalculations) -> str:
    response = _call(
        "generate_calculation_report",
        {"analysis": _serialize_report_analysis(analysis)},
        {"report"},
    )
    return _require_str(response["report"], "report")


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call)


def dispatch_classify_calculation(
    formula: str, oracle: Callable[[str], CalculationType]
) -> CalculationType:
    return _dispatch(lambda: oracle(formula), lambda: classify_calculation_native(formula))


def dispatch_extract_referenced_columns(
    formula: str, oracle: Callable[[str], list[str]]
) -> list[str]:
    return _dispatch(lambda: oracle(formula), lambda: extract_referenced_columns_native(formula))


def dispatch_extract_referenced_parameters(
    text: str, oracle: Callable[[str], list[str]]
) -> list[str]:
    return _dispatch(lambda: oracle(text), lambda: extract_referenced_parameters_native(text))


def dispatch_calculate_complexity(
    formula: str,
    calc_type: CalculationType,
    oracle: Callable[[str, CalculationType], int],
) -> int:
    return _dispatch(
        lambda: oracle(formula, calc_type),
        lambda: calculate_complexity_native(formula, calc_type),
    )


def dispatch_decode_formula(formula: str, oracle: Callable[[str], str]) -> str:
    return _dispatch(lambda: oracle(formula), lambda: decode_formula_native(formula))


def dispatch_extract_calculations(
    file_path: str, oracle: Callable[[str], WorkbookCalculations]
) -> WorkbookCalculations:
    return _dispatch(lambda: oracle(file_path), lambda: extract_calculations_native(file_path))


def dispatch_generate_calculation_report(
    analysis: WorkbookCalculations, oracle: Callable[[WorkbookCalculations], str]
) -> str:
    return _dispatch(
        lambda: oracle(analysis), lambda: generate_calculation_report_native(analysis)
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MAX_XML_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustCalculationExtractorError",
    "TIMEOUT_SECONDS",
    "calculate_complexity_native",
    "classify_calculation_native",
    "configured_binary",
    "configured_mode",
    "decode_formula_native",
    "dispatch_calculate_complexity",
    "dispatch_classify_calculation",
    "dispatch_decode_formula",
    "dispatch_extract_calculations",
    "dispatch_extract_referenced_columns",
    "dispatch_extract_referenced_parameters",
    "dispatch_generate_calculation_report",
    "extract_calculations_native",
    "extract_referenced_columns_native",
    "extract_referenced_parameters_native",
    "generate_calculation_report_native",
    "parse_response",
]
