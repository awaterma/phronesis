"""Invoke a pinned reviewed SymPy target in a fresh Python process."""
import collections
import collections.abc
import importlib
import json
from pathlib import Path
import sys
import traceback

for alias in ("Mapping", "MutableMapping", "Sequence", "Iterable", "Callable", "Set", "MutableSet"):
    if not hasattr(collections, alias):
        setattr(collections, alias, getattr(collections.abc, alias))
root = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root))
import mpmath
import sympy

module, target, control = sys.argv[2:]
test = importlib.import_module(module)
if not all(Path(obj.__file__).resolve().is_relative_to(root) for obj in (test, sympy)):
    raise RuntimeError("import escaped snapshot")
getattr(test, control)()
try:
    getattr(test, target)()
    status = {"status": "pass"}
except Exception as error:
    frames = traceback.extract_tb(error.__traceback__)
    status = {"status": "exception", "exception": type(error).__name__,
              "target_frame": next((f.line for f in reversed(frames) if f.name == target), None),
              "leaf": frames[-1].name}
print(json.dumps(dict(status, control="pass", python=sys.version.split()[0], mpmath=mpmath.__version__)))
