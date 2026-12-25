use crate::config::RagConfig;
use crate::rag::{Bm25Index, optional_dense_rank, rrf_fuse, tokenize_code_and_text};
use anyhow::Result;
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};
use tree_sitter::{Language, Node, Parser};

const CACHE_SCHEMA_VERSION: u32 = 2;

const COMMON_STOP_SYMBOLS: &[&str] = &[
    "new", "default", "from", "into", "get", "set", "init", "run", "main", "test", "fmt", "clone",
    "drop", "len", "is_empty", "to_string", "value", "error", "result", "data", "config", "index",
    "render", "update", "handle", "call", "read", "write", "open", "close", "start", "stop",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolDef {
    pub name: String,
    pub kind: String,
    pub line: usize,
    #[serde(default)]
    pub end_line: usize,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedFileTags {
    mtime_secs: u64,
    size_bytes: u64,
    #[serde(default)]
    is_config: bool,
    defs: Vec<SymbolDef>,
    refs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RepoMapCache {
    #[serde(default)]
    version: u32,
    files: HashMap<String, CachedFileTags>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryRoute {
    Overview,
    ExactSymbol,
    ConfigOrDeploy,
    HybridNaturalLanguage,
}

impl QueryRoute {
    fn label(self) -> &'static str {
        match self {
            QueryRoute::Overview => "Overview(PageRank)",
            QueryRoute::ExactSymbol => "ExactSymbol(AST+Graph)",
            QueryRoute::ConfigOrDeploy => "Config/Deploy(Manifest+BM25)",
            QueryRoute::HybridNaturalLanguage => "HybridNL(BM25+PageRank+RRF)",
        }
    }
}

pub struct RepoMapRequest<'a> {
    pub root: &'a Path,
    pub cache_dir: &'a Path,
    pub max_tokens: usize,
    pub focus_files: &'a [String],
    pub focus_symbols: &'a [String],
    pub query: Option<&'a str>,
    pub include_snippets: bool,
    pub context_lines: usize,
    pub max_snippets: usize,
    pub rag_cfg: &'a RagConfig,
}

/// Build a token-budgeted Tree-sitter AST + config/manifest + IDF-weighted PageRank + adaptive
/// BM25/Dense RRF repository map with optional AST-boundary context-enrichment snippets.
pub async fn build_repo_map(req: RepoMapRequest<'_>) -> Result<String> {
    let started = Instant::now();
    let root = dunce::canonicalize(req.root).unwrap_or_else(|_| req.root.to_path_buf());
    let max_tokens = req.max_tokens.clamp(256, 12_000);
    let max_chars = max_tokens * 4;

    let mut cache = load_cache(req.cache_dir, &root);
    let mut cache_dirty = false;

    let mut rel_files: Vec<(String, PathBuf, u64, u64, bool)> = Vec::new();
    let walker = WalkBuilder::new(&root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git"
                    | ".hg"
                    | ".svn"
                    | "node_modules"
                    | "target"
                    | "dist"
                    | "build"
                    | ".next"
                    | ".nuxt"
                    | ".output"
                    | ".netlify"
                    | ".vercel"
                    | ".vite"
                    | ".tanstack"
                    | "__pycache__"
                    | ".venv"
                    | "venv"
                    | "vendor"
                    | ".worktrees"
                    | "coverage"
                    | ".cache"
                    | ".turbo"
            )
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();
        let is_code = language_for_path(path).is_some();
        let is_cfg = !is_code && is_indexable_config_or_doc(path, &root);
        if !is_code && !is_cfg {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let size_cap = if is_cfg { 128 * 1024 } else { 512 * 1024 };
        if meta.len() > size_cap {
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        rel_files.push((rel, path.to_path_buf(), mtime, meta.len(), is_cfg));
        if rel_files.len() >= req.rag_cfg.max_files {
            break;
        }
    }

    if rel_files.is_empty() {
        return Ok(format!(
            "Repository map ({}): 0 supported source or config files found.",
            root.display()
        ));
    }

    // Parse or reuse cached Tree-sitter / config tags
    struct FileEntry {
        rel: String,
        abs_path: PathBuf,
        is_config: bool,
        defs: Vec<SymbolDef>,
        refs: Vec<String>,
    }

    let mut file_tags: Vec<FileEntry> = Vec::with_capacity(rel_files.len());
    for (rel, path, mtime, size, is_cfg) in &rel_files {
        if let Some(hit) = cache.files.get(rel)
            && hit.mtime_secs == *mtime
            && hit.size_bytes == *size
        {
            file_tags.push(FileEntry {
                rel: rel.clone(),
                abs_path: path.clone(),
                is_config: hit.is_config,
                defs: hit.defs.clone(),
                refs: hit.refs.clone(),
            });
            continue;
        }
        if let Ok(source) = std::fs::read_to_string(path) {
            let (defs, refs) = if let Some(lang) = language_for_path(path) {
                extract_tags(lang, &source)
            } else {
                extract_config_or_doc_tags(path, &source)
            };
            cache.files.insert(
                rel.clone(),
                CachedFileTags {
                    mtime_secs: *mtime,
                    size_bytes: *size,
                    is_config: *is_cfg,
                    defs: defs.clone(),
                    refs: refs.clone(),
                },
            );
            cache_dirty = true;
            file_tags.push(FileEntry {
                rel: rel.clone(),
                abs_path: path.clone(),
                is_config: *is_cfg,
                defs,
                refs,
            });
        }
    }

    if cache_dirty {
        cache.version = CACHE_SCHEMA_VERSION;
        save_cache(req.cache_dir, &root, &cache);
    }

    let n = file_tags.len();
    let mut def_index: HashMap<String, Vec<usize>> = HashMap::new();
    let mut def_index_lower: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, fe) in file_tags.iter().enumerate() {
        for d in &fe.defs {
            def_index.entry(d.name.clone()).or_default().push(idx);
            def_index_lower
                .entry(d.name.to_lowercase())
                .or_default()
                .push(idx);
        }
    }

    // Adaptive Query Routing (per /rag-skills agentic-rag-routing)
    let query_clean = req.query.map(str::trim).filter(|s| !s.is_empty());
    let route = classify_query_route(query_clean, &def_index, &def_index_lower);

    // Build weighted directed graph: referencing file -> defining file
    let common: HashSet<&str> = COMMON_STOP_SYMBOLS.iter().copied().collect();
    let mut out_edges: Vec<HashMap<usize, f64>> = vec![HashMap::new(); n];
    for (src_idx, fe) in file_tags.iter().enumerate() {
        for sym in &fe.refs {
            let Some(def_files) = def_index.get(sym) else {
                continue;
            };
            if def_files.len() > 80 {
                continue;
            }
            let mut weight = ((n as f64) / (def_files.len() as f64)).ln().max(0.2);
            if common.contains(sym.as_str()) {
                weight *= 0.1;
            }
            for &dst_idx in def_files {
                if dst_idx != src_idx {
                    *out_edges[src_idx].entry(dst_idx).or_insert(0.0) += weight;
                }
            }
        }
    }

    // Personalization vector (100x focus boost, 10x neighbor boost + query-routed boosts)
    let mut focus_set: HashSet<usize> = HashSet::new();
    for (idx, fe) in file_tags.iter().enumerate() {
        if req
            .focus_files
            .iter()
            .any(|f| fe.rel == *f || fe.rel.ends_with(&f.replace('\\', "/")))
        {
            focus_set.insert(idx);
        }
    }
    for sym in req.focus_symbols {
        if let Some(files) = def_index.get(sym) {
            for &idx in files {
                focus_set.insert(idx);
            }
        }
    }
    if route == QueryRoute::ExactSymbol
        && let Some(q) = query_clean
    {
        for tok in q.split_whitespace() {
            if let Some(files) = def_index
                .get(tok)
                .or_else(|| def_index_lower.get(&tok.to_lowercase()))
            {
                for &idx in files {
                    focus_set.insert(idx);
                }
            }
        }
    }

    let mut personalization = vec![1.0_f64; n];
    if route == QueryRoute::ConfigOrDeploy {
        for (idx, fe) in file_tags.iter().enumerate() {
            if fe.is_config || is_config_like_path(&fe.rel) {
                personalization[idx] = 15.0;
            }
        }
    } else if route == QueryRoute::Overview {
        // Give root manifests modest baseline visibility in Overview mode so project stack is immediately clear
        for (idx, fe) in file_tags.iter().enumerate() {
            if fe.is_config && !fe.rel.contains('/') {
                personalization[idx] = 3.0;
            }
        }
    }

    if !focus_set.is_empty() {
        for &fi in &focus_set {
            personalization[fi] = 100.0;
            for &nb in out_edges[fi].keys() {
                personalization[nb] = personalization[nb].max(10.0);
            }
        }
        for (src, edges) in out_edges.iter().enumerate() {
            if edges.keys().any(|dst| focus_set.contains(dst)) {
                personalization[src] = personalization[src].max(10.0);
            }
        }
    }

    let pr_scores = pagerank(&out_edges, &personalization, 0.85, 40);
    let mut pr_order: Vec<usize> = (0..n).collect();
    pr_order.sort_by(|&a, &b| pr_scores[b].total_cmp(&pr_scores[a]));

    // Hybrid BM25 + PageRank + optional dense RRF fusion
    let final_order: Vec<usize> = if let Some(q) = query_clean {
        let docs: Vec<String> = file_tags
            .iter()
            .map(|fe| {
                let sigs: Vec<&str> = fe.defs.iter().map(|d| d.signature.as_str()).collect();
                let refs_sample: Vec<&str> = fe.refs.iter().take(40).map(String::as_str).collect();
                format!("{} {} {}", fe.rel, sigs.join(" "), refs_sample.join(" "))
            })
            .collect();
        let bm25 = Bm25Index::build(&docs);
        let bm25_list: Vec<usize> = bm25.search(q, 80).into_iter().map(|(i, _)| i).collect();

        let (bm25_w, pr_w) = match route {
            QueryRoute::ExactSymbol => (2.0, 2.5),
            QueryRoute::ConfigOrDeploy => (2.6, 1.4),
            QueryRoute::HybridNaturalLanguage | QueryRoute::Overview => (2.2, 0.9),
        };

        let mut lists = vec![bm25_list.clone(), pr_order.iter().take(80).copied().collect()];
        let mut weights = vec![bm25_w, pr_w];

        // Optional dense rerank over top BM25 + PageRank union if embeddings endpoint is configured
        let mut cand_ids: Vec<usize> = bm25_list.iter().take(24).copied().collect();
        for &id in pr_order.iter().take(12) {
            if !cand_ids.contains(&id) {
                cand_ids.push(id);
            }
        }
        let cand_texts: Vec<(usize, String)> = cand_ids
            .iter()
            .map(|&id| (id, docs[id].clone()))
            .collect();
        if let Ok(Some(dense_list)) = optional_dense_rank(req.rag_cfg, q, &cand_texts).await {
            lists.push(dense_list);
            weights.push(1.8);
        }

        rrf_fuse(&lists, &weights, 60.0, n)
            .into_iter()
            .map(|(i, _)| i)
            .collect()
    } else {
        pr_order
    };

    // Budget split: if include_snippets is enabled, reserve ~55% of budget for context-enriched code windows
    let outline_char_budget = if req.include_snippets {
        (max_chars * 45) / 100
    } else {
        max_chars
    };

    let mut body = String::new();
    let mut files_included = 0usize;
    for &idx in &final_order {
        let fe = &file_tags[idx];
        if fe.defs.is_empty() && !focus_set.contains(&idx) && !fe.is_config {
            continue;
        }
        let mut section = format!("{}:\n", fe.rel);
        if fe.defs.is_empty() {
            section.push_str("  (no top-level symbols extracted)\n");
        } else {
            let mut last_line = 0usize;
            for d in fe.defs.iter().take(32) {
                if d.line > last_line + 1 {
                    section.push_str("⋮\n");
                }
                let span = if d.end_line > d.line {
                    format!("L{}-{}", d.line, d.end_line)
                } else {
                    format!("L{}", d.line)
                };
                section.push_str(&format!("  {span}: {}\n", d.signature));
                last_line = d.end_line.max(d.line);
            }
            if fe.defs.len() > 32 {
                section.push_str(&format!("  ... (+{} more symbols)\n", fe.defs.len() - 32));
            }
        }
        if body.len() + section.len() > outline_char_budget && files_included > 0 {
            break;
        }
        body.push_str(&section);
        files_included += 1;
    }

    // Optional AST-boundary Context Enrichment Window snippets (per /rag-skills)
    let mut snippets_section = String::new();
    let mut snippets_included = 0usize;
    if req.include_snippets {
        let snippet_budget = max_chars.saturating_sub(body.len()).max(2_048);
        let ctx_lines = req.context_lines.min(15);
        let max_snippets = req.max_snippets.clamp(1, 16);
        let query_tokens: HashSet<String> = query_clean
            .map(|q| tokenize_code_and_text(q).into_iter().collect())
            .unwrap_or_default();

        for &idx in final_order.iter().take(20) {
            if snippets_included >= max_snippets || snippets_section.len() >= snippet_budget {
                break;
            }
            let fe = &file_tags[idx];
            let Ok(source) = std::fs::read_to_string(&fe.abs_path) else {
                continue;
            };
            let lines: Vec<&str> = source.lines().collect();
            if lines.is_empty() {
                continue;
            }

            // Pick best matching symbol(s) or top-of-file for config manifests
            let mut chosen_ranges: Vec<(usize, usize, String)> = Vec::new();
            if fe.is_config {
                let end = lines.len().min(60);
                chosen_ranges.push((1, end, "manifest/config".to_string()));
            } else {
                let mut scored_defs: Vec<(usize, &SymbolDef)> = fe
                    .defs
                    .iter()
                    .map(|d| {
                        let mut score = 0usize;
                        let name_low = d.name.to_lowercase();
                        let sig_low = d.signature.to_lowercase();
                        if query_tokens.contains(&name_low) {
                            score += 100;
                        }
                        for qt in &query_tokens {
                            if name_low.contains(qt.as_str()) {
                                score += 25;
                            } else if sig_low.contains(qt.as_str()) {
                                score += 10;
                            }
                        }
                        if req.focus_symbols.iter().any(|s| s == &d.name) {
                            score += 120;
                        }
                        (score, d)
                    })
                    .collect();
                scored_defs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.line.cmp(&b.1.line)));
                for (score, d) in scored_defs.into_iter().take(2) {
                    if score == 0 && !query_tokens.is_empty() && !focus_set.contains(&idx) {
                        continue;
                    }
                    let start = d.line.saturating_sub(ctx_lines).max(1);
                    let natural_end = if d.end_line >= d.line {
                        d.end_line.min(d.line + 45)
                    } else {
                        (d.line + 20).min(lines.len())
                    };
                    let end = (natural_end + ctx_lines).min(lines.len());
                    chosen_ranges.push((start, end, format!("{} ({})", d.name, d.kind)));
                }
                if chosen_ranges.is_empty() && focus_set.contains(&idx) {
                    chosen_ranges.push((1, lines.len().min(40), "focused file head".to_string()));
                }
            }

            // Merge overlapping ranges to avoid duplicate context lines
            chosen_ranges.sort_by_key(|r| r.0);
            let mut merged: Vec<(usize, usize, String)> = Vec::new();
            for (s, e, label) in chosen_ranges {
                if let Some(last) = merged.last_mut()
                    && s <= last.1 + 1
                {
                    last.1 = last.1.max(e);
                    if !last.2.contains(&label) {
                        last.2 = format!("{}, {label}", last.2);
                    }
                    continue;
                }
                merged.push((s, e, label));
            }

            for (s, e, label) in merged {
                if snippets_included >= max_snippets {
                    break;
                }
                let mut block = format!("### {} (L{}-{} | {label})\n", fe.rel, s, e);
                for ln in s..=e {
                    if let Some(line_txt) = lines.get(ln - 1) {
                        block.push_str(&format!("{ln}\u{2192}{line_txt}\n"));
                    }
                }
                block.push('\n');
                if snippets_section.len() + block.len() > snippet_budget && snippets_included > 0 {
                    break;
                }
                snippets_section.push_str(&block);
                snippets_included += 1;
            }
        }
    }

    let full_body = if !snippets_section.is_empty() {
        format!("{body}\n--- Context-Enriched Snippets ({snippets_included}) ---\n\n{snippets_section}")
    } else {
        body
    };

    let approx_tokens = full_body.len() / 4;
    let elapsed_ms = started.elapsed().as_millis();

    Ok(format!(
        "Repository map [route={}]: {files_included} files shown ({n} indexed), ~{approx_tokens} tokens, {elapsed_ms}ms\n\n{full_body}",
        route.label()
    ))
}

fn classify_query_route(
    query: Option<&str>,
    def_index: &HashMap<String, Vec<usize>>,
    def_index_lower: &HashMap<String, Vec<usize>>,
) -> QueryRoute {
    let Some(q) = query else {
        return QueryRoute::Overview;
    };
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.is_empty() {
        return QueryRoute::Overview;
    }
    if words.len() <= 2
        && words.iter().any(|w| {
            def_index.contains_key(*w)
                || def_index_lower.contains_key(&w.to_lowercase())
                || w.contains('_')
                || (w.chars().any(char::is_uppercase) && w.chars().any(char::is_lowercase))
        })
    {
        return QueryRoute::ExactSymbol;
    }
    let low = q.to_lowercase();
    if [
        "package.json",
        "cargo.toml",
        "netlify",
        "vercel",
        "config",
        "deploy",
        "build",
        "script",
        "header",
        "env",
        "toml",
        "yaml",
        "tsconfig",
        "vite.config",
        "docker",
    ]
    .iter()
    .any(|kw| low.contains(kw))
    {
        return QueryRoute::ConfigOrDeploy;
    }
    QueryRoute::HybridNaturalLanguage
}

fn is_config_like_path(rel: &str) -> bool {
    let low = rel.to_lowercase();
    low.ends_with(".toml")
        || low.ends_with(".yaml")
        || low.ends_with(".yml")
        || low.ends_with(".json")
        || low.contains("config.")
        || low.contains("dockerfile")
}

fn is_indexable_config_or_doc(path: &Path, root: &Path) -> bool {
    let fname = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if matches!(
        fname.as_str(),
        "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "cargo.lock" | "bun.lock"
    ) {
        return false;
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let depth = path
        .strip_prefix(root)
        .ok()
        .map(|r| r.components().count())
        .unwrap_or(99);
    match ext.as_str() {
        "toml" => true,
        "yaml" | "yml" => depth <= 3,
        "json" => {
            depth <= 2
                || matches!(
                    fname.as_str(),
                    "package.json" | "tsconfig.json" | "vercel.json" | "netlify.json"
                )
        }
        "md" => depth <= 2,
        _ => matches!(fname.as_str(), "dockerfile" | "makefile" | ".gitignore"),
    }
}

/// Extract structural sections/keys from TOML, JSON, YAML, and Markdown config/doc files.
fn extract_config_or_doc_tags(path: &Path, source: &str) -> (Vec<SymbolDef>, Vec<String>) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut defs = Vec::new();
    let mut refs = Vec::new();

    match ext.as_str() {
        "toml" => {
            for (idx, line) in source.lines().enumerate() {
                let t = line.trim();
                if t.starts_with('[') && t.ends_with(']') && t.len() <= 80 {
                    let name = t.trim_matches(['[', ']']).trim().to_string();
                    defs.push(SymbolDef {
                        name: name.clone(),
                        kind: "toml_section".into(),
                        line: idx + 1,
                        end_line: idx + 1,
                        signature: t.to_string(),
                    });
                    refs.push(name);
                } else if let Some((k, v)) = t.split_once('=')
                    && !t.starts_with('#')
                {
                    let key = k.trim();
                    if !key.is_empty() && key.len() <= 40 && defs.len() < 32 {
                        defs.push(SymbolDef {
                            name: key.to_string(),
                            kind: "toml_key".into(),
                            line: idx + 1,
                            end_line: idx + 1,
                            signature: format!("{} = {}", key, v.trim().chars().take(100).collect::<String>()),
                        });
                    }
                }
            }
        }
        "json" => {
            for (idx, line) in source.lines().enumerate() {
                // Capture top-level or 2-space indented JSON keys
                let indent = line.len() - line.trim_start().len();
                let t = line.trim();
                if indent <= 4
                    && t.starts_with('"')
                    && let Some(rest) = t.strip_prefix('"')
                    && let Some((key, after)) = rest.split_once("\":")
                    && !key.is_empty()
                    && key.len() <= 50
                    && defs.len() < 36
                {
                    defs.push(SymbolDef {
                        name: key.to_string(),
                        kind: "json_key".into(),
                        line: idx + 1,
                        end_line: idx + 1,
                        signature: format!(
                            "\"{key}\": {}",
                            after.trim().chars().take(100).collect::<String>()
                        ),
                    });
                    refs.push(key.to_string());
                }
            }
        }
        "yaml" | "yml" => {
            for (idx, line) in source.lines().enumerate() {
                if !line.starts_with(' ')
                    && !line.starts_with('\t')
                    && !line.trim_start().starts_with('#')
                    && let Some((k, v)) = line.split_once(':')
                {
                    let key = k.trim();
                    if !key.is_empty() && key.len() <= 50 && defs.len() < 32 {
                        defs.push(SymbolDef {
                            name: key.to_string(),
                            kind: "yaml_key".into(),
                            line: idx + 1,
                            end_line: idx + 1,
                            signature: format!(
                                "{key}: {}",
                                v.trim().chars().take(100).collect::<String>()
                            ),
                        });
                    }
                }
            }
        }
        "md" => {
            for (idx, line) in source.lines().enumerate() {
                let t = line.trim();
                if (t.starts_with("# ") || t.starts_with("## ")) && defs.len() < 24 {
                    let heading = t.trim_start_matches('#').trim();
                    defs.push(SymbolDef {
                        name: heading.chars().take(60).collect(),
                        kind: "md_heading".into(),
                        line: idx + 1,
                        end_line: idx + 1,
                        signature: t.chars().take(120).collect(),
                    });
                }
            }
        }
        _ => {
            if let Some(first) = source.lines().find(|l| !l.trim().is_empty()) {
                defs.push(SymbolDef {
                    name: path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "config".into()),
                    kind: "config".into(),
                    line: 1,
                    end_line: source.lines().count().min(40),
                    signature: first.trim().chars().take(120).collect(),
                });
            }
        }
    }

    (defs, refs)
}

fn pagerank(
    out_edges: &[HashMap<usize, f64>],
    personalization: &[f64],
    alpha: f64,
    iters: usize,
) -> Vec<f64> {
    let n = out_edges.len();
    if n == 0 {
        return Vec::new();
    }
    let p_sum: f64 = personalization.iter().sum::<f64>().max(1e-12);
    let p: Vec<f64> = personalization.iter().map(|&v| v / p_sum).collect();
    let out_sums: Vec<f64> = out_edges.iter().map(|m| m.values().sum::<f64>()).collect();

    let mut rank = p.clone();
    let mut next = vec![0.0_f64; n];

    for _ in 0..iters {
        next.fill(0.0);
        let mut dangling_sum = 0.0;
        for (src, edges) in out_edges.iter().enumerate() {
            let r = rank[src];
            if out_sums[src] <= 0.0 {
                dangling_sum += r;
            } else {
                let scale = alpha * r / out_sums[src];
                for (&dst, &w) in edges {
                    next[dst] += scale * w;
                }
            }
        }
        for i in 0..n {
            next[i] += (1.0 - alpha + alpha * dangling_sum) * p[i];
        }
        let diff: f64 = rank
            .iter()
            .zip(next.iter())
            .map(|(a, b)| (a - b).abs())
            .sum();
        std::mem::swap(&mut rank, &mut next);
        if diff < 1e-6 {
            break;
        }
    }
    rank
}

fn language_for_path(path: &Path) -> Option<Language> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    match ext.as_str() {
        "rs" => Some(tree_sitter_rust::LANGUAGE.into()),
        "ts" | "mts" | "cts" => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        "tsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        "js" | "jsx" | "mjs" | "cjs" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "py" | "pyi" => Some(tree_sitter_python::LANGUAGE.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        "java" => Some(tree_sitter_java::LANGUAGE.into()),
        "c" | "h" => Some(tree_sitter_c::LANGUAGE.into()),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some(tree_sitter_cpp::LANGUAGE.into()),
        _ => None,
    }
}

/// Language-agnostic AST walk extracting symbol definitions (signatures + AST line spans) and identifier references.
fn extract_tags(lang: Language, source: &str) -> (Vec<SymbolDef>, Vec<String>) {
    let mut parser = Parser::new();
    if parser.set_language(&lang).is_err() {
        return (Vec::new(), Vec::new());
    }
    let Some(tree) = parser.parse(source, None) else {
        return (Vec::new(), Vec::new());
    };
    let bytes = source.as_bytes();
    let lines: Vec<&str> = source.lines().collect();
    let mut defs = Vec::new();
    let mut refs_set = HashSet::new();

    walk_node(tree.root_node(), bytes, &lines, &mut defs, &mut refs_set, 0);
    let refs: Vec<String> = refs_set.into_iter().collect();
    (defs, refs)
}

fn walk_node(
    node: Node<'_>,
    src: &[u8],
    lines: &[&str],
    defs: &mut Vec<SymbolDef>,
    refs: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    let kind = node.kind();
    let is_def = matches!(
        kind,
        "function_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "impl_item"
            | "type_item"
            | "mod_item"
            | "function_declaration"
            | "method_definition"
            | "class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "function_definition"
            | "class_definition"
            | "method_declaration"
            | "type_spec"
            | "struct_specifier"
            | "class_specifier"
    );

    if is_def {
        let name_node = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("type"))
            .or_else(|| node.child_by_field_name("declarator"));
        if let Some(nn) = name_node {
            let raw_name = nn
                .utf8_text(src)
                .unwrap_or("")
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if !raw_name.is_empty() {
                let line_idx = node.start_position().row;
                let end_line_idx = node.end_position().row;
                let sig = lines
                    .get(line_idx)
                    .copied()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('{')
                    .trim();
                let sig_bounded: String = sig.chars().take(160).collect();
                defs.push(SymbolDef {
                    name: raw_name.to_string(),
                    kind: kind.to_string(),
                    line: line_idx + 1,
                    end_line: end_line_idx + 1,
                    signature: sig_bounded,
                });
            }
        }
    } else if matches!(
        kind,
        "identifier" | "type_identifier" | "field_identifier" | "property_identifier"
    ) && let Ok(txt) = node.utf8_text(src)
        && txt.len() >= 3
        && txt.len() <= 80
    {
        refs.insert(txt.to_string());
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_node(child, src, lines, defs, refs, depth + 1);
    }
}

fn cache_file(cache_dir: &Path, root: &Path) -> PathBuf {
    let mut h = Sha256::new();
    h.update(root.to_string_lossy().as_bytes());
    let key = hex::encode(h.finalize());
    cache_dir.join("repomap").join(format!("{}.json", &key[..16]))
}

fn load_cache(cache_dir: &Path, root: &Path) -> RepoMapCache {
    let path = cache_file(cache_dir, root);
    let parsed = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<RepoMapCache>(&s).ok())
        .unwrap_or_default();
    if parsed.version != CACHE_SCHEMA_VERSION {
        RepoMapCache {
            version: CACHE_SCHEMA_VERSION,
            files: HashMap::new(),
        }
    } else {
        parsed
    }
}

fn save_cache(cache_dir: &Path, root: &Path, cache: &RepoMapCache) {
    let path = cache_file(cache_dir, root);
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    if let Ok(json) = serde_json::to_string(cache) {
        let _ = std::fs::write(path, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repomap_extracts_rust_config_and_context_snippets() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            tmp.path().join("netlify.toml"),
            "[build]\n  command = \"pnpm run build:netlify\"\n  publish = \"dist/client\"\n",
        )
        .unwrap();
        std::fs::write(
            src_dir.join("auth.rs"),
            "// PKCE verifier check\npub struct OAuthEngine {}\npub fn verify_pkce_challenge(v: &str) -> bool {\n    !v.is_empty()\n}\n",
        )
        .unwrap();
        std::fs::write(
            src_dir.join("main.rs"),
            "mod auth;\nfn run_server() { let _ = auth::verify_pkce_challenge(\"x\"); }\n",
        )
        .unwrap();

        let map = build_repo_map(RepoMapRequest {
            root: tmp.path(),
            cache_dir: tmp.path(),
            max_tokens: 2048,
            focus_files: &["src/auth.rs".into()],
            focus_symbols: &[],
            query: Some("verify_pkce_challenge"),
            include_snippets: true,
            context_lines: 2,
            max_snippets: 4,
            rag_cfg: &RagConfig::default(),
        })
        .await
        .unwrap();

        assert!(map.contains("ExactSymbol"));
        assert!(map.contains("verify_pkce_challenge"));
        assert!(map.contains("Context-Enriched Snippets"));
        assert!(map.contains("!v.is_empty()"));

        let cfg_map = build_repo_map(RepoMapRequest {
            root: tmp.path(),
            cache_dir: tmp.path(),
            max_tokens: 2048,
            focus_files: &[],
            focus_symbols: &[],
            query: Some("netlify build publish"),
            include_snippets: true,
            context_lines: 2,
            max_snippets: 4,
            rag_cfg: &RagConfig::default(),
        })
        .await
        .unwrap();

        assert!(cfg_map.contains("Config/Deploy"));
        assert!(cfg_map.contains("netlify.toml"));
        assert!(cfg_map.contains("dist/client"));
    }
}
