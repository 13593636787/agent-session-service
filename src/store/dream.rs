use super::*;

pub(super) fn cursor(c: &Connection, s: &Scope) -> Result<i64> {
    Ok(c.query_row(
        "SELECT dream_cursor FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![s.owner_id, s.home_id, s.agent_id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}
pub(super) fn page(c: &Connection, job: &Job, _public_agent_id: &str) -> Result<DreamDialoguePage> {
    let s = &job.scope;
    if job.kind != "dream" {
        return Ok(DreamDialoguePage::default());
    }
    let after_seq = cursor(c, s)?;
    let bound: Option<i64> = c.query_row(
        "SELECT dream_through_seq FROM jobs WHERE id=?1",
        [job.id],
        |r| r.get(0),
    )?;
    let through_seq = match bound {
        Some(seq) => seq.max(after_seq),
        None => c
            .query_row(
                "SELECT max(
                    coalesce((SELECT max(seq) FROM public_messages WHERE owner_id=?1 AND home_id=?2 AND manage_memory=1 AND role!='tool'), 0),
                    coalesce((SELECT max(seq) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND manage_memory=1 AND role!='tool'), 0)
                )",
                params![s.owner_id, s.home_id, s.agent_id],
                |r| r.get::<_, i64>(0),
            )?
            .max(after_seq),
    };
    c.execute(
        "UPDATE jobs SET dream_through_seq=?1 WHERE id=?2",
        params![through_seq, job.id],
    )?;
    let policy = crate::memory_stages::policy()?;
    let fetch_limit = policy.dream_dialogue_messages.saturating_add(1) as i64;
    let mut stmt = c.prepare(
        "SELECT seq,thread_id,turn_id,role,content,created_at_ms FROM (
            SELECT seq,thread_id,turn_id,role,content,created_at_ms FROM (
                SELECT seq,thread_id,turn_id,role,content,created_at_ms
                FROM public_messages
                WHERE owner_id=?1 AND home_id=?2 AND seq>?3 AND seq<=?4 AND manage_memory=1 AND role!='tool'
                ORDER BY seq LIMIT ?5
            )
            UNION
            SELECT seq,thread_id,turn_id,role,content,created_at_ms FROM (
                SELECT seq,thread_id,turn_id,role,content,created_at_ms
                FROM private_messages
                WHERE owner_id=?1 AND home_id=?2 AND agent_id=?6 AND seq>?3 AND seq<=?4 AND manage_memory=1 AND role!='tool'
                ORDER BY seq LIMIT ?5
            )
        ) ORDER BY seq LIMIT ?5",
    )?;
    let rows = stmt.query_map(
        params![
            s.owner_id,
            s.home_id,
            after_seq,
            through_seq,
            fetch_limit,
            s.agent_id,
        ],
        |r| {
            let role: String = r.get(3)?;
            Ok(DreamDialogueMessage {
                seq: r.get(0)?,
                thread_id: r.get(1)?,
                turn_id: r.get(2)?,
                role: if role == "user" {
                    Role::User
                } else {
                    Role::Assistant
                },
                content: r.get(4)?,
                created_at_ms: r.get(5)?,
            })
        },
    )?;
    let mut messages: Vec<DreamDialogueMessage> = Vec::new();
    let mut bytes = 0;
    let mut truncated = false;
    for row in rows {
        let row = row?;
        if messages.last().is_some_and(|prev| prev.seq == row.seq) {
            continue;
        }
        if messages.len() >= policy.dream_dialogue_messages {
            truncated = true;
            break;
        }
        if bytes + row.content.len() > policy.dream_dialogue_bytes {
            if messages.is_empty() {
                let mut end = policy.dream_dialogue_bytes;
                while end > 0 && !row.content.is_char_boundary(end) {
                    end -= 1;
                }
                let mut truncated_row = row;
                truncated_row.content.truncate(end);
                bytes = truncated_row.content.len();
                messages.push(truncated_row);
            } else {
                truncated = true;
                break;
            }
            continue;
        }
        bytes += row.content.len();
        messages.push(row);
    }
    let end_seq = if truncated {
        messages.last().map_or(through_seq, |m| m.seq)
    } else {
        through_seq
    };
    let (start_changes, last_dream_at_ms): (u32, i64) = c
        .query_row(
            "SELECT changes, last_dream_at_ms FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, 0));
    c.execute(
        "UPDATE jobs SET dream_start_cursor=?1, dream_page_end_seq=?2, dream_start_changes=coalesce(dream_start_changes, ?3) WHERE id=?4",
        params![after_seq, end_seq, start_changes, job.id],
    )?;
    Ok(DreamDialoguePage {
        after_seq,
        end_seq,
        through_seq,
        last_dream_at_ms,
        messages,
    })
}
pub(super) fn commit(
    c: &Connection,
    snapshot: &JobSnapshot,
    end_seq: i64,
    _public_writer: bool,
) -> Result<bool> {
    let page = &snapshot.dream;
    let s = &snapshot.job.scope;
    if snapshot.job.kind != "dream"
        || end_seq > page.end_seq
        || end_seq < page.after_seq
        || (end_seq < page.end_seq && end_seq <= page.after_seq)
        || end_seq > page.through_seq
    {
        return Err(Error::Invalid("invalid_dream_cursor"));
    }
    let bound: Option<i64> = c.query_row(
        "SELECT dream_through_seq FROM jobs WHERE id=?1",
        [snapshot.job.id],
        |r| r.get(0),
    )?;
    if bound != Some(page.through_seq) {
        return Err(Error::Conflict("stale_dream_cursor"));
    }
    let current_cursor = cursor(c, s)?;
    let next_cursor = if current_cursor == page.after_seq {
        end_seq
    } else {
        current_cursor.max(end_seq)
    };
    c.execute(
        "UPDATE private_state SET dream_cursor=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",
        params![next_cursor, s.owner_id, s.home_id, s.agent_id],
    )?;
    Ok(next_cursor < page.through_seq)
}
