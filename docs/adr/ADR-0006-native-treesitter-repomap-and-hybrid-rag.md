# ADR-0006: Native Rust Tree-sitter `RepoMap`, IDF PageRank, and BM25/Dense RRF Hybrid RAG

- **Status**: Accepted
- **Date**: 2026-12-21
- **Context**: Cold-starting an agent on an unfamiliar repository via `Glob` + `Read` burns context and tool turns. OpenClaude uses JS `web-tree-sitter` + IDF-weighted PageRank (`RepoMap`), while `/rag-skills` (`hybrid-search-bm25-dense`, `rag-for-code-documentation`) establishes that code retrieval needs exact identifier matching (BM25 with camelCase/snake_case tokenization) fused via Reciprocal Rank Fusion rather than dense embeddings alone, with zero heavy infrastructure required out of the box.

## Decision

1. Compile native Rust **`tree-sitter`** grammars for 8 languages (`Rust`, `TypeScript/TSX`, `JavaScript/JSX`, `Python`, `Go`, `Java`, `C`, `C++`) directly into `laca` (`src/rag/repomap.rs`).
2. Build an IDF-weighted cross-file symbol reference graph ranked by personalized PageRank (`alpha = 0.85`, 40 iterations, 100x focus boost, 10x neighbor boost, 0.1x stop-symbol damping) with an `mtime + size` disk cache under `<data_dir>/cache/repomap/`.
3. When `RepoMap(query=...)` is provided, fuse ranked lists via **Reciprocal Rank Fusion (`k = 60`)** (`src/rag/mod.rs`):
   - In-process code-aware **Okapi BM25** (`k1 = 1.5, b = 0.75`, splitting `camelCase` and `snake_case`, weight `2.2`).
   - Structural **PageRank** order (weight `0.8`).
   - **Optional dense reranking** via any configured OpenAI-compatible `/v1/embeddings` endpoint (e.g., Ollama or 9Router, 8s timeout, weight `1.8`), degrading silently to BM25 + PageRank when unconfigured or offline.

## Alternatives Considered

1. **Require an external vector database (Qdrant / Chroma / pgvector)**: Violates the single-binary, zero-setup experience for local coding projects that change constantly on disk.
2. **Dense embeddings only**: Misses exact symbol names, error codes, and config keys that BM25 retrieves deterministically in milliseconds.
3. **Regex-only symbol extraction**: Brittle across nested types, impl blocks, and multi-language syntax compared to Tree-sitter ASTs.

## Consequences

- **Positive**: Millisecond-class structural maps and hybrid code search with zero external services, persistent mtime caching, and instant opt-in dense semantic reranking.
- **Negative / Trade-offs**: Compiled C/C++ Tree-sitter grammars add binary size (~17 MB total) and require a C/C++ toolchain when compiling `laca` from source (hidden from end users via prebuilt releases).
