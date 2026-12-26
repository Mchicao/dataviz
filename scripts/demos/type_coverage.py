from __future__ import annotations

import argparse
import random
import tempfile
import zipfile
from collections.abc import Iterator
from datetime import UTC, date, datetime, time, timedelta
from decimal import Decimal
from pathlib import Path
from typing import Any
from xml.sax.saxutils import quoteattr

from tableauhyperapi import (
    NULLABLE,
    Connection,
    CreateMode,
    HyperProcess,
    Inserter,
    Interval,
    SqlType,
    TableDefinition,
    TableName,
    Telemetry,
)

SEED = 20261224
ZIP_TIME = (2026, 1, 1, 0, 0, 0)
WORDS = ("Ñandú", "Çeşme", "Żółć", "東京", "Привет", "سلام", "🦙 llama", "e\u0301", 'a"b,c', "x\ny")
Column = tuple[str, SqlType, str, str]

TYPED: list[Column] = [
    ("Id", SqlType.big_int(), "integer", "dimension"),
    ("Grupo ñ", SqlType.text(), "string", "dimension"),
    ("Texto", SqlType.text(), "string", "dimension"),
    ("Activo", SqlType.bool(), "boolean", "dimension"),
    ("Precio", SqlType.numeric(18, 4), "real", "measure"),
    ("Grande", SqlType.numeric(38, 10), "real", "measure"),
    ("Medida", SqlType.double(), "real", "measure"),
    ("Corto", SqlType.small_int(), "integer", "measure"),
    ("Entero", SqlType.int(), "integer", "measure"),
    ("Largo", SqlType.big_int(), "integer", "measure"),
    ("Fecha", SqlType.date(), "date", "dimension"),
    ("Hora", SqlType.time(), "datetime", "dimension"),
    ("Momento", SqlType.timestamp(), "datetime", "dimension"),
    ("Momento UTC", SqlType.timestamp_tz(), "datetime", "dimension"),
    ("Intervalo", SqlType.interval(), "string", "dimension"),
    ("Binario", SqlType.bytes(), "string", "dimension"),
    ("Vacío", SqlType.text(), "string", "dimension"),
]
GROUPED: list[Column] = [
    ("Id", SqlType.big_int(), "integer", "dimension"),
    ("Grupo ñ", SqlType.text(), "string", "dimension"),
    ("Activo", SqlType.bool(), "boolean", "dimension"),
    ("Precio", SqlType.numeric(18, 4), "real", "measure"),
    ("Medida", SqlType.double(), "real", "measure"),
    ("Fecha", SqlType.date(), "date", "dimension"),
]
PLAIN = str.maketrans({"í": "i", " ": "-"})
REFUSED = ("Hora", "Momento UTC", "Intervalo", "Binario")
SIMPLE = ("Id", "Grupo ñ", "Precio", "Medida")


def selected(names: set[str]) -> tuple[list[Column], Iterator[list[Any]]]:
    wanted = [index for index, column in enumerate(TYPED) if column[0] in names]
    rows = ([row[index] for index in wanted] for row in typed_rows(500))
    return [TYPED[index] for index in wanted], rows


def typed_rows(count: int) -> Iterator[list[Any]]:
    rng = random.Random(SEED)
    origin = datetime(1999, 12, 31, 23, 59, 59, 999999)
    for number in range(count):
        moment = origin + timedelta(seconds=number * 86_461, microseconds=number)
        values: list[Any] = [
            number,
            WORDS[number % 4],
            WORDS[number % len(WORDS)] * (number % 3),
            number % 3 == 0,
            Decimal(rng.randint(-(10**12), 10**12)).scaleb(-4),
            Decimal(rng.randint(-(10**27), 10**27)).scaleb(-10),
            rng.choice((0.1, -1e-300, 1e300, 1 / 3, -0.0)) * rng.randint(1, 9),
            rng.randint(-(2**15), 2**15 - 1),
            rng.randint(-(2**31), 2**31 - 1),
            rng.randint(-(2**52), 2**52),
            moment.date() if number % 5 else date(1900, 1, 1),
            time(number % 24, number % 60, number * 7 % 60, number * 997 % 1_000_000),
            moment,
            moment.replace(tzinfo=UTC),
            Interval(number % 5 - 2, number % 31 - 15, number * 1_000_003),
            rng.randbytes(number % 9),
            None,
        ]
        yield [
            None if index > 1 and (number + index) % 7 == 0 else value
            for index, value in enumerate(values)
        ]


def grouped_rows(count: int) -> Iterator[list[Any]]:
    rng = random.Random(SEED)
    for number in range(count):
        yield [
            number,
            WORDS[number % len(WORDS)],
            None if number % 11 == 0 else number % 2 == 0,
            Decimal(rng.randint(-(10**9), 10**9)).scaleb(-4),
            None if number % 13 == 0 else rng.random() * 1000,
            date(2020, 1, 1) + timedelta(days=number % 1461),
        ]


def write_extract(
    hyper: HyperProcess, path: Path, columns: list[Column], rows: Iterator[list[Any]]
) -> None:
    table = TableDefinition(
        TableName("Extract", "Extract"),
        [TableDefinition.Column(name, kind, NULLABLE) for name, kind, _, _ in columns],
    )
    with Connection(hyper.endpoint, str(path), CreateMode.CREATE_AND_REPLACE) as connection:
        connection.catalog.create_schema("Extract")
        connection.catalog.create_table(table)
        with Inserter(connection, table) as inserter:
            inserter.add_rows(rows)
            inserter.execute()


def column_tag(name: str, datatype: str, role: str) -> str:
    kind = "quantitative" if role == "measure" else "nominal"
    return f"<column name={quoteattr(f'[{name}]')} datatype='{datatype}' role='{role}' type='{kind}' />"


def sheet(title: str, mark: str, columns: str, rows: str) -> str:
    return f"""<worksheet name={quoteattr(title)}><table><view>
<datasource-dependencies datasource='Datos' />
<cols>{columns}</cols><rows>{rows}</rows></view>
<panes><pane mark-class='{mark}'><mark class='{mark}' /></pane></panes></table></worksheet>
"""


def workbook(columns: list[Column]) -> str:
    tags = "\n".join(column_tag(name, datatype, role) for name, _, datatype, role in columns)
    calculations = "\n".join(
        f"<column name='[{name}]' datatype='{datatype}' role='measure' type='quantitative'>"
        f"<calculation class='tableau' formula={quoteattr(formula)} /></column>"
        for name, datatype, formula in (
            ("Total precio", "real", "SUM([Precio])"),
            ("Media medida", "real", "AVG([Medida])"),
            ("Filas", "integer", "COUNT([Id])"),
        )
    )
    sheets = {
        "Precio por grupo": ("bar", "[Datos].[Grupo ñ]", "[Datos].[Total precio]"),
        "Filas por activo": ("bar", "[Datos].[Activo]", "[Datos].[Filas]"),
        "Medida por fecha": ("line", "[Datos].[Fecha]", "[Datos].[Media medida]"),
    }
    present = {name for name, _, _, _ in columns}
    sheets = {title: parts for title, parts in sheets.items() if parts[1][9:-1] in present}
    for name, _, _, role in columns:
        if role == "dimension" and name not in ("Id", "Grupo ñ", "Activo", "Fecha"):
            sheets[f"Filas por {name}"] = ("bar", f"[Datos].[{name}]", "[Datos].[Filas]")
    tables = "".join(sheet(title, *parts) for title, parts in sheets.items())
    height = 100_000 // len(sheets)
    zones = "".join(
        f"<zone id='{number + 1}' name={quoteattr(title)} type='worksheet' "
        f"x='0' y='{number * height}' w='100000' h='{height}' />"
        for number, title in enumerate(sheets)
    )
    return f"""<?xml version='1.0' encoding='utf-8'?>
<workbook version='18.1'>
<datasources><datasource name='Datos' inline='true' version='18.1'>
<connection class='hyper' dbname='Data/datos.hyper' schema='Extract' tablename='Extract'>
<relation name='Extract' table='[Extract].[Extract]' type='table' /></connection>
{tags}
{calculations}
</datasource></datasources>
<worksheets>{tables}</worksheets>
<dashboards><dashboard name='Resumen'>
<size maxwidth='1200' maxheight='800' minwidth='1200' minheight='800' />
<zones>{zones}</zones></dashboard></dashboards>
</workbook>
"""


def package(
    hyper: HyperProcess, target: Path, columns: list[Column], rows: Iterator[list[Any]]
) -> None:
    with tempfile.TemporaryDirectory(prefix="dv-demo-") as folder:
        extract = Path(folder, "datos.hyper")
        write_extract(hyper, extract, columns, rows)
        members = {
            f"{target.stem}.twb": workbook(columns).encode(),
            "Data/datos.hyper": extract.read_bytes(),
        }
    with zipfile.ZipFile(target, "w") as archive:
        for name, data in members.items():
            entry = zipfile.ZipInfo(name, ZIP_TIME)
            entry.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(entry, data)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    output: Path = parser.parse_args().output
    output.mkdir(parents=True, exist_ok=True)
    parameters = {"log_config": "", "default_database_version": "3"}
    with HyperProcess(Telemetry.DO_NOT_SEND_USAGE_DATA_TO_TABLEAU, parameters=parameters) as hyper:
        names = {name for name, _, _, _ in TYPED}
        accepted = names - set(REFUSED)
        package(hyper, output / "synthetic-types.twbx", *selected(accepted))
        for name in sorted(names - set(SIMPLE)):
            slug = name.translate(PLAIN).lower()
            package(hyper, output / f"synthetic-type-{slug}.twbx", *selected({*SIMPLE, name}))
        target = output / "synthetic-row-groups.twbx"
        package(hyper, target, GROUPED, grouped_rows(300_000))
    for path in sorted(output.glob("synthetic-*.twbx")):
        print(f"{path.name}: {path.stat().st_size / 1e6:.2f} MB")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
