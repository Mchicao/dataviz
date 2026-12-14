import sys

from apps.dataviz_service.mcp.rust_engine import (
    engine_from_environment,
    launch_from_environment,
    launch_http_from_environment,
)
from apps.dataviz_service.mcp.stdio import main

if __name__ == "__main__":
    args = sys.argv[1:]
    if args == ["--http"]:
        if engine_from_environment() != "rust":
            print(
                "--http requires DATAVIZ_MCP_ENGINE=rust; use the ASGI app for Python HTTP.",
                file=sys.stderr,
            )
            sys.exit(2)
        sys.exit(launch_http_from_environment())
    if args:
        print("Usage: python -m apps.dataviz_service.mcp [--http]", file=sys.stderr)
        sys.exit(2)
    if engine_from_environment() == "rust":
        sys.exit(launch_from_environment())
    main()
