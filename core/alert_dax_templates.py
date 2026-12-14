
from collections.abc import Mapping

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox


def _message_measure_python(
    table_name: str,
    check_empty: bool = True,
    check_maintenance: bool = True,
    check_outdated: bool = False,
    date_column: str | None = None,
    days_tolerance: int = 7,
    custom_message: str | None = None,
    kpi_rules: list[dict] | None = None,
) -> str:

    dax = "// Medida generada automáticamente por BI Bridge Studio\n"
    dax += "VAR _ActivarMantenimiento = 0 -- Cambiar a 1 para activar manualmente\n"

    dax += f"VAR _ConteoDatos = COUNTROWS('{table_name}') + 0\n"

    if check_outdated and date_column:
        dax += f"VAR _UltimaFecha = MAX('{table_name}'[{date_column}])\n"
        dax += "VAR _DiasDesactualizado = DATEDIFF(_UltimaFecha, TODAY(), DAY)\n"

    kpi_vars = []
    if kpi_rules:
        for i, rule in enumerate(kpi_rules):
            expr = rule.get("expression")
            op = rule.get("operator", "<")
            val = rule.get("threshold", "0")
            var_name = f"_KPIAlerta_{i}"
            dax += f"VAR {var_name} = ({expr}) {op} {val}\n"
            kpi_vars.append(var_name)

    dax += "\n// Criterios de Activación\n"
    conditions = []
    messages_parts = []

    if check_maintenance:
        dax += 'VAR _MsgMaint = IF(_ActivarMantenimiento = 1, "🔧 MODO MANTENIMIENTO ACTIVO", BLANK())\n'
        conditions.append("_ActivarMantenimiento = 1")
        messages_parts.append("_MsgMaint")

    if check_empty:
        dax += 'VAR _MsgEmpty = IF(_ConteoDatos = 0, "🚫 LA TABLA NO TIENE DATOS", BLANK())\n'
        conditions.append("_ConteoDatos = 0")
        messages_parts.append("_MsgEmpty")

    if check_outdated and date_column:
        dax += f'VAR _MsgOutdated = IF(_DiasDesactualizado > {days_tolerance}, "📅 DATOS DESACTUALIZADOS (" & _DiasDesactualizado & " días)", BLANK())\n'
        conditions.append(f"_DiasDesactualizado > {days_tolerance}")
        messages_parts.append("_MsgOutdated")

    if kpi_rules:
        for i, rule in enumerate(kpi_rules):
            rule_msg = rule.get("message", f"KPI fuera de rango ({i + 1})")
            dax += f'VAR _MsgKPI_{i} = IF({kpi_vars[i]}, "⚠️ {rule_msg}", BLANK())\n'
            conditions.append(kpi_vars[i])
            messages_parts.append(f"_MsgKPI_{i}")

    dax += "\nRETURN\n"
    if custom_message:
        condition_str = " || ".join(conditions) if conditions else "FALSE()"
        dax += f'    IF({condition_str}, "{custom_message}", BLANK())\n'
    else:
        msgs_joined = ", ".join(messages_parts)
        dax += f'    COMBINEVALUES(" | ", {msgs_joined})\n'

    return dax


def _color_text_measure_python(table_name: str, measure_name_message: str) -> str:
    dax = f"""
VAR _AlertaActiva = NOT(ISBLANK([{measure_name_message}]))
RETURN
    IF(
        _AlertaActiva,
        "#D64550", -- Rojo
        "#FFFFFF00" -- Transparente
    )
"""
    return dax.strip()


def _color_bg_measure_python(table_name: str, measure_name_message: str) -> str:
    dax = f"""
VAR _AlertaActiva = NOT(ISBLANK([{measure_name_message}]))
RETURN
    IF(
        _AlertaActiva,
        "#FFFFFF", -- Blanco Opaco (tapa el visual de atrás)
        "#FFFFFF00" -- Transparente
    )
"""
    return dax.strip()


def _rust_text(op: str, args: Mapping[str, object]) -> str:
    return toolbox.require(toolbox.execute(op, args), str, "DAX measure")


class AlertDaxGenerator:
    @staticmethod
    def generate_message_measure(
        table_name: str,
        check_empty: bool = True,
        check_maintenance: bool = True,
        check_outdated: bool = False,
        date_column: str | None = None,
        days_tolerance: int = 7,
        custom_message: str | None = None,
        kpi_rules: list[dict] | None = None,
    ) -> str:
        args = {
            "table_name": table_name,
            "check_empty": check_empty,
            "check_maintenance": check_maintenance,
            "check_outdated": check_outdated,
            "date_column": date_column,
            "days_tolerance": days_tolerance,
            "custom_message": custom_message,
            "kpi_rules": kpi_rules,
        }
        return toolbox.dispatch(
            "alert_dax_message",
            lambda: _message_measure_python(**args),
            lambda: _rust_text("alert_dax_message", args),
        )

    @staticmethod
    def generate_color_text_measure(table_name: str, measure_name_message: str) -> str:
        args = {"table_name": table_name, "measure_name_message": measure_name_message}
        return toolbox.dispatch(
            "alert_dax_color_text",
            lambda: _color_text_measure_python(table_name, measure_name_message),
            lambda: _rust_text("alert_dax_color_text", args),
        )

    @staticmethod
    def generate_color_bg_measure(table_name: str, measure_name_message: str) -> str:
        args = {"table_name": table_name, "measure_name_message": measure_name_message}
        return toolbox.dispatch(
            "alert_dax_color_bg",
            lambda: _color_bg_measure_python(table_name, measure_name_message),
            lambda: _rust_text("alert_dax_color_bg", args),
        )
