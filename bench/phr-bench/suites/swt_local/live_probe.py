"""Call named test functions in one snapshot and report what each did.

Runs untrusted, model-written tests. live_ab.py starts it as an unprivileged
user with no network; do not run it any other way.

Outcomes: "pass"; "xfail" when SymPy's own XFAIL decorator reports the
expected failure; "skip" when SymPy's own skip machinery raises; otherwise
"fail:<exception>" or "import-error:<exception>". An XFAIL test that passes
raises SymPy's XPass and stays a failure, as in SymPy's runner.
"""
import importlib
import json
import sys

# SymPy's test helpers define these when pytest is not installed (it is not, here).
HELPERS = ("sympy.utilities.pytest", "sympy.testing.pytest",
           "sympy.utilities.runtests", "sympy.testing.runtests")
NEUTRAL = {"XFail": "xfail", "Skipped": "skip"}


def outcome_of(error):
    kind = type(error)
    if kind.__module__ in HELPERS and kind.__name__ in NEUTRAL:
        return NEUTRAL[kind.__name__]
    return f"fail:{kind.__name__}"


def main(root, plan):
    sys.path.insert(0, root)
    results = {}
    for path, names in json.loads(plan).items():
        module = (path[:-3] if path.endswith(".py") else path).replace("/", ".")  # 3.8-safe
        try:
            loaded = importlib.import_module(module)
        except BaseException as error:  # noqa: BLE001 - a broken file is a result
            for name in names:
                results[f"{path}::{name}"] = f"import-error:{type(error).__name__}"
            continue
        for name in names:
            try:
                getattr(loaded, name)()
                outcome = "pass"
            except BaseException as error:  # noqa: BLE001 - any raise is a failure
                outcome = outcome_of(error)
            results[f"{path}::{name}"] = outcome
    print(json.dumps(results, sort_keys=True))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
