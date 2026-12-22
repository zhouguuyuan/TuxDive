"""在加载服务和启动任何子进程之前，取走桌面启动器的一次性身份凭据。"""

import os

OWNER_TOKEN_ENV = "FREEFALL_OWNER_TOKEN"


def take_owner_token() -> str | None:
    token = os.environ.pop(OWNER_TOKEN_ENV, None)
    return token if token and len(token) >= 32 else None
