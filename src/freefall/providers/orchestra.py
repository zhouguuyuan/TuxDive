"""Orchestra's native pools speak Messages, not Chat Completions."""

import json
import os
import re
import shutil
import subprocess

from ..config import ConfigError
from .anthropic import AnthropicProvider

ROLES = {"super": "agentos-superior", "sub": "agentos-subordinate"}
PLANNER = "orchestra:super"
DECIDER = "structured:orchestra:sub"


def _command_path(name: str) -> str | None:
    search_path = os.environ.get("PATH", "").split(os.pathsep) if os.environ.get("PATH") else []
    local_bin = os.path.expanduser("~/.local/bin")
    if local_bin not in search_path:
        search_path.append(local_bin)
    return shutil.which(name, path=os.pathsep.join(search_path))


def _validated_gateway(url: object) -> str:
    if not isinstance(url, str):
        raise ConfigError("Expected Orchestra at http://127.0.0.1:PORT")
    match = re.fullmatch(r"http://127\.0\.0\.1:([0-9]{1,5})/?", url)
    if not match or not 0 < int(match[1]) <= 65535:
        raise ConfigError("Expected Orchestra at http://127.0.0.1:PORT")
    return url.rstrip("/") + "/v1"


def _legacy_gateway() -> str:
    try:
        url = subprocess.check_output(
            ["orchestra", "url"], text=True, timeout=4, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.SubprocessError) as exc:
        raise ConfigError("Cannot locate Orchestra. Check orchestra url or set TUXDIVE_ORCHESTRA_URL.") from exc
    return _validated_gateway(url)


def _praxismesh_gateway(command: str) -> str:
    try:
        output = subprocess.check_output(
            [command, "orchestra", "status"], text=True, timeout=4, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise ConfigError("Cannot query PraxisMesh Orchestra status.") from exc
    try:
        status = json.loads(output)
    except (TypeError, json.JSONDecodeError) as exc:
        raise ConfigError("PraxisMesh returned invalid Orchestra status.") from exc
    if not isinstance(status, dict) or status.get("status") != "ready" or status.get("running") is not True:
        raise ConfigError("PraxisMesh Orchestra is not ready.")
    return _validated_gateway(status.get("url"))


def gateway():
    url = os.getenv("TUXDIVE_ORCHESTRA_URL")
    if url is not None:
        return _validated_gateway(url)
    command = _command_path("praxismesh")
    if command:
        return _praxismesh_gateway(command)
    return _legacy_gateway()


class OrchestraProvider(AnthropicProvider):
    def auth_headers(self, key: str) -> dict[str, str]:
        return {"authorization": f"Bearer {key}"}


def create(model, config):
    if model not in ROLES:
        raise ConfigError("Choose orchestra:super or orchestra:sub")
    # This is the gateway's local sentinel, never an upstream API key.
    provider = OrchestraProvider(ROLES[model], "local-gateway", gateway())
    provider.name = "orchestra:" + model
    return provider
