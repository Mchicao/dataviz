import json
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TOOLS = Path(os.environ.get("DATAVIZ_LINUX_TOOLS", Path.home() / ".local/opt"))
HYPERD = TOOLS / "hyper/hyperd"
MANIFEST = Path(__file__).with_name("demos.json")
CORPUS = ROOT / ".cache/demos"
GENERATED = ROOT / ".cache/generated-demos"
SERVERS = {
    "rust": Path(os.environ.get("RUST_SERVER", ROOT / "rust-target/release/dataviz-server")),
    "blood": Path(os.environ.get("BLOOD_SERVER", ROOT / "blood-bin/server-release")),
}
MCP = {
    "rust": Path(os.environ.get("RUST_MCP", ROOT / "rust-target/release/dataviz-mcp")),
    "blood": Path(os.environ.get("BLOOD_MCP", ROOT / "blood-bin/mcp-release")),
}


def demos(names: list[str]) -> list[Path]:
    folder = ROOT / "Demos"
    return [next(folder.rglob(name), folder / name) for name in names]


def corpus() -> list[Path]:
    fetched = [CORPUS / entry["name"] for entry in json.loads(MANIFEST.read_text())]
    return [*fetched, *sorted(GENERATED.glob("*.twbx"))]


def show_load() -> None:
    print(f"load average before the run: {os.getloadavg()[0]:.1f}", flush=True)


def require(paths: list[Path]) -> None:
    missing = [str(path) for path in paths if not path.is_file()]
    if missing:
        raise SystemExit("missing files: " + ", ".join(missing))
