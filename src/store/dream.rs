//! Public dialogue checkpoints share the memory transaction and partition lock.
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
pub(super) fn page(c: &Connection, job: &Job, public_agent_id: &str) -> Result<DreamDialoguePage> {
    let s = &job.scope;
    if job.kind != "dream" || s.agent_id == public_agent_id {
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
                    coalesce((SELECT max(seq) FROM public_messages WHERE owner_id=?1 AND home_id=?2), 0),
                    coalesce((SELECT max(seq) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3), 0)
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
    let mut stmt = c.prepare(
        "SELECT seq,thread_id,turn_id,role,content FROM (
            SELECT seq,thread_id,turn_id,role,content FROM (
                SELECT seq,thread_id,turn_id,role,content
                FROM public_messages
                WHERE owner_id=?1 AND home_id=?2 AND seq>?3 AND seq<=?4 AND role IN ('user','assistant')
                ORDER BY seq LIMIT ?5
            )
            UNION ALL
            SELECT seq,thread_id,turn_id,role,content FROM (
                SELECT seq,thread_id,turn_id,role,content
                FROM private_messages
                WHERE owner_id=?1 AND home_id=?2 AND agent_id=?6 AND seq>?3 AND seq<=?4 AND role IN ('user','assistant')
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
            policy.dream_dialogue_messages as i64,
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
            })
        },
    )?;
    let mut messages: Vec<DreamDialogueMessage> = Vec::new();
    let mut bytes = 0;
    for row in rows {
        let row = row?;
        if messages.last().is_some_and(|prev| prev.seq == row.seq) {
            continue;
        }
        if bytes + row.content.len() > policy.dream_dialogue_bytes {
            if messages.is_empty() {
                return Err(Error::Capacity);
            }
            break;
        }
        bytes += row.content.len();
        messages.push(row);
    }
    // Deleted rows may leave gaps. No surviving message is skipped by this step.
    let end_seq = messages.last().map_or(through_seq, |m| m.seq);
    Ok(DreamDialoguePage {
        after_seq,
        end_seq,
        through_seq,
        messages,
    })
}
pub(super) fn commit(
    c: &Connection,
    snapshot: &JobSnapshot,
    end_seq: i64,
    public_writer: bool,
) -> Result<bool> {
    let page = &snapshot.dream;
    let s = &snapshot.job.scope;
    if snapshot.job.kind != "dream"
        || public_writer
        || end_seq != page.end_seq
        || end_seq < page.after_seq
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
    let changed=c.execute("UPDATE private_state SET dream_cursor=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND dream_cursor=?5",
        params![end_seq,s.owner_id,s.home_id,s.agent_id,page.after_seq])?;
    if changed != 1 {
        return Err(Error::Conflict("stale_dream_cursor"));
    }
    Ok(end_seq < page.through_seq)
}
