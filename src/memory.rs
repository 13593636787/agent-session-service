use crate::contract::*;
use chrono::TimeZone;
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

pub const SCORE_BASELINE: f64 = 0.10;
pub const SCORE_MAX: f64 = 2.0;
const FRESH_GRACE_MS: i64 = 7 * 86_400_000;
const STALE_EPISODIC_DAYS: i64 = 45;

fn protected_fact_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?:",
            r"过敏|忌口|禁用|禁食|乳糖不耐|素食|纯素|清真|无麸质|药物|用药|处方|哮喘|糖尿病|高血压|心脏病|血型|急救|手术|病史|生日|纪念日",
            r"|\b(?:allergy|allergies|allergic|intoleran\w*|vegan|vegetarian|gluten[-\s]?free|halal|kosher|celiac|nut[-\s]?free|medication|prescription|asthma|diabetes|hypertension|blood\s+type|emergency|birthday|anniversary)\b",
            r"|\b(?:allergie\w*|allergisch\w*|laktoseintoleran\w*|glutenfrei\w*|vegan\w*|vegetar\w*|medikament\w*|rezept|blutdruck|notfall|geburtstag|jahrestag)\b",
            r"|\b(?:allergi[ae]|allergic[oaie]|intolleran\w*|vegan[oaie]|vegetarian[oaie]|senza\s+glutine|farmac\w*|ricetta|emergenza|compleanno|anniversario)\b",
            r"|\b(?:allergique\w*|intoleran\w*|vegetalien\w*|vegetarien\w*|sans\s+gluten|medicament\w*|ordonnance|urgence|anniversaire)\b",
            r"|\b(?:alergia\w*|alergic[oa]s?|intoleran\w*|vegan[oa]s?|vegetarian[oa]s?|sin\s+gluten|medicamento\w*|receta|emergencia|cumpleanos|aniversario)\b",
            r")",
        ))
        .expect("valid protected_fact_regex")
    })
}

fn core_durable_predicate_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?:",
            r"喜欢|偏好|习惯|讨厌|不喜欢|最爱|常喝|常听|常去|只用|买断|住在|定居|地址|职业|任职|公司|毕业于?|学位|孩子|小孩|宝宝|双胞胎|结婚|会说|型号|滤芯|保修|放在|存放在|收在|锁在|位于|保险箱|抽屉|储物|柜|钥匙|门锁|密码锁|车牌|护照|证件|户口|保单|车险|路由器|宽带|端口|服务器",
            r"|\b(?:prefer\w*|favourit\w*|favorit\w*|dislik\w*|hate[sd]?|habit\w*|usually|live[sd]?\s+in|address|occupation|career|works?\s+at|company|graduated|degree|child|children|kids?|twins|married|speaks?|owns?|model|filter|warranty|stored\s+in|kept\s+in|locked\s+in|safe|drawer|cabinet|closet|passport|license|insurance|router|port|server)\b",
            r"|\b(?:bevorzug\w*|lieblings\w*|hasst|gewohnheit\w*|wohnt|beruf|modell)\b",
            r"|\b(?:preferisc\w*|preferit[oaie]|odia|abitudin\w*|vive|lavoro|modello)\b",
            r"|\b(?:prefere\w*|favori\w*|deteste|habitude\w*|habite|metier|modele)\b",
            r"|\b(?:prefier\w*|favorit[oa]s?|odia|costumbre\w*|vive|trabajo|modelo)\b",
            r")",
        ))
        .expect("valid core_durable_predicate_regex")
    })
}

fn undated_actor_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?:",
            r"妻子|丈夫|老婆|老公|女儿|儿子|父母|爸爸|妈妈|姐姐|妹妹|哥哥|弟弟|宠物",
            r"|\b(?:wife|husband|spouse|daughter|son|mother|father|sister|brother|partner|pet|dog|cat|engineer|doctor|teacher)\b",
            r"|\b(?:ehefrau|ehemann|tochter|sohn|haustier)\b",
            r"|\b(?:moglie|marito|figli[oa]|animale)\b",
            r"|\b(?:epouse|mari|fille|fils|animal)\b",
            r"|\b(?:espos[oa]|hij[oa]|mascota)\b",
            r")",
        ))
        .expect("valid undated_actor_regex")
    })
}

pub fn is_core_durable_predicate(m: &MemoryEntry, folded: &str) -> bool {
    if folded.contains("is looking for a new") || folded.contains("is seeking ") {
        return false;
    }
    if matches!(
        m.temporal_kind.as_str(),
        "standing" | "recurring" | "duration_since"
    ) || ongoing_since_regex().is_match(&m.text)
    {
        return true;
    }
    !folded.is_empty() && core_durable_predicate_regex().is_match(folded)
}

pub fn is_undated_actor_or_identifier(text: &str, folded: &str) -> bool {
    (!folded.is_empty() && undated_actor_regex().is_match(folded))
        || !crate::text_norm::extract_alnum_identifiers(text).is_empty()
}

pub fn today_for_retention(now: i64) -> chrono::NaiveDate {
    if now >= 946_684_800_000 {
        if let chrono::LocalResult::Single(dt) = chrono::Local.timestamp_millis_opt(now) {
            return dt.date_naive();
        }
    }
    chrono::Local::now().date_naive()
}

fn parse_ymd_date(raw: &str) -> Option<chrono::NaiveDate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(trimmed, "%Y/%m/%d"))
        .ok()
}

fn inline_ymd_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b((?:19|20)\d{2})[-/](\d{1,2})[-/](\d{1,2})\b")
            .expect("valid inline_ymd_regex")
    })
}

fn ongoing_since_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:since|as\s+of|starting\s+from)\s+(?:19|20)\d{2}\b|\bfrom\s+(?:19|20)\d{2}(?:[-/]\d{1,2}(?:[-/]\d{1,2})?)?\s+onwards?\b|自\s*(?:19|20)\d{2}|从\s*(?:19|20)\d{2}[^，,。.;；\n]{0,16}(?:起|开始|以来|至今)|(?:19|20)\d{2}(?:[-/年]\d{1,2}(?:[-/月]\d{1,2}[日号]?)?|年)?\s*(?:起|开始|以来)|\bborn\s+in\s+(?:19|20)\d{2}\b|(?:19|20)\d{2}\s*年\s*(?:出生|生于|生人))",
        )
        .expect("valid ongoing_since_regex")
    })
}

pub(crate) fn resolved_event_end_date(m: &MemoryEntry) -> Option<chrono::NaiveDate> {
    if matches!(
        m.temporal_kind.as_str(),
        "duration_since" | "recurring" | "standing"
    ) {
        return None;
    }
    if ongoing_since_regex().is_match(&m.text) {
        return None;
    }
    if !m.event_end_ymd.is_empty() {
        if let Some(d) = parse_ymd_date(&m.event_end_ymd) {
            return Some(d);
        }
    }
    if !m.event_start_ymd.is_empty() {
        if let Some(d) = parse_ymd_date(&m.event_start_ymd) {
            return Some(d);
        }
    }
    let mut latest: Option<chrono::NaiveDate> = None;
    for cap in inline_ymd_regex().captures_iter(&m.text) {
        if let (Ok(y), Ok(mo), Ok(da)) = (
            cap[1].parse::<i32>(),
            cap[2].parse::<u32>(),
            cap[3].parse::<u32>(),
        ) {
            if let Some(d) = chrono::NaiveDate::from_ymd_opt(y, mo, da) {
                latest = Some(latest.map_or(d, |cur| cur.max(d)));
            }
        }
    }
    latest
}

fn is_stale_assistant_boilerplate(m: &MemoryEntry, folded: &str) -> bool {
    if m.user_asserted {
        return false;
    }
    folded.starts_with("assistant recommended")
        || folded.starts_with("assistant suggested")
        || folded.starts_with("assistant listed")
        || folded.starts_with("for the user")
        || folded.starts_with("助手推荐")
        || folded.starts_with("助手建议")
}

pub fn is_protected_memory(m: &MemoryEntry) -> bool {
    if m.usage.retention_protected {
        return true;
    }
    if !m.validity_date.is_empty() {
        return false;
    }
    if !m.is_kv_entry()
        && m.user_asserted
        && m.source_turn_id.is_empty()
        && m.event_start_ymd.is_empty()
    {
        return true;
    }
    let folded = crate::text_norm::fold_for_search(&m.text);
    !folded.is_empty() && protected_fact_regex().is_match(&folded)
}

pub fn is_cross_turn_confirmed(m: &MemoryEntry) -> bool {
    m.usage
        .last_confirmed_at_ms
        .is_some_and(|ts| ts > m.created_at_ms)
}

pub fn last_used(m: &MemoryEntry) -> i64 {
    let confirmed_ts = if is_cross_turn_confirmed(m) {
        m.usage.last_confirmed_at_ms.unwrap_or(0)
    } else {
        0
    };
    m.last_accessed_at_ms
        .max(m.created_at_ms)
        .max(m.updated_at_ms)
        .max(m.usage.last_recalled_at_ms.unwrap_or(0))
        .max(confirmed_ts)
}

fn effective_access_units(m: &MemoryEntry) -> u64 {
    m.usage
        .access_count
        .max(1)
        .saturating_add(u64::from(is_cross_turn_confirmed(m)))
}

pub fn log_score(m: &MemoryEntry, now: i64) -> f64 {
    score(m, now).ln()
}

pub fn score(m: &MemoryEntry, now: i64) -> f64 {
    SCORE_BASELINE
        + (frequency_factor(effective_access_units(m)) - SCORE_BASELINE) * time_factor(m, now)
}

pub fn normalized_hotness(m: &MemoryEntry, now: i64) -> f64 {
    ((score(m, now) - SCORE_BASELINE) / (SCORE_MAX - SCORE_BASELINE)).clamp(0.0, 1.0)
}

pub fn frequency_factor(access_count: u64) -> f64 {
    const CAP: f64 = SCORE_MAX;
    const SCALE: f64 = 6.0;
    1.0 + (CAP - 1.0) * (1.0 - (-((access_count.max(1) - 1) as f64 / SCALE)).exp())
}

pub fn time_factor(m: &MemoryEntry, now: i64) -> f64 {
    const HALF_LIFE_DAYS: f64 = 45.0;
    let days = now.saturating_sub(last_used(m)).max(0) as f64 / 86_400_000.0;
    2.0_f64.powf(-days / HALF_LIFE_DAYS)
}

pub fn compare(a: &MemoryEntry, b: &MemoryEntry, now: i64) -> std::cmp::Ordering {
    log_score(a, now)
        .total_cmp(&log_score(b, now))
        .then_with(|| last_used(a).cmp(&last_used(b)))
        .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        .then_with(|| a.id.cmp(&b.id))
}

pub fn base_retention_tier_at(m: &MemoryEntry, _now: i64, today: chrono::NaiveDate) -> u8 {
    if is_protected_memory(m) {
        return 4;
    }
    let confirmed = is_cross_turn_confirmed(m);
    let folded = crate::text_norm::fold_for_search(&m.text);
    if is_stale_assistant_boilerplate(m, &folded) && m.usage.access_count <= 1 && !confirmed {
        return 0;
    }
    let core_durable = is_core_durable_predicate(m, &folded);
    if let Some(d) = resolved_event_end_date(m) {
        let past_days = today.signed_duration_since(d).num_days();
        if past_days < 0 {
            return 2;
        }
        if past_days <= STALE_EPISODIC_DAYS {
            return if core_durable || m.usage.access_count >= 2 || confirmed {
                2
            } else {
                1
            };
        }
        return if core_durable || m.usage.access_count >= 2 || confirmed {
            2
        } else {
            0
        };
    }
    if core_durable
        || is_undated_actor_or_identifier(&m.text, &folded)
        || m.usage.access_count >= 2
        || confirmed
    {
        2
    } else {
        1
    }
}

pub fn is_tier3_window_eligible(m: &MemoryEntry, now: i64, today: chrono::NaiveDate) -> bool {
    if is_protected_memory(m) {
        return false;
    }
    let confirmed = is_cross_turn_confirmed(m);
    let folded = crate::text_norm::fold_for_search(&m.text);
    if is_stale_assistant_boilerplate(m, &folded) && m.usage.access_count <= 1 && !confirmed {
        return false;
    }
    let anchor = if confirmed {
        m.created_at_ms
            .max(m.usage.last_confirmed_at_ms.unwrap_or(0))
    } else {
        m.created_at_ms
    };
    if now.saturating_sub(anchor) <= FRESH_GRACE_MS {
        return true;
    }
    resolved_event_end_date(m).is_some_and(|d| today.signed_duration_since(d).num_days() <= 7)
}

pub fn retention_tier_at(m: &MemoryEntry, now: i64, today: chrono::NaiveDate) -> u8 {
    if is_protected_memory(m) {
        return 4;
    }
    let confirmed = is_cross_turn_confirmed(m);
    let folded = crate::text_norm::fold_for_search(&m.text);
    if is_stale_assistant_boilerplate(m, &folded) && m.usage.access_count <= 1 && !confirmed {
        return 0;
    }
    if is_tier3_window_eligible(m, now, today) {
        return 3;
    }
    base_retention_tier_at(m, now, today)
}

pub fn retention_tier(m: &MemoryEntry, now: i64) -> u8 {
    retention_tier_at(m, now, today_for_retention(now))
}

pub fn retention_score(m: &MemoryEntry, now: i64, today: chrono::NaiveDate) -> f64 {
    let ev_end = resolved_event_end_date(m);
    let lu = last_used(m);
    let eff_used_ms = match ev_end {
        Some(d) if d <= today => {
            let noon_ms = d
                .and_hms_opt(12, 0, 0)
                .and_then(|dt| chrono::Local.from_local_datetime(&dt).earliest())
                .map_or(lu, |dt| dt.timestamp_millis());
            lu.max(now.min(noon_ms))
        }
        _ => lu,
    };
    let folded = crate::text_norm::fold_for_search(&m.text);
    let half_life_days = if ev_end.is_some_and(|d| d < today)
        && !is_protected_memory(m)
        && !is_core_durable_predicate(m, &folded)
    {
        21.0
    } else {
        60.0
    };
    let days = now.saturating_sub(eff_used_ms).max(0) as f64 / 86_400_000.0;
    SCORE_BASELINE
        + (frequency_factor(effective_access_units(m)) - SCORE_BASELINE)
            * 2.0_f64.powf(-days / half_life_days)
}

pub fn compare_for_retention(
    a: &MemoryEntry,
    b: &MemoryEntry,
    now: i64,
    today: chrono::NaiveDate,
) -> std::cmp::Ordering {
    let a_active = crate::dates::validity_expired(&a.validity_date, today).is_ok_and(|e| !e);
    let b_active = crate::dates::validity_expired(&b.validity_date, today).is_ok_and(|e| !e);
    a_active
        .cmp(&b_active)
        .then_with(|| retention_tier_at(a, now, today).cmp(&retention_tier_at(b, now, today)))
        .then_with(|| {
            base_retention_tier_at(a, now, today).cmp(&base_retention_tier_at(b, now, today))
        })
        .then_with(|| {
            retention_score(a, now, today).total_cmp(&retention_score(b, now, today))
        })
        .then_with(|| last_used(a).cmp(&last_used(b)))
        .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        .then_with(|| a.id.cmp(&b.id))
}

pub fn strongest<'a>(
    sources: impl Iterator<Item = &'a MemoryEntry>,
    now: i64,
) -> Option<&'a MemoryEntry> {
    sources.max_by(|a, b| compare(a, b, now))
}

pub fn enforce_capacity(snapshot: &mut MemorySnapshot) {
    enforce_at(snapshot, now_ms());
}

pub fn enforce_at(snapshot: &mut MemorySnapshot, now: i64) {
    enforce_limit_at(snapshot, now, DEFAULT_MAX_PRIVATE_MEMORIES);
}

pub fn enforce_limit_at(snapshot: &mut MemorySnapshot, now: i64, max_entries: usize) {
    if max_entries > 0 && snapshot.entries.len() > max_entries {
            let today = today_for_retention(now);
            snapshot.entries.retain(|m| {
                !crate::dates::validity_expired(&m.validity_date, today).unwrap_or(false)
            });
            if snapshot.entries.len() > max_entries {
                let tier3_cap = ((max_entries * 15) / 100).clamp(1, 32);
                struct RetentionKey {
                    idx: usize,
                    active: bool,
                    eff_tier: u8,
                    base_tier: u8,
                    eligible_t3: bool,
                    s_ret: f64,
                    lu: i64,
                }
                let mut items: Vec<RetentionKey> = (0..snapshot.entries.len())
                    .map(|idx| {
                        let m = &snapshot.entries[idx];
                        let active = crate::dates::validity_expired(&m.validity_date, today)
                            .is_ok_and(|e| !e);
                        let base_tier = base_retention_tier_at(m, now, today);
                        let eligible_t3 = is_tier3_window_eligible(m, now, today);
                        let s_ret = retention_score(m, now, today);
                        let lu = last_used(m);
                        RetentionKey {
                            idx,
                            active,
                            eff_tier: base_tier,
                            base_tier,
                            eligible_t3,
                            s_ret,
                            lu,
                        }
                    })
                    .collect();
                let mut t3_pos: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(pos, it)| it.eligible_t3.then_some(pos))
                    .collect();
                t3_pos.sort_by(|&pa, &pb| {
                    let a = &items[pa];
                    let b = &items[pb];
                    b.active
                        .cmp(&a.active)
                        .then_with(|| b.base_tier.cmp(&a.base_tier))
                        .then_with(|| b.s_ret.total_cmp(&a.s_ret))
                        .then_with(|| b.lu.cmp(&a.lu))
                        .then_with(|| {
                            snapshot.entries[b.idx]
                                .created_at_ms
                                .cmp(&snapshot.entries[a.idx].created_at_ms)
                        })
                        .then_with(|| snapshot.entries[b.idx].id.cmp(&snapshot.entries[a.idx].id))
                });
                for pos in t3_pos.into_iter().take(tier3_cap) {
                    items[pos].eff_tier = 3;
                }
                items.sort_by(|a, b| {
                    b.active
                        .cmp(&a.active)
                        .then_with(|| b.eff_tier.cmp(&a.eff_tier))
                        .then_with(|| b.base_tier.cmp(&a.base_tier))
                        .then_with(|| b.s_ret.total_cmp(&a.s_ret))
                        .then_with(|| b.lu.cmp(&a.lu))
                        .then_with(|| {
                            snapshot.entries[b.idx]
                                .created_at_ms
                                .cmp(&snapshot.entries[a.idx].created_at_ms)
                        })
                        .then_with(|| snapshot.entries[b.idx].id.cmp(&snapshot.entries[a.idx].id))
                });
                let kept_indices: HashSet<usize> =
                    items[..max_entries].iter().map(|it| it.idx).collect();
                let mut cur_idx = 0usize;
                snapshot.entries.retain(|_| {
                    let idx = cur_idx;
                    cur_idx += 1;
                    kept_indices.contains(&idx)
                });
            }
    }
    snapshot.entries.sort_by(|a, b| a.id.cmp(&b.id));
}
