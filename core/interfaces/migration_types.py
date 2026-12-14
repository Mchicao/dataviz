from enum import StrEnum
from pathlib import Path

from pydantic import BaseModel, Field, field_validator


class MigrationMode(StrEnum):
    PBIRS = "PBIRS"
    PBIR = "PBIR"


class PBIXGenerationMode(StrEnum):
    MANUAL = "MANUAL"
    AUTOMATED_DESKTOP = "AUTOMATED_DESKTOP"


class DataSourceConfig(BaseModel):

    original_caption: str
    new_caption: str | None = None
    connection_type: str
    server: str | None = None
    database: str | None = None

    optimized_sql: str | None = None

    username: str | None = None


class MigrationRequest(BaseModel):

    project_name: str = Field(..., min_length=1)
    source_file: Path
    output_dir: Path
    mode: MigrationMode = MigrationMode.PBIR
    pbix_mode: PBIXGenerationMode = PBIXGenerationMode.MANUAL

    convert_calculations: bool = True
    enable_bpa: bool = False
    cleanup_on_failure: bool = True

    datasources: list[DataSourceConfig] = Field(default_factory=list)

    @field_validator("source_file")
    def validate_source(cls, v):
        if not v.exists():
            raise ValueError(f"Source file {v} does not exist")
        if v.suffix.lower() not in [".twb", ".twbx"]:
            raise ValueError("File must be .twb or .twbx")
        return v

    class Config:
        frozen = True
