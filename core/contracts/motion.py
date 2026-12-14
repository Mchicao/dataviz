
from __future__ import annotations

from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

from core.contracts.analysis import Reference, Sha256

Color = Annotated[str, Field(pattern=r"^#[0-9a-fA-F]{6}$")]


class MotionBinding(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid")
    row: int = Field(ge=0, le=9999, strict=True)
    column: Reference
    evidence_id: Reference


class MotionScene(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid", allow_inf_nan=False)
    scene_id: Annotated[str, Field(pattern=r"^[a-z][a-z0-9_]{0,63}$")]
    kind: Literal["metric", "bar"] = "metric"
    title: str = Field(min_length=1, max_length=80)
    annotation: str = Field(default="", max_length=160)
    duration_seconds: float = Field(default=4.0, ge=2.0, le=12.0)
    binding: MotionBinding
    bar_maximum: float | None = Field(default=None, gt=0)

    @model_validator(mode="after")
    def bar_requires_scale(self) -> MotionScene:
        if self.kind == "bar" and self.bar_maximum is None:
            raise ValueError("una barra requiere escala positiva explícita")
        if self.kind == "metric" and self.bar_maximum is not None:
            raise ValueError("la composición metric no usa bar_maximum")
        return self


class MotionAudio(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid", allow_inf_nan=False)
    asset_id: Reference
    sha256: Sha256
    gain_db: float = Field(default=-12, ge=-60, le=0)
    fade_in_seconds: float = Field(default=0.3, ge=0, le=5)
    fade_out_seconds: float = Field(default=0.3, ge=0, le=5)


class MotionSpec(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid", allow_inf_nan=False)
    schema_version: Literal["1.0.0"] = "1.0.0"
    motion_id: Annotated[str, Field(pattern=r"^[a-z][a-z0-9_]{0,63}$")]
    snapshot_id: Reference
    snapshot_hash: Sha256
    title: str = Field(min_length=1, max_length=80)
    format: Literal["landscape", "portrait", "square"] = "landscape"
    fps: Literal[24, 30, 60] = 30
    background: Color = "#111827"
    foreground: Color = "#f8fafc"
    accent: Color = "#38bdf8"
    audio: MotionAudio | None = None
    scenes: tuple[MotionScene, ...] = Field(min_length=1, max_length=30)

    @model_validator(mode="after")
    def bounded_timeline(self) -> MotionSpec:
        if len({scene.scene_id for scene in self.scenes}) != len(self.scenes):
            raise ValueError("scene_id debe ser único")
        if sum(scene.duration_seconds for scene in self.scenes) > 180:
            raise ValueError("timeline excede 180 segundos")
        return self
