import logging
import shutil
import subprocess

logger = logging.getLogger(__name__)


class DscmdWrapper:

    def __init__(self, dscmd_path: str | None = None):
        self.dscmd_cmd = dscmd_path if dscmd_path else "dscmd"
        self._check_availability()

    def _check_availability(self):
        if shutil.which(self.dscmd_cmd) is None:
            logger.warning(
                f"'{self.dscmd_cmd}' not found in PATH. DAX Studio integration will be disabled."
            )
            self.available = False
        else:
            self.available = True

    def generate_vpax(
        self, connection_string: str, output_path: str, database_name: str | None = None
    ) -> bool:
        if not self.available:
            logger.error("dscmd is not available.")
            return False

        cmd = [self.dscmd_cmd, "vpax", output_path, "-s", connection_string]

        if database_name:
            cmd.extend(["-d", database_name])

        try:
            logger.info("Generating VPAX")
            subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
            logger.info("VPAX generation successful.")
            return True

        except subprocess.CalledProcessError as e:
            logger.error("VPAX generation failed (exit code %d)", e.returncode)
            return False
        except Exception as e:
            logger.error("VPAX generation failed (%s)", type(e).__name__)
            return False

    def export_query_results(
        self,
        connection_string: str,
        dax_query: str,
        output_csv: str,
        database_name: str | None = None,
    ) -> bool:
        if not self.available:
            return False

        try:
            cmd = [self.dscmd_cmd, "csv", output_csv, "-s", connection_string, "-q", dax_query]

            if database_name:
                cmd.extend(["-d", database_name])

            logger.info("Exporting DAX query results")
            subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
            logger.info("DAX query export successful.")
            return True

        except subprocess.CalledProcessError as e:
            logger.error("DAX query export failed (exit code %d)", e.returncode)
            return False
        except Exception as e:
            logger.error("DAX query export failed (%s)", type(e).__name__)
            return False

    def is_xmla_connection(self, connection_string: str) -> bool:
        return connection_string.lower().startswith("powerbi://")
