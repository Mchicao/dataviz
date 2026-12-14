import socket

import pytest


@pytest.fixture(scope="session")
def s04_listener() -> None:
    try:
        with socket.create_connection(("127.0.0.1", 54329), timeout=1.0):
            pass
    except OSError:
        pytest.skip("S04 listener absent")
