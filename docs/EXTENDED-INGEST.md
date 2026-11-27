# Extended ingest

This note records the ingest surfaces shipped with the Graph Capability
Improvement Patch: the SQL external profile, the SCIP plugin example, and
`[parsers] extension_language` aliases. It also records why live Postgres
introspection is deferred.

## SQL external profile

SQL support is opt-in and uses the existing external-extractor profile path:

```toml
[[parsers.external]]
extractor = "sql"
```

The profile registers `.sql` and uses a deterministic line scan rather than a
tree-sitter grammar:

- `CREATE TABLE` and `CREATE VIEW` become `Struct` nodes.
- Table body columns become `Variable` nodes with `Contains` edges.
- `REFERENCES` targets and `FROM`/`JOIN`/`INTO`/`UPDATE`/`DELETE FROM` reads and
  writes become `References` edges with the `sql_table` tier.

Evidence:

- `packages/atlas-parser/tests/sql_profile.rs` parses
  `tests/fixtures/sql/schema.sql` through `ParserRegistry` and asserts tables,
  columns, foreign-key references, view extraction, and the `sql_table` tier.
- `default_registry_does_not_parse_sql` and
  `sql_profile_links_no_grammar_and_stays_out_of_the_default_install` prove the
  default install does not parse `.sql` and the profile adds no grammar source.
- The profile adds no crate dependency. `ExternalExtractor::Sql` has no
  `default_lib_function` and `ExternalLangParser::new` short-circuits to
  `assemble(config, None)`.

Release binary size:

| Artifact | Bytes | Delta vs pre-patch |
|---|---:|---:|
| pre-patch `atlas` baseline | 41,778,816 | — |
| current `atlas` | 42,992,256 | +1,213,440 (+2.90%) |
| `atlas-scip-plugin` (separate example bin) | 563,672 | not linked into `atlas` |

The delta covers every shipped surface in this patch, not SQL alone. The SQL
profile adds line-scanning code to `atlas-parser` but no grammar, database
client, or network stack: `cargo tree -p atlas-parser` contains no
`sqlx`/`postgres` crate, `ExternalExtractor::Sql::default_lib_function()` is
empty, and the default registry still rejects `.sql`. Default-install parser
behavior is therefore unchanged even though the patch as a whole grew the
binary.

## Live Postgres introspection: deferred

Live Postgres introspection is deliberately deferred. This patch adds no
database client crate (`sqlx`, `tokio-postgres`, `postgres`, or equivalent) and
no network probe path.

Rationale:

- Atlas graph writes must stay offline, deterministic, and reproducible from
  repository files. A live database adds mutable external state to build/update.
- A client crate expands the dependency graph, TLS surface, and release binary
  for a feature that most repositories do not index.
- The repository-file path already covers schema truth that is checked in:
  migrations, DDL, and `schema.sql` snapshots are indexed by the SQL profile.

Preferred alternatives until a concrete requirement lands:

1. Commit the generated schema/DDL and let the SQL profile index it.
2. Export code intelligence to SCIP and use the plugin adapter below.
3. Use `[[parsers.external]]` plugin mode for a repository-local tool that
   already has database credentials and emits `atlas-parser.v1`.

Reconsider only with an explicit dependency decision covering connection
timeouts, credential handling, least-privilege roles, and deterministic graph
output.

## SCIP plugin adapter

`packages/atlas-parser/src/bin/atlas-scip-plugin.rs` is a documented example
adapter that maps a SCIP index to the existing out-of-process parser protocol:

```bash
# Produce SCIP JSON with the Sourcegraph toolchain.
scip print --json index.scip > index.scip.json

# Build and configure the adapter.
cargo build -p atlas-parser --bin atlas-scip-plugin
```

```toml
[[parsers.external]]
language_name = "scip"
extensions = ["rs", "ts", "py"]
command = "atlas-scip-plugin"
args = ["--scip", "index.scip.json"]
protocol = "atlas-parser.v1"
timeout_ms = 30000
```

For each file Atlas sends one `atlas-parser.v1` request on stdin. The adapter
selects the matching `documents[].relative_path`, maps definition occurrences
to nodes, maps all occurrences to `References` edges, and echoes the request
`protocol`, `path`, and `file_hash`. Unknown symbol kinds are skipped rather
than guessed. Source bytes are only used for size accounting; the adapter does
not parse source, call a model, or touch the network.

Mapping rules:

| SCIP input | Atlas output |
|---|---|
| `symbols[].display_name` + `kind` | node name and `NodeKind` |
| definition occurrence (`symbol_roles & 1`) | node + `Contains` edge |
| reference occurrence | `References` edge to the recovered owner path |
| `relative_path` + descriptor path | qualified name `<file>::<kind>::<name>` |

Limitations: the adapter trusts the SCIP index for symbol identity, does not
enrich rationale or imports, and skips symbol kinds it cannot map. Plugin
commands run as the Atlas user with no OS sandbox; only run trusted adapters.

Evidence: `packages/atlas-parser/tests/scip_plugin.rs` runs the compiled adapter
through `ExternalLangParser` and `atlas-parser.v1` against
`packages/atlas-parser/tests/data/scip/index.json`, asserting definitions,
cross-file reference targets, line numbers, and protocol identity. Unit tests
inside the adapter cover owner-path recovery and unknown-kind skipping.

## Extension aliases

`[parsers] extension_language` maps extra extensions onto a language that is
already registered by a built-in handler or `[[parsers.external]]` entry:

```toml
[parsers.extension_language]
tmpl = "rust"
mts = "typescript"
zsh = "bash"   # requires [[parsers.external]] extractor = "bash"

[[parsers.external]]
extractor = "bash"
```

Rules:

- Keys are normalized to a bare lowercase extension; a leading dot is accepted.
  Dots and path separators inside the key are rejected.
- Values must be a bundled language, a profile extractor language, or an
  external parser language. Build/update fail closed when the target has no
  registered handler.
- An alias cannot shadow an extension already owned by a different language,
  including an `[[parsers.external]]` extension.
- Aliases are applied before registry dispatch, so classification, parsing,
  coverage, and `parser_key` reuse all use the target language's extractor
  revision and grammar ABI.

`atlas doctor` suggests ready-to-paste snippets for the top unclassified
extensions that have a known language owner, for example `mts = "typescript"`
plus the profile entry needed for `zsh = "bash"`.

Evidence: `packages/atlas-engine/src/config/parsers.rs` covers validation and
normalization, `packages/atlas-parser/src/registry.rs` covers dispatch and
shadow rejection, and
`build_graph_dispatches_extension_aliases_to_target_language` proves full
build-path dispatch.
