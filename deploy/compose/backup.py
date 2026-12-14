
from __future__ import annotations

import argparse
import datetime
import logging
import os
import sys
import tarfile
from pathlib import Path

logger = logging.getLogger("dataviz_compose.backup")


def create_backup(data_dir: Path, backup_dir: Path, prefix: str = "dataviz_backup") -> Path:
    if not data_dir.exists():
        raise FileNotFoundError(f"Data directory not found: {data_dir}")

    backup_dir.mkdir(parents=True, exist_ok=True)
    timestamp = datetime.datetime.now(datetime.UTC).strftime("%Y%m%d_%H%M%S")
    archive_path = backup_dir / f"{prefix}_{timestamp}.tar.gz"

    logger.info("Creating backup archive from %s to %s", data_dir, archive_path)

    with tarfile.open(archive_path, "w:gz") as tar:
        for root, _, files in os.walk(data_dir):
            for file in files:
                full_path = Path(root) / file
                arcname = full_path.relative_to(data_dir)
                tar.add(full_path, arcname=arcname)

    if not archive_path.exists() or archive_path.stat().st_size == 0:
        raise RuntimeError(f"Backup archive creation failed or returned empty file: {archive_path}")

    with tarfile.open(archive_path, "r:gz") as tar:
        members = tar.getmembers()
        logger.info(
            "Backup archive verified successfully (%d files, %d bytes)",
            len(members),
            archive_path.stat().st_size,
        )

    return archive_path


def main() -> None:
    parser = argparse.ArgumentParser(description="Backup DataVIZ persistent volumes")
    parser.add_argument(
        "--data-dir",
        type=Path,
        default=Path(".cache/dataviz"),
        help="Path to persistent data directory",
    )
    parser.add_argument(
        "--backup-dir",
        type=Path,
        default=Path("backups"),
        help="Directory to store backup archives",
    )
    parser.add_argument(
        "--prefix",
        type=str,
        default="dataviz_backup",
        help="Backup archive filename prefix",
    )

    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")

    try:
        archive = create_backup(args.data_dir, args.backup_dir, args.prefix)
        print(f"BACKUP_SUCCESS: {archive}")
    except Exception as err:
        logger.error("Backup failed: %s", err)
        sys.exit(1)

if __name__ == "__main__":
    main()
