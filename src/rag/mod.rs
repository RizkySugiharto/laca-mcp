pub mod repomap;

use crate::config::RagConfig;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Lightweight in-process Okapi BM25 index for fast, deterministic keyword & identifier retrieval.
#[derive(Debug, Clone)]
pub struct Bm25Index {
    doc_count: usize,
    avg_dl: f64,
    doc_lens: Vec<usize>,
    /// term -> list of (doc_idx, term_freq)
    postings: HashMap<String, Vec<(usize, usize)>>,
}

impl Bm25Index {
    pub fn build(docs: &[String]) -> Self {
        let doc_count = docs.len();
        let mut doc_lens = Vec::with_capacity(doc_count);
        let mut postings: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut total_len = 0usize;

        for (doc_idx, doc) in docs.iter().enumerate() {
            let tokens = tokenize_code_and_text(doc);
            doc_lens.push(tokens.len());
            total_len += tokens.len();

            let mut tf: HashMap<String, usize> = HashMap::new();
            for tok in tokens {
                *tf.entry(tok).or_insert(0) += 1;
            }
            for (term, freq) in tf {
                postings.entry(term).or_default().push((doc_idx, freq));
            }
        }

        let avg_dl = if doc_count == 0 {
            1.0
        } else {
            (total_len as f64 / doc_count as f64).max(1.0)
        };

        Self {
            doc_count,
            avg_dl,
            doc_lens,
            postings,
        }
    }

    pub fn search(&self, query: &str, top_k: usize) -> Vec<(usize, f64)> {
        if self.doc_count == 0 || top_k == 0 {
            return Vec::new();
        }
        let k1 = 1.5_f64;
        let b = 0.75_f64;
        let query_terms: HashSet<String> = tokenize_code_and_text(query).into_iter().collect();
        let mut scores: HashMap<usize, f64> = HashMap::new();

        for term in query_terms {
            let Some(list) = self.postings.get(&term) else {
                continue;
            };
            let df = list.len() as f64;
            let n = self.doc_count as f64;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();

            for &(doc_idx, freq) in list {
                let tf = freq as f64;
                let dl = self.doc_lens[doc_idx] as f64;
                let numer = tf * (k1 + 1.0);
                let denom = tf + k1 * (1.0 - b + b * (dl / self.avg_dl));
                *scores.entry(doc_idx).or_insert(0.0) += idf * (numer / denom);
            }
        }

        let mut ranked: Vec<(usize, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(top_k);
        ranked
    }
}

/// Code-aware tokenizer: splits on non-alphanumeric separators AND splits camelCase / snake_case
/// identifiers so both exact symbols (`parseFrontmatter`) and parts (`parse`, `frontmatter`) match.
pub fn tokenize_code_and_text(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in input.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if raw.is_empty() {
            continue;
        }
        let low = raw.to_lowercase();
        if low.len() >= 2 {
            out.push(low.clone());
        }
        // Split snake_case and camelCase sub-tokens
        let mut part = String::new();
        let mut prev_lower = false;
        for ch in raw.chars() {
            if ch == '_' {
                if part.len() >= 2 {
                    let p = part.to_lowercase();
                    if p != low {
                        out.push(p);
                    }
                }
                part.clear();
                prev_lower = false;
            } else {
                if ch.is_uppercase() && prev_lower && part.len() >= 2 {
                    let p = part.to_lowercase();
                    if p != low {
                        out.push(p);
                    }
                    part.clear();
                }
                part.push(ch);
                prev_lower = ch.is_lowercase();
            }
        }
        if part.len() >= 2 {
            let p = part.to_lowercase();
            if p != low {
                out.push(p);
            }
        }
    }
    out
}

/// Reciprocal Rank Fusion (Cormack et al., k=60) combining arbitrary ranked lists without
/// brittle score-scale normalization (per `/rag-skills` hybrid-search-bm25-dense).
pub fn rrf_fuse(lists: &[Vec<usize>], weights: &[f64], k: f64, top_k: usize) -> Vec<(usize, f64)> {
    let mut fused: HashMap<usize, f64> = HashMap::new();
    for (list_idx, list) in lists.iter().enumerate() {
        let w = weights.get(list_idx).copied().unwrap_or(1.0);
        for (rank, &doc_idx) in list.iter().enumerate() {
            *fused.entry(doc_idx).or_insert(0.0) += w / (k + (rank as f64) + 1.0);
        }
    }
    let mut ranked: Vec<(usize, f64)> = fused.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.truncate(top_k);
    ranked
}

#[derive(Debug, Serialize)]
struct EmbeddingReq<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Debug, Deserialize)]
struct EmbeddingResp {
    data: Vec<EmbeddingItem>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingItem {
    embedding: Vec<f32>,
}

/// Optional dense embeddings reranker via OpenAI-compatible `/v1/embeddings` (e.g. 9Router or Ollama).
/// Returns cosine-ranked doc indices when configured, or `Ok(None)` when disabled/unreachable.
pub async fn optional_dense_rank(
    cfg: &RagConfig,
    query: &str,
    candidate_texts: &[(usize, String)],
) -> Result<Option<Vec<usize>>> {
    let (Some(base_url), Some(model)) = (
        cfg.embeddings_base_url.as_deref(),
        cfg.embeddings_model.as_deref(),
    ) else {
        return Ok(None);
    };
    if candidate_texts.is_empty() {
        return Ok(None);
    }

    let mut inputs = Vec::with_capacity(candidate_texts.len() + 1);
    inputs.push(query.to_string());
    for (_, txt) in candidate_texts {
        inputs.push(txt.chars().take(2000).collect());
    }

    let endpoint = format!("{}/embeddings", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()?;
    let mut req = client.post(&endpoint).json(&EmbeddingReq {
        model,
        input: &inputs,
    });
    if let Some(key) = crate::config::AppConfig::resolve_secret(cfg.embeddings_api_key.as_deref()) {
        req = req.bearer_auth(key);
    }

    let resp = match req.send().await {
        Ok(r) if r.status().is_success() => r.json::<EmbeddingResp>().await?,
        _ => return Ok(None),
    };
    if resp.data.len() != inputs.len() {
        return Ok(None);
    }
    let q_vec = &resp.data[0].embedding;
    let mut scored: Vec<(usize, f64)> = candidate_texts
        .iter()
        .enumerate()
        .map(|(i, &(doc_idx, _))| (doc_idx, cosine_similarity(q_vec, &resp.data[i + 1].embedding)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok(Some(scored.into_iter().map(|(idx, _)| idx).collect()))
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 { 0.0 } else { dot / denom }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bm25_and_rrf_rank_code_identifiers() {
        let docs = vec![
            "fn handle_oauth_token_exchange(pkce: &str)".into(),
            "fn render_dashboard_html(state: &AppState)".into(),
            "struct TailscaleFunnelWatchdog { dns_name: String }".into(),
        ];
        let idx = Bm25Index::build(&docs);
        let hits = idx.search("oauth pkce", 3);
        assert_eq!(hits[0].0, 0);

        let fused = rrf_fuse(&[vec![0, 2, 1], vec![2, 0, 1]], &[1.0, 1.0], 60.0, 3);
        assert!(fused[0].0 == 0 || fused[0].0 == 2);
    }
}
