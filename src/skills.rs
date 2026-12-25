use crate::config::SkillsConfig;
use crate::rag::Bm25Index;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalSkill {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: PathBuf,
    pub skill_dir: PathBuf,
    pub allowed_tools: Vec<String>,
    pub argument_hint: Option<String>,
    pub references: Vec<String>,
    pub scripts: Vec<String>,
}

/// Discovers and indexes local `SKILL.md` packages across global homes
/// (`~/.agents/skills` incl. zechenzhangAGI/AI-research-SKILLs, `~/.gemini/config/skills`,
/// `~/.claude/skills`, `~/.openclaude/skills`) and dynamically from any active project CWD.
#[derive(Debug, Clone)]
pub struct SkillRegistry {
    skills: Vec<LocalSkill>,
    by_name: HashMap<String, usize>,
    search_roots: Vec<PathBuf>,
}

impl SkillRegistry {
    /// Discover global and extra configured skill directories (cached at server startup).
    pub fn discover_global(cfg: &SkillsConfig) -> Self {
        let mut roots: Vec<(String, PathBuf)> = Vec::new();

        for extra in &cfg.extra_dirs {
            if extra.is_dir() {
                roots.push(("custom".to_string(), extra.clone()));
            }
        }

        if cfg.auto_discover_global
            && let Some(home) = dirs::home_dir()
        {
            for (label, rel) in [
                ("global:agents", ".agents/skills"),
                ("global:gemini", ".gemini/config/skills"),
                ("global:claude", ".claude/skills"),
                ("global:openclaude", ".openclaude/skills"),
            ] {
                let candidate = home.join(rel);
                if candidate.is_dir() {
                    roots.push((label.to_string(), candidate));
                }
            }
        }

        Self::from_roots(roots)
    }

    /// Merge project-local skills discovered from `cwd` (walking up to `.git` root, stopping
    /// before `$HOME`) on top of this global registry. Project-local skills take precedence.
    pub fn with_project_cwd(&self, cwd: &Path, cfg: &SkillsConfig) -> Self {
        if !cfg.auto_discover_project {
            return self.clone();
        }
        let mut project_roots: Vec<(String, PathBuf)> = Vec::new();
        for dir in walk_up_to_repo_root(cwd) {
            for rel in [
                ".agents/skills",
                ".agent/skills",
                ".claude/skills",
                ".openclaude/skills",
            ] {
                let candidate = dir.join(rel);
                if candidate.is_dir() {
                    project_roots.push(("project".to_string(), candidate));
                }
            }
        }
        if project_roots.is_empty() {
            return self.clone();
        }

        let project_reg = Self::from_roots(project_roots);
        if project_reg.skills.is_empty() {
            return self.clone();
        }

        // Merge with project-local skills winning precedence over global skills of the same name.
        let mut skills = project_reg.skills;
        let mut by_name = project_reg.by_name;
        let mut search_roots = project_reg.search_roots;

        for r in &self.search_roots {
            if !search_roots.contains(r) {
                search_roots.push(r.clone());
            }
        }
        for s in &self.skills {
            let key = s.name.to_lowercase();
            if by_name.contains_key(&key) {
                continue;
            }
            let idx = skills.len();
            by_name.insert(key, idx);
            skills.push(s.clone());
        }

        Self {
            skills,
            by_name,
            search_roots,
        }
    }

    fn from_roots(roots: Vec<(String, PathBuf)>) -> Self {
        let mut seen_canonical: HashSet<PathBuf> = HashSet::new();
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut skills: Vec<LocalSkill> = Vec::new();
        let mut search_roots = Vec::new();

        for (source, root) in roots {
            let canon_root = dunce::canonicalize(&root).unwrap_or_else(|_| root.clone());
            if !search_roots.contains(&canon_root) {
                search_roots.push(canon_root.clone());
            }
            let mut found = Vec::new();
            collect_skill_files(&canon_root, 0, 5, &mut found);
            found.sort();

            for skill_file in found {
                let canon_file = dunce::canonicalize(&skill_file).unwrap_or(skill_file);
                if !seen_canonical.insert(canon_file.clone()) {
                    continue;
                }
                if let Ok(skill) = parse_skill_file(&canon_file, &canon_root, &source) {
                    let key = skill.name.to_lowercase();
                    if by_name.contains_key(&key) {
                        continue; // higher-precedence skill wins
                    }
                    let idx = skills.len();
                    by_name.insert(key, idx);
                    skills.push(skill);
                }
            }
        }

        Self {
            skills,
            by_name,
            search_roots,
        }
    }

    pub fn search_roots(&self) -> &[PathBuf] {
        &self.search_roots
    }

    pub fn all(&self) -> &[LocalSkill] {
        &self.skills
    }

    pub fn get(&self, name: &str) -> Option<&LocalSkill> {
        let trimmed = name.trim().trim_start_matches('/').to_lowercase();
        self.by_name.get(&trimmed).map(|&idx| &self.skills[idx])
    }

    /// Hybrid BM25 + exact/substring match over skill names and descriptions.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&LocalSkill> {
        if query.trim().is_empty() {
            return self.skills.iter().take(limit).collect();
        }
        let docs: Vec<String> = self
            .skills
            .iter()
            .map(|s| format!("{} {} {}", s.name, s.name.replace('-', " "), s.description))
            .collect();
        let bm25 = Bm25Index::build(&docs);
        let q_low = query.to_lowercase();
        let mut scored: Vec<(usize, f64)> = bm25.search(query, limit * 3);

        // Boost exact/prefix name hits
        let mut map: HashMap<usize, f64> = scored.drain(..).collect();
        for (idx, s) in self.skills.iter().enumerate() {
            let nl = s.name.to_lowercase();
            if nl == q_low {
                *map.entry(idx).or_insert(0.0) += 20.0;
            } else if nl.contains(&q_low) {
                *map.entry(idx).or_insert(0.0) += 8.0;
            }
        }
        let mut ranked: Vec<(usize, f64)> = map.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked
            .into_iter()
            .take(limit)
            .map(|(i, _)| &self.skills[i])
            .collect()
    }

    /// Load full `SKILL.md` content with `$ARGUMENTS` and `${SKILL_DIR}` expansion.
    pub fn render_skill(&self, name: &str, args: Option<&str>) -> Result<String> {
        let skill = self.get(name).ok_or_else(|| {
            let suggestions: Vec<String> = self
                .search(name, 5)
                .into_iter()
                .map(|s| s.name.clone())
                .collect();
            anyhow::anyhow!(
                "skill '{}' not found locally. Closest matches: {:?}",
                name,
                suggestions
            )
        })?;

        let raw = std::fs::read_to_string(&skill.path)?;
        let body = strip_frontmatter(&raw);
        let arg_str = args.unwrap_or("").trim();
        let skill_dir_str = skill.skill_dir.display().to_string();

        let mut expanded = body
            .replace("${CLAUDE_SKILL_DIR}", &skill_dir_str)
            .replace("${SKILL_DIR}", &skill_dir_str)
            .replace("$ARGUMENTS", arg_str);

        if !arg_str.is_empty() && !body.contains("$ARGUMENTS") {
            expanded.push_str(&format!("\n\n## User Arguments\n{arg_str}\n"));
        }

        let mut out = format!(
            "# Skill: {}\n- Source: {}\n- File: {}\n- Directory: {}\n",
            skill.name,
            skill.source,
            skill.path.display(),
            skill_dir_str
        );
        if !skill.references.is_empty() {
            out.push_str(&format!(
                "- Bundled references (use `Read` on demand): {}\n",
                skill.references.join(", ")
            ));
        }
        if !skill.scripts.is_empty() {
            out.push_str(&format!(
                "- Bundled scripts: {}\n",
                skill.scripts.join(", ")
            ));
        }
        out.push_str("\n---\n\n");
        out.push_str(&expanded);
        Ok(out)
    }

    /// Compact progressive-disclosure catalog injected into MCP `instructions`.
    pub fn compact_catalog(&self, char_budget: usize) -> String {
        if self.skills.is_empty() {
            return "No local skills discovered yet.".to_string();
        }
        let mut out = format!(
            "{} local skills available via the `Skill` tool (call `Skill(skill=\"<name>\")` to load full instructions, or `Skill(query=\"<topic>\")` to search):\n",
            self.skills.len()
        );
        let mut shown = 0usize;
        for s in &self.skills {
            let short_desc: String = s.description.chars().take(120).collect();
            let line = format!("- {}: {}\n", s.name, short_desc);
            if out.len() + line.len() > char_budget {
                break;
            }
            out.push_str(&line);
            shown += 1;
        }
        if shown < self.skills.len() {
            out.push_str(&format!(
                "... and {} more local skills searchable via `Skill(query=...)` or `ToolSearch`.\n",
                self.skills.len() - shown
            ));
        }
        out
    }
}

fn walk_up_to_repo_root(start: &Path) -> Vec<PathBuf> {
    let home = dirs::home_dir().map(|h| dunce::canonicalize(&h).unwrap_or(h));
    let mut chain = Vec::new();
    let mut cur = Some(dunce::canonicalize(start).unwrap_or_else(|_| start.to_path_buf()));
    while let Some(dir) = cur {
        // Stop before $HOME so workspace discovery never leaks global home skills
        // (unless the workspace itself IS $HOME).
        if !chain.is_empty() && home.as_deref() == Some(dir.as_path()) {
            break;
        }
        let is_git = dir.join(".git").exists();
        chain.push(dir.clone());
        if is_git {
            break;
        }
        cur = dir.parent().map(|p| p.to_path_buf());
        if chain.len() >= 8 {
            break;
        }
    }
    chain
}

fn collect_skill_files(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<PathBuf>) {
    if depth > max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || name_str == "node_modules" || name_str == "target" {
            continue;
        }
        if path.is_file() && name_str.eq_ignore_ascii_case("SKILL.md") {
            out.push(path);
        } else if path.is_dir() {
            collect_skill_files(&path, depth + 1, max_depth, out);
        }
    }
}

fn parse_skill_file(file: &Path, root: &Path, source: &str) -> Result<LocalSkill> {
    let raw = std::fs::read_to_string(file)?;
    let fm = parse_frontmatter(&raw);
    let skill_dir = file.parent().unwrap_or(root).to_path_buf();

    let fallback_name = skill_dir
        .strip_prefix(root)
        .ok()
        .map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join(":")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            skill_dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "unnamed-skill".to_string())
        });

    let name = fm.get("name").cloned().unwrap_or(fallback_name);
    let description = fm.get("description").cloned().unwrap_or_else(|| {
        strip_frontmatter(&raw)
            .lines()
            .find(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
            .unwrap_or("Local skill package")
            .trim()
            .to_string()
    });

    let allowed_tools = fm
        .get("allowed-tools")
        .map(|s| {
            s.split([',', ' '])
                .map(|t| t.trim().trim_matches(['[', ']', '"', '\'']).to_string())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let argument_hint = fm.get("argument-hint").cloned();

    let references = list_subdir_files(&skill_dir.join("references"), &skill_dir);
    let scripts = list_subdir_files(&skill_dir.join("scripts"), &skill_dir);

    Ok(LocalSkill {
        name,
        description,
        source: source.to_string(),
        path: file.to_path_buf(),
        skill_dir,
        allowed_tools,
        argument_hint,
        references,
        scripts,
    })
}

fn list_subdir_files(sub: &Path, base: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if !sub.is_dir() {
        return out;
    }
    if let Ok(rd) = std::fs::read_dir(sub) {
        for e in rd.flatten().take(20) {
            let p = e.path();
            if p.is_file()
                && let Ok(rel) = p.strip_prefix(base)
            {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

/// Lightweight YAML frontmatter parser supporting single-line values and folded `>-`/`|` blocks.
fn parse_frontmatter(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    else {
        return map;
    };
    let end_idx = rest
        .find("\n---")
        .or_else(|| rest.find("\r\n---"))
        .unwrap_or(0);
    if end_idx == 0 {
        return map;
    }
    let block = &rest[..end_idx];

    let mut current_key: Option<String> = None;
    let mut current_val = String::new();

    for line in block.lines() {
        if let Some(ref key) = current_key
            && (line.starts_with(' ') || line.starts_with('\t'))
        {
            let piece = line.trim();
            if !piece.is_empty() {
                if !current_val.is_empty() {
                    current_val.push(' ');
                }
                current_val.push_str(piece.trim_start_matches("- "));
            }
            let _ = key;
            continue;
        }
        if let Some(key) = current_key.take() {
            let cleaned = current_val.trim().trim_matches(['"', '\'']).to_string();
            if !cleaned.is_empty() {
                map.insert(key, cleaned);
            }
            current_val.clear();
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim();
            if matches!(val, ">" | ">-" | "|" | "|-" | "") {
                current_key = Some(key);
                current_val.clear();
            } else {
                map.insert(key, val.trim_matches(['"', '\'']).to_string());
            }
        }
    }
    if let Some(key) = current_key {
        let cleaned = current_val.trim().trim_matches(['"', '\'']).to_string();
        if !cleaned.is_empty() {
            map.insert(key, cleaned);
        }
    }
    map
}

fn strip_frontmatter(raw: &str) -> &str {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    else {
        return trimmed;
    };
    if let Some(idx) = rest.find("\n---") {
        let after = &rest[idx + 4..];
        after.trim_start_matches(['\r', '\n'])
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_folded_frontmatter_and_expands_args() {
        let tmp = tempfile::tempdir().unwrap();
        let sdir = tmp.path().join(".agents/skills/demo-skill");
        std::fs::create_dir_all(sdir.join("references")).unwrap();
        std::fs::write(sdir.join("references/guide.md"), "Ref content").unwrap();
        std::fs::write(
            sdir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: >-\n  Run deterministic\n  code checks.\n---\n\n# Demo\nArg: $ARGUMENTS\nDir: ${SKILL_DIR}\n",
        )
        .unwrap();

        let cfg = SkillsConfig {
            auto_discover_global: false,
            auto_discover_project: true,
            extra_dirs: vec![],
            instruction_char_budget: 2000,
        };
        let global = SkillRegistry::discover_global(&cfg);
        assert_eq!(global.all().len(), 0);
        let reg = global.with_project_cwd(tmp.path(), &cfg);
        assert_eq!(reg.all().len(), 1);
        let rendered = reg.render_skill("demo-skill", Some("--fast")).unwrap();
        assert!(rendered.contains("Arg: --fast"));
        assert!(rendered.contains("references/guide.md"));
    }
}
