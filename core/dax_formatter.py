import re

from core.rust_dax_formatter import (
    dispatch_format_dax,
    dispatch_format_dax_local,
    dispatch_format_measure,
    dispatch_validate_dax_syntax,
)

try:
    import requests

    REQUESTS_AVAILABLE = True
except ImportError:
    REQUESTS_AVAILABLE = False

DAX_FORMATTER_URL = "https:\x2f\x2fwww.daxformatter.com/api/daxformatter/DaxFormat"


def _format_dax_python(dax_code: str, timeout: int = 10) -> str:
    if not REQUESTS_AVAILABLE:
        return _format_dax_local_python(dax_code)

    if not dax_code or not dax_code.strip():
        return dax_code

    try:
        response = requests.post(
            DAX_FORMATTER_URL,
            data={"fx": dax_code},
            timeout=timeout,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )

        if response.status_code == 200:
            result = response.json()
            formatted = result.get("formatted", dax_code)
            if result.get("errors"):
                return dax_code
            return formatted

        return dax_code

    except Exception:
        return _format_dax_local_python(dax_code)


def format_dax(dax_code: str, timeout: int = 10) -> str:
    return dispatch_format_dax(dax_code, timeout, _format_dax_python)


def _format_dax_local_python(dax_code: str) -> str:
    if not dax_code:
        return dax_code

    code = " ".join(dax_code.split())

    keywords = [
        "RETURN",
        "VAR",
        "EVALUATE",
        "DEFINE",
        "MEASURE",
        "COLUMN",
    ]

    for kw in keywords:
        code = re.sub(rf"\b({kw})\b", r"\n\1", code, flags=re.IGNORECASE)

    if code.count(",") > 3:
        code = re.sub(r",\s*", ",\n    ", code)

    code = re.sub(r"\n\s*\n", "\n", code)

    return code.strip()


def _format_dax_local(dax_code: str) -> str:
    return dispatch_format_dax_local(dax_code, _format_dax_local_python)


def _format_measure_python(measure_name: str, expression: str) -> str:
    formatted_expr = _format_dax_python(expression)
    return f"{measure_name} = \n{formatted_expr}"


def format_measure(measure_name: str, expression: str) -> str:
    return dispatch_format_measure(measure_name, expression, _format_measure_python)


def _validate_dax_syntax_python(dax_code: str) -> tuple[bool, str]:
    if not dax_code or not dax_code.strip():
        return False, "Código DAX vacío"

    open_parens = dax_code.count("(")
    close_parens = dax_code.count(")")
    if open_parens != close_parens:
        return False, f"Paréntesis desbalanceados: {open_parens} abiertos, {close_parens} cerrados"

    quotes = dax_code.count('"')
    if quotes % 2 != 0:
        return False, "Comillas desbalanceadas"

    open_brackets = dax_code.count("[")
    close_brackets = dax_code.count("]")
    if open_brackets != close_brackets:
        return (
            False,
            f"Corchetes desbalanceados: {open_brackets} abiertos, {close_brackets} cerrados",
        )

    return True, ""


def validate_dax_syntax(dax_code: str) -> tuple[bool, str]:
    return dispatch_validate_dax_syntax(dax_code, _validate_dax_syntax_python)


if __name__ == "__main__":
    sample_dax = (
        "\n"
        '    CALCULATE(SUM(Sales[Amount]),FILTER(ALL(Date),Date[Year]=YEAR(TODAY())),Products[Category]="Electronics")\n'
        "    "
    )

    print("DAX Original:")
    print(sample_dax)
    print("\nDAX Formateado:")
    print(format_dax(sample_dax))
