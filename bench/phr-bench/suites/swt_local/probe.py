"""Check reviewed SymPy 14774 assertions with the same runtime on each snapshot."""
import collections
import collections.abc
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
from sympy import Symbol, acsc, asec, asin, latex
from sympy.printing.tests.test_latex import test_latex_basic, test_latex_functions

if not Path(sympy.__file__).resolve().is_relative_to(root):
    raise RuntimeError("wrong source loaded")
x = Symbol("x")
outputs = {f.__name__: latex(f(x), inv_trig_style="full") for f in (acsc, asec)}
test_latex_basic()
if latex(asin(x), inv_trig_style="full") != r"\arcsin{\left (x \right )}":
    raise AssertionError("existing arcsine control regressed")
status = "pass"
try:
    test_latex_functions()
except AssertionError as error:
    frame = traceback.extract_tb(error.__traceback__)[-1]
    status = "fail" if "latex(acsc(x)," in (frame.line or "") else "inconclusive"
print(json.dumps({
    "upstream": status,
    "controls": True,
    "acsc": outputs["acsc"] == r"\operatorname{arccsc}{\left (x \right )}",
    "asec": outputs["asec"] == r"\operatorname{arcsec}{\left (x \right )}",
    "actual": outputs,
    "python": sys.version.split()[0],
    "mpmath": mpmath.__version__,
}))
