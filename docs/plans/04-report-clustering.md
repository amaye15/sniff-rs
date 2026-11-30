# Phase 4: report extras and better clustering

Four parts. Each part is a separate commit.

## 4.1 "Surprising connections" in GRAPH_REPORT.md

A deterministic, explainable section after "God nodes".

- **Candidates:** links whose two ends are in different communities.
  Derived relations (`has_column`, `type_drift`, `in_folder`, `contains`,
  `has_schema`) and `shares_key` are not candidates.
- **Order:** sort by these keys, in turn:
  1. confidence: EXTRACTED, then INFERRED, then AMBIGUOUS;
  2. the number of links between those two communities, ascending (the
     only link between two groups is the most surprising);
  3. the product of the two community sizes, descending;
  4. the two ends have different `file_type`s before the same type;
  5. score, descending;
  6. node ids, ascending, to break ties.
- Show the top 10. Each row shows: both ends, both community labels, the
  relation, the confidence, the evidence, and why it was ranked (for
  example: "the only link between 'billing' (40 nodes) and 'hr'
  (25 nodes)").
- Also put it in `graph.json`, as `graph.surprising: [{source, target,
  relation, reason}]`. Add the field to `src/graph.schema.json` (allowed
  within version 1, since fields may be added), and to the `mcp` `report`
  tool if Phase 1a has merged.

## 4.2 "Suggested questions"

Up to 8 questions, made from templates, each with the exact command that
answers it. No model is used.

| Source | Question | Command |
|---|---|---|
| Top cut nodes (articulation points) | "Why does `X` join `A` and `B`?" | `sniff-rs explain <graph> X` |
| Top 2 surprising links | "How is `a` related to `b`?" | `sniff-rs path <graph> a b` |
| Top 2 god nodes | "What depends on `X`?" | `sniff-rs neighbors <graph> X --depth 2` |
| An AMBIGUOUS link group | "Which `x` does `y` mean?" | `sniff-rs explain <graph> y` |
| `type_drift` (with `--columns`) | "Why is `c` text in `T` but i64 elsewhere?" | `sniff-rs explain <graph> column:c` |
| Unlinked files | "What are the N files that link to nothing?" | `sniff-rs graph <dir> --unlinked-report` |

- Take sources in that order and skip a template that has no data.
- The order and the wording are deterministic.
- `<graph>` is the actual output path, as written. In `graph.json`, it
  is `graph.questions: [{question, command}]`, also in the schema.

## 4.3 `--cluster-only` and `--exclude-hubs`

- `sniff-rs graph --cluster-only <GRAPH> [--resolution X]
  [--exclude-hubs P] [--clustering ...]` reads an existing `graph.json`
  (or a graph folder). It recomputes communities, labels, god nodes,
  surprising links and questions, and rewrites `graph.json`,
  `GRAPH_REPORT.md` and any exports in that folder. It reads no data
  file.
  - **Invariant:** a cold build at resolution `r` and a build at 1.0
    re-clustered at `r` give byte-identical outputs. Fields that hold the
    resolution and parameters must be updated too.
- `--exclude-hubs P` (a percentile, from 50 to 100):
  - Nodes whose degree is above the P-th percentile of node degrees are
    hubs.
  - They are left out of community detection. After it, each hub joins
    the community that most of its neighbours are in (ties go to the
    lowest community id).
  - In the report, hubs are listed in a "Hubs" section instead of under
    god nodes.
  - Off by default. Config: `[graph] exclude_hubs = 99`.

## 4.4 Leiden refinement (`--clustering louvain|leiden`)

Louvain can make communities that are not connected (Traag, Waltman and
van Eck, "From Louvain to Leiden", Sci. Rep. 2019). Add Leiden: local
moving, then a refinement phase inside each community, then aggregation
on the refined partition.

- Use the paper's algorithm with modularity as the quality function,
  and the same resolution parameter.
- Randomness: use a fixed-seed PRNG (seed from `--seed`, default 0), so
  the output is deterministic.
- Keep the current Louvain byte-identical when `--clustering louvain` is
  used.

**Oracle:**
- the `leiden` check in `tools/oracles` (see the executor protocol, step 4). It reads the `graph.json` that sniff-rs writes and recomputes
  everything itself.
  - The reference Leiden is an independent Rust implementation from
    crates.io. Look first for `network_partitions`, the Rust core of
    graspologic's Leiden. If no maintained one builds, say so, and use
    the checks below without a reference implementation.
  - Use `petgraph` for connectivity, and compute modularity in the
    oracle from its definition.
- Planted-partition benchmark graphs, made by the oracle with a seeded
  PRNG: stochastic block models with known communities. Use 30 graphs,
  with the share of links between communities from 0.1 to 0.6 and n = 250
  to 2,000. Feed them to sniff-rs as a `--links` file over generated
  nodes, or by another route the oracle documents. Compare with the
  ground truth by NMI, for both our Leiden and our Louvain. Also compare
  with the reference Leiden at the same resolution.
- On every graph fixture and on the 50,000-file `gen-scale` graph:
  - every Leiden community must be connected;
  - report how many Louvain communities are disconnected;
  - modularity, ours against the reference's: within 1%, and report the
    numbers.
- Break the refinement (skip it) and show that the connectivity check
  fails on at least one graph.

**Default.** Do not change the default. Report the numbers. The planner
decides whether Leiden becomes the default.

## Verification

- `xtask compare`: GRAPH_REPORT.md and graph.json gain the new
  sections and fields for graph fixtures. Every other output must be
  identical.
- Unit tests for the ordering in 4.1, the templates in 4.2, the hub
  percentile in 4.3 and the connectivity in 4.4.

## Docs

- README graph section, `--help`, `CHANGELOG.md`.
- `docs/history/39-report-and-clustering.md`.
