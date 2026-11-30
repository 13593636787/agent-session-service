//! Cross-tier semantic compaction. Independent support review precedes mutation.
use super::*;
use serde::Deserialize;
use std::collections::BTreeSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Merge {
    pub source_ids: Vec<String>,
    pub text: String,
}
pub async fn apply(
    model: &dyn Model,
    memory: &mut MemorySnapshot,
    groups: Vec<Merge>,
    deadline: Instant,
) -> Result<()> {
    if groups.len() > 8 {
        return Err(Error::ModelOutput);
    }
    let mut used = BTreeSet::new();
    let mut proposed = Vec::new();
    let mut pairs = Vec::new();
    for g in groups {
        if g.source_ids.len() < 2
            || g.source_ids.len() > 8
            || g.source_ids.iter().any(|i| !used.insert(i.clone()))
        {
            return Err(Error::ModelOutput);
        }
        let sources = memory
            .entries
            .iter()
            .filter(|m| g.source_ids.contains(&m.id))
            .collect::<Vec<_>>();
        if sources.len() != g.source_ids.len()
            || sources
                .iter()
                .any(|m| m.tier == MemoryTier::Profile || m.superseded_by.is_some())
            || g.text.trim().is_empty()
            || g.text.contains('\0')
            || g.text.len() + 1 > ACTIVE_MEMORY_BYTES
        {
            return Err(Error::ModelOutput);
        }
        let source_bytes = sources.iter().map(|m| m.text.len() + 1).sum::<usize>();
        if g.text.len() + 1 >= source_bytes {
            continue;
        }
        let numbers = |text: &str| {
            text.split(|c: char| !c.is_numeric())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
        };
        if numbers(&g.text) != sources.iter().flat_map(|m| numbers(&m.text)).collect() {
            return Err(Error::ModelOutput);
        }
        let mut item = (*sources[0]).clone();
        let mut ids = g.source_ids.clone();
        ids.sort();
        item.id = crate::lifecycle::stable_id(&[&ids.join(":"), &g.text]);
        item.text = g.text;
        item.tier = if sources.iter().any(|m| m.tier == MemoryTier::Active) {
            MemoryTier::Active
        } else {
            MemoryTier::Outdated
        };
        item.evidence = sources
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        item.created_at_ms = sources
            .iter()
            .map(|m| m.created_at_ms)
            .min()
            .ok_or(Error::ModelOutput)?;
        item.updated_at_ms = sources
            .iter()
            .map(|m| m.updated_at_ms)
            .max()
            .ok_or(Error::ModelOutput)?;
        item.last_accessed_at_ms = sources
            .iter()
            .map(|m| m.last_accessed_at_ms)
            .max()
            .ok_or(Error::ModelOutput)?;
        item.usage.access_count = sources
            .iter()
            .map(|m| m.usage.access_count)
            .max()
            .unwrap_or(1);
        item.usage.recall_count = sources
            .iter()
            .map(|m| m.usage.recall_count)
            .max()
            .unwrap_or(0);
        item.usage.last_recalled_at_ms = sources
            .iter()
            .filter_map(|m| m.usage.last_recalled_at_ms)
            .max();
        item.usage.last_context_hit_at_ms = sources
            .iter()
            .filter_map(|m| m.usage.last_context_hit_at_ms)
            .max();
        pairs.push(json!({"id":format!("s{}",proposed.len()),"sources":sources.iter().map(|m|m.text.as_str()).collect::<Vec<_>>(),"summary":item.text}));
        proposed.push((ids, item));
    }
    if proposed.is_empty() {
        return Ok(());
    }
    super::verify::check(model, pairs, true, vec![], deadline).await?;
    for (sources, combined) in proposed {
        for m in &mut memory.entries {
            if sources.contains(&m.id) {
                m.tier = MemoryTier::Outdated;
                m.superseded_by = Some(combined.id.clone());
                m.usage.cold_since_ms.get_or_insert(now_ms());
            }
        }
        memory.entries.push(combined);
    }
    Ok(())
}
