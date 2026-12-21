# 03 Long-term memory

Status: built in phase 4 (2026-12-21), with these differences from the design below:

- Summaries of files and symbols come from their doc comments (and Python docstrings), not from the
  explorer role. Communities, session summaries and page summaries are not built yet.
- `edges.bin` is a list of fixed-size records sorted by source (and `redges.bin` the same sorted by
  target), not compressed sparse rows; `nodes.bin` is sorted by id and searched by bisection.
- Calls and uses are resolved by name across the project: one candidate gives confidence 70, two or
  three give 35 each, more are not recorded.
- The vector scan is a plain loop over int8 rows (no explicit SIMD); it has not been measured on a
  large store yet.
- The memory keeper runs when the user quits the interface, not after `-p` requests: with small
  models it wrote notes about code it had not checked, so its instructions now limit it to what the
  user said.
- Recall at turn start adds at most about 300 tokens of the best-matching notes, and only above a
  score threshold.

## What it is for

Agents start every session knowing nothing. Memory gives them two things:

1. **Knowledge of the project**: its files, symbols and how they connect, and what each part is
   for, without reading the files again.
2. **Durable notes**: decisions, the user's preferences and corrections, facts learned the hard way,
   pointers to outside resources. One fact per note, with why it matters.

Running locally changes the trade-off: calls cost nothing, so an agent may query memory several
times while it works on one step. Context and time still cost, so what memory returns must be
compact and relevant.

## Inspiration: a code knowledge graph

The approach follows knowledge-graph tools for code (graphify is the model we looked at). What
works well there, and what Crimson keeps:

- **Nodes with provenance:** each node names its source file and line, so an agent can go straight
  to the code.
- **Typed edges with confidence:** `imports`, `calls`, `defines`, `mentions`, ..., each marked as
  extracted from the code (certain) or inferred (with a score).
- **Communities:** clusters of related nodes with a label, used as a map of the project.
- **Queries with a token budget:** start at the nodes that match the question, walk outward along
  edges, and stop at the budget. The answer is one short line per node, not file contents.
- **Freshness:** the graph records the commit it was built from, so staleness is visible.

What Crimson does differently:

- **Embeddings choose the starting nodes.** Keyword matching on names picks wrong starting points
  for questions phrased in plain words; nearest neighbours in embedding space, combined with a
  lexical match for exact identifiers, pick better ones.
- **Binary, memory-mapped files instead of one large JSON file.** Opening the memory costs nothing;
  a query reads only the pages it touches.
- **Updated as files change,** file by file, not rebuilt.
- **Notes live in the same graph** as code nodes, linked to the files and symbols they talk about.

## Storage

One store per project (`~/.crimson/projects/<project-id>/memory/`) and one global store
(`~/.crimson/memory/`) for notes about the user that apply everywhere.

```
manifest.json        format version, embedding model and dimension, built-at commit, segment list
seg-<n>/
  nodes.bin          fixed-size records: id, kind, label (string offset), source (file, line),
                     community, created, updated, confidence
  strings.bin        all text, interned: labels, short summaries, note bodies
  edges.bin          adjacency in compressed sparse rows: per node an offset, then
                     (target, relation, confidence) entries
  vectors.bin        one int8 vector per embedded node, with a per-row scale
  lexical.bin        an inverted index of identifiers and words (for exact matches)
  tombstones.bin     ids removed since the segment was written
```

- **Segments are written once and never changed.** New and changed items go into a small new
  segment; deletions are tombstones; segments are merged in the background. Readers never block.
- **All files are memory-mapped.** Nothing is parsed at open.
- **Vector search is a brute-force scan** of `vectors.bin` with SIMD int8 dot products. At 100,000
  nodes of 768 dimensions that is about 77 MB, which we expect to scan in a few milliseconds (an estimate from memory bandwidth, not yet measured). An approximate index
  (HNSW) is added only if a store grows far beyond that.

## What goes in

| Kind | From | Updated |
|---|---|---|
| file, symbol (function, type, module) | tree-sitter parsing of the project | when the file changes (on save by Crimson, and a check of modification times at start) |
| summary of a file or symbol | the explorer role, the first time it reads it, in one line | when the code under it changes |
| note: `user`, `feedback`, `project`, `reference` | the memory keeper role at the end of a session, and `memory_write` when the user says "remember …" | edited or deleted when found wrong |
| session summary | the memory keeper | once, at the end of a session |
| page summary | the researcher role, for pages worth keeping | rarely |

Notes say why they matter and how to apply them. A note that names a file or symbol is linked to
it; when that code changes, the note is marked to be checked before it is used.

## How it is read

`memory_query(question, budget?)`:

1. Embed the question; take the nearest nodes from `vectors.bin`; add exact matches from
   `lexical.bin`; merge the scores.
2. Walk outward from those nodes along edges, highest confidence first, until the budget (in
   tokens, default 1,500) is used.
3. Return compact lines, for example:

```
NODE ChatStream.next [src=crimson-api/src/stream.rs:88] Reads one server-sent event; splits <think> text
NODE note:feedback-small-diffs [note] Keep edits under 50 lines per call; the user reviews each one
EDGE ChatStream.next -calls-> ThinkSplit.feed
```

At the start of each turn the lead also gets a few of the most relevant notes automatically, within
a small budget. Agents can then make further queries as they work.

## Embeddings: where they come from

The Saarlet API today has chat and completions, not embeddings. In order of preference:

1. **An embeddings endpoint on the server,** serving an embedding model next to the chat models.
   Crimson uses it when `/v1/models` lists an embedding model.
2. **A small embedding model run by Crimson itself,** downloaded on first use (tens of MB), so the
   binary stays small. The inference code must be pure Rust (for example `candle`) and compiled in:
   a runtime that needs its own shared library would break the single-binary rule.
3. **No embeddings:** lexical match plus the graph. Works for identifiers, worse for questions in
   plain words.

**Decided:** option 1. Saarlet gets an embeddings endpoint (built first, and developed further in
Saarlet itself). Option 3 is the fallback when the node serves no embedding model. Option 2 is not
planned.
