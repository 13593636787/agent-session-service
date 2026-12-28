use super::*;
use serde_json::json;

#[allow(clippy::too_many_arguments)]
pub(super) fn append(
    c: &mut Connection,
    s: &Scope,
    m: &MessageInput,
    public_writer: bool,
    manage_memory: bool,
    summary_enabled: bool,
    default_lang: crate::lang::Lang,
    public_refs: Option<&Value>,
) -> Result<Value> {
    super::threads::validate_thread_id(&s.thread_id)?;
    if public_refs.is_some() {
        if !public_writer {
            return Err(Error::Forbidden);
        }
        if m.role == Role::Tool {
            return Err(Error::Invalid("invalid_public_refs"));
        }
    }
    let public_refs_json =
        super::threads::validate_public_refs(public_refs, SecurityTier::Verified)?;
    let mut tx = c.transaction()?;
    let is_turn_end = m.role == Role::Assistant;
    let explicit_lang = if m.lang.trim().is_empty() {
        None
    } else {
        Some(crate::lang::Lang::parse(&m.lang).ok_or(Error::Invalid("invalid_message"))?)
    };
    let effective_lang =
        crate::lang::resolve_api_lang_with_default(explicit_lang, &m.content, default_lang);
    let stored_lang = effective_lang.as_str();
    let previous: Option<(Message, bool)> = tx
        .query_row(
            "SELECT seq,message_id,turn_id,ordinal,role,content,lang,created_at_ms,memory_extracted,manage_memory
             FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND message_id=?5",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.message_id],
            |r| Ok((queries::row_message(r)?, r.get::<_, bool>(9)?)),
        )
        .optional()?;
    if let Some((old, old_manage)) = previous {
        let refs_match = if public_writer && m.role != Role::Tool {
            let old_refs: String = tx
                .query_row(
                    "SELECT public_refs_json FROM public_thread_messages
                     WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND message_id=?4",
                    params![s.owner_id, s.home_id, s.thread_id, m.message_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| "[]".to_owned());
            old_refs == public_refs_json
        } else {
            true
        };
        if old.input.turn_id == m.turn_id
            && old.input.role == m.role
            && old.input.content == m.content
            && old.input.lang == stored_lang
            && old_manage == manage_memory
            && refs_match
        {
            return Ok(json!({
                "message_seq": old.seq,
                "duplicate": true,
                "completed": old.input.role == Role::Assistant,
                "memory_extracted": old.memory_extracted
            }));
        }
        return Err(Error::Conflict("idempotency_conflict"));
    }
    ensure_owner(&tx, s)?;
    if let Some(existing_tier) = tx
        .query_row(
            "SELECT security_tier FROM public_threads WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
            params![s.owner_id, s.home_id, s.thread_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        if existing_tier != SecurityTier::Verified.as_str() {
            return Err(Error::Forbidden);
        }
    }
    if m.role != Role::User {
        let has_user: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND turn_id=?5 AND +role='user')",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id],
            |r| r.get(0),
        )?;
        if !has_user {
            return Err(Error::Conflict("turn_must_start_with_user"));
        }
    }
    let bytes: i64 = tx.query_row(
        "SELECT coalesce(sum(length(CAST(content AS BLOB))),0) FROM private_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id],
        |r| r.get(0),
    )?;
    if bytes + m.content.len() as i64 > 65536 {
        return Err(Error::Capacity);
    }
    let stored_ordinal: u32 = tx.query_row(
        "SELECT coalesce(max(ordinal) + 1, 0) FROM private_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id],
        |r| r.get(0),
    )?;
    let now = now_ms();
    let content_folded = crate::text_norm::fold_for_search(&m.content);
    tx.execute(
        "INSERT OR IGNORE INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6)",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id, now],
    )?;
    tx.execute(
        "INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,manage_memory,content,content_folded,lang,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            s.owner_id,
            s.home_id,
            s.thread_id,
            s.agent_id,
            m.turn_id,
            m.message_id,
            stored_ordinal,
            role_str(&m.role),
            i32::from(manage_memory),
            m.content,
            content_folded,
            stored_lang,
            now
        ],
    )?;
    let seq = tx.last_insert_rowid();
    fts::insert(&tx, seq, s, &m.content, Some(effective_lang))?;
    tx.execute(
        "UPDATE turns SET last_seq=CASE WHEN ?3 IS NOT NULL OR completed_at_ms IS NULL THEN ?1 ELSE last_seq END,next_ordinal=?2,completed_at_ms=CASE WHEN ?3 IS NOT NULL THEN ?3 ELSE completed_at_ms END,memory_done=CASE WHEN ?4=1 THEN 0 ELSE memory_done END,summary_done=CASE WHEN ?5=1 THEN 0 ELSE summary_done END WHERE owner_id=?6 AND home_id=?7 AND thread_id=?8 AND agent_id=?9 AND turn_id=?10",
        params![
            seq,
            stored_ordinal + 1,
            is_turn_end.then_some(now),
            i32::from(manage_memory && m.role == Role::User),
            i32::from(manage_memory && summary_enabled && is_turn_end && public_writer),
            s.owner_id,
            s.home_id,
            s.thread_id,
            s.agent_id,
            m.turn_id
        ],
    )?;
    if public_writer && m.role != Role::Tool {
        tx.execute(
            "INSERT INTO public_messages(seq,owner_id,home_id,thread_id,turn_id,message_id,ordinal,role,manage_memory,content,lang,created_at_ms) SELECT seq,owner_id,home_id,thread_id,turn_id,message_id,ordinal,role,manage_memory,content,lang,created_at_ms FROM private_messages WHERE seq=?1",
            [seq],
        )?;
        super::threads::mirror_legacy_append_to_public_thread(
            &mut tx,
            s,
            m,
            stored_ordinal,
            now,
            &public_refs_json,
        )?;
    }
    if manage_memory && (m.role == Role::User || (summary_enabled && is_turn_end && public_writer))
    {
        let enqueue = (|| -> Result<()> {
            let sp = tx.savepoint()?;
            if m.role == Role::User {
                maintenance::queue(&sp, s, &m.turn_id, "memory", seq, public_writer)?;
            }
            if summary_enabled && is_turn_end && public_writer {
                sp.execute(
                    "UPDATE jobs SET state='canceled',lease_until_ms=0,updated_at_ms=?1
                     WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5
                       AND turn_id=?6 AND kind='summary' AND state='pending'",
                    params![now, s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id],
                )?;
                maintenance::queue(&sp, s, &m.turn_id, "summary", seq, public_writer)?;
            }
            maintenance::prune(&sp)?;
            sp.commit()?;
            Ok(())
        })();
        if let Err(error) = enqueue {
            tracing::warn!(
                stage = "maintenance_enqueue",
                turn_id = %m.turn_id,
                message_seq = seq,
                code = %error,
                "message persisted; background enqueue skipped"
            );
        }
    }
    tx.commit()?;
    Ok(json!({
        "message_seq": seq,
        "duplicate": false,
        "completed": is_turn_end,
        "memory_extracted": false
    }))
}
pub(super) fn delete_thread(c: &mut Connection, s: &Scope) -> Result<()> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    tx.execute(
        "UPDATE owner_state SET generation=generation+1 WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
    )?;
    tx.execute(
        "DELETE FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![s.owner_id, s.home_id, s.thread_id],
    )?;
    let had_thread: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM public_threads WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3)
         OR EXISTS(SELECT 1 FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3)",
        params![s.owner_id, s.home_id, s.thread_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "DELETE FROM public_threads WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![s.owner_id, s.home_id, s.thread_id],
    )?;
    if had_thread {
        super::threads::record_thread_deletion(
            &tx,
            &s.owner_id,
            &s.home_id,
            SecurityTier::Verified.as_str(),
            &s.thread_id,
            now_ms(),
            "thread_deleted",
        )?;
    }
    tx.execute(
        "DELETE FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![s.owner_id, s.home_id, s.thread_id],
    )?;
    tx.execute(
        "DELETE FROM shared_sources WHERE owner_id IN (?1, ?2) AND home_id=?3 AND thread_id=?4",
        params![s.owner_id, HOME_SHARED_OWNER, s.home_id, s.thread_id],
    )?;
    tx.execute(
        "DELETE FROM private_sources WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![s.owner_id, s.home_id, s.thread_id],
    )?;
    invalidate_remaining(&tx, s)?;
    maintenance::prune(&tx)?;
    tx.commit()?;
    Ok(())
}
pub(super) fn clear_memory_scoped(
    c: &mut Connection,
    s: &Scope,
    shared: bool,
    scope_mode: super::SharedClearScope,
    _public_agent_id: &str,
) -> Result<()> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    let barrier: i64 = tx.query_row(
        "SELECT coalesce(max(seq),0) FROM private_messages",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE owner_state SET generation=generation+1 WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
    )?;
    if shared {
        let ts = super::migrate::next_shared_ts(&tx, &s.home_id, now_ms())?;
        let clear_user = matches!(
            scope_mode,
            super::SharedClearScope::User | super::SharedClearScope::All
        );
        let clear_home = matches!(
            scope_mode,
            super::SharedClearScope::Home | super::SharedClearScope::All
        );
        if clear_user {
            tx.execute(
                "UPDATE owner_state SET shared_barrier=max(shared_barrier,?1) WHERE owner_id=?2 AND home_id=?3",
                params![barrier, s.owner_id, s.home_id],
            )?;
            tx.execute(
                "UPDATE shared_memories SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3 AND scope_type='user' AND deleted_at_ms IS NULL",
                params![ts, s.owner_id, s.home_id],
            )?;
            tx.execute(
                "UPDATE shared_category_state SET revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3",
                params![ts, s.owner_id, s.home_id],
            )?;
            tx.execute(
                "DELETE FROM shared_sources WHERE owner_id=?1 AND home_id=?2",
                params![s.owner_id, s.home_id],
            )?;
        }
        if clear_home {
            tx.execute(
                "INSERT OR IGNORE INTO owner_state(owner_id,home_id) VALUES(?1,?2)",
                params![HOME_SHARED_OWNER, s.home_id],
            )?;
            tx.execute(
                "UPDATE owner_state SET shared_barrier=max(shared_barrier,?1) WHERE owner_id=?2 AND home_id=?3",
                params![barrier, HOME_SHARED_OWNER, s.home_id],
            )?;
            tx.execute(
                "UPDATE shared_memories SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3 AND scope_type='home' AND deleted_at_ms IS NULL",
                params![ts, HOME_SHARED_OWNER, s.home_id],
            )?;
            tx.execute(
                "UPDATE shared_category_state SET revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3",
                params![ts, HOME_SHARED_OWNER, s.home_id],
            )?;
            tx.execute(
                "DELETE FROM shared_sources WHERE owner_id=?1 AND home_id=?2",
                params![HOME_SHARED_OWNER, s.home_id],
            )?;
        }
    } else {
        tx.execute("UPDATE private_state SET revision=revision+1,changes=0,barrier=?1,dream_cursor=max(dream_cursor,?1) WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",params![barrier,s.owner_id,s.home_id,s.agent_id])?;
        tx.execute(
            "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
        )?;
        tx.execute(
            "DELETE FROM private_sources WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
        )?;
        tx.execute("UPDATE jobs SET state='canceled',updated_at_ms=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind IN ('memory','dream') AND state IN ('pending','running','dead')",params![now_ms(),s.owner_id,s.home_id,s.agent_id])?;
    }
    invalidate_remaining(&tx, s)?;
    maintenance::prune(&tx)?;
    tx.commit()?;
    Ok(())
}
fn invalidate_remaining(c: &Connection, s: &Scope) -> Result<()> {
    let epoch = generation(c, s)?;
    c.execute("UPDATE jobs SET generation=?1,state='pending',attempts=0,lease_until_ms=0,next_at_ms=0 WHERE owner_id=?2 AND home_id=?3 AND state IN ('pending','running')",params![epoch,s.owner_id,s.home_id])?;
    Ok(())
}

pub(super) fn purge_owner(c: &mut Connection, s: &Scope, public_agent_id: &str) -> Result<()> {
    purge_subject_inner(c, &s.owner_id, Some(&s.home_id), false, public_agent_id, false)
}

pub(super) fn purge_subject(
    c: &mut Connection,
    owner_id: &str,
    home_id: Option<&str>,
    include_home: bool,
    public_agent_id: &str,
) -> Result<()> {
    purge_subject_inner(c, owner_id, home_id, include_home, public_agent_id, true)
}

fn purge_subject_inner(
    c: &mut Connection,
    owner_id: &str,
    home_id: Option<&str>,
    include_home: bool,
    public_agent_id: &str,
    strict_subject: bool,
) -> Result<()> {
    if strict_subject {
        validate_subject_owner_id(owner_id)?;
    } else if owner_id.is_empty() || owner_id == HOME_SHARED_OWNER || owner_id.len() > 256 || owner_id.chars().any(char::is_control) {
        return Err(Error::Invalid("invalid_owner_id"));
    }
    if include_home && home_id.is_none() {
        return Err(Error::Invalid("home_id_required_for_include_home"));
    }
    if let Some(hid) = home_id {
        if hid.is_empty() || hid.len() > 256 || hid.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid_home_id"));
        }
        if owner_id.starts_with("dev:") {
            let (parsed_home, _) = validate_device_principal(owner_id)
                .map_err(|_| Error::Invalid("invalid_owner_id"))?;
            if hid != parsed_home {
                return Err(Error::Invalid("device_home_mismatch"));
            }
        }
    }
    let tx = c.transaction()?;
    let barrier: i64 = tx.query_row(
        "SELECT coalesce(max(seq),0) FROM private_messages",
        [],
        |r| r.get(0),
    )?;
    if let Some(hid) = home_id {
        tx.execute(
            "DELETE FROM shared_sources WHERE owner_id=?1 AND home_id=?2 AND thread_id IN (
               SELECT thread_id FROM public_threads WHERE owner_id=?3 AND home_id=?2
               UNION
               SELECT thread_id FROM turns WHERE owner_id=?3 AND home_id=?2
             )",
            params![HOME_SHARED_OWNER, hid, owner_id],
        )?;
        for table in [
            "agent_private_entries",
            "public_threads",
            "thread_deletions",
            "turns",
            "summaries",
            "shared_memories",
            "shared_category_state",
            "private_memories",
            "private_sources",
            "private_state",
            "jobs",
            "maintenance_queues",
            "owner_state",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE owner_id=?1 AND home_id=?2"),
                params![owner_id, hid],
            )?;
        }
        if include_home {
            let ts = super::migrate::next_shared_ts(&tx, hid, now_ms())?;
            tx.execute(
                "INSERT OR IGNORE INTO owner_state(owner_id,home_id) VALUES(?1,?2)",
                params![HOME_SHARED_OWNER, hid],
            )?;
            tx.execute(
                "UPDATE owner_state SET shared_barrier=max(shared_barrier,?1) WHERE owner_id=?2 AND home_id=?3",
                params![barrier, HOME_SHARED_OWNER, hid],
            )?;
            tx.execute(
                "UPDATE shared_memories SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3 AND scope_type='home' AND deleted_at_ms IS NULL",
                params![ts, HOME_SHARED_OWNER, hid],
            )?;
            tx.execute(
                "UPDATE shared_category_state SET revision=revision+1, updated_at_ms=?1
                 WHERE owner_id=?2 AND home_id=?3",
                params![ts, HOME_SHARED_OWNER, hid],
            )?;
            let _ = public_agent_id;
            tx.execute(
                "DELETE FROM shared_sources WHERE owner_id=?1 AND home_id=?2",
                params![HOME_SHARED_OWNER, hid],
            )?;
        }
    } else {
        tx.execute(
            "DELETE FROM shared_sources WHERE owner_id=?1 AND (home_id, thread_id) IN (
               SELECT home_id, thread_id FROM public_threads WHERE owner_id=?2
               UNION
               SELECT home_id, thread_id FROM turns WHERE owner_id=?2
             )",
            params![HOME_SHARED_OWNER, owner_id],
        )?;
        for table in [
            "agent_private_entries",
            "public_threads",
            "thread_deletions",
            "turns",
            "summaries",
            "shared_memories",
            "shared_category_state",
            "private_memories",
            "private_sources",
            "private_state",
            "jobs",
            "maintenance_queues",
            "owner_state",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE owner_id=?1"),
                params![owner_id],
            )?;
        }
    }
    maintenance::prune(&tx)?;
    tx.commit()?;
    Ok(())
}
