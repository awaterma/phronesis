"""Call named test functions in one snapshot and report what each did.

Runs untrusted, model-written tests. live_ab.py starts it as an unprivileged
user with no network; do not run it any other way.
"""
import importlib
import json
import sys


def main(root, plan):
    sys.path.insert(0, root)
    results = {}
    for path, names in json.loads(plan).items():
        module = path.removesuffix(".py").replace("/", ".")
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
                outcome = f"fail:{type(error).__name__}"
            results[f"{path}::{name}"] = outcome
    print(json.dumps(results, sort_keys=True))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
