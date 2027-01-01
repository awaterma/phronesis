"""Rename a column in every .sql file: rename.py OLD NEW"""
import pathlib
import re
import sys

old, new = sys.argv[1:]
for path in sorted(pathlib.Path(".").rglob("*.sql")):
    text = path.read_text()
    path.write_text(re.sub(rf"\b{old}\b", new, text))
