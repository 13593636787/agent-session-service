use super::common::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};
use std::sync::OnceLock;

fn historical_grammar() -> &'static Regex {
    static GRAMMAR: OnceLock<Regex> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:lunedi|martedi|mercoledi|giovedi|venerdi|sabato|domenica)";
        let full_month = r"(?:gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|agosto|settembre|ottobre|novembre|dicembre)";
        let month = r"(?:gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|agosto|settembre|ottobre|novembre|dicembre|gen|feb|mar|apr|mag|giu|lug|ago|set|ott|nov|dic)";
        let num = r"(?:[0-9]{1,3}|un|uno|una|due|tre|quattro|cinque|sei|sette|otto|nove|dieci|undici|dodici|tredici|quattordici|quindici|sedici|diciassette|diciotto|diciannove|venti|trenta)";
        let mo = r"(?:questo\s+mese|(?:il\s+)?mese\s+scorso|scorso\s+mese)";
        let part = r"(?:(?:all'|a\s+)?inizio|(?:a\s+)?meta|(?:alla\s+|a\s+)?fine)";
        let tod = r"(?:mattina|pomeriggio|sera|notte)";
        let pattern = format!(
            r"(?ix)
          (?-u:\b)(?P<half_mo_ago>mezzo\s+mese\s+fa)(?-u:\b)
        | (?-u:\b)(?P<half_yr_ago>mezzo\s+anno\s+fa)(?-u:\b)
        | (?-u:\b)(?P<couple_ago>(?:un\s+)?paio\s+di\s+giorni\s+fa)(?-u:\b)
        | (?-u:\b)(?P<ago_n>{num})\s+(?P<ago_unit>giorn[oi]|settiman[ae]|mes[ei]|ann[oi])\s+fa(?-u:\b)
        | (?-u:\b)(?:nell'|nel\s+)?ultimo\s+(?P<recent_half_mo>mezzo\s+mese)(?-u:\b)
        | (?-u:\b)(?:nell'|nel\s+)?ultimo\s+(?P<recent_half_yr>mezzo\s+anno)(?-u:\b)
        | (?-u:\b)(?:negli\s+|nelle\s+)?(?:ultim[ie]|scors[ie])\s+(?P<recent_n>{num})\s+(?P<recent_unit>giorn[oi]|settiman[ae]|mes[ei])(?-u:\b)
        | (?-u:\b)(?P<rel_mo_part>{part})\s+(?:del\s+|di\s+)?(?P<rel_mo_for_part>{mo})(?-u:\b)
        | (?-u:\b)(?P<rel_mo1>{mo})(?:\s+il|\s+giorno)?\s+(?P<rel_md1>[0-9]{{1,2}})(?-u:\b)
        | (?-u:\b)(?:il\s+)?(?:giorno\s+)?(?P<rel_md2>[0-9]{{1,2}})\s+(?:del\s+|di\s+)?(?P<rel_mo2>{mo})(?-u:\b)
        | (?-u:\b)(?P<yhalf>prim[oa]|second[oa])\s+(?:semestre|meta)(?:\s+(?:del\s+|dell'|di\s+)?(?P<yhalf_yr>quest'anno|anno\s+scorso|[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<q_ord>primo|secondo|terzo|quarto|[1-4][°o]?)\s+trimestre(?:\s+(?:del\s+)?(?P<q_ord_y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?:(?P<qy1>[0-9]{{4}})\s*[-/]?\s*)?q(?P<q_num>[1-4])(?:\s+(?P<qy2>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<rel_q>questo\s+trimestre|(?:il\s+)?trimestre\s+scorso|scorso\s+trimestre)(?-u:\b)
        | (?-u:\b)(?P<day_of_wk>{day})\s+di\s+questa\s+settimana(?-u:\b)
        | (?-u:\b)(?P<day_of_last_wk>{day})\s+della\s+settimana\s+scorsa(?-u:\b)
        | (?-u:\b)(?P<wknd_p>questo\s+(?:fine\s+settimana|weekend)|(?:il\s+)?(?:fine\s+settimana|weekend)\s+scorso|scorso\s+(?:fine\s+settimana|weekend))(?-u:\b)
        | (?-u:\b)(?P<last_day>{day})\s+scors[oa](?-u:\b)
        | (?-u:\b)scors[oa]\s+(?P<last_day2>{day})(?-u:\b)
        | (?-u:\b)(?P<d>[0-9]{{1,2}})\s+(?P<m>{month})(?:\s+(?P<y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<mp>{part})\s+(?:di\s+)?(?P<m_only>{month})(?:\s+(?P<my>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<m_yr_m>{month})\s+(?P<m_yr_y>[0-9]{{4}})(?-u:\b)
        | (?-u:\b)(?:a|in|nel\s+mese\s+di)\s+(?P<in_m>{full_month})(?-u:\b)
        | (?-u:\b)nel\s+(?P<in_y>20[0-9]{{2}})(?-u:\b)
        | (?-u:\b)(?P<relative>l'altro\s+ieri(?:\s+{tod})?|altro\s+ieri(?:\s+{tod})?|ieri(?:\s+{tod})?|stamattina|stasera|stanotte|poco\s+fa|oggi(?:\s+{tod})?|questa\s+settimana|la\s+settimana\s+scorsa|settimana\s+scorsa|questo\s+mese|il\s+mese\s+scorso|mese\s+scorso|quest'anno|questo\s+anno|l'anno\s+scorso|anno\s+scorso)(?-u:\b)
        | (?-u:\b)il\s+(?P<short_d>[0-9]{{1,2}})(?-u:\b)
        | (?-u:\b)(?P<bare_wd>{day})(?-u:\b)"
        );
        Regex::new(&pattern).expect("valid it historical grammar")
    })
}

fn it_part(raw: &str) -> &'static str {
    if raw.contains("inizio") {
        "early"
    } else if raw.contains("meta") {
        "mid"
    } else {
        "late"
    }
}

fn it_quarter_ord(raw: &str) -> Option<u32> {
    match raw {
        "primo" | "1" | "1°" | "1o" => Some(1),
        "secondo" | "2" | "2°" | "2o" => Some(2),
        "terzo" | "3" | "3°" | "3o" => Some(3),
        "quarto" | "4" | "4°" | "4o" => Some(4),
        _ => None,
    }
}

fn parse_historical_capture(
    c: &Captures<'_>,
    today: NaiveDate,
    range_start: Option<NaiveDate>,
) -> Option<DateWindow> {
    let text = |name| c.name(name).map(|m| m.as_str());
    if text("half_mo_ago").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_days(Days::new(16))?,
            end: today.checked_sub_days(Days::new(14))?,
        });
    }
    if text("half_yr_ago").is_some() {
        let start = today.with_day(1)?.checked_sub_months(Months::new(6))?;
        return month_start_window(start);
    }
    if text("couple_ago").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_days(Days::new(3))?,
            end: today.checked_sub_days(Days::new(1))?,
        });
    }
    if let Some(unit) = text("ago_unit") {
        let count = parse_word_number(text("ago_n")?)?;
        let u = if unit.starts_with("giorn") {
            "day"
        } else if unit.starts_with("settiman") {
            "week"
        } else if unit.starts_with("mes") {
            "month"
        } else if unit.starts_with("ann") {
            "year"
        } else {
            return None;
        };
        return past_duration(today, count, u);
    }
    if text("recent_half_mo").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_days(Days::new(15))?,
            end: today,
        });
    }
    if text("recent_half_yr").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_months(Months::new(6))?,
            end: today,
        });
    }
    if let Some(unit) = text("recent_unit") {
        let count = parse_word_number(text("recent_n")?)?;
        let u = if unit.starts_with("giorn") {
            "day"
        } else if unit.starts_with("settiman") {
            "week"
        } else if unit.starts_with("mes") {
            "month"
        } else {
            return None;
        };
        return recent_duration(today, count, u);
    }
    if let (Some(p), Some(mo)) = (text("rel_mo_part"), text("rel_mo_for_part")) {
        let sub = u32::from(mo.contains("scors"));
        return past_month_offset(today, sub, None, Some(it_part(p)));
    }
    if let (Some(mo), Some(d)) = (
        text("rel_mo1").or_else(|| text("rel_mo2")),
        text("rel_md1").or_else(|| text("rel_md2")),
    ) {
        let sub = u32::from(mo.contains("scors"));
        return past_month_offset(today, sub, Some(d.parse().ok()?), None);
    }
    if let Some(h) = text("yhalf") {
        let (y, cur) = match text("yhalf_yr") {
            Some("anno scorso") => (today.year() - 1, false),
            Some("quest'anno") | None => (today.year(), true),
            Some(other) => {
                let parsed = other.parse::<i32>().ok()?;
                (parsed, parsed == today.year())
            }
        };
        let win = half_year_window(y, h.starts_with("prim"))?;
        return if cur {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(ord) = text("q_ord") {
        let q = it_quarter_ord(ord)?;
        let y_opt = text("q_ord_y").and_then(|v| v.parse().ok());
        return past_abs_quarter(today, q, y_opt);
    }
    if let Some(qn) = text("q_num") {
        let q: u32 = qn.parse().ok()?;
        let y_opt = text("qy1")
            .or_else(|| text("qy2"))
            .and_then(|v| v.parse().ok());
        return past_abs_quarter(today, q, y_opt);
    }
    if let Some(rq) = text("rel_q") {
        return past_quarter_offset(today, u32::from(rq.contains("scors")));
    }
    if let Some(wd) = text("day_of_wk") {
        return week(today, 0, Some(wd));
    }
    if let Some(wd) = text("day_of_last_wk") {
        return week(today, 1, Some(wd));
    }
    if let Some(p) = text("wknd_p") {
        return week(today, u64::from(p.contains("scors")), Some("末"));
    }
    if let Some(wd) = text("last_day").or_else(|| text("last_day2")) {
        return prev_weekday_strict(today, wd);
    }
    if let (Some(d), Some(m)) = (text("d"), text("m")) {
        let month = parse_named_month(m)?;
        let dom: u32 = d.parse().ok()?;
        if let Some(y) = text("y") {
            return Some(day(NaiveDate::from_ymd_opt(y.parse().ok()?, month, dom)?));
        }
        return past_month_day(today, month, dom, range_start);
    }
    if let (Some(mp), Some(m)) = (text("mp"), text("m_only")) {
        let month = parse_named_month(m)?;
        let y_opt = text("my").and_then(|v| v.parse().ok());
        return past_month_only(today, month, y_opt, Some(it_part(mp)));
    }
    if let (Some(m), Some(y)) = (text("m_yr_m"), text("m_yr_y")) {
        return past_month_only(today, parse_named_month(m)?, Some(y.parse().ok()?), None);
    }
    if let Some(m) = text("in_m") {
        return past_month_only(today, parse_named_month(m)?, None, None);
    }
    if let Some(y) = text("in_y") {
        let yr: i32 = y.parse().ok()?;
        let win = calendar_year(yr)?;
        return if yr == today.year() {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(sd) = text("short_d") {
        return past_short_day(today, sd.parse().ok()?, range_start);
    }
    if let Some(bw) = text("bare_wd") {
        return bare_past_weekday(today, bw);
    }
    let rel = text("relative")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let prev = |n| Some(day(today.checked_sub_days(Days::new(n))?));
    match rel.as_str() {
        "oggi" | "stamattina" | "stasera" | "stanotte" | "poco fa" => prev(0),
        "ieri" => prev(1),
        "l'altro ieri" | "altro ieri" => prev(2),
        "questa settimana" => week(today, 0, None),
        "la settimana scorsa" | "settimana scorsa" => week(today, 1, None),
        "questo mese" => past_month_offset(today, 0, None, None),
        "il mese scorso" | "mese scorso" => past_month_offset(today, 1, None, None),
        "quest'anno" | "questo anno" => clamp_to_today(calendar_year(today.year())?, today),
        "l'anno scorso" | "anno scorso" => calendar_year(today.year() - 1),
        other if other.starts_with("oggi ") => prev(0),
        other if other.starts_with("ieri ") => prev(1),
        other if other.starts_with("l'altro ieri ") || other.starts_with("altro ieri ") => prev(2),
        _ => None,
    }
}

pub(crate) fn collect_historical(
    folded: &str,
    char_map: &[(usize, usize)],
    today: NaiveDate,
    strict: bool,
) -> std::result::Result<Vec<RawSpan>, ()> {
    let mut found = Vec::<(usize, usize, RawSpan)>::new();
    for c in historical_grammar().captures_iter(folded) {
        let Some(m) = c.get(0) else {
            continue;
        };
        let range_start = found
            .last()
            .filter(|(_, end, _)| range_separator(&folded[*end..m.start()]))
            .map(|(_, _, s)| s.window.start);
        let Some(window) = parse_historical_capture(&c, today, range_start) else {
            if strict {
                return Err(());
            }
            continue;
        };
        let Some((orig_start, orig_end)) = map_norm_span(folded, char_map, m.start(), m.end())
        else {
            continue;
        };
        found.push((
            m.start(),
            m.end(),
            RawSpan {
                orig_start,
                orig_end,
                window,
            },
        ));
    }
    Ok(found.into_iter().map(|(_, _, s)| s).collect())
}

struct ItValidityGrammar {
    week_day: Regex,
    offset: Regex,
    rel_month_day: Regex,
    rel_month_part: Regex,
    quarter_ord: Regex,
    year_half: Regex,
    year_part: Regex,
    day_month: Regex,
    month_only: Regex,
    bare_day: Regex,
}

fn validity_grammar() -> &'static ItValidityGrammar {
    static GRAMMAR: OnceLock<ItValidityGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:lunedi|martedi|mercoledi|giovedi|venerdi|sabato|domenica)";
        let month = r"(?:gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|agosto|settembre|ottobre|novembre|dicembre|gen|feb|mar|apr|mag|giu|lug|ago|set|ott|nov|dic)";
        let num = r"(?:[0-9]{1,4}|un|uno|una|due|tre|quattro|cinque|sei|sette|otto|nove|dieci|undici|dodici|tredici|quattordici|quindici|sedici|diciassette|diciotto|diciannove|venti|trenta)";
        let part = r"(?:(?:all'|a\s+)?inizio|(?:a\s+)?meta|(?:alla\s+|a\s+)?fine)";
        let rel_mo = r"(?:questo\s+mese|(?:il\s+)?prossimo\s+mese|mese\s+prossimo)";
        ItValidityGrammar {
            week_day: Regex::new(&format!(
                r"^(?:(?P<period>quest[oa]|prossim[oa])\s+(?P<d1>{day})|(?P<d2>{day})\s+(?P<period2>prossim[oa]|della\s+prossima\s+settimana|di\s+questa\s+settimana)|(?P<bare>{day}))$"
            ))
            .expect("valid it_week_day"),
            offset: Regex::new(&format!(
                r"^(?:prossim[ie]\s+)?(?P<n>{num})\s+(?P<unit>giorn[oi]|settiman[ae]|mes[ei]|trimestr[ei]|ann[oi])(?:\s+dopo)?$"
            ))
            .expect("valid it_offset"),
            rel_month_day: Regex::new(&format!(
                r"^(?:(?P<p1>{rel_mo})(?:\s+il|\s+giorno)?\s+(?P<d1>[0-9]{{1,2}})|(?:il\s+)?(?:giorno\s+)?(?P<d2>[0-9]{{1,2}})\s+(?:del\s+|di\s+)?(?P<p2>{rel_mo}))$"
            ))
            .expect("valid it_rel_month_day"),
            rel_month_part: Regex::new(&format!(
                r"^(?P<mp>{part})\s+(?:del\s+|di\s+)?(?P<mo>{rel_mo})$"
            ))
            .expect("valid it_rel_month_part"),
            quarter_ord: Regex::new(
                r"^(?P<q>primo|secondo|terzo|quarto|[1-4][°o]?)\s+trimestre(?:\s+(?:del\s+)?(?P<y>[0-9]{4}))?$",
            )
            .expect("valid it_quarter_ord"),
            year_half: Regex::new(
                r"^(?P<h>prim[oa]|second[oa])\s+(?:semestre|meta)(?:\s+(?:del\s+|dell'|di\s+)?(?P<y>quest'anno|anno\s+prossimo|prossimo\s+anno|[0-9]{4}))?$",
            )
            .expect("valid it_year_half"),
            year_part: Regex::new(
                r"^(?P<p>(?:all'|a\s+)?inizio|(?:a\s+)?meta|(?:alla\s+|a\s+)?fine)\s+(?:del\s+|dell')?(?P<y>quest'anno|anno\s+prossimo|prossimo\s+anno|[0-9]{4})$",
            )
            .expect("valid it_year_part"),
            day_month: Regex::new(&format!(
                r"^(?P<d>[0-9]{{1,2}})\s+(?P<m>{month})(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid it_day_month"),
            month_only: Regex::new(&format!(
                r"^(?:(?P<mp>{part})\s+(?:di\s+)?)?(?P<m>{month})(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid it_month_only"),
            bare_day: Regex::new(r"^(?:il\s+|giorno\s+)(?P<d>[0-9]{1,2})$")
                .expect("valid it_bare_day"),
        }
    })
}

pub(crate) fn parse_validity(
    folded: &str,
    today: NaiveDate,
    anchor: NaiveDate,
) -> Option<NaiveDate> {
    match folded {
        "oggi" | "stamattina" | "stasera" | "stanotte" | "fine giornata" | "fine della giornata"
        | "oggi mattina" | "oggi pomeriggio" | "oggi sera" | "oggi notte" | "tutto il giorno" => {
            return Some(today);
        }
        "domani" | "domani mattina" | "domani pomeriggio" | "domani sera" | "domani notte" => {
            return today.checked_add_days(Days::new(1));
        }
        "dopodomani" => return today.checked_add_days(Days::new(2)),
        "questa settimana"
        | "questo fine settimana"
        | "fine settimana"
        | "questo weekend"
        | "weekend"
        | "fine della settimana" => return future_week_day(today, 0, None),
        "la prossima settimana"
        | "prossima settimana"
        | "settimana prossima"
        | "il prossimo fine settimana"
        | "prossimo fine settimana"
        | "fine settimana prossimo"
        | "prossimo weekend"
        | "fine della prossima settimana" => return future_week_day(today, 1, None),
        "questo mese"
        | "fine mese"
        | "fine del mese"
        | "a fine mese"
        | "alla fine del mese" => {
            return month_end(today.year(), today.month());
        }
        "inizio mese" | "inizio del mese" | "a inizio mese" | "all'inizio del mese" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 10)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 10);
        }
        "meta mese" | "meta del mese" | "a meta mese" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 20)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 20);
        }
        "il prossimo mese" | "prossimo mese" | "mese prossimo" | "fine del prossimo mese" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return month_end(next.year(), next.month());
        }
        "questo trimestre" | "fine trimestre" | "fine del trimestre" => {
            return future_rel_quarter(today, 0);
        }
        "il prossimo trimestre" | "prossimo trimestre" | "trimestre prossimo" => {
            return future_rel_quarter(today, 1);
        }
        "quest'anno"
        | "questo anno"
        | "fine anno"
        | "fine dell'anno"
        | "a fine anno"
        | "alla fine dell'anno" => {
            return NaiveDate::from_ymd_opt(today.year(), 12, 31);
        }
        "l'anno prossimo" | "anno prossimo" | "prossimo anno" | "il prossimo anno" => {
            return NaiveDate::from_ymd_opt(today.year() + 1, 12, 31);
        }
        "mezzo mese" | "quindici giorni" => return today.checked_add_days(Days::new(15)),
        "mezzo anno" | "sei mesi" => return today.checked_add_months(Months::new(6)),
        "un paio di giorni" | "paio di giorni" => return today.checked_add_days(Days::new(2)),
        "qualche giorno" | "alcuni giorni" | "pochi giorni" => {
            return today.checked_add_days(Days::new(7));
        }
        _ => {}
    }

    let g = validity_grammar();
    if let Some(c) = g.week_day.captures(folded) {
        if let Some(bare) = c.name("bare") {
            return future_weekday(anchor, weekday_offset(bare.as_str())?);
        }
        let period = c
            .name("period")
            .or_else(|| c.name("period2"))?
            .as_str();
        let day_name = c.name("d1").or_else(|| c.name("d2"))?.as_str();
        let wd = weekday_offset(day_name)?;
        let weeks = if period.contains("prossim") { 1 } else { 0 };
        return future_week_day(today, weeks, Some(wd));
    }
    if let Some(c) = g.offset.captures(folded) {
        let count = parse_word_number(&c["n"])?;
        let unit = match &c["unit"] {
            u if u.starts_with("giorn") => "day",
            u if u.starts_with("settiman") => "week",
            u if u.starts_with("mes") => "month",
            u if u.starts_with("trimestr") => "quarter",
            u if u.starts_with("ann") => "year",
            _ => return None,
        };
        return future_duration(today, count, unit);
    }
    if let Some(c) = g.rel_month_day.captures(folded) {
        let p = c.name("p1").or_else(|| c.name("p2"))?.as_str();
        let dom: u32 = c.name("d1").or_else(|| c.name("d2"))?.as_str().parse().ok()?;
        let base = if p.contains("prossimo") {
            today.with_day(1)?.checked_add_months(Months::new(1))?
        } else {
            today.with_day(1)?
        };
        return NaiveDate::from_ymd_opt(base.year(), base.month(), dom);
    }
    if let Some(c) = g.rel_month_part.captures(folded) {
        let base = if c["mo"].contains("prossimo") {
            today.with_day(1)?.checked_add_months(Months::new(1))?
        } else {
            today.with_day(1)?
        };
        return month_part_end(base.year(), base.month(), Some(it_part(&c["mp"])));
    }
    if let Some(c) = g.quarter_ord.captures(folded) {
        let q = it_quarter_ord(&c["q"])?;
        let y_opt = c.name("y").and_then(|m| m.as_str().parse().ok());
        return future_abs_quarter(anchor, q, y_opt);
    }
    if let Some(c) = g.year_half.captures(folded) {
        let yr = match c.name("y").map(|m| m.as_str()) {
            Some("anno prossimo") | Some("prossimo anno") => today.year() + 1,
            Some("quest'anno") | None => today.year(),
            Some(other) => other.parse().ok()?,
        };
        return if c["h"].starts_with("prim") {
            NaiveDate::from_ymd_opt(yr, 6, 30)
        } else {
            NaiveDate::from_ymd_opt(yr, 12, 31)
        };
    }
    if let Some(c) = g.year_part.captures(folded) {
        let yr = match &c["y"] {
            "quest'anno" => today.year(),
            "anno prossimo" | "prossimo anno" => today.year() + 1,
            other => other.parse().ok()?,
        };
        return match it_part(&c["p"]) {
            "early" => NaiveDate::from_ymd_opt(yr, 1, 31),
            "mid" => NaiveDate::from_ymd_opt(yr, 6, 30),
            _ => NaiveDate::from_ymd_opt(yr, 12, 31),
        };
    }
    if let Some(c) = g.day_month.captures(folded) {
        let month = parse_named_month(&c["m"])?;
        let dom: u32 = c["d"].parse().ok()?;
        return if let Some(y) = c.name("y") {
            NaiveDate::from_ymd_opt(y.as_str().parse().ok()?, month, dom)
        } else {
            future_month_day(anchor, month, dom)
        };
    }
    if let Some(c) = g.month_only.captures(folded) {
        let month = parse_named_month(&c["m"])?;
        let part = c.name("mp").map(|m| it_part(m.as_str()));
        return if let Some(y) = c.name("y") {
            month_part_end(y.as_str().parse().ok()?, month, part)
        } else {
            future_month_period(anchor, month, part)
        };
    }
    if let Some(c) = g.bare_day.captures(folded) {
        return future_bare_day(anchor, c["d"].parse().ok()?);
    }
    None
}
