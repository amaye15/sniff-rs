# Phase 6: SVG, a markdown wiki, a call-flow diagram, and a Neo4j push

graphify writes SVG, a markdown wiki and a call-flow page, and pushes to
Neo4j. sniff-rs already writes GraphML, GEXF, DOT, Cypher, JSON-LD,
Mermaid, HTML, SQLite and an Obsidian vault (`--export`, in
`src/knowledge_graph.rs`).

## 6a: `--export svg` → `graph.svg`

- A static drawing with no script and no external resource.
- **Layout:** deterministic.
  1. Place communities first. Give each community a disc whose area is
     proportional to its member count. Pack the discs with a fixed spiral
     placement, largest first.
  2. Then place each community's nodes with a Fruchterman-Reingold force
     layout inside its disc. Use a fixed seed and a fixed number of
     iterations, and start from positions set by node-id order.
  3. Round coordinates to 0.1. This makes the output byte-identical
     across runs and `--jobs`.
- **What is drawn:**
  - Draw the top 400 nodes by degree (`--svg-nodes N` overrides), and
    every link between two drawn nodes.
  - Node radius grows with the square root of degree. Colour comes from
    the community, using a fixed palette.
  - Put labels on the top 60 nodes.
  - Draw a legend of the 12 largest communities with their labels.
  - Each node has a `<title>` element with its id, which browsers show
    as a tooltip.
- **Oracle:** the `exports` check in `tools/oracles` (see the executor protocol, step 4). It checks 6a, 6b and 6c.
  - The SVG parses with `roxmltree`.
  - Every `<line>` endpoint is a drawn node's centre.
  - There is no NaN or Inf.
  - The node count is as specified.
  - It renders with `resvg` (a Rust SVG renderer) to a non-blank image.
  - It is byte-identical over 3 runs and at `--jobs 1` and `--jobs 8`.

## 6b: `--wiki` → a `wiki/` folder

- Plain markdown with relative links that work on GitHub and in any
  viewer, unlike Obsidian's `[[wikilinks]]`.
- `index.md`: the overview, the communities table, the god nodes, and
  the surprising links if Phase 4 has merged.
- One `community-<id>-<slug>.md` per community:
  - its members table (node, type, degree);
  - its top words;
  - its strongest internal links, with evidence;
  - links to the neighbouring communities' pages.
- One page per god node (top 20): its links grouped by relation.
- Refuse to write into a non-empty folder this tool did not write. Use
  the existing output-folder marker rules, as for the Obsidian vault.
- **Oracle** (in the `exports` check in `tools/oracles`):
  - Parse every page with `pulldown-cmark`. Every relative link resolves
    to a file.
  - Every node appears on exactly one community page.
  - The counts match `graph.json`.

## 6c: `--export callflow` → `callflow.svg`

- Needs `--symbols` (Phase 5). Without it, the command is an error that
  says so.
- A layered drawing of code dependencies between files: file-level
  `imports` and `calls` aggregated from symbols. Use a Sugiyama-style
  layout:
  1. Break cycles with a deterministic depth-first search.
  2. Use longest-path layering.
  3. Order nodes in a layer with barycenter sweeps (fixed count).
  4. Draw straight edges with arrowheads.
- Cap it at 150 files, choosing the largest connected part first.
- **Oracle:**
  - The drawing parses.
  - Every drawn edge goes down a layer, or is drawn as a marked back
    edge for a broken cycle.
  - It is byte-identical over 3 runs.

## 6d: `--push neo4j:<uri>`

- Pipe the existing Cypher export into `cypher-shell` (it must be on
  `PATH`), exactly as `--load-into` pipes SQL into `psql`.
- Pass the user and password through `NEO4J_USERNAME` and
  `NEO4J_PASSWORD`, never in argv.
- Clear our earlier load first: delete every node with our label (check
  the label the Cypher export uses). This makes re-runs idempotent.
- A failing `cypher-shell` is an error that points at its output.
- **Verify:**
  - Start a throwaway Neo4j with `brew install neo4j`, or Docker if it's
    available. Push the fixture graphs. Check the node and relationship
    counts and three sample paths with Cypher queries against
    `graph.json`.
  - If no Neo4j can be started, say so. Then mark 6d as unverified and
    leave it out of the merge.
  - No automated test starts a server (this matches the `--load-into`
    precedent). Test the argument parsing and the missing-binary error.

## Docs

- README exports list, `--help`, `CHANGELOG.md`.
- `docs/history/41-exports-svg-wiki-callflow-neo4j.md`.
