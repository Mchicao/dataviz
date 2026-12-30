import os
import shutil
import stat
import subprocess
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
PRE_COMMIT = REPO_ROOT / "scripts/hooks/pre-commit"
POST_COMMIT = REPO_ROOT / "scripts/hooks/post-commit"
PRE_PUSH = REPO_ROOT / "scripts/hooks/pre-push"


def find_bash() -> str:
    git_bash = Path(r"C:\Program Files\Git\bin\bash.exe")
    if git_bash.is_file():
        return str(git_bash)
    found = shutil.which("bash")
    if found:
        return found
    pytest.skip("bash is not available")


def run_cmd(
    args: list[str],
    cwd: Path,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def init_repo(root: Path) -> None:
    assert run_cmd(["git", "init", "-q"], root).returncode == 0
    assert run_cmd(["git", "config", "user.email", "test@example.com"], root).returncode == 0
    assert run_cmd(["git", "config", "user.name", "Test"], root).returncode == 0


def write_executable(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8", newline="\n")
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


@pytest.mark.parametrize(
    ("name", "sql", "allowed"),
    [
        ("0032_old", "DROP TABLE credentials;", True),
        ("rollback_0033_new", "DROP TABLE credentials;", True),
        ("0033_new", "BEGIN; drop\n TABLE IF EXISTS credentials;", False),
        ("0033_new", "CREATE UNIQUE INDEX idx\nON public.jobs(id);", False),
        ("0033_new", "CREATE INDEX IF NOT EXISTS idx ON jobs(id);", False),
        ("0033_new", "CREATE INDEX CONCURRENTLY idx ON jobs(id);", True),
        ("0033_new", "CREATE TABLE public.x(id int); CREATE INDEX idx ON x(id);", True),
    ],
)
def test_forward_migration_guard(tmp_path: Path, name: str, sql: str, allowed: bool) -> None:
    init_repo(tmp_path)
    target = tmp_path / "rust/service-store/migrations" / f"{name}.sql"
    target.parent.mkdir(parents=True)
    target.write_text(sql, encoding="utf-8")
    assert run_cmd(["git", "add", "."], tmp_path).returncode == 0
    target.write_text("SELECT 1;", encoding="utf-8")
    result = run_cmd([find_bash(), str(PRE_COMMIT)], tmp_path)
    assert (result.returncode == 0) == allowed, result.stderr
    if not allowed:
        assert "unsafe migration" in result.stderr


def test_pre_commit_validates_staged_rust_content_independently_of_worktree(tmp_path: Path):
    if shutil.which("rustfmt") is None:
        pytest.skip("rustfmt is not available")
    bash = find_bash()
    init_repo(tmp_path)
    (tmp_path / "rust").mkdir()
    target = tmp_path / "rust" / "demo.rs"

    target.write_text("fn main(){let x=1;}\n", encoding="utf-8", newline="\n")
    assert run_cmd(["git", "add", "rust/demo.rs"], tmp_path).returncode == 0
    target.write_text("fn main() {\n    let x = 1;\n}\n", encoding="utf-8", newline="\n")
    dirty_index = run_cmd([bash, str(PRE_COMMIT)], tmp_path)
    assert dirty_index.returncode != 0
    assert "not formatted (staged content)" in dirty_index.stderr
    assert target.read_text(encoding="utf-8") == "fn main() {\n    let x = 1;\n}\n"

    assert run_cmd(["git", "add", "rust/demo.rs"], tmp_path).returncode == 0
    target.write_text("fn main(){let unstaged=2;}\n", encoding="utf-8", newline="\n")
    clean_index = run_cmd([bash, str(PRE_COMMIT)], tmp_path)
    assert clean_index.returncode == 0, clean_index.stderr
    assert target.read_text(encoding="utf-8") == "fn main(){let unstaged=2;}\n"


def test_pre_commit_validates_staged_python_content_independently_of_worktree(tmp_path: Path):
    bash = find_bash()
    init_repo(tmp_path)
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    write_executable(
        fake_bin / "uv",
        "#!/usr/bin/env bash\n"
        "content=$(cat)\n"
        "if grep -q 'BAD_STAGED' <<< \"$content\"; then\n"
        "  echo 'staged lint error' >&2\n"
        "  exit 1\n"
        "fi\n"
        "exit 0\n",
    )
    env = os.environ.copy()
    env["PATH"] = f"{fake_bin}{os.pathsep}{env.get('PATH', '')}"

    py_file = tmp_path / "check.py"
    py_file.write_text("BAD_STAGED = 1\n", encoding="utf-8", newline="\n")
    assert run_cmd(["git", "add", "check.py"], tmp_path).returncode == 0
    py_file.write_text("CLEAN = 1\n", encoding="utf-8", newline="\n")
    dirty_index = run_cmd([bash, str(PRE_COMMIT)], tmp_path, env=env)
    assert dirty_index.returncode != 0
    assert "staged lint error" in dirty_index.stderr
    assert py_file.read_text(encoding="utf-8") == "CLEAN = 1\n"

    assert run_cmd(["git", "add", "check.py"], tmp_path).returncode == 0
    py_file.write_text("BAD_STAGED = 2\n", encoding="utf-8", newline="\n")
    clean_index = run_cmd([bash, str(PRE_COMMIT)], tmp_path, env=env)
    assert clean_index.returncode == 0, clean_index.stderr
    assert py_file.read_text(encoding="utf-8") == "BAD_STAGED = 2\n"


@pytest.mark.parametrize(
    ("tool_script", "expect_clean", "expected_stderr"),
    [
        ("exit 2\n", False, "could not inspect running builds via tasklist"),
        ("printf 'INFO: no valid csv\\n'\nexit 0\n", False, "unexpected tasklist output"),
        ("printf '\"cargo.exe\",\"1234\",\"Console\",\"1\",\"10 K\"\\n'\nexit 0\n", False, "when no build is running"),
        ("printf '\"notepad.exe\",\"1234\",\"Console\",\"1\",\"10 K\"\\n'\nexit 0\n", True, "cleaning it"),
    ],
)
def test_post_commit_handles_tasklist_states_safely(
    tmp_path: Path,
    tool_script: str,
    expect_clean: bool,
    expected_stderr: str,
):
    bash = find_bash()
    init_repo(tmp_path)
    (tmp_path / "rust" / "target" / "debug").mkdir(parents=True)
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    cargo_log = tmp_path / "cargo.log"
    write_executable(
        fake_bin / "du",
        "#!/usr/bin/env bash\nprintf '99\\t%s\\n' \"$2\"\n",
    )
    write_executable(fake_bin / "tasklist", "#!/usr/bin/env bash\n" + tool_script)
    write_executable(
        fake_bin / "cargo",
        f"#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> '{cargo_log.as_posix()}'\n",
    )
    env = os.environ.copy()
    env["DATAVIZ_DEBUG_LIMIT_GIB"] = "40"

    res = run_cmd(
        [
            bash,
            "-c",
            'PATH="$(cygpath -u "$1" 2>/dev/null || printf "%s" "$1"):$PATH" exec bash "$2"',
            "_",
            str(fake_bin),
            str(POST_COMMIT),
        ],
        tmp_path,
        env=env,
    )
    assert res.returncode == 0
    assert expected_stderr in res.stderr
    assert cargo_log.exists() is expect_clean
    if expect_clean:
        assert "clean --locked --offline --profile dev" in cargo_log.read_text(encoding="utf-8")


@pytest.mark.parametrize(
    ("pgrep_script", "expect_clean", "expected_stderr"),
    [
        ("exit 2\n", False, "could not inspect running builds via pgrep"),
        ("printf '1\\n'\nexit 0\n", False, "when no build is running"),
        ("printf '0\\n'\nexit 1\n", True, "cleaning it"),
    ],
)
def test_post_commit_handles_pgrep_states_safely(
    tmp_path: Path,
    pgrep_script: str,
    expect_clean: bool,
    expected_stderr: str,
):
    bash = find_bash()
    init_repo(tmp_path)
    (tmp_path / "rust" / "target" / "debug").mkdir(parents=True)
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    cargo_log = tmp_path / "cargo.log"
    write_executable(
        fake_bin / "du",
        "#!/usr/bin/env bash\nprintf '99\\t%s\\n' \"$2\"\n",
    )
    write_executable(fake_bin / "pgrep", "#!/usr/bin/env bash\n" + pgrep_script)
    write_executable(
        fake_bin / "cargo",
        f"#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> '{cargo_log.as_posix()}'\n",
    )
    env = os.environ.copy()
    env["DATAVIZ_DEBUG_LIMIT_GIB"] = "40"

    res = run_cmd(
        [
            bash,
            "-c",
            'fake="$(cygpath -u "$1" 2>/dev/null || printf "%s" "$1")"; '
            'PATH="$fake:/usr/bin:/bin:/mingw64/bin" exec bash "$2"',
            "_",
            str(fake_bin),
            str(POST_COMMIT),
        ],
        tmp_path,
        env=env,
    )
    assert res.returncode == 0
    assert expected_stderr in res.stderr
    assert cargo_log.exists() is expect_clean
    if expect_clean:
        assert "clean --locked --offline --profile dev" in cargo_log.read_text(encoding="utf-8")


@pytest.mark.parametrize(
    ("path", "text", "unrelated", "error"),
    [
        ("notes.md", "public", False, None),
        ("Ejemplos/report.json", "{}", False, "private reports"),
        ("Demos/client.pbix", "x", False, "private reports"),
        ("notes.md", "made for Hidden Client", False, "private terms"),
        ("notes.md", "AKIA" + "A" * 16, False, "private terms"),
        ("notes.md", "public", True, "does not continue"),
    ],
)
def test_pre_push_keeps_private_material_local(
    tmp_path: Path, path: str, text: str, unrelated: bool, error: str | None
) -> None:
    def git(*args: str) -> str:
        result = run_cmd(["git", *args], work)
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    remote = tmp_path / "remote.git"
    work = tmp_path / "work"
    work.mkdir()
    assert run_cmd(["git", "init", "-q", "--bare", str(remote)], tmp_path).returncode == 0
    init_repo(work)
    hooks = tmp_path / "hooks"
    hooks.mkdir()
    write_executable(hooks / "pre-push", PRE_PUSH.read_text(encoding="utf-8"))
    git("remote", "add", "origin", str(remote))
    git("commit", "-q", "--allow-empty", "-m", "base")
    git("push", "-q", "origin", "HEAD:refs/heads/main")
    git("config", "core.hooksPath", str(hooks))
    git("config", "dataviz.privateterm", "hidden client")
    if unrelated:
        git("checkout", "-q", "--orphan", "other")
    target = work / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")
    git("add", "-f", ".")
    git("commit", "-q", "-m", "change")
    if error and "private" in error:
        target.unlink()
        git("add", "-A")
        git("commit", "-q", "--allow-empty", "-m", "remove it again")
    result = run_cmd(["git", "push", "origin", "HEAD:refs/heads/topic"], work)
    assert (result.returncode == 0) == (error is None), result.stderr
    if error:
        assert error in result.stderr
