# RepoMap, Hybrid RAG, Local Skills & Context Compaction

How `laca` keeps Gemini Web fast, grounded, and well within context limits across large multi-language codebases and hundreds of local skills.

---

## 1. Native Rust `RepoMap` + Hybrid RAG (`src/rag/`)

```mermaid
flowchart TD
    WALK["Gitignore-aware Walk (<=4000 files, <=512 KiB/file)"]
    CACHE["Disk Tag Cache (<data_dir>/cache/repomap/<hash>.json)"]
    TS["Native Tree-sitter AST Parser (8 Languages)"]
    GRAPH["Directed Reference Graph (IDF-Weighted Edges)"]
    PR["Personalized PageRank (alpha=0.85, 40 iters)"]
    BM25["Code-Aware Okapi BM25 (camelCase + snake_case)"]
    DENSE["Optional Dense Reranker (/v1/embeddings)"]
    RRF["Reciprocal Rank Fusion (k=60)"]
    OUT["Token-Budgeted Signature Outline (256..8192 tokens)"]

    WALK --> CACHE
    CACHE -- "Cache miss (mtime/size changed)" --> TS
    TS --> CACHE
    CACHE --> GRAPH --> PR
    PR -- "No query" --> OUT
    CACHE --> BM25
    BM25 --> RRF
    PR --> RRF
    DENSE -. "When rag.embeddings_base_url set" .-> RRF
    RRF --> OUT
```

### Supported Languages (Compiled In-Process)
Rust (`.rs`), TypeScript (`.ts`, `.mts`, `.cts`, `.tsx`), JavaScript (`.js`, `.jsx`, `.mjs`, `.cjs`), Python (`.py`, `.pyi`), Go (`.go`), Java (`.java`), C (`.c`, `.h`), C++ (`.cc`, `.cpp`, `.cxx`, `.hpp`, `.hh`).

### Structural Graph Ranking (PageRank)
- **Definitions extracted**: Functions, methods, structs, enums, traits, impls, classes, interfaces, type aliases, modules (up to 32 signatures shown per file, each bounded to 160 chars).
- **References extracted**: `identifier`, `type_identifier`, `field_identifier`, `property_identifier` nodes (`3..=80` chars).
- **IDF edge weighting**: Each cross-file symbol reference adds `max(ln(N / df), 0.2)` from referencing file to defining file. Ultra-high-fanout symbols (`df > 80`) are skipped; common boilerplate names (`new`, `default`, `from`, `run`, `handle`, etc.) are damped by `0.1x`.
- **Focus personalization**: Files matching `focus_files` or defining `focus_symbols` receive a **100x** personalization weight, and their direct incoming/outgoing graph neighbors receive **10x** (matching OpenClaude/Aider).

### Hybrid Query Retrieval (`query` Supplied)
- **Code-aware Okapi BM25** (`k1 = 1.5`, `b = 0.75`): Indexes each file's relative path plus extracted symbol signatures. `tokenize_code_and_text` emits both full identifiers (`parseFrontmatter`, `oauth_token`) and split sub-tokens (`parse`, `frontmatter`, `oauth`, `token`).
- **Optional Dense Embeddings** (`optional_dense_rank`): When `rag.embeddings_base_url` and `rag.embeddings_model` are configured (e.g. Ollama `nomic-embed-text` or 9Router `/v1/embeddings`), embeds the query plus the top-36 union of BM25 + PageRank candidates (8s timeout; gracefully degrades to `None` if unreachable) and ranks by cosine similarity.
- **Reciprocal Rank Fusion** (`rrf_fuse`, `k = 60`): Combines ranked lists without brittle score-scale normalization using weights `BM25 = 2.2`, `PageRank = 0.8`, and `Dense = 1.8` (when active).

---

## 2. Two-Tier Local `Skill` Engine (`src/skills.rs`)

Gemini Web only knows about cloud-installed skills unless bridged locally. `laca`'s `SkillRegistry` exposes every local `SKILL.md` package on your machine using **progressive disclosure**:

### Discovery Roots & Precedence (Highest Wins)
1. **Dynamic Project-Local Skills** *(re-evaluated per `Skill`/`ToolSearch` call from the session's active CWD, walking up to `.git` and stopping before `$HOME`)*:
   - `.agents/skills`
   - `.agent/skills`
   - `.claude/skills`
   - `.openclaude/skills`
2. **Custom Directories**: `skills.extra_dirs` from `config.toml`.
3. **Startup-Cached Global Homes** (`skills.auto_discover_global = true`):
   - `~/.agents/skills` *(includes `rag-skills` and `zechenzhangAGI/AI-research-SKILLs` collections)*
   - `~/.gemini/config/skills`
   - `~/.claude/skills`
   - `~/.openclaude/skills`

### Progressive Disclosure & Expansion
- At `initialize`, `compact_catalog` embeds a bounded skill directory summary (`skills.instruction_char_budget = 3500` chars) into MCP `instructions` so Gemini knows local skills exist without consuming tens of thousands of tokens up front.
- On `Skill(query=...)`, BM25 + exact/substring name boosting searches all discovered skills (269+ on a typical multi-tool workstation).
- On `Skill(skill="<name>", args="...")`, `render_skill` strips YAML frontmatter (supporting folded `>-`/`|` descriptions), expands `$ARGUMENTS`, `${SKILL_DIR}`, and `${CLAUDE_SKILL_DIR}`, and lists relative paths under `references/` and `scripts/` so Gemini can `Read` supporting docs on demand.

---

## 3. RTK Output Compaction & `snip` Spillover Store (`src/compress.rs`)

Long compiler logs, test runs, or grep dumps degrade LLM reasoning and blow past context budgets. `laca` enforces deterministic output hygiene on every noisy tool (`Bash`, `Monitor`, `Grep`, `Edit`, `Skill`, `ToolSearch`, `Agent`):

1. **`rtk_compress`**:
   - Strips ANSI escape sequences (`\x1b[...`).
   - Resolves `\r` spinner overwrites (retaining the final segment on each line).
   - Collapses consecutive identical lines (`... (repeated N more times)`) and >2 consecutive blank lines.
   - Caps individual lines at 1,200 characters.
2. **Automatic Spillover (`compact_or_spill`)**:
   - If the compressed text exceeds the tool's inline budget (e.g., `18,000` chars for `Bash`, `20,000` for `Grep`), `laca` writes the full raw output to `<data_dir>/spillovers/<8-hex-sha256>.txt` and returns a UTF-8-safe **60% head / 40% tail preview** plus `<persisted-output snip_id="...">`.
3. **Targeted Inspection & Working Memory (`snip`)**:
   - `snip(action="read" | "search" | "summarize" | "prune")` inspects or regex-searches the full spilled file without re-running the command.
   - `snip(action="note" | "notes" | "prune")` maintains persistent server-side key/value working-memory checkpoints (`_notes.json`) for long-horizon tasks.
