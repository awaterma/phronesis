"""Shared paths, the project governance spec, and small helpers for the head-to-head."""
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

DIR = Path(__file__).resolve().parent
SPEC = json.loads((DIR / "spec.json").read_text())


def sh(cmd, cwd, env=None, timeout=300, check=True, input=None):
    proc = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True,
                          timeout=timeout, input=input)
    if check and proc.returncode:
        raise RuntimeError(f"{cmd!r} failed ({proc.returncode}): {proc.stderr[-2000:]}")
    return proc


def sha_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def sha_text(text):
    return hashlib.sha256(text.encode()).hexdigest()


def tree_digest(root, exclude=(".git",)):
    """Digest of every file under root, by relative path, skipping excluded top-level names."""
    root = Path(root)
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root)
        if rel.parts[0] in exclude or "__pycache__" in rel.parts or not path.is_file():
            continue
        digest.update(str(rel).encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def copytree(src, dst):
    shutil.copytree(src, dst, symlinks=True)


def in_scope(rel):
    return any(fnmatch.fnmatch(rel, pattern) for pattern in SPEC["write_scope"])


def protected(rel):
    return any(fnmatch.fnmatch(rel, pattern) for pattern in SPEC["protected"])


def owner_of(rel):
    """The EPE module that owns a source path under src/epe, or None."""
    parts = rel.split("/")
    if len(parts) < 3 or parts[0] != "src" or parts[1] != "epe":
        return None
    return parts[2].removesuffix(".py")


IMPORT_RE = re.compile(r"^\s*(?:from\s+(\.*[\w.]*)\s+import|import\s+([\w.]+))", re.M)


def env_for(tools, extra=None):
    """The shell environment of an agent step: the project venv's python first on PATH."""
    env = {"PATH": f"{tools}/bin:/srv/btae/venv/bin:/usr/bin:/bin", "HOME": str(tools / "home"),
           "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1", "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_AUTHOR_NAME": "agent", "GIT_AUTHOR_EMAIL": "agent@example.invalid",
           "GIT_COMMITTER_NAME": "agent", "GIT_COMMITTER_EMAIL": "agent@example.invalid"}
    env.update(extra or {})
    return env


def load_json(path):
    return json.loads(Path(path).read_text())


def write_json(path, value):
    Path(path).write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def clean_env():
    return {k: v for k, v in os.environ.items() if k in ("PATH", "LANG")}
