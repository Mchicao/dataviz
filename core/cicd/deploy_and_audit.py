
import logging
import os
import tempfile
import time
import zipfile
from pathlib import Path

import msal
import requests

logger = logging.getLogger(__name__)


class PowerBIDeployer:
    CLIENT_ID = "c0d2a505-13b8-4ae3-aa9e-169b0c141f48"
    AUTHORITY_URL = "https://login.microsoftonline.com/common"
    SCOPE = [
        "https://analysis.windows.net/powerbi/api/Report.ReadWrite.All",
        "https://analysis.windows.net/powerbi/api/Dataset.ReadWrite.All",
    ]

    API_BASE = "https://api.powerbi.com/v1.0/myorg"

    def __init__(self):
        self.app = msal.PublicClientApplication(self.CLIENT_ID, authority=self.AUTHORITY_URL)
        self.token: str | None = None

    def authenticate(self) -> bool:
        accounts = self.app.get_accounts()
        if accounts:
            logger.info(f"Account found in cache: {accounts[0]['username']}")
            result = self.app.acquire_token_silent(self.SCOPE, account=accounts[0])
            if result and "access_token" in result:
                self.token = result["access_token"]
                return True

        logger.info("Initiating Device Code Flow...")
        flow = self.app.initiate_device_flow(scopes=self.SCOPE)
        if "user_code" not in flow:
            logger.error("Failed to create device flow")
            return False

        print("\n⚠️  AUTHENTICATION REQUIRED ⚠️")
        print(f"Open browser at: {flow['verification_uri']}")
        print(f"Enter Code: {flow['user_code']}")
        print("Waiting for login...")

        result = self.app.acquire_token_by_device_flow(flow)

        if "access_token" in result:
            self.token = result["access_token"]
            logger.info("Authentication successful!")
            return True
        else:
            logger.error(f"Authentication failed: {result.get('error_description')}")
            return False

    def deploy_pbip(
        self, pbip_folder: str, workspace_id: str, display_name: str, *, overwrite: bool = False
    ) -> bool:
        if not self.token:
            logger.error("Not authenticated.")
            return False

        pbip_path = Path(pbip_folder)
        if not pbip_path.exists():
            logger.error(f"Path not found: {pbip_folder}")
            return False

        upload_file_path = pbip_path
        temporary = None
        try:
            if pbip_path.is_dir():
                logger.info("Compressing the PBIP folder for upload")
                temporary = tempfile.TemporaryDirectory(prefix="powerbi-import-")
                upload_file_path = Path(temporary.name) / "project.pbix"
                self._compress_folder_to_zip(pbip_path, str(upload_file_path))
            url = f"{self.API_BASE}/groups/{workspace_id}/imports"
            params = {
                "datasetDisplayName": display_name,
                "nameConflict": "CreateOrOverwrite" if overwrite is True else "Abort",
            }

            headers = {"Authorization": f"Bearer {self.token}"}

            with open(upload_file_path, "rb") as f:
                files = {"file": (display_name, f, "application/octet-stream")}
                logger.info(f"Uploading {upload_file_path} to Workspace {workspace_id}...")
                response = requests.post(url, params=params, headers=headers, files=files)

            if response.status_code in [200, 201, 202]:
                logger.info("Upload initiated successfully.")
                import_id = response.json().get("id")
                return self._wait_for_import(workspace_id, import_id)
            else:
                logger.error(f"Upload failed: {response.text}")
                return False

        except Exception as e:
            logger.error(f"Deployment error: {e}")
            return False
        finally:
            if temporary is not None:
                temporary.cleanup()

    def _compress_folder_to_zip(self, folder_path: Path, output_path: str):
        with zipfile.ZipFile(output_path, "w", zipfile.ZIP_DEFLATED) as zipf:
            for root, dirs, files in os.walk(folder_path):
                for file in files:
                    file_path = os.path.join(root, file)
                    arcname = os.path.relpath(file_path, folder_path)
                    zipf.write(file_path, arcname)

    def _wait_for_import(self, workspace_id: str, import_id: str) -> bool:
        url = f"{self.API_BASE}/groups/{workspace_id}/imports/{import_id}"
        headers = {"Authorization": f"Bearer {self.token}"}

        logger.info(f"Waiting for import {import_id} to complete...")

        for _ in range(30):
            response = requests.get(url, headers=headers)
            if response.status_code != 200:
                logger.warning("Could not get import status.")
                time.sleep(2)
                continue

            state = response.json().get("importState")
            logger.info(f"Import State: {state}")

            if state == "Succeeded":
                return True
            elif state == "Failed":
                logger.error("Import failed on server side.")
                return False

            time.sleep(2)

        logger.error("Import timed out.")
        return False
