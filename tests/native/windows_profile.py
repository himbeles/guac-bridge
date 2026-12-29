"""Run Windows clients, the tray and the ConPTY helper in one disposable profile."""
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import tempfile
from unittest.mock import patch


@contextmanager
def windows_profile():
    client = Path(__file__).resolve().parents[2] / 'target/release/guac-bridge.exe'
    with tempfile.TemporaryDirectory(prefix='guac-test-') as directory:
        root = Path(directory).resolve()
        with patch.dict(os.environ, GUAC_BRIDGE_TEST_PROFILE=str(root), LOCALAPPDATA=str(root)):
            # An old CLI ignores the profile. Never send it a shutdown command.
            subprocess.run([client, 'list'], check=True, capture_output=True, timeout=10)
            if not (root / 'data').is_dir():
                raise RuntimeError('Rebuild the Windows client with test profile support')
            try:
                yield root
            finally:
                subprocess.run([client, 'prepare-update'], check=True, capture_output=True, timeout=30)
