use super::*;
use serde_json::json;
use std::collections::HashSet;

pub(super) fn queue(
    c: &Connection,
    s: &Scope,
    turn_id: &str,
    kind: &str,
    message_seq: i64,
    public_writer: bool,
) -> Result<()> {
    if kind == "memory" {
        let (first_seq, latest_ext_seq): (i64, i64) = c.query_row(
            "SELECT coalesce(min(seq),0), coalesce(max(CASE WHEN role IN ('user','assistant') THEN seq ELSE 0 END),0)
             FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, turn_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if (first_seq > 0 && first_seq <= memory_barrier(c, s, public_writer)?)
            || latest_ext_seq <= private_barrier(c, s)?
        {
            return Ok(());
        }
    }
    let exists:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind=?6 AND message_seq=?7 AND state IN ('pending','running','dead'))",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind,message_seq],|r|r.get(0))?;
    if exists {
        return Ok(());
    }
    if !super::scheduling::admit(c, s, turn_id, kind, message_seq)? {
        return Ok(());
    }
    let epoch = generation(c, s)?;
    let now = now_ms();
    c.execute("INSERT INTO jobs(owner_id,home_id,thread_id,agent_id,turn_id,kind,generation,created_at_ms,updated_at_ms,message_seq) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind,epoch,now,message_seq])?;
    Ok(())
}
pub(super) fn enqueue(
    c: &mut Connection,
    s: &Scope,
    id: &str,
    public_writer: bool,
) -> Result<Value> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    let state = tx
        .query_row(
            "SELECT last_seq,memory_done,completed_at_ms,memory_done_seq FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    if state.2.is_none() {
        return Err(Error::Conflict("turn_incomplete"));
    }
    let first_seq: i64 = tx.query_row(
        "SELECT coalesce(min(seq),0) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id, id],
        |r| r.get(0),
    )?;
    if first_seq <= memory_barrier(&tx, s, public_writer)? {
        return Err(Error::Conflict("memory_extraction_revoked"));
    }
    let _has_user: i64 = tx
        .query_row(
            "SELECT max(+seq) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND +role='user'",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, id],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .ok_or(Error::Conflict("turn_missing_user"))?;
    let target_seq: i64 = {
        let mut stmt = tx.prepare(
            "SELECT seq, role, content FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(
                params![s.owner_id, s.home_id, s.thread_id, s.agent_id, id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .filter_map(|(seq, role, content)| {
                if role == "user"
                    || (role == "assistant"
                        && !crate::extraction::private::is_boilerplate_assistant(&content))
                {
                    Some(seq)
                } else {
                    None
                }
            })
            .max()
            .unwrap_or(_has_user)
    };
    let managed: bool = tx.query_row(
        "SELECT manage_memory FROM private_messages WHERE seq=?1",
        [target_seq],
        |r| r.get(0),
    )?;
    if !managed {
        return Err(Error::Conflict("memory_management_disabled"));
    }
    if state.3 >= target_seq {
        return Ok(json!({"status":"complete"}));
    }
    queue(&tx, s, id, "memory", target_seq, public_writer)?;

    let state: String = tx
        .query_row(
            "SELECT state FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind='memory' AND message_seq=?6 ORDER BY id DESC LIMIT 1",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, id, target_seq],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::Capacity)?;
    tx.commit()?;
    Ok(json!({"status":state}))
}
pub(super) fn claim(
    c: &mut Connection,
    kind: Option<&str>,
    public_agent_id: &str,
    dream_enabled: bool,
    dream_min_interval_ms: i64,
    summary_enabled: bool,
) -> Result<Option<JobSnapshot>> {
    let now = now_ms();
    let job = {
        let tx = c.transaction()?;
        super::scheduling::expire(&tx, now)?;
        if dream_enabled && matches!(kind, None | Some("memory") | Some("dream")) {
            enqueue_due_dreams(&tx, dream_min_interval_ms, now)?;
        }
        let mut selected =
            super::scheduling::select(&tx, kind, public_agent_id, dream_enabled, summary_enabled, now)?;
        let Some(mut job) = selected.take() else {
            tx.commit()?;
            return Ok(None);
        };
        job.attempts += 1;
        tx.execute(
            "UPDATE jobs SET state='running',attempts=?1,lease_until_ms=?2,updated_at_ms=?3 WHERE id=?4",
            params![job.attempts, now + JOB_LEASE_MS, now, job.id],
        )?;
        tx.commit()?;
        job
    };
    let snapshot_result: Result<JobSnapshot> = (|| {
        let tx = c.transaction()?;
        let public_writer = job.scope.agent_id == public_agent_id;
        let barrier = if job.kind == "memory" {
            memory_barrier(&tx, &job.scope, public_writer)?
        } else {
            0
        };
        let turn = event_turn(&tx, &job)?;
        let turn_memory_done_seq: i64 = tx
            .query_row(
                "SELECT coalesce(memory_done_seq, 0) FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
                params![job.scope.owner_id, job.scope.home_id, job.scope.thread_id, job.scope.agent_id, job.turn_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let before_seq = turn.messages.first().map_or(job.message_seq, |m| m.seq);
        let recent_turns: Vec<Turn> = queries::recent_before(&tx, &job.scope, false, 4, before_seq)?
            .into_iter()
            .filter(|turn| {
                turn.turn_id != job.turn_id
                    && turn.messages.first().is_some_and(|m| m.seq > barrier)
                    && turn
                        .messages
                        .last()
                        .is_some_and(|m| m.seq < before_seq)
            })
            .collect();
        let summary = if barrier > 0 {
            Summary::default()
        } else {
            queries::summary(&tx, &job.scope)?
        };
        let load_shared = job.kind == "memory";
        let load_private = job.kind == "memory" || job.kind == "dream";
        let dream_page = super::dream::page(&tx, &job, public_agent_id)?;
        let private = if load_private {
            let today_ymd = date_string_from_ms(now);
            if job.kind == "dream" {
                let d_texts: Vec<&str> = dream_page
                    .messages
                    .iter()
                    .filter(|m| m.role == Role::User)
                    .map(|m| m.content.as_str())
                    .collect();
                let lang = dream_page
                    .messages
                    .iter()
                    .find(|m| m.role == Role::User)
                    .and_then(|m| crate::lang::detect_text_lang(&m.content));
                queries::private_candidates_for_dream(
                    &tx,
                    &job.scope,
                    &today_ymd,
                    &d_texts,
                    dream_page.last_dream_at_ms,
                    lang,
                )?
            } else {
                let mut u_texts: Vec<&str> = turn
                    .messages
                    .iter()
                    .filter(|m| {
                        matches!(m.input.role, Role::User | Role::Assistant)
                            && (m.seq > turn_memory_done_seq || m.input.role == Role::User)
                    })
                    .map(|m| m.input.content.as_str())
                    .collect();
                let u_bytes: usize = u_texts.iter().map(|s| s.len()).sum();
                if u_bytes <= 64 {
                    for rt in recent_turns.iter().rev().take(2) {
                        for rm in &rt.messages {
                            if rm.input.role == Role::User && u_texts.len() < 4 {
                                u_texts.push(rm.input.content.as_str());
                            }
                        }
                    }
                }
                let lang = turn
                    .messages
                    .iter()
                    .find(|m| m.input.role == Role::User)
                    .and_then(|m| crate::lang::Lang::parse(&m.input.lang));
                queries::private_candidates_for_extract(
                    &tx,
                    &job.scope,
                    &today_ymd,
                    &u_texts,
                    lang,
                )?
            }
        } else {
            MemorySnapshot::default()
        };
        let snapshot = JobSnapshot {
            dream: dream_page,
            turn_memory_done_seq,
            turn,
            recent_turns,
            summary,
            shared: if load_shared {
                queries::shared_snapshot(&tx, &job.scope)?
            } else {
                vec![]
            },
            private,
            job: job.clone(),
        };
        tx.commit()?;
        Ok(snapshot)
    })();
    match snapshot_result {
        Ok(snapshot) => Ok(Some(snapshot)),
        Err(error) => {
            if let Ok(tx) = c.transaction() {
                let code = error.to_string();
                let _ = super::scheduling::fail(&tx, &job, &code, now_ms());
                let _ = prune(&tx);
                let _ = tx.commit();
            }
            Err(error)
        }
    }
}
fn event_turn(c: &Connection, job: &Job) -> Result<Turn> {
    let s = &job.scope;
    let message = c.query_row(
        "SELECT seq,message_id,turn_id,ordinal,role,content,lang,created_at_ms,memory_extracted
         FROM private_messages
         WHERE seq=?1 AND owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5",
        params![job.message_seq, s.owner_id, s.home_id, s.thread_id, s.agent_id],
        queries::row_message,
    )?;
    if job.kind == "memory" {
        let mut stmt = c.prepare(
            "SELECT seq,message_id,turn_id,ordinal,role,content,lang,created_at_ms,
                    CASE WHEN manage_memory=0 THEN 1 ELSE memory_extracted END
             FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND turn_id=?5
             ORDER BY ordinal ASC, seq ASC",
        )?;
        let messages = stmt
            .query_map(
                params![s.owner_id, s.home_id, s.thread_id, s.agent_id, job.turn_id],
                queries::row_message,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let messages = if messages.is_empty() {
            vec![message.clone()]
        } else {
            messages
        };
        Ok(Turn {
            turn_id: message.input.turn_id,
            completed_at_ms: message.created_at_ms,
            messages,
        })
    } else if message.input.role == Role::Assistant {
        queries::turn_by_id_upto(c, s, &job.turn_id, message.seq)
    } else if job.kind != "summary" {
        Ok(Turn {
            turn_id: message.input.turn_id.clone(),
            completed_at_ms: message.created_at_ms,
            messages: vec![message],
        })
    } else {
        Err(Error::Invalid("summary_requires_assistant_message"))
    }
}

pub(super) fn enforce_private_partition_cap_tx(
    tx: &Connection,
    owner_id: &str,
    home_id: &str,
    agent_id: &str,
    max_entries: usize,
    now: i64,
) -> Result<Vec<String>> {
    if max_entries == 0 {
        return Ok(Vec::new());
    }
    let total_count: i64 = tx.query_row(
        "SELECT count(*) FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![owner_id, home_id, agent_id],
        |r| r.get(0),
    )?;
    if (total_count.max(0) as usize) <= max_entries {
        return Ok(Vec::new());
    }
    let probe_scope = Scope {
        owner_id: owner_id.to_owned(),
        home_id: home_id.to_owned(),
        thread_id: "_".to_owned(),
        agent_id: agent_id.to_owned(),
    };
    let all_rows = queries::private_with_rowids(tx, &probe_scope)?.2;
    let before_all_ids: Vec<String> = all_rows
        .iter()
        .map(|(_, m)| m.id.clone())
        .collect();
    let mut snap = MemorySnapshot {
        entries: all_rows.into_iter().map(|(_, m)| m).collect(),
        ..Default::default()
    };
    crate::memory::enforce_limit_at(&mut snap, now, max_entries);
    let kept: HashSet<&str> = snap.entries.iter().map(|m| m.id.as_str()).collect();
    let mut evicted = Vec::new();
    for id in before_all_ids {
        if !kept.contains(id.as_str()) {
            tx.execute(
                "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
                params![owner_id, home_id, agent_id, id],
            )?;
            evicted.push(id);
        }
    }
    Ok(evicted)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish(
    c: &mut Connection,
    snapshot: &JobSnapshot,
    mut update: MaintenanceUpdate,
    public_agent_id: &str,
    dream_enabled: bool,
    dream_min_interval_ms: i64,
    summary_enabled: bool,
    summary_max_bytes: usize,
    max_private_memories: usize,
) -> Result<()> {
    let mut normalized_shared = Vec::new();
    for shared in update.shared {
        if shared.operation != crate::shared::Operation::Delete {
            if let Some(items) = shared.value.as_array() {
                for (index, item) in items.iter().enumerate() {
                    let mut expanded = shared.clone();
                    expanded.id = format!("c{index}");
                    expanded.value = item.clone();
                    normalized_shared.push(expanded);
                }
                continue;
            }
        }
        normalized_shared.push(shared);
    }
    update.shared = normalized_shared;
    for shared in &mut update.shared {
        if shared.operation == crate::shared::Operation::Delete {
            shared.value = json!({});
        } else {
            crate::shared::canonicalize_item_value(&mut shared.category, &mut shared.value)?;
        }
    }
    let public_writer = snapshot.job.scope.agent_id == public_agent_id;
    validate_update(
        snapshot,
        &update,
        public_writer,
        summary_enabled,
        summary_max_bytes,
    )?;
    let tx = c.transaction()?;
    let job = &snapshot.job;
    let s = &job.scope;
    let now = now_ms();
    let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND state='running' AND generation=?2 AND attempts=?3 AND lease_until_ms>?4 AND owner_id=?5 AND home_id=?6 AND thread_id=?7 AND agent_id=?8 AND turn_id=?9 AND kind=?10 AND message_seq=?11)",params![job.id,job.generation,job.attempts,now,s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id,job.kind,job.message_seq],|r|r.get(0))?;
    if !live || generation(&tx, s)? != job.generation {
        return Err(Error::Conflict("stale_job"));
    }
    let home_bar = home_shared_barrier(&tx, s)?;
    let user_bar = user_shared_barrier(&tx, s)?;
    let priv_bar = private_barrier(&tx, s)?;
    if job.kind == "memory" {
        update.shared.retain(|change| {
            let scope_type = scope_type_for_category(&change.category);
            let bar = if scope_type == "home" {
                home_bar
            } else {
                user_bar
            };
            job.message_seq > bar
        });
        if job.message_seq <= priv_bar {
            update.private = None;
        }
    }
    let memory_changed = !update.shared.is_empty() || update.private.is_some();
    let shared_written = !update.shared.is_empty();
    let mut revisions = std::collections::BTreeMap::<String, i64>::new();
    for change in &update.shared {
        let storage_owner = storage_owner_for_category(&s.owner_id, &change.category);
        let revision = if let Some(&rev) = revisions.get(&change.category) {
            rev
        } else {
            let rev = tx
                .query_row(
                    "SELECT revision FROM shared_category_state WHERE owner_id=?1 AND home_id=?2 AND category=?3",
                    params![storage_owner, s.home_id, change.category],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            revisions.insert(change.category.clone(), rev);
            rev
        };
        if revision != change.expected_revision {
            return Err(Error::Conflict("revision_conflict"));
        }
    }
    let shared_ts = if update.shared.is_empty() {
        now
    } else {
        super::migrate::next_shared_ts(&tx, &s.home_id, now)?
    };
    for change in &update.shared {
        let storage_owner = storage_owner_for_category(&s.owner_id, &change.category);
        let scope_type = scope_type_for_category(&change.category);
        let revision = revisions[&change.category];
        let insert_hits_tombstone = matches!(change.operation, crate::shared::Operation::Insert | crate::shared::Operation::Upsert)
            && !change.id.is_empty()
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4 AND deleted_at_ms IS NOT NULL)",
                params![storage_owner, s.home_id, change.category, change.id],
                |r| r.get::<_, bool>(0),
            )?;
        let effective_id = if change.operation != crate::shared::Operation::Delete
            && (change.id.is_empty() || insert_hits_tombstone)
        {
            let mut index = 0_u32;
            loop {
                let candidate = format!("c{index}");
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4)",
                    params![storage_owner, s.home_id, change.category, candidate],
                    |r| r.get(0),
                )?;
                if !exists {
                    break candidate;
                }
                index = index.saturating_add(1);
                if index > 10_000 {
                    return Err(Error::Capacity);
                }
            }
        } else {
            change.id.clone()
        };
        if change.operation == crate::shared::Operation::Delete {
            let category: Option<String> = tx
                .query_row(
                    "SELECT category FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4 AND deleted_at_ms IS NULL",
                    params![storage_owner, s.home_id, change.category, effective_id],
                    |r| r.get(0),
                )
                .optional()?;
            if category.as_deref() != Some(change.category.as_str()) {
                return Err(Error::Invalid("unknown_shared_memory_id"));
            }
            tx.execute(
                "UPDATE shared_memories SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1, source_agent_id=?2, source_turn_id=?3
                 WHERE owner_id=?4 AND home_id=?5 AND category=?6 AND id=?7",
                params![shared_ts, s.agent_id, job.turn_id, storage_owner, s.home_id, change.category, effective_id],
            )?;
        } else {
            let existing_row: Option<(String, String, i64, Option<i64>)> = tx
                .query_row(
                    "SELECT value_json, create_time, updated_at_ms, deleted_at_ms FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4",
                    params![storage_owner, s.home_id, change.category, effective_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if existing_row.as_ref().is_some_and(|(_, _, _, del)| del.is_some()) {
                return Err(Error::Conflict("shared_memory_tombstoned"));
            }
            let existing_value = existing_row
                .as_ref()
                .and_then(|(raw, _, _, _)| serde_json::from_str::<Value>(raw).ok());
            let mut value_to_store = change.value.clone();
            let user_texts: Vec<&str> = snapshot
                .turn
                .messages
                .iter()
                .filter(|m| m.input.role == Role::User)
                .map(|m| m.input.content.as_str())
                .collect();
            if change.category == "media_preferences" {
                if let Some((_, ref old_ct, old_ts, _)) = existing_row {
                    strip_superseded_carried_media_items(
                        &tx,
                        s,
                        &effective_id,
                        old_ct,
                        old_ts,
                        existing_value.as_ref(),
                        &mut value_to_store,
                        &user_texts,
                    )?;
                }
            }
            let is_singleton = matches!(
                change.category.as_str(),
                "volume_preference" | "locale_preference"
            );
            if is_singleton {
                tx.execute(
                    "UPDATE shared_memories
                     SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                     WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND id!=?5 AND deleted_at_ms IS NULL",
                    params![shared_ts, storage_owner, s.home_id, change.category, effective_id],
                )?;
            }
            let uid = super::migrate::next_shared_uid();
            let resolved_key = super::memory_crud::resolve_public_memory_key(
                &change.category,
                None,
                &value_to_store,
            )
            .unwrap_or_default();
            let effective_key = if !resolved_key.is_empty() {
                let conflict: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND memory_key=?4 AND id!=?5 AND deleted_at_ms IS NULL)",
                    params![storage_owner, s.home_id, change.category, resolved_key, effective_id],
                    |r| r.get(0),
                )?;
                if conflict {
                    if change.category == "media_preferences" {
                        String::new()
                    } else {
                        tx.execute(
                            "UPDATE shared_memories
                             SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                             WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND memory_key=?5
                               AND id!=?6 AND deleted_at_ms IS NULL",
                            params![
                                shared_ts,
                                storage_owner,
                                s.home_id,
                                change.category,
                                resolved_key,
                                effective_id
                            ],
                        )?;
                        resolved_key
                    }
                } else {
                    resolved_key
                }
            } else {
                String::new()
            };
            if existing_row.is_none() {
                let active_count: i64 = tx.query_row(
                    "SELECT count(*) FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND deleted_at_ms IS NULL",
                    params![storage_owner, s.home_id],
                    |r| r.get(0),
                )?;
                if active_count >= super::memory_crud::MAX_SHARED_ACTIVE_PER_PARTITION {
                    return Err(Error::Capacity);
                }
            }
            let overwrite_key = matches!(
                change.category.as_str(),
                "device_aliases" | "clarification_defaults" | "volume_preference" | "locale_preference"
            );
            tx.execute(
                "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,NULL)
                 ON CONFLICT(owner_id,home_id,category,id) DO UPDATE SET
                   value_json=excluded.value_json,
                   create_time=excluded.create_time,
                   revision=shared_memories.revision+1,
                   updated_at_ms=excluded.updated_at_ms,
                   scope_type=excluded.scope_type,
                   memory_key=CASE WHEN ?14 OR excluded.memory_key != '' THEN excluded.memory_key ELSE shared_memories.memory_key END,
                   memory_uid=CASE WHEN shared_memories.memory_uid != '' THEN shared_memories.memory_uid ELSE excluded.memory_uid END,
                   source_agent_id=excluded.source_agent_id,
                   source_turn_id=excluded.source_turn_id",
                params![storage_owner, s.home_id, effective_id, change.category, value_to_store.to_string(), date_string_from_ms(shared_ts), revision + 1, shared_ts, scope_type, effective_key, uid, s.agent_id, job.turn_id, overwrite_key],
            )?;
            if change.category == "media_preferences" {
                prune_conflicting_media_rows(
                    &tx,
                    s,
                    &effective_id,
                    existing_value.as_ref(),
                    &value_to_store,
                    &user_texts,
                    revision + 1,
                    shared_ts,
                )?;
            }
        }
    }
    for (category, revision) in &revisions {
        let storage_owner = storage_owner_for_category(&s.owner_id, category);
        tx.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(owner_id,home_id,category) DO UPDATE SET revision=excluded.revision,updated_at_ms=excluded.updated_at_ms",
            params![storage_owner, s.home_id, category, revision + 1, shared_ts],
        )?;
        tx.execute("INSERT OR IGNORE INTO shared_sources(owner_id,home_id,category,thread_id) VALUES(?1,?2,?3,?4)",params![storage_owner,s.home_id,category,s.thread_id])?;
    }
    let private_written = update.private.is_some();
    if let Some(mut memory) = update.private {
        let noop_dream_rewrite = job.kind == "dream"
            && update.deleted_private_ids.is_empty()
            && update.merged_private_sources.is_empty()
            && memory.entries == snapshot.private.entries;
        if !noop_dream_rewrite {
        let (current_revision, _) = queries::private_state_meta(&tx, s)?;
        if current_revision != memory.revision {
            return Err(Error::Conflict("revision_conflict"));
        }
        let is_partial = memory.partial || snapshot.private.partial;
        let current_rows: Vec<(i64, MemoryEntry)> = if is_partial {
            let mut touched_ids: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            for e in &snapshot.private.entries {
                touched_ids.insert(e.id.as_str());
            }
            for e in &memory.entries {
                touched_ids.insert(e.id.as_str());
            }
            for id in &update.deleted_private_ids {
                touched_ids.insert(id.as_str());
            }
            for (old_id, new_id) in &update.merged_private_sources {
                touched_ids.insert(old_id.as_str());
                touched_ids.insert(new_id.as_str());
            }
            let id_list: Vec<&str> = touched_ids.into_iter().collect();
            queries::private_by_ids(&tx, s, &id_list)?
        } else {
            queries::private_with_rowids(&tx, s)?.2
        };
        let current_by_id: std::collections::HashMap<&str, (i64, &MemoryEntry)> = current_rows
            .iter()
            .map(|(rowid, e)| (e.id.as_str(), (*rowid, e)))
            .collect();
        let snap_by_id: std::collections::HashMap<&str, &MemoryEntry> = snapshot
            .private
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e))
            .collect();
        let deleted_ids: HashSet<&str> = update
            .deleted_private_ids
            .iter()
            .map(String::as_str)
            .collect();
        let merged_into: std::collections::HashMap<&str, &str> = update
            .merged_private_sources
            .iter()
            .map(|(old_id, new_id)| (old_id.as_str(), new_id.as_str()))
            .collect();
        for m in &mut memory.entries {
            if let Some(&(_, live)) = current_by_id.get(m.id.as_str()) {
                if live.is_kv_entry() {
                    m.namespace = live.namespace.clone();
                    m.memory_key = live.memory_key.clone();
                    if job.kind == "dream" {
                        let expanded = preserve_and_expand_kv_triggers(
                            &live.text,
                            &live.recall_triggers,
                            &m.recall_triggers,
                        );
                        let next_reviewed = m
                            .usage
                            .last_reviewed_at_ms
                            .max(live.usage.last_reviewed_at_ms);
                        *m = live.clone();
                        m.recall_triggers = expanded;
                        m.usage.last_reviewed_at_ms = next_reviewed;
                        continue;
                    }
                }
                m.usage.recall_count = m.usage.recall_count.max(live.usage.recall_count);
                m.usage.access_count = m.usage.access_count.max(live.usage.access_count);
                m.last_accessed_at_ms = m.last_accessed_at_ms.max(live.last_accessed_at_ms);
                if live.usage.last_recalled_at_ms > m.usage.last_recalled_at_ms {
                    m.usage.last_recalled_at_ms = live.usage.last_recalled_at_ms;
                }
                if live.usage.last_confirmed_at_ms > m.usage.last_confirmed_at_ms {
                    m.usage.last_confirmed_at_ms = live.usage.last_confirmed_at_ms;
                }
                if live.usage.last_reviewed_at_ms > m.usage.last_reviewed_at_ms {
                    m.usage.last_reviewed_at_ms = live.usage.last_reviewed_at_ms;
                }
                m.usage.retention_protected |= live.usage.retention_protected;
            }
        }
        let surviving_ids: HashSet<String> = memory.entries.iter().map(|m| m.id.clone()).collect();
        for (_, live) in &current_rows {
            if surviving_ids.contains(&live.id) {
                continue;
            }
            if deleted_ids.contains(live.id.as_str()) {
                continue;
            }
            let Some(old) = snap_by_id.get(live.id.as_str()) else {
                memory.entries.push(live.clone());
                continue;
            };
            let delta_recall = live
                .usage
                .recall_count
                .saturating_sub(old.usage.recall_count);
            let delta_access = live
                .usage
                .access_count
                .saturating_sub(old.usage.access_count);
            let newer_recalled = live.usage.last_recalled_at_ms > old.usage.last_recalled_at_ms;
            if let Some(&target_id) = merged_into.get(live.id.as_str()) {
                if delta_recall > 0 || delta_access > 0 || newer_recalled {
                    if let Some(target) = memory.entries.iter_mut().find(|m| m.id == target_id) {
                        target.usage.recall_count =
                            target.usage.recall_count.saturating_add(delta_recall);
                        target.usage.access_count =
                            target.usage.access_count.saturating_add(delta_access);
                        target.last_accessed_at_ms =
                            target.last_accessed_at_ms.max(live.last_accessed_at_ms);
                        if live.usage.last_recalled_at_ms > target.usage.last_recalled_at_ms {
                            target.usage.last_recalled_at_ms = live.usage.last_recalled_at_ms;
                        }
                        if live.usage.last_confirmed_at_ms > target.usage.last_confirmed_at_ms {
                            target.usage.last_confirmed_at_ms = live.usage.last_confirmed_at_ms;
                        }
                        if live.usage.last_reviewed_at_ms > target.usage.last_reviewed_at_ms {
                            target.usage.last_reviewed_at_ms = live.usage.last_reviewed_at_ms;
                        }
                        target.usage.retention_protected |= live.usage.retention_protected;
                    }
                }
                continue;
            }
            if delta_recall > 0 || newer_recalled {
                memory.entries.push(live.clone());
            }
        }
        crate::memory::enforce_limit_at(&mut memory, now, max_private_memories);
        let final_ids: HashSet<&str> = memory.entries.iter().map(|m| m.id.as_str()).collect();
        for (_, live) in &current_rows {
            if !final_ids.contains(live.id.as_str()) {
                tx.execute(
                    "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
                    params![s.owner_id, s.home_id, s.agent_id, live.id],
                )?;
            }
        }
        for m in &memory.entries {
            if let Some(&(rowid, live)) = current_by_id.get(m.id.as_str()) {
                let ns = if !live.namespace.is_empty() {
                    live.namespace.as_str()
                } else {
                    m.namespace.as_str()
                };
                let mk = if !live.memory_key.is_empty() {
                    live.memory_key.as_str()
                } else {
                    m.memory_key.as_str()
                };
                let row_rev = if live.text == m.text {
                    live.row_revision
                } else {
                    live.row_revision + 1
                };
                let changed_row = live.text != m.text
                    || live.created_at_ms != m.created_at_ms
                    || live.create_time != m.create_time
                    || live.validity_date != m.validity_date
                    || live.updated_at_ms != m.updated_at_ms
                    || live.last_accessed_at_ms != m.last_accessed_at_ms
                    || live.source_thread_id != m.source_thread_id
                    || live.source_turn_id != m.source_turn_id
                    || live.user_asserted != m.user_asserted
                    || live.evidence != m.evidence
                    || live.recall_triggers != m.recall_triggers
                    || live.usage != m.usage
                    || live.namespace != ns
                    || live.memory_key != mk
                    || live.row_revision != row_rev;
                if changed_row {
                    let fts_changed = live.text != m.text
                        || live.recall_triggers != m.recall_triggers
                        || live.memory_key != mk;
                    let (ev_s, ev_e, ev_k) = if !m.event_start_ymd.is_empty() {
                        (m.event_start_ymd.clone(), m.event_end_ymd.clone(), m.temporal_kind.clone())
                    } else {
                        crate::dates::extract_event_time_metadata(&m.text)
                    };
                    tx.execute(
                        "UPDATE private_memories SET text=?1,kind=?2,created_at_ms=?3,create_time=?4,validity_date=?5,updated_at_ms=?6,last_accessed_at_ms=?7,source_thread_id=?8,source_turn_id=?9,user_asserted=?10,evidence=?11,recall_triggers_json=?12,usage_json=?13,namespace=?14,memory_key=?15,row_revision=?16,event_start_ymd=?17,event_end_ymd=?18,temporal_kind=?19 WHERE owner_id=?20 AND home_id=?21 AND agent_id=?22 AND id=?23",
                        params![m.text,kind_str(&m.kind),m.created_at_ms,m.create_time,m.validity_date,m.updated_at_ms,m.last_accessed_at_ms,m.source_thread_id,m.source_turn_id,m.user_asserted,m.evidence,serde_json::to_string(&m.recall_triggers)?,serde_json::to_string(&m.usage)?,ns,mk,row_rev,ev_s,ev_e,ev_k,s.owner_id,s.home_id,s.agent_id,m.id],
                    )?;
                    if fts_changed {
                        super::fts::upsert_private_memory_full(
                            &tx,
                            rowid,
                            &s.owner_id,
                            &s.home_id,
                            &s.agent_id,
                            &m.text,
                            &m.recall_triggers,
                            mk,
                            &ev_s,
                            &ev_e,
                        )?;
                    }
                }
            } else {
                let row_rev = m.row_revision.max(1);
                let (ev_s, ev_e, ev_k) = if !m.event_start_ymd.is_empty() {
                    (m.event_start_ymd.clone(), m.event_end_ymd.clone(), m.temporal_kind.clone())
                } else {
                    crate::dates::extract_event_time_metadata(&m.text)
                };
                tx.execute(
                    "INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision,event_start_ymd,event_end_ymd,temporal_kind) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)",
                    params![s.owner_id,s.home_id,s.agent_id,m.id,m.text,kind_str(&m.kind),m.created_at_ms,m.create_time,m.validity_date,m.updated_at_ms,m.last_accessed_at_ms,m.source_thread_id,m.source_turn_id,m.user_asserted,m.evidence,serde_json::to_string(&m.recall_triggers)?,serde_json::to_string(&m.usage)?,m.namespace,m.memory_key,row_rev,ev_s,ev_e,ev_k],
                )?;
                let new_rowid = tx.last_insert_rowid();
                super::fts::upsert_private_memory_full(
                    &tx,
                    new_rowid,
                    &s.owner_id,
                    &s.home_id,
                    &s.agent_id,
                    &m.text,
                    &m.recall_triggers,
                    &m.memory_key,
                    &ev_s,
                    &ev_e,
                )?;
            }
        }
        let _ = enforce_private_partition_cap_tx(&tx, &s.owner_id, &s.home_id, &s.agent_id, max_private_memories, now)?;
        tx.execute("INSERT OR IGNORE INTO private_sources(owner_id,home_id,agent_id,thread_id) VALUES(?1,?2,?3,?4)",params![s.owner_id,s.home_id,s.agent_id,s.thread_id])?;
        if job.kind == "dream" {
            tx.execute(
                "UPDATE private_state SET revision=revision+1 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
                params![s.owner_id, s.home_id, s.agent_id],
            )?;
        } else {
            tx.execute(
                "UPDATE private_state SET revision=revision+1,changes=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",
                params![memory.changes_since_review, s.owner_id, s.home_id, s.agent_id],
            )?;
        }
        }
    }
    if let Some(summary) = update.summary {
        let current = queries::summary(&tx, s)?;
        if current.revision != summary.revision {
            return Err(Error::Conflict("revision_conflict"));
        }
        tx.execute("INSERT INTO summaries(owner_id,home_id,thread_id,text,through_seq,revision,updated_at_ms,document_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(owner_id,home_id,thread_id) DO UPDATE SET text=excluded.text,through_seq=excluded.through_seq,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms,document_json=excluded.document_json",params![s.owner_id,s.home_id,s.thread_id,summary.text,summary.through_seq,current.revision+1,now,serde_json::to_string(&summary.document)?])?;
    }
    let continued = match update.dream_cursor {
        Some(end) => super::dream::commit(&tx, snapshot, end, public_writer)?,
        None => false,
    };
    if continued {
        tx.execute(
            "UPDATE jobs SET state='pending',attempts=0,lease_until_ms=0,next_at_ms=0,updated_at_ms=?1,last_error=NULL,dream_start_cursor=NULL,dream_page_end_seq=NULL WHERE id=?2",
            params![now, job.id],
        )?;
    } else {
        tx.execute("UPDATE jobs SET state='done',lease_until_ms=0,updated_at_ms=?1,last_error=NULL WHERE id=?2",params![now,job.id])?;
        if job.kind == "dream" {
            let cur_changes: u32 = tx
                .query_row(
                    "SELECT changes FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
                    params![s.owner_id, s.home_id, s.agent_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let start_changes: Option<u32> = tx
                .query_row(
                    "SELECT dream_start_changes FROM jobs WHERE id=?1",
                    [job.id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let baseline = start_changes.unwrap_or(snapshot.private.changes_since_review);
            let next_changes = if cur_changes == baseline {
                0
            } else {
                cur_changes.saturating_sub(baseline)
            };
            tx.execute(
                "UPDATE private_state SET changes=?1, last_dream_at_ms=?2 WHERE owner_id=?3 AND home_id=?4 AND agent_id=?5",
                params![next_changes, now, s.owner_id, s.home_id, s.agent_id],
            )?;
        }
    }
    if !continued {
        tx.execute("UPDATE maintenance_queues SET last_completed_seq=max(last_completed_seq,?1) WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind=?5 AND thread_key=?6",params![job.message_seq,s.owner_id,s.home_id,s.agent_id,job.kind,if job.kind!="summary"{""}else{s.thread_id.as_str()}])?;
    }
    if !continued && job.kind == "summary" {
        let remaining: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind='summary' AND state IN ('pending','running'))",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, job.turn_id],
            |r| r.get(0),
        )?;
        if !remaining {
            tx.execute(
                "UPDATE turns SET summary_done=1 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
                params![s.owner_id, s.home_id, s.thread_id, s.agent_id, job.turn_id],
            )?;
        }
    } else if !continued && job.kind == "memory" {
        let is_extractable_role = snapshot
            .turn
            .messages
            .iter()
            .find(|m| m.seq == job.message_seq)
            .is_some_and(|m| matches!(m.input.role, Role::User | Role::Assistant));
        if is_extractable_role {
            let subturn_anchor_seq = snapshot
                .turn
                .messages
                .iter()
                .rev()
                .find(|m| m.input.role == Role::User && m.seq <= job.message_seq)
                .map_or(job.message_seq, |m| m.seq);
            let next_user_seq = snapshot
                .turn
                .messages
                .iter()
                .find(|m| {
                    m.input.role == Role::User
                        && m.seq > subturn_anchor_seq.max(job.message_seq)
                })
                .map(|m| m.seq);
            let processed_max_seq = snapshot
                .turn
                .messages
                .iter()
                .filter(|m| next_user_seq.is_none_or(|nu| m.seq < nu))
                .map(|m| m.seq)
                .max()
                .unwrap_or(job.message_seq)
                .max(job.message_seq);
            tx.execute(
                "UPDATE jobs SET state='done',lease_until_ms=0,next_at_ms=0,updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5
                   AND turn_id=?6 AND kind='memory' AND state='pending' AND message_seq<=?7",
                params![
                    now,
                    s.owner_id,
                    s.home_id,
                    s.thread_id,
                    s.agent_id,
                    job.turn_id,
                    processed_max_seq
                ],
            )?;
            if memory_changed {
                tx.execute(
                    "UPDATE private_messages SET memory_extracted=1, memory_extracted_at_ms=?1
                     WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5
                       AND turn_id=?6 AND +role IN ('user','assistant') AND seq<=?7 AND memory_extracted=0",
                    params![
                        now,
                        s.owner_id,
                        s.home_id,
                        s.thread_id,
                        s.agent_id,
                        job.turn_id,
                        processed_max_seq
                    ],
                )?;
            }
            let remaining: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM jobs j
                    JOIN private_messages pm ON pm.seq = j.message_seq
                    WHERE j.owner_id=?1 AND j.home_id=?2 AND j.thread_id=?3
                      AND j.agent_id=?4 AND j.turn_id=?5 AND j.kind='memory'
                      AND j.state IN ('pending','running') AND +pm.role IN ('user','assistant')
                )",
                params![s.owner_id, s.home_id, s.thread_id, s.agent_id, job.turn_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE turns SET memory_done_seq=max(memory_done_seq,?1), memory_done=CASE WHEN ?2=0 THEN 1 ELSE memory_done END WHERE owner_id=?3 AND home_id=?4 AND thread_id=?5 AND agent_id=?6 AND turn_id=?7",
                params![
                    processed_max_seq,
                    i32::from(remaining),
                    s.owner_id,
                    s.home_id,
                    s.thread_id,
                    s.agent_id,
                    job.turn_id
                ],
            )?;
        }
    }
    if dream_enabled && job.kind == "memory" && (private_written || !shared_written) {
        let (changes, last_dream_at_ms): (u32, i64) = tx.query_row(
            "SELECT changes, last_dream_at_ms FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream' AND state='pending')",
            params![s.owner_id, s.home_id, s.agent_id],
            |r| r.get(0),
        )?;
        let interval_elapsed = last_dream_at_ms == 0
            || last_dream_at_ms > now
            || now.saturating_sub(last_dream_at_ms) >= dream_min_interval_ms;
        if !pending && changes >= DREAM_CHANGE_THRESHOLD && interval_elapsed {
            if let Err(error) = queue(&tx, s, &job.turn_id, "dream", job.message_seq, false) {
                tracing::warn!(
                    stage = "dream_enqueue",
                    job_id = job.id,
                    code = %error,
                    "skipping dream enqueue after memory commit"
                );
            }
        } else if pending {
            tx.execute(
                "UPDATE jobs SET thread_id=?4,turn_id=?5,message_seq=?6
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream'
                   AND state='pending' AND dream_through_seq IS NULL
                   AND NOT EXISTS(SELECT 1 FROM jobs existing WHERE existing.owner_id=?1 AND existing.home_id=?2 AND existing.agent_id=?3 AND existing.thread_id=?4 AND existing.turn_id=?5 AND existing.kind='dream' AND existing.message_seq=?6 AND existing.id!=jobs.id)",
                params![s.owner_id, s.home_id, s.agent_id, s.thread_id, job.turn_id, job.message_seq],
            )?;
        }
    }
    prune(&tx)?;
    tx.commit()?;
    tracing::info!(stage="maintenance_commit",job_id=job.id,message_seq=job.message_seq,
        kind=%job.kind,status="ok");
    Ok(())
}
fn preserve_and_expand_kv_triggers(
    text: &str,
    existing: &[String],
    proposed: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut total_bytes = 0usize;
    for raw in existing {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let key = crate::text_norm::fold_for_search(t);
        if seen.insert(key) {
            total_bytes += t.len() + 1;
            out.push(t.to_owned());
        }
    }
    let cleaned_new = crate::retrieval::sanitize_triggers(text, proposed);
    for t in cleaned_new {
        if out.len() >= crate::contract::RECALL_TRIGGER_ITEMS {
            break;
        }
        let key = crate::text_norm::fold_for_search(&t);
        if seen.contains(&key) {
            continue;
        }
        if total_bytes + t.len() + 1 > crate::contract::RECALL_TRIGGER_BYTES {
            continue;
        }
        seen.insert(key);
        total_bytes += t.len() + 1;
        out.push(t);
    }
    out
}

fn validate_update(
    snapshot: &JobSnapshot,
    update: &MaintenanceUpdate,
    public_writer: bool,
    summary_enabled: bool,
    summary_max_bytes: usize,
) -> Result<()> {
    if update.dream_cursor.is_some() && snapshot.job.kind != "dream" {
        return Err(Error::Invalid("invalid_dream_cursor"));
    }
    if snapshot.job.kind == "dream" && !update.shared.is_empty() {
        return Err(Error::Invalid("memory_route_mismatch"));
    }
    if snapshot.job.kind == "summary" {
        if !update.shared.is_empty()
            || update.private.is_some()
            || !public_writer
            || (summary_enabled && update.summary.is_none())
        {
            return Err(Error::Invalid("invalid_summary_update"));
        }
    } else if update.summary.is_some() {
        return Err(Error::Invalid("invalid_memory_update"));
    }
    if let Some(summary) = &update.summary {
        crate::notes::validate_summary_with_max_bytes(summary, summary_max_bytes)?;
        let last = snapshot
            .turn
            .messages
            .iter()
            .map(|m| m.seq)
            .max()
            .unwrap_or(0);
        if summary.text.contains('\0')
            || summary.text.len() > crate::notes::summary_storage_bytes(summary_max_bytes)
            || summary.through_seq != last
            || summary.through_seq < snapshot.summary.through_seq
            || summary.revision != snapshot.summary.revision
        {
            return Err(Error::Invalid("invalid_summary"));
        }
    }
    if update.shared.len() > 16 {
        return Err(Error::Invalid("invalid_shared_update"));
    }
    let mut operations = HashSet::new();
    for shared in &update.shared {
        if !crate::shared::CATEGORIES.contains(&shared.category.as_str())
            || shared.id.len() > 128
            || !operations.insert((&shared.category, &shared.id, &shared.operation))
            || shared.value.to_string().len() > 16384
        {
            return Err(Error::Invalid("invalid_shared_update"));
        }
        if shared.operation != crate::shared::Operation::Delete {
            crate::shared::validate_category(&shared.category, &shared.value)?;
        } else if shared.id.is_empty() {
            return Err(Error::Invalid("invalid_shared_delete"));
        }
    }
    if let Some(memory) = &update.private {
        if memory.revision != snapshot.private.revision {
            return Err(Error::Invalid("invalid_private_window"));
        }
        let orig_triggers_by_id: std::collections::HashMap<&str, (&str, &[String])> = snapshot
            .private
            .entries
            .iter()
            .map(|orig| {
                (
                    orig.id.as_str(),
                    (orig.text.as_str(), orig.recall_triggers.as_slice()),
                )
            })
            .collect();
        let mut ids = HashSet::new();
        for m in &memory.entries {
            let cleaned_triggers = crate::retrieval::sanitize_triggers(&m.text, &m.recall_triggers);
            let triggers_or_text_modified = orig_triggers_by_id
                .get(m.id.as_str())
                .is_none_or(|&(orig_txt, orig_tr)| {
                    orig_txt != m.text.as_str() || orig_tr != m.recall_triggers.as_slice()
                });
            if m.usage.access_count == 0
                || m.id.is_empty()
                || m.id.len() > MAX_MEMORY_ID_BYTES
                || m.text.contains('\0')
                || m.evidence.contains('\0')
                || m.text.trim().is_empty()
                || m.text.len() > EXPLICIT_PRIVATE_TEXT_BYTES
                || !ids.insert(&m.id)
                || m.evidence.len() > 16384
                || m.recall_triggers.len() > crate::contract::RECALL_TRIGGER_ITEMS
                || crate::contract::memory_trigger_bytes(m) > crate::contract::RECALL_TRIGGER_BYTES
                || m.recall_triggers
                    .iter()
                    .any(|t| t.len() > crate::contract::RECALL_TRIGGER_TEXT_BYTES)
                || (triggers_or_text_modified && cleaned_triggers != m.recall_triggers)
                || m.source_thread_id.len() > 256
                || (!m.source_turn_id.is_empty() && validate_turn_id(&m.source_turn_id).is_err())
                || m.created_at_ms < 0
                || chrono::NaiveDate::parse_from_str(&m.create_time, "%Y/%m/%d").is_err()
                || (!m.validity_date.is_empty()
                    && chrono::NaiveDate::parse_from_str(&m.validity_date, "%Y/%m/%d").is_err())
                || m.updated_at_ms < m.created_at_ms
            {
                return Err(Error::Invalid("invalid_private_entry"));
            }
        }
    }
    Ok(())
}
pub(super) fn release(c: &mut Connection, job: &Job) -> Result<()> {
    let tx = c.transaction()?;
    super::scheduling::release(&tx, job, now_ms())?;
    tx.commit()?;
    Ok(())
}
pub(super) fn fail(c: &mut Connection, job: &Job, code: &str) -> Result<()> {
    let tx = c.transaction()?;
    super::scheduling::fail(&tx, job, code, now_ms())?;
    prune(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn prune(c: &Connection) -> Result<()> {
    c.execute("DELETE FROM jobs WHERE id IN (SELECT id FROM jobs WHERE state IN ('done','canceled','dead') ORDER BY id DESC LIMIT -1 OFFSET ?1)",[MAX_FINISHED_JOBS])?;
    c.execute("DELETE FROM maintenance_queues WHERE NOT EXISTS(SELECT 1 FROM jobs j WHERE j.owner_id=maintenance_queues.owner_id AND j.home_id=maintenance_queues.home_id AND j.agent_id=maintenance_queues.agent_id AND j.kind=maintenance_queues.kind AND (j.kind!='summary' OR j.thread_id=maintenance_queues.thread_key))", [])?;
    Ok(())
}

fn user_shared_barrier(c: &Connection, s: &Scope) -> Result<i64> {
    Ok(c.query_row(
        "SELECT shared_barrier FROM owner_state WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}

fn home_shared_barrier(c: &Connection, s: &Scope) -> Result<i64> {
    Ok(c.query_row(
        "SELECT shared_barrier FROM owner_state WHERE owner_id=?1 AND home_id=?2",
        params![HOME_SHARED_OWNER, s.home_id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}

fn private_barrier(c: &Connection, s: &Scope) -> Result<i64> {
    Ok(c.query_row(
        "SELECT barrier FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![s.owner_id, s.home_id, s.agent_id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}

pub(super) fn shared_barriers(c: &Connection, s: &Scope) -> Result<(i64, i64)> {
    Ok((user_shared_barrier(c, s)?, home_shared_barrier(c, s)?))
}

fn memory_barrier(c: &Connection, s: &Scope, public_writer: bool) -> Result<i64> {
    if public_writer {
        Ok(user_shared_barrier(c, s)?.max(private_barrier(c, s)?))
    } else {
        private_barrier(c, s)
    }
}

pub(super) fn retry(c: &mut Connection, s: &Scope, kind: &str, turn_id: &str) -> Result<Value> {
    let tx = c.transaction()?;
    let state=tx.query_row("SELECT id,state FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind=?6 ORDER BY CASE WHEN state IN ('pending','running','dead','canceled') THEN 0 ELSE 1 END,message_seq LIMIT 1",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?.ok_or(Error::NotFound)?;
    if state.1 == "canceled" || state.1 == "dead" {
        return Err(Error::Conflict("job_revoked"));
    }
    let status = state.1.as_str();
    let result = json!({"status":status});
    tx.commit()?;
    Ok(result)
}

fn enqueue_due_dreams(
    tx: &Connection,
    dream_min_interval_ms: i64,
    now: i64,
) -> Result<()> {
    let due: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT ps.owner_id, ps.home_id, ps.agent_id
             FROM private_state ps
             WHERE ps.changes >= ?1
               AND (ps.last_dream_at_ms = 0 OR ps.last_dream_at_ms > ?2 OR (?2 - ps.last_dream_at_ms) >= ?3)
               AND EXISTS (
                   SELECT 1 FROM private_messages m
                   WHERE m.owner_id = ps.owner_id AND m.home_id = ps.home_id
                     AND m.agent_id = ps.agent_id AND m.role = 'user' AND m.manage_memory = 1
               )
               AND NOT EXISTS (
                   SELECT 1 FROM jobs j
                   WHERE j.owner_id = ps.owner_id AND j.home_id = ps.home_id AND j.agent_id = ps.agent_id
                     AND j.kind IN ('memory', 'dream') AND j.state IN ('pending', 'running')
               )
             ORDER BY ps.last_dream_at_ms ASC, ps.owner_id ASC, ps.agent_id ASC
             LIMIT 16",
        )?;
        let rows = stmt
            .query_map(
                params![DREAM_CHANGE_THRESHOLD, now, dream_min_interval_ms],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for (owner_id, home_id, agent_id) in due {
        let anchor: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT thread_id, turn_id, seq FROM private_messages
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND role='user' AND manage_memory=1
                 ORDER BY seq DESC LIMIT 1",
                params![owner_id, home_id, agent_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((thread_id, turn_id, seq)) = anchor else {
            continue;
        };
        let scope = Scope {
            owner_id,
            home_id,
            thread_id,
            agent_id,
        };
        if let Err(error) = queue(tx, &scope, &turn_id, "dream", seq, false) {
            tracing::warn!(
                stage = "dream_due_enqueue",
                code = %error,
                "skipping idle due dream enqueue"
            );
        }
    }
    Ok(())
}

fn media_id_numeric(id: &str) -> i64 {
    id.strip_prefix('c')
        .and_then(|rest| rest.parse::<i64>().ok())
        .unwrap_or(0)
}

fn media_item_reasserted(
    policy: &crate::shared::Policy,
    key: &str,
    norm: &str,
    newly_added_other_fields: &HashSet<String>,
    user_texts: &[&str],
) -> bool {
    let masked: Vec<&str> = newly_added_other_fields
        .iter()
        .map(String::as_str)
        .collect();
    policy.media_item_asserted_with_polarity(key, norm, &masked, user_texts)
}

fn collect_newly_added_media_by_key(
    prev_obj: Option<&serde_json::Map<String, Value>>,
    next_obj: &serde_json::Map<String, Value>,
) -> std::collections::HashMap<&'static str, HashSet<String>> {
    let collect = |obj: &serde_json::Map<String, Value>, key: &str| -> HashSet<String> {
        obj.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|v| v.trim().to_lowercase())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let mut out = std::collections::HashMap::new();
    for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
        let next_set = collect(next_obj, key);
        let added = match prev_obj {
            Some(prev) => {
                let prev_set = collect(prev, key);
                next_set.difference(&prev_set).cloned().collect()
            }
            None => next_set,
        };
        out.insert(key, added);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn strip_superseded_carried_media_items(
    tx: &Connection,
    s: &Scope,
    target_id: &str,
    old_create_time: &str,
    old_updated_at_ms: i64,
    previous_value: Option<&Value>,
    next_value: &mut Value,
    user_texts: &[&str],
) -> Result<()> {
    let (Some(prev_obj), Some(next_obj)) =
        (previous_value.and_then(Value::as_object), next_value.as_object_mut())
    else {
        return Ok(());
    };
    let target_num = media_id_numeric(target_id);
    let newer_rows: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT id, value_json, create_time, updated_at_ms FROM shared_memories
             WHERE owner_id=?1 AND home_id=?2 AND category='media_preferences' AND id!=?3 AND deleted_at_ms IS NULL",
        )?;
        let rows = stmt
            .query_map(params![s.owner_id, s.home_id, target_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .filter(|(other_id, _, other_ct, other_ts)| {
                (other_ct.as_str(), *other_ts, media_id_numeric(other_id), other_id.as_str())
                    > (old_create_time, old_updated_at_ms, target_num, target_id)
            })
            .map(|(_, json, _, _)| json)
            .collect()
    };
    if newer_rows.is_empty() {
        return Ok(());
    }
    let mut newer_by_key: std::collections::HashMap<&str, HashSet<String>> =
        std::collections::HashMap::new();
    for raw in &newer_rows {
        let Ok(val) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                let set = newer_by_key.entry(key).or_default();
                for item in arr.iter().filter_map(Value::as_str) {
                    let norm = item.trim().to_lowercase();
                    if !norm.is_empty() {
                        set.insert(norm);
                    }
                }
            }
        }
    }
    let policy = crate::shared::Policy::default_cached()?;
    let added_by_key = collect_newly_added_media_by_key(Some(prev_obj), next_obj);
    for (cur_key, opp_key) in [
        ("music_like", "music_dislike"),
        ("music_dislike", "music_like"),
        ("video_like", "video_dislike"),
        ("video_dislike", "video_like"),
    ] {
        let Some(opp_newer) = newer_by_key.get(opp_key) else {
            continue;
        };
        if opp_newer.is_empty() {
            continue;
        }
        let other_added: HashSet<String> = added_by_key
            .iter()
            .filter(|(&k, _)| k != cur_key)
            .flat_map(|(_, set)| set.iter().cloned())
            .collect();
        let old_set: HashSet<String> = prev_obj
            .get(cur_key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|v| v.trim().to_lowercase())
            .collect();
        if let Some(arr) = next_obj.get_mut(cur_key).and_then(Value::as_array_mut) {
            arr.retain(|item| {
                let Some(text) = item.as_str() else {
                    return false;
                };
                let norm = text.trim().to_lowercase();
                let carried_over = old_set.contains(&norm)
                    && !media_item_reasserted(policy, cur_key, &norm, &other_added, user_texts);
                !(carried_over && opp_newer.contains(&norm))
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn prune_conflicting_media_rows(
    tx: &Connection,
    s: &Scope,
    winner_id: &str,
    previous_value: Option<&Value>,
    winner_value: &Value,
    user_texts: &[&str],
    next_revision: i64,
    shared_ts: i64,
) -> Result<()> {
    let Some(winner_obj) = winner_value.as_object() else {
        return Ok(());
    };
    let prev_obj = previous_value.and_then(Value::as_object);
    let policy = crate::shared::Policy::default_cached()?;
    let added_by_key = collect_newly_added_media_by_key(prev_obj, winner_obj);
    let collect_norm = |obj: &serde_json::Map<String, Value>, key: &str| -> HashSet<String> {
        obj.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|v| v.trim().to_lowercase())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let active_asserted = |key: &str| -> HashSet<String> {
        let now_set = collect_norm(winner_obj, key);
        let Some(prev) = prev_obj else {
            return now_set;
        };
        let old_set = collect_norm(prev, key);
        let other_added: HashSet<String> = added_by_key
            .iter()
            .filter(|(&k, _)| k != key)
            .flat_map(|(_, set)| set.iter().cloned())
            .collect();
        now_set
            .into_iter()
            .filter(|item| {
                !old_set.contains(item)
                    || media_item_reasserted(policy, key, item, &other_added, user_texts)
            })
            .collect()
    };
    let pairs = [
        ("music_like", "music_dislike"),
        ("video_like", "video_dislike"),
    ];
    let mut prune_from: Vec<(&str, HashSet<String>)> = Vec::new();
    for (like_key, dislike_key) in pairs {
        let likes = active_asserted(like_key);
        let dislikes = active_asserted(dislike_key);
        if !likes.is_empty() {
            prune_from.push((dislike_key, likes));
        }
        if !dislikes.is_empty() {
            prune_from.push((like_key, dislikes));
        }
    }
    if prune_from.is_empty() {
        return Ok(());
    }
    let others: Vec<(String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, value_json FROM shared_memories
             WHERE owner_id=?1 AND home_id=?2 AND category='media_preferences' AND id!=?3 AND deleted_at_ms IS NULL",
        )?;
        let rows = stmt
            .query_map(params![s.owner_id, s.home_id, winner_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for (other_id, other_json) in others {
        let Ok(mut val) = serde_json::from_str::<Value>(&other_json) else {
            continue;
        };
        let Some(obj) = val.as_object_mut() else {
            continue;
        };
        let mut modified = false;
        for (target_key, conflicts) in &prune_from {
            if let Some(arr) = obj.get_mut(*target_key).and_then(Value::as_array_mut) {
                let before = arr.len();
                arr.retain(|item| {
                    item.as_str()
                        .is_none_or(|text| !conflicts.contains(&text.trim().to_lowercase()))
                });
                if arr.len() != before {
                    modified = true;
                }
            }
        }
        if !modified {
            continue;
        }
        let all_empty = ["music_like", "music_dislike", "video_like", "video_dislike"]
            .iter()
            .all(|k| {
                obj.get(*k)
                    .and_then(Value::as_array)
                    .is_none_or(|a| a.is_empty())
            });
        let media_owner = storage_owner_for_category(&s.owner_id, "media_preferences");
        if all_empty {
            tx.execute(
                "UPDATE shared_memories SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3 AND category='media_preferences' AND id=?4",
                params![shared_ts, media_owner, s.home_id, other_id],
            )?;
        } else {
            let _ = next_revision;
            tx.execute(
                "UPDATE shared_memories SET value_json=?1, revision=revision+1
                 WHERE owner_id=?2 AND home_id=?3 AND category='media_preferences' AND id=?4",
                params![val.to_string(), media_owner, s.home_id, other_id],
            )?;
        }
    }
    Ok(())
}
