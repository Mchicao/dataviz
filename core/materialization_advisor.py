import re
from dataclasses import dataclass

from core import rust_core_toolbox as toolbox
from core.calculation_extractor import CalculatedField


@dataclass
class MaterializationSuggestion:
    calc_name: str
    logic_type: str
    complexity: int
    description: str

    @property
    def title(self) -> str:
        return f"Materializar lógica de {self.calc_name}"


def _analyze_python(
    calculations: list[CalculatedField], threshold: int = 4
) -> list[MaterializationSuggestion]:
    suggestions = []

    for calc in calculations:
        formula = calc.formula.upper()

        if "CASE" in formula:
            when_count = formula.count("WHEN")
            if when_count >= threshold:
                suggestions.append(
                    MaterializationSuggestion(
                        calc_name=calc.caption,
                        logic_type="CASE",
                        complexity=when_count,
                        description=f"El cálculo contiene {when_count} condiciones WHEN. Se recomienda crear una tabla de equivalencias en la BD.",
                    )
                )
                continue

        if re.search(r"\bIF\b|\bIIF\s*\(", formula):
            branch_count = len(re.findall(r"\bIF\b|\bELSEIF\b|\bIIF\s*\(", formula))
            if branch_count >= threshold:
                suggestions.append(
                    MaterializationSuggestion(
                        calc_name=calc.caption,
                        logic_type="IF/ELSEIF",
                        complexity=branch_count,
                        description=f"El cálculo contiene {branch_count} bloques lógicos. Considera mover esta lógica a una tabla dimensional.",
                    )
                )

    return sorted(suggestions, key=lambda x: x.complexity, reverse=True)


def _analyze_rust(
    calculations: list[CalculatedField], threshold: int = 4
) -> list[MaterializationSuggestion]:
    payload = [{"caption": calc.caption, "formula": calc.formula} for calc in calculations]
    result = toolbox.execute(
        "analyze_materialization", {"calculations": payload, "threshold": threshold}
    )
    return [
        MaterializationSuggestion(
            calc_name=toolbox.require(item.get("calc_name"), str, "calc_name"),
            logic_type=toolbox.require(item.get("logic_type"), str, "logic_type"),
            complexity=toolbox.require(item.get("complexity"), int, "complexity"),
            description=toolbox.require(item.get("description"), str, "description"),
        )
        for item in toolbox.require_list(result, dict, "suggestions")
    ]


def analyze_materialization_opportunities(
    calculations: list[CalculatedField], threshold: int = 4
) -> list[MaterializationSuggestion]:
    return toolbox.dispatch(
        "analyze_materialization",
        lambda: _analyze_python(calculations, threshold),
        lambda: _analyze_rust(calculations, threshold),
    )
