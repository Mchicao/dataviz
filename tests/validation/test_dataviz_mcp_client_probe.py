from pathlib import Path

from scripts import validate_dataviz_mcp_clients as probe


def _fixture() -> probe.Fixture:
    return probe.Fixture(
        repo=Path("C:/DataVIZ"),
        tenant_id="tenant-a",
        project_id="project-a",
        runtime_role="runtime-role",
        env_values={"FIRST": "one", "SECOND": "two"},
    )


def test_claude_registration_keeps_all_options_before_server_name() -> None:
    argv = probe._claude_add_argv("claude", _fixture())
    separator = argv.index("--")
    name_index = argv.index(probe.SERVER_NAME)

    assert argv[:3] == ["claude", "mcp", "add"]
    assert argv[3:name_index] == [
        "--env",
        "FIRST=one",
        "--env",
        "SECOND=two",
        "--transport",
        "stdio",
        "--scope",
        "user",
    ]
    assert name_index == separator - 1
    assert argv[separator + 1 :] == probe._server_argv(_fixture())


def test_codex_registration_uses_native_stdio_cli_shape() -> None:
    argv = probe._codex_add_argv("codex", _fixture())
    separator = argv.index("--")

    assert argv[:4] == ["codex", "mcp", "add", probe.SERVER_NAME]
    assert argv[4:separator] == ["--env", "FIRST=one", "--env", "SECOND=two"]
    assert argv[separator + 1 :] == probe._server_argv(_fixture())


def test_opencode_configuration_tracks_v1_and_v2_schema_without_enablement_flags() -> None:
    fixture = _fixture()
    v1 = probe._opencode_config(fixture, "1.18.25")
    v2 = probe._opencode_config(fixture, "2.0.0")

    v1_server = v1["mcp"][probe.SERVER_NAME]
    v2_server = v2["mcp"]["servers"][probe.SERVER_NAME]

    for server in (v1_server, v2_server):
        assert server["type"] == "local"
        assert server["command"] == probe._server_argv(fixture)
        assert server["environment"] == fixture.env_values
        assert "enabled" not in server
        assert "disabled" not in server

    assert v1_server["timeout"] == 30_000
    assert v2_server["timeout"] == {
        "startup": 30_000,
        "catalog": 30_000,
        "execution": 60_000,
    }
    assert "servers" not in v1["mcp"]
    assert set(v2["mcp"]) == {"servers"}


def test_opencode_major_version_is_fail_safe() -> None:
    assert probe._opencode_major_version("1.18.25") == 1
    assert probe._opencode_major_version("v2.1.0") == 2
    assert probe._opencode_major_version("unknown") == 1


def test_opencode_config_can_add_probe_only_environment_without_mutating_fixture() -> None:
    fixture = _fixture()
    config = probe._opencode_config(
        fixture,
        "1.18.25",
        command=["python", "proxy.py"],
        extra_environment={"DATAVIZ_MCP_PROTOCOL_TRACE_FILE": "C:/Temp/trace.log"},
    )
    server = config["mcp"][probe.SERVER_NAME]

    assert server["command"] == ["python", "proxy.py"]
    assert server["environment"]["DATAVIZ_MCP_PROTOCOL_TRACE_FILE"] == "C:/Temp/trace.log"
    assert fixture.env_values == {"FIRST": "one", "SECOND": "two"}


def test_opencode_connection_parser_is_scoped_to_dataviz_server_line() -> None:
    output = (
        "✓ codegraph connected\n"
        "✓ context7 connected\n"
        "✗ dataviz_compat failed\n"
        "  MCP error -32000: Connection closed\n"
    )
    assert probe._opencode_server_connected(output) is False
    assert probe._opencode_server_connected("✓ dataviz_compat connected\n") is True
    assert probe._opencode_server_connected(
        "\x1b[34m✓\x1b[0m dataviz_compat \x1b[90mconnected\x1b[0m\n"
    ) is True


def test_stdio_trace_proxy_source_compiles(tmp_path: Path) -> None:
    command, trace = probe._write_stdio_trace_proxy(tmp_path, _fixture())

    assert command[0]
    proxy_path = Path(command[1])
    assert proxy_path.exists()
    compile(proxy_path.read_text(encoding="utf-8"), str(proxy_path), "exec")
    assert trace.name == "mcp-protocol-trace.log"
