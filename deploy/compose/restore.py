
from __future__ import annotations

import argparse
import logging
import sys
import tarfile
from pathlib import Path

logger = logging.getLogger("dataviz_compose.restore")


def is_safe_path(target_dir: Path, member_path: Path) -> bool:
    resolved_target = target_dir.resolve()
    resolved_member = (target_dir / member_path).resolve()
    try:
        resolved_member.relative_to(resolved_target)
        return True
    except ValueError:
        return False


def restore_backup(backup_file: Path, target_dir: Path) -> int:
    if not backup_file.exists():
        raise FileNotFoundError(f"Backup file not found: {backup_file}")

    target_dir.mkdir(parents=True, exist_ok=True)
    logger.info("Restoring backup from %s to %s", backup_file, target_dir)

    extracted_count = 0
    with tarfile.open(backup_file, "r:gz") as tar:
        for member in tar.getmembers():
            member_path = Path(member.name)
            if not is_safe_path(target_dir, member_path):
                raise ValueError(f"Unsafe file path detected in archive: {member.name}")

            tar.extract(member, path=target_dir, filter="data")
            extracted_count += 1

    logger.info("Restore completed successfully (%d files extracted)", extracted_count)
    return extracted_count


def main() -> None:
    parser = argparse.ArgumentParser(description="Restore DataVIZ persistent volume backup")
    parser.add_argument(
        "--backup-file",
        type=Path,
        required=True,
        help="Path to backup archive (.tar.gz)",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=Path(".cache/dataviz"),
        help="Target data directory to restore into",
    )

    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")

    try:
        count = restore_backup(args.backup_file, args.target_dir)
        print(f"RESTORE_SUCCESS: {count} files restored to {args.target_dir}")
    except Exception as err:
        logger.error("Restore failed: %s", err)
        sys.exit(1)

if __name__ == "__main__":
    main()
