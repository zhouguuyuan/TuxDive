"""Orchestra's native pools speak Messages, not Chat Completions."""

import os
import re
import subprocess

from ..config import ConfigError
from .anthropic import AnthropicProvider

ROLES = {"super": "agentos-superior", "sub": "agentos-subordinate"}
PLANNER = "orchestra:super"
DECIDER = "structured:orchestra:sub"


def gateway():
    url = os.getenv("TUXDIVE_ORCHESTRA_URL")
    if not url:
        try:
            url = subprocess.check_output(["orchestra", "url"], text=True, timeout=4).strip()
        except (OSError, subprocess.SubprocessError) as exc:
            raise ConfigError("Cannot locate Orchestra. Check orchestra url or set TUXDIVE_ORCHESTRA_URL.") from exc
    match = re.fullmatch(r"http://127\.0\.0\.1:([0-9]{1,5})/?", url)
    if not match or not 0 < int(match[1]) <= 65535:
        raise ConfigError("Expected Orchestra at http://127.0.0.1:PORT")
    return url.rstrip("/") + "/v1"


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
