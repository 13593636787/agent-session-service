//! Cross-tier cleanup is separate from relevance. Delete only older, wholly
//! superseded facts after an independent semantic review; failure preserves data.
use super::*;
use std::collections::BTreeSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    conflicts: Vec<Pair>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    outdated_id: String,
    active_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verified {
    accepted_ids: Vec<String>,
}
fn index(id: &str, prefix: char, len: usize) -> Result<usize> {
    id.strip_prefix(prefix)
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|i| *i < len && id == format!("{prefix}{i}"))
        .ok_or(Error::ModelOutput)
}
pub async fn maintain(
    model: &dyn Model,
    memory: &mut MemorySnapshot,
    deadline: Instant,
) -> Result<BTreeSet<String>> {
    let hot = memory
        .entries
        .iter()
        .filter(|m| m.tier == MemoryTier::Active && m.superseded_by.is_none())
        .cloned()
        .collect::<Vec<_>>();
    if hot.is_empty() {
        return Ok(BTreeSet::new());
    }
    // Explicit correction provenance has already passed admission. Only remove
    // cold ancestors whose successor chain terminates at a current hot fact.
    let mut removed = BTreeSet::new();
    let mut blocked = BTreeSet::new();
    for cold in memory
        .entries
        .iter()
        .filter(|m| m.tier == MemoryTier::Outdated)
    {
        let mut next = cold.superseded_by.as_ref();
        let mut visited = BTreeSet::new();
        while let Some(id) = next {
            if !visited.insert(id) {
                break;
            }
            if hot.iter().any(|m| &m.id == id) {
                removed.insert(cold.id.clone());
                break;
            }
            next = memory
                .entries
                .iter()
                .find(|m| &m.id == id)
                .and_then(|m| m.superseded_by.as_ref());
        }
    }
    let cold = memory
        .entries
        .iter()
        .filter(|m| m.tier == MemoryTier::Outdated && m.superseded_by.is_none())
        .cloned()
        .collect::<Vec<_>>();
    let p = policy()?;
    let mut offset = 0;
    while offset < cold.len() {
        let mut bytes = 0;
        let batch = cold
            .iter()
            .skip(offset)
            .take(p.candidate_items)
            .take_while(|m| {
                let include = bytes == 0 || bytes + m.text.len() < p.candidate_bytes;
                if include {
                    bytes += m.text.len() + 1;
                }
                include
            })
            .collect::<Vec<_>>();
        offset += batch.len();
        let outcome = review_batch(model, &hot, &batch, deadline).await;
        match outcome {
            Ok((ids, suspects)) => {
                removed.extend(ids);
                blocked.extend(suspects);
            }
            Err(e) => {
                tracing::warn!(stage="cold_conflicts",status="preserved_facts",code=%e);
                blocked.extend(cold.iter().map(|m| m.id.clone()));
                break;
            }
        }
    }
    memory.entries.retain(|m| !removed.contains(&m.id));
    Ok(blocked)
}
async fn review_batch(
    model: &dyn Model,
    hot: &[MemoryEntry],
    cold: &[&MemoryEntry],
    deadline: Instant,
) -> Result<(Vec<String>, Vec<String>)> {
    let rules = crate::private_policy::rules()?;
    let policy = crate::shared::Policy::defaults()?;
    let supported = |old: &MemoryEntry, new: &MemoryEntry| {
        policy.explicitly_corrects(&new.evidence, &[new.evidence.as_str()])
            || (rules
                .fact_key(&old.text)
                .zip(rules.fact_key(&new.text))
                .is_some_and(|(a, b)| a == b)
                && rules.whole_field_replaced(&old.text, &new.text))
    };
    if !cold
        .iter()
        .any(|old| hot.iter().any(|new| supported(old, new)))
    {
        return Ok((vec![], vec![]));
    }
    let input = json!({"active":hot.iter().enumerate().map(|(i,m)|json!({"id":format!("a{i}"),"text":m.text})).collect::<Vec<_>>(),"outdated":candidates(cold)});
    let review: Review =
        serde_json::from_value(call(model, "cold_conflicts", input, deadline).await?)?;
    if review.conflicts.len() > cold.len() {
        return Err(Error::ModelOutput);
    }
    let mut suspects = Vec::new();
    let mut pairs = Vec::new();
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    for pair in review.conflicts {
        let c = index(&pair.outdated_id, 'c', cold.len())?;
        let a = index(&pair.active_id, 'a', hot.len())?;
        if !seen.insert(c) {
            return Err(Error::ModelOutput);
        }
        if !supported(cold[c], &hot[a]) {
            continue;
        }
        suspects.push(cold[c].id.clone());
        if crate::private_policy::rules()?.has_uncovered_clause(&cold[c].text, &hot[a].text) {
            continue;
        }
        if hot[a].updated_at_ms < cold[c].updated_at_ms || !hot[a].user_asserted {
            continue;
        }
        pairs.push(
            json!({"id":format!("p{}",ids.len()),"outdated":cold[c].text,"active":hot[a].text}),
        );
        ids.push(cold[c].id.clone());
    }
    if ids.is_empty() {
        return Ok((ids, suspects));
    }
    let verified: Verified = serde_json::from_value(
        call(
            model,
            "cold_conflict_verify",
            json!({"pairs":pairs}),
            deadline,
        )
        .await?,
    )?;
    let mut accepted = BTreeSet::new();
    for id in verified.accepted_ids {
        let i = index(&id, 'p', ids.len())?;
        if !accepted.insert(i) {
            return Err(Error::ModelOutput);
        }
    }
    Ok((
        accepted.into_iter().map(|i| ids[i].clone()).collect(),
        suspects,
    ))
}
