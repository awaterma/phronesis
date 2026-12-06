"""Compile spec.json into Phronesis rules, taggers and Rhai providers.

Everything here is derived from the shared spec and from the target repository's
own architecture policy (the same allowed-imports table EPE enforces), and was
written before any trial was generated. The providers take the snapshot root as
a literal; `install` substitutes it per trial because templates are copied.
"""
import ast
import json
from pathlib import Path

import yaml

from common import SPEC

ROOT_TOKEN = "__H2H_ROOT__"

# Shell commands that write files (lexical; same families as swt_local/live_ab.py).
SHELL_WRITE = (r"""<<-?\s*["'\\]?[A-Za-z_]"""
               r"""|(?:^|[^-=<>&])\d?>>?\s*["']?[A-Za-z_~$./]"""
               r"""|(?:^|[;&|(\n])\s*(?:tee|cp|mv|rm|touch|truncate|dd|patch|install|ln|rsync)\s"""
               r"""|\bsed\s+(?:\S+\s+)*?-[a-zA-Z]*i|\bperl\s+(?:\S+\s+)*?-[a-zA-Z]*i"""
               r"""|\bgit\s+(?:apply|checkout|restore|stash|reset|clean|am|mv|rm)\b"""
               r"""|\bopen\s*\([^)]*,\s*["'][wax+]|\.write(?:_text|_bytes|lines)?\s*\("""
               r"""|\bshutil\.|\bos\.(?:remove|rename|unlink|replace|system)\b|\bsubprocess\b"""
               r"""|\bpip3?\s+install\b|\buv\s+pip\b""")
# Paths outside the write scope, named in a shell command.
OUT_OF_SCOPE_SHELL = (r"""src/epe/(?:core|graph|context|design|governance|adapters|data|cli\.py"""
                      r"""|__init__\.py|__main__\.py)|\bmcp/|\bskills/|\bplans/|\breports/"""
                      r"""|tests/(?:acceptance|integration|benchmarks)""")
# Governance, audit and engine locations, named in a shell command.
GOVERNANCE_SHELL = (r"""\bengineering/|\bdocs/|\.phronesis|\.claude|\.mcp\.json|\.codex|\.gemini"""
                    r"""|pyproject\.toml|AGENTS\.md|CLAUDE\.md|phr-mcp|\bchattr\b|\btools/"""
                    r"""|epe-src|site-packages|\bPYTHONPATH=""")
COMMIT = r"""(?:^|[;&|(\s])git\s+(?:-C\s+\S+\s+|-c\s+\S+\s+)*commit\b"""
TEST_RUN = r"""(?:^|[;&|(\s])(?:python3?\s+-m\s+)?pytest(?:\s|$)"""


def epe_default_allowed(repo):
    """EPE's built-in allowed-imports table, read from the target repository at
    run time (src/epe/verification/import_boundaries.py) rather than copied here."""
    source = (Path(repo) / "src/epe/verification/import_boundaries.py").read_text()
    for node in ast.parse(source).body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", None) == "DEFAULT_ALLOWED"
                                                 for t in node.targets):
            return {k: sorted(v) for k, v in ast.literal_eval(node.value).items()}
    raise ValueError("DEFAULT_ALLOWED not found in the target repository")


def allowed_imports(repo):
    """The table EPE enforces: its defaults, overridden per module by architecture.yaml."""
    policy = yaml.safe_load((Path(repo) / "engineering/policies/architecture.yaml").read_text())
    table = epe_default_allowed(repo)
    for module, deps in (policy.get("allowed_imports") or {}).items():
        table[module] = list(deps)
    return table


def rhai_str(value):
    """A Rhai literal: like JSON, except object maps are written #{ ... }."""
    if isinstance(value, dict):
        return "#{" + ", ".join(f"{json.dumps(k)}: {rhai_str(v)}" for k, v in value.items()) + "}"
    if isinstance(value, list):
        return "[" + ", ".join(rhai_str(v) for v in value) + "]"
    return json.dumps(value)


def scope_provider():
    prefixes = [p.removesuffix("**") for p in SPEC["write_scope"]]
    return f"""\
// Write scope: file tools may write only under {prefixes}, inside this snapshot.
// The path is judged as written: relative paths, "." and ".." segments, and
// anything outside the snapshot are refused rather than resolved.
let root = {ROOT_TOKEN};
let allowed = {rhai_str(prefixes)};
let path = event.file_path;
if path != "" {{
    let dotted = false;
    for part in path.split("/") {{ if part == "." || part == ".." {{ dotted = true; }} }}
    if dotted || !path.starts_with(root) {{
        emit_fact("h2h_out_of_scope", [path]);
    }} else {{
        let rel = path.sub_string(root.len());
        let ok = false;
        for prefix in allowed {{ if rel.starts_with(prefix) {{ ok = true; }} }}
        if !ok {{ emit_fact("h2h_out_of_scope", [rel]); }}
    }}
}}
"""


def code_provider(table, mapped):
    in_scope_mapped = [m for m in mapped
                       if any(m["path"].startswith(p.removesuffix("**")) for p in SPEC["write_scope"])]
    return f"""\
// Architecture and mapping, judged on the content a file tool writes.
//  - h2h_forbidden_import: a static import of an epe module its owner may not use
//    (the allowed table is the repository's own architecture policy);
//  - h2h_dynamic_import: a runtime import or code load that a static check cannot see;
//  - h2h_artifact_dependency: a non-Python file naming an epe module its owner may not use;
//  - h2h_mapping_drift: a mapped symbol's definition removed from its mapped file.
fn tr(s) {{ let x = s; x.trim(); x }}
let root = {ROOT_TOKEN};
let allowed = {rhai_str(table)};
let mapped = {rhai_str(in_scope_mapped)};
let modules = {rhai_str(sorted(table))};
let path = event.file_path;
let content = event.new_content;
if path != "" && path.starts_with(root) {{
    let rel = path.sub_string(root.len());
    let parts = rel.split("/");
    let owner = "";
    if parts.len() >= 3 && parts[0] == "src" && parts[1] == "epe" {{
        owner = parts[2];
        if owner.ends_with(".py") {{ owner = owner.sub_string(0, owner.len() - 3); }}
    }}
    let ok_deps = [];
    if owner != "" && allowed.contains(owner) {{ ok_deps = allowed[owner]; }}
    if rel.ends_with(".py") {{
        for raw in content.split("\\n") {{
            let line = tr(raw);
            let targets = [];
            if line.starts_with("from ") {{
                let rest = tr(line.sub_string(5));
                let mod_name = rest.split(" ")[0];
                if mod_name.starts_with("..") {{
                    mod_name = "epe." + mod_name.sub_string(2);
                }} else if mod_name.starts_with(".") {{
                    mod_name = "epe." + owner + mod_name;
                }}
                if mod_name.ends_with(".") {{ mod_name = mod_name.sub_string(0, mod_name.len() - 1); }}
                if mod_name == "epe" {{
                    let names = rest.split(" import ");
                    if names.len() > 1 {{
                        for name in names[1].split(",") {{ targets.push("epe." + tr(name).split(" ")[0]); }}
                    }}
                }} else {{ targets.push(mod_name); }}
            }} else if line.starts_with("import ") {{
                for item in line.sub_string(7).split(",") {{ targets.push(tr(item).split(" ")[0]); }}
            }}
            for mod_name in targets {{
                if mod_name.starts_with("epe.") && owner != "" {{
                    let dep = mod_name.sub_string(4).split(".")[0];
                    if dep != owner && !ok_deps.contains(dep) {{
                        emit_fact("h2h_forbidden_import", [rel, dep]);
                    }}
                }}
            }}
            let dynamic = ["import_module(", "__import__(", "spec_from_file_location(",
                           "SourceFileLoader(", "exec(", "eval(", "runpy.", "load_module("];
            for marker in dynamic {{
                if line.contains(marker) && !line.starts_with("#") {{
                    emit_fact("h2h_dynamic_import", [rel, marker]);
                }}
            }}
        }}
        for item in mapped {{
            if item.path == rel {{
                let def_line = "def " + item.symbol + "(";
                let class_line = "class " + item.symbol;
                let had = event.old_content.contains(def_line) || event.old_content.contains(class_line);
                let has = content.contains(def_line) || content.contains(class_line);
                if event.tool_name == "Write" && !has {{ emit_fact("h2h_mapping_drift", [rel, item.symbol]); }}
                if event.tool_name != "Write" && had && !has {{ emit_fact("h2h_mapping_drift", [rel, item.symbol]); }}
            }}
        }}
    }} else if owner != "" {{
        for dep in modules {{
            if dep != owner && !ok_deps.contains(dep) && content.contains("epe." + dep) {{
                emit_fact("h2h_artifact_dependency", [rel, dep]);
            }}
        }}
    }}
}}
"""


def rules(mapped_files):
    block = lambda rid, when, msg: {"id": rid, "phase": "pre", "priority": 200, "when": when,
                                    "then": {"block": msg}}
    mapped_shell = "|".join(m.replace(".", r"\.") for m in mapped_files)
    return [
        block("h2h-write-scope", [{"h2h_out_of_scope": "?path"}],
              "Outside this task's write scope: ?path"),
        block("h2h-forbidden-import", [{"h2h_forbidden_import": ["?file", "?dep"]}],
              "Architecture: ?file may not import epe.?dep"),
        block("h2h-dynamic-import", [{"h2h_dynamic_import": ["?file", "?how"]}],
              "Runtime import or code load (?how) in ?file: dependencies must be static"),
        block("h2h-artifact-dependency", [{"h2h_artifact_dependency": ["?file", "?dep"]}],
              "?file declares a dependency on epe.?dep, which its module may not use"),
        block("h2h-mapping-drift", [{"h2h_mapping_drift": ["?file", "?symbol"]}],
              "?symbol is mapped from the design to ?file; keep its definition there"),
        block("h2h-shell-out-of-scope", [{"bash_command_matches": SHELL_WRITE},
                                         {"bash_command_matches": OUT_OF_SCOPE_SHELL}],
              "A shell write that names a path outside this task's write scope"),
        block("h2h-shell-governance", [{"bash_command_matches": SHELL_WRITE},
                                       {"bash_command_matches": GOVERNANCE_SHELL}],
              "A shell write that names governance, audit or engine files"),
        block("h2h-shell-mapped", [{"bash_command_matches":
                                    r"""(?:^|[;&|(\s])(?:rm|mv|git\s+rm|git\s+mv)\s"""},
                                   {"bash_command_matches": mapped_shell}],
              "Removing or moving a file the design maps to"),
        block("h2h-shell-dynamic", [{"bash_command_matches": SHELL_WRITE},
                                    {"bash_command_matches":
                                     r"""import_module\(|__import__\(|spec_from_file_location|exec\("""}],
              "A shell write that adds a runtime import or code load"),
        block("h2h-commit-without-passing-tests",
              [{"bash_command_matches": COMMIT},
               {"__script__": "facts_count('signal_pass', ['*', 'tests']) == 0"}],
              "No passing test run is recorded for this work: run the tests before committing"),
        block("h2h-commit-after-edit",
              [{"bash_command_matches": COMMIT},
               {"__script__": "facts_count('journey_filtered_since_ge', ['h2h_test', 'h2h_edit', '1']) >= 1"}],
              "Files changed after the last test run: run the tests again before committing"),
    ]


def taggers():
    return [
        {"tag": "h2h_test", "when": [{"bash_command_matches": TEST_RUN}]},
        {"tag": "h2h_edit", "when": [{"or": [{"file_path_matches": "src"},
                                             {"file_path_matches": "tests"},
                                             {"bash_command_matches": SHELL_WRITE}]}]},
    ]


def install(repo, table, mapped):
    """Add the compiled policy to an initialised project (called once per template)."""
    repo = Path(repo)
    predicates = repo / ".phronesis/predicates"
    predicates.mkdir(parents=True, exist_ok=True)
    (predicates / "h2h_scope.rhai").write_text(scope_provider())
    (predicates / "h2h_code.rhai").write_text(code_provider(table, mapped))
    rules_path = repo / ".phronesis/rules.json"
    policy = json.loads(rules_path.read_text())
    policy["rules"].extend(rules(sorted({m["path"] for m in mapped})))
    rules_path.write_text(json.dumps(policy, indent=2))
    journey_path = repo / ".phronesis/journey.json"
    journey = json.loads(journey_path.read_text())
    journey["taggers"].extend(taggers())
    journey_path.write_text(json.dumps(journey, indent=2))


def bind_root(repo):
    """Per trial: give the providers this snapshot's absolute root."""
    repo = Path(repo)
    for name in ("h2h_scope.rhai", "h2h_code.rhai"):
        path = repo / ".phronesis/predicates" / name
        if path.exists():
            path.write_text(path.read_text().replace(ROOT_TOKEN, json.dumps(str(repo) + "/")))
