use super::*;
use std::collections::HashMap;

const MAX_PARTITION_JOBS: i64 = 128;
const DREAM_TRANSIENT_BACKOFF_MS: i64 = 60_000;

pub(crate) fn is_transient_infra_error(code: &str) -> bool {
    matches!(
        code,
        "model_unavailable"
            | "model_circuit_open"
            | "deadline_exceeded"
            | "storage_unavailable"
            | "capacity_exceeded"
            | "dependency_unavailable"
            | "lease_expired"
            | "revision_conflict"
    )
}

#[derive(Debug)]
struct PartitionLoad {
    owner_id: String,
    home_id: String,
    agent_id: String,
    kind: String,
    thread_key: String,
    active: i64,
    pending: i64,
    min_pending_id: i64,
}

pub(super) fn admit(
    c: &Connection,
    s: &Scope,
    turn_id: &str,
    kind: &str,
    message_seq: i64,
) -> Result<bool> {
    let thread = if kind == "summary" {
        s.thread_id.as_str()
    } else {
        ""
    };
    let count: i64 = c.query_row(
        "SELECT count(*) FROM jobs
         WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4
           AND (?4!='summary' OR thread_id=?5) AND state IN ('pending','running')",
        params![s.owner_id, s.home_id, s.agent_id, kind, thread],
        |r| r.get(0),
    )?;
    if count >= MAX_PARTITION_JOBS {
        let overflow = count - MAX_PARTITION_JOBS + 1;
        let now = now_ms();
        let evicted = c.execute(
            "UPDATE jobs SET state='canceled',lease_until_ms=0,last_error='queue_evicted',updated_at_ms=?6
             WHERE id IN (
                 SELECT id FROM jobs
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4
                   AND (?4!='summary' OR thread_id=?5) AND state='pending'
                 ORDER BY message_seq ASC, id ASC
                 LIMIT ?7
             )",
            params![s.owner_id, s.home_id, s.agent_id, kind, thread, now, overflow],
        )?;
        if evicted > 0 {
            tracing::warn!(
                stage = "queue_evicted",
                scope = "partition",
                agent_id = %s.agent_id,
                kind,
                evicted
            );
        }
        let remaining: i64 = c.query_row(
            "SELECT count(*) FROM jobs
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4
               AND (?4!='summary' OR thread_id=?5) AND state IN ('pending','running')",
            params![s.owner_id, s.home_id, s.agent_id, kind, thread],
            |r| r.get(0),
        )?;
        if remaining >= MAX_PARTITION_JOBS {
            tracing::warn!(
                stage = "maintenance_enqueue",
                scope = "partition",
                agent_id = %s.agent_id,
                kind,
                "partition queue saturated by running jobs; enqueue skipped"
            );
            return Ok(false);
        }
    }

    let active: i64 = c.query_row(
        "SELECT count(*) FROM jobs WHERE state IN ('pending','running')",
        [],
        |r| r.get(0),
    )?;
    if active >= MAX_JOBS {
        let overflow = active - MAX_JOBS + 1;
        let evicted = evict_over_quota(c, s, kind, thread, overflow)?;
        if evicted > 0 {
            tracing::warn!(
                stage = "queue_evicted",
                scope = "over_quota_partition",
                evicted
            );
        }
        let remaining: i64 = c.query_row(
            "SELECT count(*) FROM jobs WHERE state IN ('pending','running')",
            [],
            |r| r.get(0),
        )?;
        if remaining >= MAX_JOBS {
            tracing::warn!(
                stage = "maintenance_enqueue",
                scope = "global",
                turn_id = %turn_id,
                message_seq,
                kind,
                "job queue saturated with no evictable over-quota partition; enqueue skipped"
            );
            return Ok(false);
        }
    }

    c.execute(
        "INSERT OR IGNORE INTO maintenance_queues(owner_id,home_id,agent_id,kind,thread_key) VALUES(?1,?2,?3,?4,?5)",
        params![s.owner_id, s.home_id, s.agent_id, kind, thread],
    )?;
    Ok(true)
}

fn evict_over_quota(
    c: &Connection,
    incoming: &Scope,
    incoming_kind: &str,
    incoming_thread_key: &str,
    overflow: i64,
) -> Result<usize> {
    let mut loads = {
        let mut stmt = c.prepare(
            "SELECT
                 owner_id,
                 home_id,
                 agent_id,
                 kind,
                 CASE WHEN kind='summary' THEN thread_id ELSE '' END AS thread_key,
                 COUNT(*) AS active_count,
                 SUM(CASE WHEN state='pending' THEN 1 ELSE 0 END) AS pending_count,
                 COALESCE(MIN(CASE WHEN state='pending' THEN id END), 9223372036854775807) AS min_pending_id
             FROM jobs
             WHERE state IN ('pending','running')
             GROUP BY owner_id, home_id, agent_id, kind, thread_key",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(PartitionLoad {
                    owner_id: r.get(0)?,
                    home_id: r.get(1)?,
                    agent_id: r.get(2)?,
                    kind: r.get(3)?,
                    thread_key: r.get(4)?,
                    active: r.get(5)?,
                    pending: r.get(6)?,
                    min_pending_id: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };

    let mut tenant_stats: HashMap<(String, String), (i64, i64)> = HashMap::new();
    let mut incoming_part_exists = false;
    for load in &loads {
        let entry = tenant_stats
            .entry((load.owner_id.clone(), load.home_id.clone()))
            .or_insert((0, 0));
        entry.0 += load.active;
        entry.1 += 1;
        if load.owner_id == incoming.owner_id
            && load.home_id == incoming.home_id
            && load.agent_id == incoming.agent_id
            && load.kind == incoming_kind
            && load.thread_key == incoming_thread_key
        {
            incoming_part_exists = true;
        }
    }
    let incoming_tenant = (incoming.owner_id.clone(), incoming.home_id.clone());
    tenant_stats.entry(incoming_tenant.clone()).or_insert((0, 0));

    let tenant_count = tenant_stats.len() as i64;
    let tenant_quota = (MAX_JOBS / tenant_count.max(1)).max(1);
    let now = now_ms();
    let mut total_evicted = 0usize;

    for _ in 0..overflow {
        let mut best_idx: Option<usize> = None;
        let mut best_rank: Option<(i64, i64, i64, i64)> = None;

        for (idx, load) in loads.iter().enumerate() {
            if load.pending <= 0 {
                continue;
            }
            let tenant_key = (load.owner_id.clone(), load.home_id.clone());
            let (t_active, t_parts) = tenant_stats
                .get(&tenant_key)
                .copied()
                .unwrap_or((0, 0));
            let is_incoming_tenant = tenant_key == incoming_tenant;
            let t_prospective = t_active + i64::from(is_incoming_tenant);
            if t_prospective <= tenant_quota {
                continue;
            }
            let part_count =
                t_parts + i64::from(is_incoming_tenant && !incoming_part_exists);
            let part_quota = (tenant_quota / part_count.max(1)).max(1);
            let is_incoming_part = is_incoming_tenant
                && load.agent_id == incoming.agent_id
                && load.kind == incoming_kind
                && load.thread_key == incoming_thread_key;
            let p_prospective = load.active + i64::from(is_incoming_part);

            if p_prospective <= part_quota && t_active <= tenant_quota {
                continue;
            }

            let rank = (
                t_prospective,
                t_active,
                p_prospective,
                -load.min_pending_id,
            );
            if best_rank.is_none_or(|cur| rank > cur) {
                best_rank = Some(rank);
                best_idx = Some(idx);
            }
        }

        let Some(idx) = best_idx else {
            break;
        };
        let victim = &mut loads[idx];
        let evicted = c.execute(
            "UPDATE jobs SET state='canceled',lease_until_ms=0,last_error='queue_evicted',updated_at_ms=?6
             WHERE id IN (
                 SELECT id FROM jobs
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4
                   AND (?4!='summary' OR thread_id=?5) AND state='pending'
                 ORDER BY message_seq ASC, id ASC
                 LIMIT 1
             )",
            params![
                victim.owner_id,
                victim.home_id,
                victim.agent_id,
                victim.kind,
                victim.thread_key,
                now
            ],
        )?;
        if evicted == 0 {
            victim.pending = 0;
            continue;
        }
        total_evicted += evicted;
        victim.active -= evicted as i64;
        victim.pending -= evicted as i64;
        if let Some(stats) =
            tenant_stats.get_mut(&(victim.owner_id.clone(), victim.home_id.clone()))
        {
            stats.0 -= evicted as i64;
        }
    }

    Ok(total_evicted)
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
pub(super) fn select(
    c: &Connection,
    kind: Option<&str>,
    _public_agent_id: &str,
    dream_enabled: bool,
    summary_enabled: bool,
    now: i64,
) -> Result<Option<Job>> {
    let base="SELECT j.id,j.owner_id,j.home_id,j.thread_id,j.agent_id,j.turn_id,j.kind,j.generation,j.attempts,j.message_seq FROM jobs j JOIN maintenance_queues q ON q.owner_id=j.owner_id AND q.home_id=j.home_id AND q.agent_id=j.agent_id AND q.kind=j.kind AND q.thread_key=CASE WHEN j.kind='summary' THEN j.thread_id ELSE '' END WHERE (?2 IS NULL OR j.kind=?2 OR (?2='memory' AND j.kind='dream')) AND (?3=1 OR j.kind!='dream') AND (?4=1 OR j.kind!='summary') AND NOT EXISTS(SELECT 1 FROM jobs p WHERE p.home_id=j.home_id AND p.state='running' AND ((j.kind='memory' AND p.kind='memory') OR (p.owner_id=j.owner_id AND p.agent_id=j.agent_id AND ((j.kind='summary' AND p.kind='summary' AND p.thread_id=j.thread_id) OR (j.kind IN ('memory','dream') AND p.kind IN ('memory','dream'))))))";
    let normal=format!("{base} AND j.state='pending' AND j.next_at_ms<=?1 AND (j.kind!='dream' OR NOT EXISTS(SELECT 1 FROM jobs e WHERE e.owner_id=j.owner_id AND e.home_id=j.home_id AND e.agent_id=j.agent_id AND e.kind='memory' AND e.state IN ('pending','running'))) AND NOT EXISTS(SELECT 1 FROM jobs p WHERE p.owner_id=j.owner_id AND p.home_id=j.home_id AND p.agent_id=j.agent_id AND p.kind=j.kind AND (j.kind!='summary' OR p.thread_id=j.thread_id) AND p.state='pending' AND (p.message_seq<j.message_seq OR (p.message_seq=j.message_seq AND p.id<j.id))) ORDER BY CASE WHEN j.kind='dream' THEN 1 ELSE 0 END,q.last_dispatch,j.message_seq,j.id LIMIT 1");
    let job = c
        .query_row(&normal, params![now, kind, i32::from(dream_enabled), i32::from(summary_enabled)], row_job)
        .optional()?;
    if let Some(j) = &job {
        c.execute("UPDATE maintenance_queues SET last_dispatch=(SELECT coalesce(max(last_dispatch),0)+1 FROM maintenance_queues) WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind=?4 AND thread_key=?5",params![j.scope.owner_id,j.scope.home_id,j.scope.agent_id,j.kind,if j.kind=="summary"{j.scope.thread_id.as_str()}else{""}])?;
    }
    Ok(job)
}
pub(super) fn release(c: &Connection, job: &Job, now: i64) -> Result<()> {
    c.execute(
        "UPDATE jobs SET state='pending',attempts=max(attempts-1,0),lease_until_ms=0,next_at_ms=0,updated_at_ms=?1 WHERE id=?2 AND state='running' AND generation=?3 AND attempts=?4",
        params![now, job.id, job.generation, job.attempts],
    )?;
    Ok(())
}
pub(super) fn fail(c: &Connection, job: &Job, code: &str, now: i64) -> Result<()> {
    let tx = c;
    let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND state='running' AND generation=?2 AND attempts=?3)",params![job.id,job.generation,job.attempts],|r|r.get(0))?;
    if !live {
        return Ok(());
    }
    let exhausted = job.attempts >= MAX_ATTEMPTS;
    if exhausted && job.kind == "dream" && is_transient_infra_error(code) {
        tx.execute(
            "UPDATE jobs
             SET state='pending',
                 attempts=0,
                 lease_until_ms=0,
                 next_at_ms=?1,
                 last_error=?2,
                 updated_at_ms=?3,
                 dream_start_cursor=NULL,
                 dream_page_end_seq=NULL
             WHERE id=?4",
            params![now + DREAM_TRANSIENT_BACKOFF_MS, code, now, job.id],
        )?;
        tracing::warn!(
            stage = "dream_deferred_transient_error",
            job_id = job.id,
            attempts = job.attempts,
            backoff_ms = DREAM_TRANSIENT_BACKOFF_MS,
            code
        );
        return Ok(());
    }
    if exhausted {
        tx.execute(
            "UPDATE jobs SET state='canceled',lease_until_ms=0,next_at_ms=?1,last_error=?2,updated_at_ms=?1 WHERE id=?3",
            params![now, code, job.id],
        )?;
        let s = &job.scope;
        let thread_key = if job.kind == "summary" {
            s.thread_id.as_str()
        } else {
            ""
        };
        tx.execute(
            "UPDATE maintenance_queues SET last_completed_seq=max(last_completed_seq,?1) WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind=?5 AND thread_key=?6",
            params![job.message_seq, s.owner_id, s.home_id, s.agent_id, job.kind, thread_key],
        )?;
        if job.kind == "dream" {
            let (bound, start_cursor, page_end_seq, start_changes): (
                Option<i64>,
                Option<i64>,
                Option<i64>,
                Option<u32>,
            ) = tx
                .query_row(
                    "SELECT dream_through_seq, dream_start_cursor, dream_page_end_seq, dream_start_changes FROM jobs WHERE id=?1",
                    [job.id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
                .unwrap_or((None, None, None, None));
            let (cur_cursor, cur_changes): (i64, u32) = tx
                .query_row(
                    "SELECT dream_cursor, changes FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
                    params![s.owner_id, s.home_id, s.agent_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or((0, 0));
            if let Some(failed_page_end) = page_end_seq {
                let next_cursor = match start_cursor {
                    Some(copied) if cur_cursor == copied => failed_page_end,
                    _ => cur_cursor.max(failed_page_end),
                };
                let more_pages_remain = bound.is_some_and(|through| next_cursor < through);
                if more_pages_remain {
                    tx.execute(
                        "UPDATE private_state SET dream_cursor=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",
                        params![next_cursor, s.owner_id, s.home_id, s.agent_id],
                    )?;
                    tx.execute(
                        "UPDATE jobs SET state='pending',attempts=0,lease_until_ms=0,next_at_ms=0,last_error=?1,updated_at_ms=?2,dream_start_cursor=NULL,dream_page_end_seq=NULL WHERE id=?3",
                        params![code, now, job.id],
                    )?;
                    tracing::warn!(
                        stage = "dream_page_skipped",
                        job_id = job.id,
                        skipped_through_seq = next_cursor,
                        window_through_seq = bound.unwrap_or(next_cursor),
                        code
                    );
                    return Ok(());
                }
                let next_changes = match start_changes {
                    Some(copied) if cur_changes == copied => 0,
                    Some(copied) => cur_changes.saturating_sub(copied),
                    None => cur_changes,
                };
                tx.execute(
                    "UPDATE private_state SET dream_cursor=?1, changes=?2 WHERE owner_id=?3 AND home_id=?4 AND agent_id=?5",
                    params![next_cursor, next_changes, s.owner_id, s.home_id, s.agent_id],
                )?;
            } else {
                tx.execute(
                    "UPDATE private_state SET last_dream_at_ms=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",
                    params![now, s.owner_id, s.home_id, s.agent_id],
                )?;
                tracing::error!(
                    stage = "dream_snapshot_failed_cooldown",
                    job_id = job.id,
                    code
                );
            }
        }
        tracing::warn!(
            stage = "maintenance_skipped",
            job_id = job.id,
            kind = %job.kind,
            attempts = job.attempts,
            code
        );
    } else {
        tx.execute(
            "UPDATE jobs SET state='pending',lease_until_ms=0,next_at_ms=?1,last_error=?2,updated_at_ms=?3 WHERE id=?4",
            params![now + 1000 * i64::from(job.attempts), code, now, job.id],
        )?;
    }
    Ok(())
}
