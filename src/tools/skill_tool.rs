use crate::state::AppState;
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

const MAX_BATCH_SKILLS: usize = 6;

#[derive(Debug, Deserialize)]
struct SkillArgs {
    skill: Option<String>,
    /// Optional batch of up to 6 skill names to load in a single tool call.
    #[serde(default)]
    skills: Vec<String>,
    query: Option<String>,
    args: Option<String>,
}

pub async fn execute(state: Arc<AppState>, session_id: &str, raw_args: Value) -> Result<String> {
    let args: SkillArgs = serde_json::from_value(raw_args).context("invalid Skill arguments")?;
    let registry = state.skills_for_session(session_id);

    if !args.skills.is_empty() {
        let mut sections = Vec::new();
        for name in args.skills.iter().take(MAX_BATCH_SKILLS) {
            match registry.render_skill(name, args.args.as_deref()) {
                Ok(rendered) => sections.push(rendered),
                Err(err) => sections.push(format!("# Skill Error: {name}\n{err:#}")),
            }
        }
        let combined = sections.join("\n\n========================================\n\n");
        return Ok(state
            .spillovers
            .compact_or_spill("Skill:batch", "batch skills", &combined, 42_000));
    }

    if let Some(ref q) = args.query
        && !q.trim().is_empty()
    {
        let hits = registry.search(q, 15);
        if hits.is_empty() {
            return Ok(format!(
                "No local skills matched '{q}'. Total local skills installed: {}.",
                registry.all().len()
            ));
        }
        let mut out = format!("Local skills matching '{q}' ({} shown):\n", hits.len());
        for s in hits {
            out.push_str(&format!(
                "- **{}** [{}]: {}\n",
                s.name,
                s.source,
                s.description.chars().take(180).collect::<String>()
            ));
        }
        out.push_str("\nCall `Skill(skill=\"<name>\")` or `Skill(skills=[\"...\"])` to load full SKILL.md instructions.");
        return Ok(out);
    }

    let skill_name = args.skill.as_deref().unwrap_or("list").trim();
    if skill_name.is_empty() || skill_name.eq_ignore_ascii_case("list") {
        let all = registry.all();
        if all.is_empty() {
            return Ok(
                "No local skills found. Place SKILL.md folders in `.agents/skills/`, `~/.agents/skills/`, `~/.gemini/config/skills/`, or `~/.claude/skills/`."
                    .into(),
            );
        }
        let mut out = format!(
            "Discovered {} local skills (showing first 40; pass `query` to search all):\n",
            all.len()
        );
        for s in all.iter().take(40) {
            out.push_str(&format!(
                "- **{}** [{}]: {}\n",
                s.name,
                s.source,
                s.description.chars().take(140).collect::<String>()
            ));
        }
        return Ok(out);
    }

    let rendered = registry.render_skill(skill_name, args.args.as_deref())?;
    Ok(state
        .spillovers
        .compact_or_spill("Skill", skill_name, &rendered, 36_000))
}
