//! Dream selects source-bound facts; code owns candidate text, tier transitions,
//! provenance, capacity and atomic commit. Model output cannot invent facts.
use super::*;
use std::collections::BTreeSet;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    promote_ids: Vec<String>,
    remove_ids: Vec<String>,
    demote_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verified {
    accepted_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stability {
    classifications: Vec<Classification>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Classification {
    id: String,
    subject: Subject,
    persistence: Persistence,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Subject {
    Owner,
    Other,
    Unknown,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Persistence {
    Intrinsic,
    ExplicitLongTerm,
    Temporary,
    Unknown,
}
struct Candidate {
    source: MemoryEntry,
    text: String,
}
fn index(id: &str, prefix: char, len: usize) -> Result<usize> {
    id.strip_prefix(prefix)
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|i| *i < len && id == format!("{prefix}{i}"))
        .ok_or(Error::ModelOutput)
}
fn excerpt(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
pub async fn maintain(
    model: &dyn Model,
    state: &JobSnapshot,
    memory: &mut MemorySnapshot,
    deadline: Instant,
) -> Result<()> {
    let profiles = memory
        .entries
        .iter()
        .filter(|m| m.superseded_by.is_none() && m.tier == MemoryTier::Profile)
        .cloned()
        .collect::<Vec<_>>();
    let all = memory
        .entries
        .iter()
        .filter(|m| {
            m.tier == MemoryTier::Active
                && m.user_asserted
                && !m.evidence.is_empty()
                && m.superseded_by.is_none()
        })
        .flat_map(|m| {
            // Only complete source clauses are candidates. No inferred subjects or
            // profile category lexicon; unsplittable mixed facts stay active.
            m.text
                .split(['。', '；', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|text| Candidate {
                    source: m.clone(),
                    text: text.into(),
                })
        })
        .collect::<Vec<_>>();
    let start = if all.is_empty() {
        0
    } else {
        memory.revision as usize % all.len()
    };
    let candidates = all
        .iter()
        .cycle()
        .skip(start)
        .take(all.len().min(32))
        .collect::<Vec<_>>();
    if profiles.is_empty() && candidates.is_empty() {
        return Ok(());
    }
    // Classify independently before seeing the maintenance proposal. This
    // prevents a review from treating a previous selection as evidence.
    let eligible = if candidates.is_empty() {
        BTreeSet::new()
    } else {
        let classification:Stability=serde_json::from_value(call(model,"profile_stability",json!({"candidates":candidates.iter().enumerate().map(|(i,c)|json!({"id":format!("c{i}"),"text":c.text,"evidence":excerpt(&c.source.evidence,1024)})).collect::<Vec<_>>()}),deadline).await?)?;
        let mut indices = BTreeSet::new();
        if classification.classifications.len() != candidates.len() {
            return Err(Error::ModelOutput);
        }
        let mut seen = BTreeSet::new();
        for item in classification.classifications {
            let i = index(&item.id, 'c', candidates.len())?;
            if !seen.insert(i) {
                return Err(Error::ModelOutput);
            }
            if item.subject == Subject::Owner
                && matches!(
                    item.persistence,
                    Persistence::Intrinsic | Persistence::ExplicitLongTerm
                )
            {
                indices.insert(i);
            }
        }
        indices
    };
    if profiles.is_empty() && eligible.is_empty() {
        return Ok(());
    }
    let current_users = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User)
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    // All current turn input is bounded by the message/turn contract. Prior
    // context is deliberately excluded from permission to remove a profile.
    let mut input = json!({"profile":profiles.iter().enumerate().map(|(i,m)|json!({"id":format!("p{i}"),"text":m.text,"evidence":excerpt(&m.evidence,512)})).collect::<Vec<_>>(),"active_candidates":candidates.iter().enumerate().map(|(i,c)|json!({"id":format!("c{i}"),"text":c.text,"source_evidence":excerpt(&c.source.evidence,1024)})).collect::<Vec<_>>(),"current_user_messages":current_users,"max_profile_items":PROFILE_ITEMS});
    input["eligible_promote_ids"] =
        json!(eligible.iter().map(|i| format!("c{i}")).collect::<Vec<_>>());
    let mut last = Error::ModelOutput;
    for attempt in 0..=policy()?.profile_correction_retries {
        let output = call(model, "profile_maintain", input.clone(), deadline).await?;
        let result = async {
            let proposal: Proposal = serde_json::from_value(output.clone())?;
            apply(
                model,
                memory,
                ProfileInput {
                    profiles: &profiles,
                    candidates: &candidates,
                    input: &input,
                },
                proposal,
                deadline,
            )
            .await
        }
        .await;
        match result {
            Ok(()) => return Ok(()),
            Err(error @ (Error::Deadline | Error::Model | Error::Capacity)) => return Err(error),
            Err(error) => {
                if attempt == 0 {
                    input["first_rejection"] = json!({"error":error.to_string(),"original_output":output,"instruction":"原提案尚未提交。只选择合法ID；短期或不确定的事实留active，既有画像默认保留，明确当前改变才移除。重新核对独立审核未通过的提案。"});
                }
                last = error;
            }
        }
    }
    Err(last)
}
struct ProfileInput<'a> {
    profiles: &'a [MemoryEntry],
    candidates: &'a [&'a Candidate],
    input: &'a Value,
}
async fn apply(
    model: &dyn Model,
    memory: &mut MemorySnapshot,
    context: ProfileInput<'_>,
    proposal: Proposal,
    deadline: Instant,
) -> Result<()> {
    let ProfileInput {
        profiles,
        candidates,
        input,
    } = context;
    let select = |ids: &[String], prefix, len| -> Result<BTreeSet<usize>> {
        if ids.len() > PROFILE_ITEMS {
            return Err(Error::ModelOutput);
        }
        let mut result = BTreeSet::new();
        for id in ids {
            if !result.insert(index(id, prefix, len)?) {
                return Err(Error::ModelOutput);
            }
        }
        Ok(result)
    };
    let promotes = select(&proposal.promote_ids, 'c', candidates.len())?;
    if promotes.iter().any(|i| {
        !input["eligible_promote_ids"].as_array().is_some_and(|ids| {
            ids.iter()
                .any(|v| v.as_str() == Some(format!("c{i}").as_str()))
        })
    }) {
        return Err(Error::Invalid("profile_candidate_not_stable"));
    }
    let removes = select(&proposal.remove_ids, 'p', profiles.len())?;
    let demotes = select(&proposal.demote_ids, 'p', profiles.len())?;
    if !removes.is_disjoint(&demotes)
        || profiles.len() - removes.len() - demotes.len() + promotes.len() > PROFILE_ITEMS
    {
        return Err(Error::Invalid("profile_capacity_or_overlapping_actions"));
    }
    if !removes.is_empty()
        && input["current_user_messages"]
            .as_array()
            .is_none_or(|v| v.is_empty())
    {
        return Err(Error::Invalid(
            "profile_removal_requires_current_user_message",
        ));
    }
    let mut checks = Vec::new();
    for i in &promotes {
        let c = candidates[*i];
        checks.push(json!({"id":format!("add{i}"),"operation":"promote","candidate_text":c.text,"source_evidence":excerpt(&c.source.evidence,2048)}));
    }
    for i in &removes {
        checks.push(
            json!({"id":format!("remove{i}"),"operation":"remove","previous":profiles[*i].text}),
        );
    }
    for i in &demotes {
        checks.push(
            json!({"id":format!("demote{i}"),"operation":"demote","previous":profiles[*i].text}),
        );
    }
    if checks.is_empty() {
        return Ok(());
    }
    let expected = checks
        .iter()
        .filter_map(|v| v["id"].as_str())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    let reviewed:Verified=serde_json::from_value(call(model,"profile_verify",json!({"current_user_messages":input["current_user_messages"],"profile":input["profile"],"proposal":proposal,"changes":checks}),deadline).await?)?;
    let accepted = reviewed
        .accepted_ids
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    if accepted.len() != reviewed.accepted_ids.len() || !accepted.is_subset(&expected) {
        return Err(Error::ModelOutput);
    }
    if accepted != expected {
        // A valid semantic veto is a successful decision to preserve facts,
        // not a failed inference. Do not poison the maintenance queue or keep
        // asking the model until it approves. Coupled proposals stay atomic.
        tracing::info!(
            stage = "profile_review",
            status = "vetoed_preserved",
            proposed = expected.len(),
            accepted = accepted.len()
        );
        return Ok(());
    }
    let mut proposed = memory.clone();
    for i in removes {
        crate::lifecycle::forget_private_component(
            &mut proposed.entries,
            std::slice::from_ref(&profiles[i].id),
        );
    }
    for i in demotes {
        if let Some(m) = proposed.entries.iter_mut().find(|m| m.id == profiles[i].id) {
            m.tier = MemoryTier::Active;
        }
    }
    for i in promotes {
        let c = candidates[i];
        if proposed
            .entries
            .iter()
            .any(|m| m.tier == MemoryTier::Profile && m.text == c.text)
        {
            continue;
        }
        let mut entry = c.source.clone();
        entry.id = crate::lifecycle::stable_id(&["profile", &c.source.id, &c.text]);
        entry.text = c.text.clone();
        entry.tier = MemoryTier::Profile;
        // Candidate text is immutable, including all qualifiers. Remove only the
        // selected complete clause; unrelated clauses remain active.
        if let Some(source) = proposed.entries.iter_mut().find(|m| m.id == c.source.id) {
            source.evidence = source.evidence.replace(&c.text, "");
            source.text = source
                .text
                .split(['。', '；', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != c.text)
                .collect::<Vec<_>>()
                .join("；");
        }
        if proposed
            .entries
            .iter()
            .any(|m| m.id == c.source.id && m.text.is_empty())
        {
            proposed.entries.retain(|m| m.id != c.source.id);
            for old in &mut proposed.entries {
                if old.superseded_by.as_ref() == Some(&c.source.id) {
                    old.superseded_by = Some(entry.id.clone());
                }
            }
        }
        proposed.entries.push(entry);
    }
    if memory_bytes(&proposed.entries, MemoryTier::Profile) > WINDOW_BYTES {
        return Err(Error::ModelOutput);
    }
    *memory = proposed;
    Ok(())
}
