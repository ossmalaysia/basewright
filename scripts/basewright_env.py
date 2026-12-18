"""Environment compatibility for the smoke and benchmark scripts."""

import os


def basewright_env(suffix, default=None):
    current = os.environ.get(f"BASEWRIGHT_{suffix}")
    if current is not None:
        return current
    return os.environ.get(f"KEELSON_{suffix}", default)


def clean_engine_environment():
    return {
        key: value for key, value in os.environ.items()
        if key != "DATABASE_URL" and not key.startswith(("BASEWRIGHT_", "KEELSON_"))
    }
