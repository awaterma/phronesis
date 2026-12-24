# phronesis-syntax

Source-code fact extraction for [phronesis](https://github.com/awaterma/phronesis),
split out of `phronesis-mcp`. It depends only on the core `phronesis` engine
and parsing libraries.

| Module | Surface |
|--------|---------|
| crate root | `extract(file_path, content) -> SyntaxFacts`, dispatched by extension (`rs`, `swift`, `py`, `ts`, `tsx`); empty facts for anything else |
| `facts` | `SyntaxFacts` and its conversion to engine facts |
| `rust`, `swift`, `python`, `typescript` | per-language tree-sitter extractors |
| `python_imports` | what a Python file imports, and its uses of the import machinery |
| `parsed` | `ParsedFile`, a parse-once tree plus source (also covers Java and Lua) |
| `java_grammar` | the tree-sitter Java grammar in use |
| `diff_extract` | regex-based facts from a change: functions and imports added or removed, test-block stripping |
| `fact_id` | collision-free ids for derived facts |

Extraction is static and syntactic. It does not resolve names or types, and it
says nothing about whether code compiles or passes its tests.
