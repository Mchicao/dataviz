
from dataclasses import dataclass

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox

DRIVER_LABELS: dict[str, str] = {
    "redshift": "Redshift",
    "postgresql": "PostgreSQL",
    "sqlserver": "SQL Server",
    "oracle": "Oracle",
}

DEFAULT_DRIVER = "redshift"

_DRIVER_DEFAULT_PORTS: dict[str, int] = {
    "redshift": 5439,
    "postgresql": 5432,
    "sqlserver": 1433,
    "oracle": 1521,
}


def _is_valid_driver(driver: object) -> bool:
    return isinstance(driver, str) and driver in DRIVER_LABELS


def _resolve_driver_preference_python(prev: str | None, selected: str) -> str:
    if _is_valid_driver(selected):
        return selected
    if _is_valid_driver(prev):
        return prev
    return DEFAULT_DRIVER


def _resolve_driver_preference_rust(prev: str | None, selected: str) -> str:
    result = toolbox.execute(
        "db_ui_state",
        {"function": "resolve_driver_preference", "prev": prev, "selected": selected},
    )
    return toolbox.require(result, str, "driver")


def resolve_driver_preference(prev: str | None, selected: str) -> str:
    return toolbox.dispatch(
        "db_ui_state",
        lambda: _resolve_driver_preference_python(prev, selected),
        lambda: _resolve_driver_preference_rust(prev, selected),
    )


@dataclass
class FormField:

    name: str
    label: str
    default_port: int = 0
    secret: bool = False


def _driver_form_fields_python(driver: str) -> list[FormField]:
    resolved = _resolve_driver_preference_python(None, driver)
    return [
        FormField(name="server", label="Servidor"),
        FormField(
            name="port",
            label="Puerto",
            default_port=_DRIVER_DEFAULT_PORTS[resolved],
        ),
        FormField(name="database", label="Base de Datos"),
        FormField(name="username", label="Usuario"),
        FormField(name="password", label="Contraseña", secret=True),
    ]


def _driver_form_fields_rust(driver: str) -> list[FormField]:
    result = toolbox.execute("db_ui_state", {"function": "driver_form_fields", "driver": driver})
    return [
        FormField(
            name=toolbox.require(item.get("name"), str, "field name"),
            label=toolbox.require(item.get("label"), str, "field label"),
            default_port=toolbox.require(item.get("default_port"), int, "field port"),
            secret=toolbox.require(item.get("secret"), bool, "field secret"),
        )
        for item in toolbox.require_list(result, dict, "form fields")
    ]


def driver_form_fields(driver: str) -> list[FormField]:
    return toolbox.dispatch(
        "db_ui_state",
        lambda: _driver_form_fields_python(driver),
        lambda: _driver_form_fields_rust(driver),
    )
