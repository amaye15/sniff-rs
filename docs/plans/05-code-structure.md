# Phase 5: code structure (symbols, calls, inheritance, rationale, citations)

graphify parses code into functions and classes, with `calls`,
`inherits` and `mixes_in` links, and makes rationale nodes from
`# NOTE:` / `# WHY:` comments and ADR/RFC citations. sniff-rs's
`code_facts` (`src/code_facts.rs`) already lexes Python, JavaScript/
TypeScript, Rust, Go, Java and R for `imports`/`reads`/`writes`. This
phase extends those lexers. It uses no parser library.

Three sub-phases, one branch each, in order. Each is opt-in with
`--symbols` (config: `[graph] symbols = true`; part of the cache key).
Without the flag, the graph is byte-identical to before.

## 5a: symbol nodes, `defines`, `inherits`

- **The node.** A new node type, `symbol`, with id
  `symbol:<relpath>#<qualified name>`. Examples:
  `symbol:src/billing.py#Invoice.total`, `symbol:lib/api.ts#fetchUser`.
  Node attributes:
  - `kind`: `function`, `method`, `class`, `struct`, `enum`, `trait`,
    `interface` or `type`;
  - `line`, 1-based;
  - `language`.
- **What counts as a definition:**
  - Python: `def`, `async def` and `class`, nested by indentation.
  - JS/TS:
    - `function`;
    - `class`, and its methods;
    - `const`/`let`/`var` assigned an arrow function or a function
      expression;
    - `export default function`;
    - TS `interface` and `type`.
  - Rust: `fn`, `struct`, `enum`, `trait`, `type`, and the methods in an
    `impl` (qualified by the impl's type).
  - Go: `func`; methods are qualified by the receiver type; `type X
    struct|interface`.
  - Java: `class`, `interface`, `enum`, `record`, and methods.
  - R: `name <- function(` and `name = function(`.
- **Inheritance.** `inherits` (symbol → symbol, directed):
  - Python `class A(B, C)`;
  - JS/TS `extends`, and `implements`, which carries the evidence
    "implements";
  - Java `extends` and `implements`;
  - Rust `impl Trait for Type` (Type → Trait);
  - Go struct embedding of a named type.

  **Resolve the target** the same way for every language: first a
  definition in the same file, then a name imported into the file (use
  the import facts `code_facts` already has), then the only definition of
  that name in the input. A name with several candidates gives AMBIGUOUS
  links (at most 5). An unresolved name gives no link.
- **`defines`** (file → symbol) is structural, like `contains`. It is
  left out of degree counts and god nodes, and it has a low Louvain
  weight.
- **Caps:** 2,000 symbols per file. A generated or minified file (an
  average line over 300 characters, or over 5,000 lines) gives no
  symbols; say so in the file's notes.

## 5b: `calls`

- **Caller.** A call site is attributed to the innermost enclosing
  definition, or to the file node for module-level code.
- **Callee.** An identifier followed by `(` that is not a definition, a
  keyword, or a construct the lexer already knows is not a call (`if (`,
  `for (`, a macro `name!(` in Rust, a decorator line).
  - A method call `obj.m(` resolves only for `self.`/`this.`/`super.`/
    `cls.` (the enclosing class and its bases) and for `Module.f(` where
    `Module` is an imported module.
  - Other receivers are not resolved: no type inference. Say so.
- Resolve with the same order as for `inherits`. Count the calls per
  (caller, callee) pair: the evidence says "calls `f` 3 times (lines 12,
  40, 41)".
- `calls` is INFERRED (name resolution, not types), except for a call to
  a definition in the same file, which is EXTRACTED.

## 5c: rationale notes and citations

- **Rationale notes.** A comment line starting with `NOTE:`, `WHY:`,
  `HACK:`, `IMPORTANT:`, `DECISION:` or `RATIONALE:` (any case, after the
  comment marker) becomes a `note` node:
  - id: `note:<relpath>#L<line>`;
  - label: the first 120 characters of the comment;
  - the following comment lines join it.
  - It is linked with `explains` to the definition that starts next
    (within 3 lines), or else to the enclosing definition, or else to the
    file.
  - `TODO:`/`FIXME:` are not rationale; leave them out.
- **Citations**, in every text file, not only code. These are new
  identifier kinds in `content_scan`, linked with `mentions` like other
  identifiers:
  - `rfc:NNNN` (`RFC 7231`, `RFC7231`, `rfc-7231`);
  - `cve:YYYY-NNNN+`;
  - `pep:N` (`PEP 8`);
  - `adr:NNNN` (`ADR-0012`, `ADR 12`).

  An ADR citation also links (`references`) to a file named like
  `NNNN-*.md` under any `adr`/`adrs`/`decisions` folder, when one exists.

## Oracle

The oracle is the `symbols` check in `tools/oracles` (see the executor protocol, step 4). It parses every language with real parsers, applies
the same resolution rules written independently in the oracle, and
compares the result with sniff-rs's `graph.json`.

- **Python:** use a Rust Python parser: `ruff_python_parser` (from the
  ruff repository, as a git dependency) or `rustpython-parser`. It gives
  definitions, bases, calls and enclosing scopes. Inputs:
  - 5,000 programs that the oracle generates;
  - the Python standard library and site-packages `.py` files already on
    this machine, read as data. Running Python is not allowed.

  Defines and inherits must match exactly. For calls, report agreement
  and read every difference; each must be a disclosed limit.
- **JS/TS, Rust, Go, Java, R:** the `tree-sitter` crate with the official
  grammar crates (`tree-sitter-javascript`, `tree-sitter-typescript`,
  `tree-sitter-rust`, `tree-sitter-go`, `tree-sitter-java`,
  `tree-sitter-r`). Use real source trees on this machine as corpora:
  the cargo registry under `~/.cargo/registry/src` for Rust, and any
  `node_modules` or Go and Java sources you find. Defines must match
  exactly, apart from cases you list with reasons. Report the calls
  agreement.
- **Notes and citations:** a generated corpus with planted notes and
  citations, in many comment syntaxes. Exact match.
- Break one rule and show that each check fails.

## Docs

- README relations table, `--help`, `CHANGELOG.md`, `src/graph.schema.json`
  (new node type and relations).
- `docs/history/40-code-structure.md`.
