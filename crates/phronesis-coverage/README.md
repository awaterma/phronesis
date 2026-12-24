# phronesis-coverage

Per-test coverage evidence for [Phronesis](https://github.com/awaterma/phronesis):
collecting and importing per-test coverage, mapping changes to function and
branch regions, hydrating coverage facts for rules, and selecting the tests
relevant to a change.

Language packs belong to the host. Functions that need them have a
`*_with_provider` form taking a `PackSelectionProvider`; the plain names use
`NoopPackSelectionProvider`, under which pack-owned files are not selectable
and Go region mapping is unavailable.

The `go-grammar` feature (default) bundles the Go grammar.
