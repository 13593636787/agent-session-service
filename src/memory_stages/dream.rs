//! Incremental review of stored memories, independent of current extraction.
use super::*;
use std::collections::BTreeSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    merges: Vec<super::merge::Merge>,
    #[serde(default)]
    conflicts: Vec<Conflict>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Conflict {
    old_id: String,
    current_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accepted {
    accepted_ids: Vec<String>,
}
fn index(id: &str, len: usize) -> Result<usize> {
    id.strip_prefix('c')
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|i| *i < len && id == format!("c{i}"))
        .ok_or(Error::ModelOutput)
}
pub async fn maintain(
    model: &dyn Model,
    state: &JobSnapshot,
    memory: &mut MemorySnapshot,
    deadline: Instant,
) -> Result<()> {
    let entries = memory
        .entries
        .iter()
        .filter(|m| m.superseded_by.is_none() && m.tier != MemoryTier::Profile)
        .cloned()
        .collect::<Vec<_>>();
    if entries.len() < 2 {
        return Ok(());
    }
    let context = bounded_context(state)?;
    let mut anchors = crate::retrieval::rank(&context, &entries, false, now_ms(), 1);
    // Revision rotates the global review independently of current topic, so
    // quiet retained topics are eventually reviewed without unbounded passes.
    let rotating = &entries[(state.private.revision as usize) % entries.len()];
    if !anchors.iter().any(|m| m.id == rotating.id) {
        anchors.push(rotating.clone());
    }
    let mut seen = BTreeSet::new();
    for anchor in anchors {
        let peers = shortlist(&anchor.text, entries.iter().filter(|m| m.id != anchor.id))?;
        let mut group = vec![anchor.clone()];
        let mut bytes = anchor.text.len() + 1;
        for peer in peers {
            if group.len() >= policy()?.candidate_items {
                break;
            }
            if bytes + peer.text.len() < policy()?.candidate_bytes {
                bytes += peer.text.len() + 1;
                group.push(peer.clone());
            }
        }
        if group.len() < 2 {
            continue;
        }
        let mut key = group.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        key.sort();
        if !seen.insert(key) {
            continue;
        }
        let input = json!({"memories":group.iter().enumerate().map(|(i,m)|json!({"id":format!("c{i}"),"text":m.text,"tier":m.tier,"updated_at_ms":m.updated_at_ms})).collect::<Vec<_>>()});
        let result = async {
            let review: Review =
                serde_json::from_value(call(model, "dream_consolidate", input, deadline).await?)?;
            apply(model, memory, &group, review, deadline).await
        }
        .await;
        if let Err(e) = result {
            tracing::warn!(stage="dream_consolidate",status="preserved_facts",code=%e);
        }
    }
    Ok(())
}
async fn apply(
    model: &dyn Model,
    memory: &mut MemorySnapshot,
    group: &[MemoryEntry],
    mut review: Review,
    deadline: Instant,
) -> Result<()> {
    if review.conflicts.len() > group.len() || review.merges.len() > 8 {
        return Err(Error::ModelOutput);
    }
    let rules = crate::private_policy::rules()?;
    let policy = crate::shared::Policy::defaults()?;
    let mut pairs = Vec::new();
    let mut removed = Vec::new();
    let mut used = BTreeSet::new();
    for c in review.conflicts {
        let old = &group[index(&c.old_id, group.len())?];
        let current = &group[index(&c.current_id, group.len())?];
        if old.id == current.id || !used.insert(old.id.clone()) {
            return Err(Error::ModelOutput);
        }
        if !current.user_asserted
            || current.updated_at_ms < old.updated_at_ms
            || !(policy.explicitly_corrects(&current.evidence, &[&current.evidence])
                || (rules.fact_key(&old.text) == rules.fact_key(&current.text)
                    && rules.fact_key(&old.text).is_some()))
            || rules.has_uncovered_clause(&old.text, &current.text)
        {
            continue;
        }
        pairs.push(
            json!({"id":format!("p{}",removed.len()),"outdated":old.text,"active":current.text}),
        );
        removed.push((old.id.clone(), current.id.clone()));
    }
    let mut proposed = memory.clone();
    if !pairs.is_empty() {
        let accepted: Accepted = serde_json::from_value(
            call(
                model,
                "cold_conflict_verify",
                json!({"pairs":pairs}),
                deadline,
            )
            .await?,
        )?;
        let mut indices = BTreeSet::new();
        for id in accepted.accepted_ids {
            let i = id
                .strip_prefix('p')
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|i| *i < removed.len() && id == format!("p{i}"))
                .ok_or(Error::ModelOutput)?;
            if !indices.insert(i) {
                return Err(Error::ModelOutput);
            }
        }
        for i in indices {
            let (old, current) = &removed[i];
            if proposed
                .entries
                .iter()
                .any(|m| &m.id == current && m.superseded_by.is_none())
            {
                proposed.entries.retain(|m| &m.id != old);
            }
        }
    }
    for merge in &mut review.merges {
        for id in &mut merge.source_ids {
            *id = group[index(id, group.len())?].id.clone();
        }
    }
    super::merge::apply(model, &mut proposed, review.merges, deadline).await?;
    *memory = proposed;
    Ok(())
}
