//! Durable partition queues; fair dispatch, isolated retries and human-review outbox.
use super::*;

pub(super) fn register(c: &Connection, s: &Scope, kind: &str) -> Result<()> {
    let thread = if kind == "summary" {
        s.thread_id.as_str()
    } else {
        ""
    };
    c.execute("INSERT OR IGNORE INTO maintenance_queues(owner_id,home_id,agent_id,kind,thread_key) VALUES(?1,?2,?3,?4,?5)", params![s.owner_id,s.home_id,s.agent_id,kind,thread])?;
    let count:i64=c.query_row("SELECT count(*) FROM jobs WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4 AND (?4!='summary' OR thread_id=?5) AND state IN ('pending','running','dead')",params![s.owner_id,s.home_id,s.agent_id,kind,thread],|r|r.get(0))?;
    if count >= 128 {
        return Err(Error::Capacity);
    }
    Ok(())
}

pub(super) fn expire(c: &Connection, now: i64) -> Result<()> {
    let jobs = {
        let mut stmt=c.prepare("SELECT id,owner_id,home_id,thread_id,agent_id,turn_id,kind,generation,attempts,message_seq FROM jobs WHERE state='running' AND lease_until_ms<=?1")?;
        let rows = stmt
            .query_map([now], row_job)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for job in jobs {
        fail(c, &job, "lease_expired", now)?;
    }
    Ok(())
}
fn row_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        scope: Scope {
            owner_id: r.get(1)?,
            home_id: r.get(2)?,
            thread_id: r.get(3)?,
            agent_id: r.get(4)?,
        },
        turn_id: r.get(5)?,
        kind: r.get(6)?,
        generation: r.get(7)?,
        attempts: r.get(8)?,
        message_seq: r.get(9)?,
    })
}
pub(super) fn select(c: &Connection, kind: Option<&str>, now: i64) -> Result<Option<Job>> {
    // Normal work wins globally. FIFO is local to each owner/home/agent queue.
    // A retry delay blocks only that partition; dead tasks do not block normal work.
    let base="SELECT j.id,j.owner_id,j.home_id,j.thread_id,j.agent_id,j.turn_id,j.kind,j.generation,j.attempts,j.message_seq FROM jobs j JOIN maintenance_queues q ON q.owner_id=j.owner_id AND q.home_id=j.home_id AND q.agent_id=j.agent_id AND q.kind=j.kind AND q.thread_key=CASE WHEN j.kind='summary' THEN j.thread_id ELSE '' END WHERE (?2 IS NULL OR j.kind=?2 OR (?2='memory' AND j.kind='dream')) AND NOT EXISTS(SELECT 1 FROM jobs p WHERE p.owner_id=j.owner_id AND p.home_id=j.home_id AND p.agent_id=j.agent_id AND ((j.kind='summary' AND p.kind='summary' AND p.thread_id=j.thread_id) OR (j.kind!='summary' AND p.kind!='summary')) AND p.state='running')";
    let normal=format!("{base} AND j.state='pending' AND j.next_at_ms<=?1 AND (j.kind!='dream' OR NOT EXISTS(SELECT 1 FROM jobs e WHERE e.owner_id=j.owner_id AND e.home_id=j.home_id AND e.agent_id=j.agent_id AND e.kind='memory' AND e.state IN ('pending','running'))) AND NOT EXISTS(SELECT 1 FROM dead_jobs d WHERE d.job_id=j.id) AND NOT EXISTS(SELECT 1 FROM jobs p WHERE p.owner_id=j.owner_id AND p.home_id=j.home_id AND p.agent_id=j.agent_id AND p.kind=j.kind AND (j.kind!='summary' OR p.thread_id=j.thread_id) AND p.state='pending' AND (p.message_seq<j.message_seq OR (p.message_seq=j.message_seq AND p.id<j.id))) ORDER BY CASE WHEN j.kind='dream' THEN 1 ELSE 0 END,q.last_dispatch,j.message_seq,j.id LIMIT 1");
    let mut job = c
        .query_row(&normal, params![now, kind], row_job)
        .optional()?;
    if job.is_none() {
        // Never replay old failed work while its normal partition still has work.
        let cold=format!("{base} AND j.state='dead' AND j.next_at_ms<=?1 AND EXISTS(SELECT 1 FROM dead_jobs d WHERE d.job_id=j.id AND d.status='pending') AND NOT EXISTS(SELECT 1 FROM jobs p WHERE p.owner_id=j.owner_id AND p.home_id=j.home_id AND p.agent_id=j.agent_id AND p.kind=j.kind AND (j.kind!='summary' OR p.thread_id=j.thread_id) AND p.state IN ('pending','running')) ORDER BY CASE WHEN j.kind='dream' THEN 1 ELSE 0 END,q.last_dispatch,j.message_seq,j.id LIMIT 1");
        job = c.query_row(&cold, params![now, kind], row_job).optional()?;
        if let Some(j) = &job {
            c.execute("UPDATE dead_jobs SET status='retrying',recovery_attempts=recovery_attempts+1 WHERE job_id=?1",[j.id])?;
        }
    }
    if let Some(j) = &job {
        c.execute("UPDATE maintenance_queues SET last_dispatch=(SELECT coalesce(max(last_dispatch),0)+1 FROM maintenance_queues) WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4 AND thread_key=?5",params![j.scope.owner_id,j.scope.home_id,j.scope.agent_id,j.kind,if j.kind=="summary"{j.scope.thread_id.as_str()}else{""}])?;
    }
    Ok(job)
}
pub(super) fn fail(c: &Connection, job: &Job, code: &str, now: i64) -> Result<()> {
    let tx = c;
    let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND state='running' AND generation=?2 AND attempts=?3)",params![job.id,job.generation,job.attempts],|r|r.get(0))?;
    if !live {
        return Ok(());
    }
    let recovery: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM dead_jobs WHERE job_id=?1)",
        [job.id],
        |r| r.get(0),
    )?;
    let exhausted = recovery || job.attempts >= MAX_ATTEMPTS;
    tx.execute("UPDATE jobs SET state=?1,lease_until_ms=0,next_at_ms=?2,last_error=?3,updated_at_ms=?4 WHERE id=?5",params![if exhausted{"dead"}else{"pending"},if exhausted{now}else{now+1000*i64::from(job.attempts)},code,now,job.id])?;
    if exhausted {
        tx.execute("INSERT INTO dead_jobs(job_id,status,failed_at_ms) VALUES(?1,'pending',?2) ON CONFLICT(job_id) DO UPDATE SET status='review',review_reason=?3",params![job.id,now,code])?;
        if recovery {
            tx.execute("INSERT INTO maintenance_notifications(job_id,code,created_at_ms) VALUES(?1,?2,?3) ON CONFLICT(job_id) DO UPDATE SET code=excluded.code,created_at_ms=excluded.created_at_ms,acknowledged_at_ms=NULL",params![job.id,code,now])?;
            tracing::warn!(
                stage = "human_maintenance_notification",
                job_id = job.id,
                code,
                status = "pending"
            );
        }
    }
    Ok(())
}
