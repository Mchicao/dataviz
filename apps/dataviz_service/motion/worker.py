from __future__ import annotations

import hashlib
import json
import os
import shutil
import signal
import subprocess
import threading
from collections.abc import Callable
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from uuid import uuid4

from core.contracts.analysis import AnalysisSnapshot
from core.contracts.motion import MotionSpec

from .compiler import compile_motion, snapshot_hash


class MotionUnavailable(RuntimeError):
    pass


@dataclass(frozen=True)
class PreparedMotion:
    job_id: str
    directory: Path
    snapshot_id: str
    snapshot_hash: str


class MotionWorker:
    def __init__(
        self,
        root: Path,
        *,
        authorize: Callable[[AnalysisSnapshot], bool],
        approve_render: Callable[[str], bool],
        font_file: Path,
        font_family: str,
        cargo_lock: Path | None = None,
        audio_assets: dict[str, Path] | None = None,
        build_environment: dict[str, str] | None = None,
        target_directory: Path | None = None,
        clock: Callable[[], datetime] = lambda: datetime.now(UTC),
        max_jobs: int = 32,
    ) -> None:
        if max_jobs < 1:
            raise ValueError("max_jobs must be positive")
        self._max_jobs = max_jobs
        self._preparing = 0
        self.root = root.resolve()
        self.authorize = authorize
        self.approve_render = approve_render
        self.font_file = font_file.resolve()
        self.font_family = font_family
        self.cargo_lock = cargo_lock.resolve() if cargo_lock else None
        self.clock = clock
        self.audio_assets = audio_assets or {}
        self.build_environment = build_environment or {}
        self.target_directory = (target_directory or self.root / "cargo-target").resolve()
        self._lock = threading.RLock()
        self._executing: set[str] = set()
        self._build_lock = threading.Lock()
        self._claimed: set[str] = set()
        self._processes: dict[str, subprocess.Popen[str]] = {}
        self._jobs: dict[str, tuple[PreparedMotion, AnalysisSnapshot, dict[str, str]]] = {}
        self._results: dict[str, dict[str, object]] = {}
        self._recover()
        self._prune()

    def _persist(self, job_id: str) -> None:
        with self._lock:
            prepared, snapshot, hashes = self._jobs[job_id]
            state = {
                "snapshot": snapshot.model_dump(mode="json"),
                "hashes": hashes,
                "result": self._results[job_id],
            }
            temporary = prepared.directory / "state.tmp"
            temporary.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
            temporary.replace(prepared.directory / "state.json")

    def _recover(self) -> None:
        if not self.root.exists():
            return
        for state_file in self.root.glob("*/state.json"):
            job_id = state_file.parent.name
            if len(job_id) != 32 or any(char not in "0123456789abcdef" for char in job_id):
                continue
            if state_file.parent.is_symlink() or not state_file.resolve().is_relative_to(self.root):
                continue
            try:
                state = json.loads(state_file.read_text(encoding="utf-8"))
                snapshot = AnalysisSnapshot.model_validate(state["snapshot"])
                prepared = PreparedMotion(
                    job_id, state_file.parent, snapshot.snapshot_id, snapshot_hash(snapshot)
                )
                self._jobs[job_id] = (prepared, snapshot, state["hashes"])
                self._results[job_id] = state["result"]
                if self._results[job_id]["status"] in {"building", "inspecting", "rendering"}:
                    self._results[job_id].update(status="interrupted", render_verified=False)
                    self._persist(job_id)
            except (OSError, ValueError, KeyError, TypeError):
                continue

    def _transition(self, job_id: str, status: str) -> None:
        with self._lock:
            if self._results[job_id]["status"] == "cancelled":
                raise MotionUnavailable("job cancelado")
            self._results[job_id]["status"] = status
        self._persist(job_id)

    def _run(
        self, job_id: str, command: list[str], *, timeout: float
    ) -> subprocess.CompletedProcess[str]:
        prepared, _ = self._job(job_id)
        with self._lock:
            if self._results[job_id]["status"] == "cancelled":
                raise MotionUnavailable("job cancelado")
        process = subprocess.Popen(
            command,
            cwd=prepared.directory,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env={**os.environ, **self.build_environment},
            start_new_session=os.name != "nt",
        )
        with self._lock:
            cancelled = self._results[job_id]["status"] == "cancelled"
            if not cancelled:
                self._processes[job_id] = process
        if cancelled:
            self._terminate(process)
            process.communicate()
            raise MotionUnavailable("job cancelado")
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            self._terminate(process)
            process.communicate()
            raise MotionUnavailable("FFframes excedió el tiempo de ejecución") from None
        finally:
            with self._lock:
                self._processes.pop(job_id, None)
        if self._results[job_id]["status"] == "cancelled":
            raise MotionUnavailable("job cancelado")
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)

    @staticmethod
    def _terminate(process: subprocess.Popen[str]) -> None:
        if process.poll() is not None:
            return
        if os.name == "nt":
            subprocess.run(
                ["taskkill", "/PID", str(process.pid), "/T", "/F"],
                capture_output=True,
                check=False,
                timeout=10,
            )
        else:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def _check_snapshot(self, snapshot: AnalysisSnapshot) -> None:
        if not self.authorize(snapshot):
            raise PermissionError("snapshot revocado o inaccesible")
        if self.clock() >= snapshot.expires_at or snapshot.freshness != "fresh":
            raise PermissionError("Motion requiere snapshot vigente y frescura demostrada")

    def _prune(self, *, reserve: bool = False) -> None:
        now = self.clock()
        for job_id, (prepared, snapshot, _) in sorted(
            self._jobs.items(), key=lambda item: item[1][1].expires_at,
        ):
            if job_id in self._claimed or job_id in self._executing:
                continue
            status = self._results[job_id]["status"]
            terminal = status in {"completed", "cancelled", "failed", "interrupted"}
            full = len(self._jobs) + self._preparing + int(reserve) > self._max_jobs
            if status != "prepared" and not terminal:
                continue
            if snapshot.expires_at > now and not (terminal and full):
                continue
            directory = prepared.directory
            if directory.is_symlink() or directory.resolve() != self.root / job_id:
                continue
            try:
                if directory.exists():
                    shutil.rmtree(directory)
            except OSError:
                continue
            del self._jobs[job_id]
            del self._results[job_id]

    def prepare(
        self, spec: MotionSpec, snapshot: AnalysisSnapshot, *, principal_id: str | None = None
    ) -> PreparedMotion:
        with self._lock:
            self._prune(reserve=True)
            if len(self._jobs) + self._preparing >= self._max_jobs:
                raise MotionUnavailable("límite de trabajos Motion alcanzado")
            self._preparing += 1
        directory = self.root / uuid4().hex
        created = False
        try:
            snapshot = AnalysisSnapshot.model_validate(snapshot.model_dump())
            self._check_snapshot(snapshot)
            self.root.mkdir(parents=True, exist_ok=True)
            directory.mkdir()
            created = True
            return self._prepare(directory, spec, snapshot, principal_id)
        except Exception:
            if created:
                with self._lock:
                    if directory.exists():
                        shutil.rmtree(directory)
                    self._jobs.pop(directory.name, None)
                    self._results.pop(directory.name, None)
            raise
        finally:
            with self._lock:
                self._preparing -= 1

    def _prepare(
        self, directory: Path, spec: MotionSpec, snapshot: AnalysisSnapshot, principal_id: str | None,
    ) -> PreparedMotion:
        if not self.font_file.is_file() or self.font_file.suffix.lower() not in {".ttf", ".otf"}:
            raise MotionUnavailable("el worker necesita una fuente local TTF/OTF configurada")
        compiled = compile_motion(spec, snapshot, font_family=self.font_family)
        audio_file = None
        if spec.audio:
            audio_file = self.audio_assets.get(spec.audio.asset_id)
            if (
                not audio_file
                or audio_file.suffix.lower() != ".wav"
                or not audio_file.is_file()
                or hashlib.sha256(audio_file.read_bytes()).hexdigest() != spec.audio.sha256
            ):
                raise PermissionError("audio ausente o modificado; requiere asset autorizado WAV")
        job_id = directory.name
        (directory / "src").mkdir()
        (directory / "media").mkdir()
        files = {
            "Cargo.toml": compiled.cargo_toml,
            "src/main.rs": compiled.rust_source,
            "captions.vtt": compiled.captions_vtt,
            "motion.json": spec.model_dump_json(indent=2),
            "manifest.json": json.dumps(compiled.manifest, ensure_ascii=False, indent=2),
        }
        for relative, content in files.items():
            (directory / relative).write_text(content, encoding="utf-8")
        shutil.copyfile(
            self.font_file, directory / "media" / ("font" + self.font_file.suffix.lower())
        )
        if audio_file:
            shutil.copyfile(audio_file, directory / "media" / "soundtrack.wav")
            if (
                hashlib.sha256((directory / "media" / "soundtrack.wav").read_bytes()).hexdigest()
                != spec.audio.sha256
            ):
                raise PermissionError("audio modificado durante la preparación")
        if self.cargo_lock:
            if not self.cargo_lock.is_file():
                raise MotionUnavailable("Cargo.lock configurado no existe")
            shutil.copyfile(self.cargo_lock, directory / "Cargo.lock")
        hashes = {
            path.relative_to(directory).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
            for path in directory.rglob("*")
            if path.is_file()
        }
        prepared = PreparedMotion(job_id, directory, snapshot.snapshot_id, snapshot_hash(snapshot))
        with self._lock:
            self._jobs[job_id] = (prepared, snapshot, hashes)
            self._results[job_id] = {
                "job_id": job_id,
                "principal_id": principal_id,
                "spec_hash": hashlib.sha256(spec.model_dump_json().encode("utf-8")).hexdigest(),
                "status": "prepared",
                "attempts": 0,
            }
            self._persist(job_id)
        return prepared

    def _job(self, job_id: str) -> tuple[PreparedMotion, AnalysisSnapshot]:
        with self._lock:
            if job_id not in self._jobs:
                raise KeyError("job inexistente para este worker")
            prepared, snapshot, registered = self._jobs[job_id]
            hashes = dict(registered)
        return self._validated_job(job_id, prepared, snapshot, hashes)

    def _validated_job(
        self,
        job_id: str,
        prepared: PreparedMotion,
        snapshot: AnalysisSnapshot,
        hashes: dict[str, str],
    ) -> tuple[PreparedMotion, AnalysisSnapshot]:
        if prepared.directory.resolve() != self.root / job_id:
            raise PermissionError("job fuera del sandbox")
        self._check_snapshot(snapshot)
        for relative, expected in hashes.items():
            path = prepared.directory / relative
            if not path.resolve().is_relative_to(prepared.directory.resolve()):
                raise PermissionError("archivo fuera del sandbox")
            if not path.is_file() or hashlib.sha256(path.read_bytes()).hexdigest() != expected:
                raise PermissionError("bundle modificado después de prepararlo")
        allowed = set(hashes) | {
            "engine",
            "engine.exe",
            "target",
            "out.mp4",
            "inspection.json",
            "render.json",
            "state.json",
            "state.tmp",
            "build.log",
            "audio.json",
        }
        for path in prepared.directory.iterdir():
            if path.name not in allowed and path.name not in {"src", "media"}:
                raise PermissionError("archivo ajeno al bundle controlado")
        for folder in ("src", "media"):
            observed = {
                path.relative_to(prepared.directory).as_posix()
                for path in (prepared.directory / folder).rglob("*")
                if path.is_file()
            }
            expected = {relative for relative in hashes if relative.startswith(folder + "/")}
            if observed != expected:
                raise PermissionError("archivo ajeno a la plantilla controlada")
        for output in ("target", "out.mp4", "inspection.json", "render.json"):
            if (
                not (prepared.directory / output)
                .resolve()
                .is_relative_to(prepared.directory.resolve())
            ):
                raise PermissionError("salida fuera del sandbox")
        return prepared, snapshot

    def get_snapshot(self, job_id: str) -> AnalysisSnapshot:
        _, snapshot = self._job(job_id)
        return AnalysisSnapshot.model_validate(snapshot.model_dump())

    def get_output(self, job_id: str) -> Path:
        prepared, _ = self._job(job_id)
        with self._lock:
            result = dict(self._results[job_id])
        output = prepared.directory / "out.mp4"
        if result["status"] != "completed" or not result.get("render_verified"):
            raise MotionUnavailable("el job no contiene un vídeo aprobado")
        if not output.is_file() or hashlib.sha256(output.read_bytes()).hexdigest() != result.get(
            "output_sha256"
        ):
            raise PermissionError("vídeo ausente o modificado")
        return output

    def get_captions(self, job_id: str) -> Path:
        prepared, _ = self._job(job_id)
        return prepared.directory / "captions.vtt"

    def cancel(self, job_id: str) -> dict[str, object]:
        self._job(job_id)
        with self._lock:
            status = self._results[job_id]["status"]
            if status in {"completed", "failed", "interrupted"}:
                raise ValueError("el job ya terminó; no se puede cancelar")
            changed = status != "cancelled"
            if changed:
                self._results[job_id].update(status="cancelled", render_verified=False)
            process = self._processes.get(job_id)
        if changed:
            self._persist(job_id)
        if process:
            self._terminate(process)
        return self.metadata(job_id)

    def retry(self, job_id: str) -> PreparedMotion:
        prepared, snapshot = self._job(job_id)
        if self._results[job_id]["status"] not in {"failed", "cancelled", "interrupted"}:
            raise ValueError("retry requiere job fallido, cancelado o interrumpido")
        return self.regenerate(
            job_id,
            MotionSpec.model_validate_json(
                (prepared.directory / "motion.json").read_text(encoding="utf-8")
            ),
            snapshot,
        )

    def regenerate(
        self, job_id: str, spec: MotionSpec, snapshot: AnalysisSnapshot
    ) -> PreparedMotion:
        _, previous = self._job(job_id)
        if (snapshot.tenant_id, snapshot.project_id) != (previous.tenant_id, previous.project_id):
            raise PermissionError("no se puede regenerar entre proyectos")
        return self.prepare(spec, snapshot, principal_id=self._results[job_id].get("principal_id"))

    def metadata(self, job_id: str) -> dict[str, object]:
        prepared, _snapshot = self._job(job_id)
        with self._lock:
            result = dict(self._results.get(job_id, {}))
        return {
            **json.loads((prepared.directory / "manifest.json").read_text(encoding="utf-8")),
            **result,
        }

    def _begin(self, job_id: str, *, claim: bool) -> None:
        with self._lock:
            result = self._results[job_id]
            if result["status"] != "prepared" or job_id in self._claimed:
                raise ValueError("el job no está preparado; use retry o regenerate")
            attempts = int(result["attempts"])
            result.update(attempts=attempts + 1, status="building")
            if claim:
                self._claimed.add(job_id)
            try:
                self._persist(job_id)
            except Exception:
                self._claimed.discard(job_id)
                if result["status"] == "building":
                    result.update(attempts=attempts, status="prepared")
                raise

    def release_claim(self, job_id: str) -> None:
        with self._lock:
            if job_id not in self._claimed:
                return
            self._claimed.discard(job_id)
            result = self._results[job_id]
            if result["status"] == "building":
                result.update(attempts=int(result["attempts"]) - 1, status="prepared")
                self._persist(job_id)

    def _authorize_execution(self, job_id: str, *, render: bool) -> None:
        self._job(job_id)
        if render and not self.approve_render(job_id):
            raise PermissionError("render requiere aprobación humana del job")

    def claim(self, job_id: str) -> None:
        self._job(job_id)
        self._begin(job_id, claim=True)

    def execute(self, job_id: str, *, render: bool = False) -> dict[str, object]:
        with self._lock:
            if job_id in self._executing:
                raise ValueError("el job ya está en ejecución")
            claimed = job_id in self._claimed
            self._claimed.discard(job_id)
            self._executing.add(job_id)
        try:
            if not claimed:
                self._authorize_execution(job_id, render=render)
                self._begin(job_id, claim=False)
            try:
                if claimed:
                    self._authorize_execution(job_id, render=render)
                return self._execute(job_id, render=render)
            except Exception as error:
                self._fail(job_id, error)
                raise
        finally:
            with self._lock:
                self._executing.discard(job_id)

    def _fail(self, job_id: str, error: Exception) -> None:
        expected = isinstance(error, (MotionUnavailable, PermissionError, OSError, ValueError))
        with self._lock:
            failed = self._results[job_id]["status"] != "cancelled"
            if failed:
                self._results[job_id].update(
                    status="failed",
                    error=str(error) if expected else "fallo inesperado del worker",
                    render_verified=False,
                )
        if failed:
            self._persist(job_id)

    def _execute(self, job_id: str, *, render: bool) -> dict[str, object]:
        prepared, snapshot = self._job(job_id)
        cargo = shutil.which("cargo")
        if not cargo:
            raise MotionUnavailable("cargo no disponible")
        if not (prepared.directory / "Cargo.lock").is_file():
            raise MotionUnavailable(
                "falta Cargo.lock revisado; no se resolverán dependencias online"
            )
        target = self.target_directory
        command = [
            cargo,
            "build",
            "--release",
            "--locked",
            "--offline",
            "--target-dir",
            str(target),
        ]
        with self._build_lock:
            build = self._run(job_id, command, timeout=600)
            (prepared.directory / "build.log").write_text(build.stderr, encoding="utf-8")
            if build.returncode:
                raise MotionUnavailable(
                    "FFframes no pudo compilar offline/locked; revisar dependencias locales"
                )
            compiled_binary = (
                target / "release" / ("dataviz-motion.exe" if os.name == "nt" else "dataviz-motion")
            )
            if not compiled_binary.is_file() or not compiled_binary.resolve().is_relative_to(
                target.resolve()
            ):
                raise MotionUnavailable("FFframes no produjo el binario esperado")
            binary = prepared.directory / ("engine.exe" if os.name == "nt" else "engine")
            shutil.copyfile(compiled_binary, binary)
            binary.chmod(binary.stat().st_mode | 0o100)
            digest = hashlib.sha256(binary.read_bytes()).hexdigest()
            with self._lock:
                self._jobs[job_id][2][binary.name] = digest
            self._persist(job_id)
        self._job(job_id)
        self._transition(job_id, "inspecting")
        inspection = self._run(
            job_id,
            [str(binary), "inspect", "--fail-on", "warning", "--json"],
            timeout=120,
        )
        if inspection.returncode:
            raise MotionUnavailable("inspect no aprobó el bundle; el vídeo no se renderizó")
        self._check_snapshot(snapshot)
        (prepared.directory / "inspection.json").write_text(inspection.stdout, encoding="utf-8")
        result: dict[str, object] = {
            "job_id": job_id,
            "engine": "fframes",
            "inspection_passed": True,
            "render_verified": False,
        }
        if render:
            if not self.approve_render(job_id):
                raise PermissionError("aprobación revocada")
            self._transition(job_id, "rendering")
            process = self._run(
                job_id,
                [str(binary), "render", "-o", "out.mp4"],
                timeout=600,
            )
            self._check_snapshot(snapshot)
            output = prepared.directory / "out.mp4"
            if process.returncode or not output.is_file() or output.stat().st_size == 0:
                raise MotionUnavailable("FFframes no produjo un MP4 verificable")
            probe = shutil.which("ffprobe")
            if not probe:
                raise MotionUnavailable("MP4 generado pero ffprobe no disponible para verificarlo")
            checked = subprocess.run(
                [
                    probe,
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,width,height,nb_frames,duration",
                    "-of",
                    "json",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            if checked.returncode:
                raise MotionUnavailable("ffprobe no pudo verificar MP4")
            metadata = self.metadata(job_id)
            streams = json.loads(checked.stdout).get("streams", [])
            videos = [stream for stream in streams if stream.get("codec_type") == "video"]
            audios = [stream for stream in streams if stream.get("codec_type") == "audio"]
            expected_frames = round(float(metadata["duration_seconds"]) * int(metadata["fps"]))
            if (
                len(videos) != 1
                or videos[0].get("width") != metadata["width"]
                or videos[0].get("height") != metadata["height"]
                or int(videos[0].get("nb_frames", -1)) != expected_frames
                or abs(float(videos[0].get("duration", 0)) - float(metadata["duration_seconds"]))
                > 1 / int(metadata["fps"])
                or (bool(metadata.get("audio_expected")) and len(audios) != 1)
            ):
                raise MotionUnavailable("MP4 no coincide con dimensiones y frames declarados")
            result.update(
                {
                    "render_verified": True,
                    "output": "out.mp4",
                    "output_sha256": hashlib.sha256(output.read_bytes()).hexdigest(),
                    "probe": json.loads(checked.stdout),
                }
            )
            if metadata.get("audio_expected"):
                audio = self._run(job_id, [str(binary), "audio", "analyze", "--json"], timeout=120)
                if audio.returncode:
                    raise MotionUnavailable("no se pudo analizar el audio FFframes")
                (prepared.directory / "audio.json").write_text(audio.stdout, encoding="utf-8")
                result["audio_analysis"] = json.loads(audio.stdout)
                report = result["audio_analysis"].get("report", {})
                if (
                    result["audio_analysis"].get("missing_files")
                    or report.get("clipped_samples") != 0
                    or report.get("true_peak_dbtp", 0) > -1
                    or report.get("integrated_lufs") is None
                ):
                    raise MotionUnavailable(
                        "audio incompleto, silencioso o fuera del margen de pico"
                    )
                result["audio_verified"] = True
            (prepared.directory / "render.json").write_text(
                json.dumps(result, indent=2), encoding="utf-8"
            )
        with self._lock:
            if self._results[job_id]["status"] == "cancelled":
                raise MotionUnavailable("job cancelado")
            self._results[job_id].update(result, status="completed")
        self._persist(job_id)
        return self.metadata(job_id)
