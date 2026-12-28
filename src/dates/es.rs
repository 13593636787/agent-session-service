use super::common::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};
use std::sync::OnceLock;

fn historical_grammar() -> &'static Regex {
    static GRAMMAR: OnceLock<Regex> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:lunes|martes|miercoles|jueves|viernes|sabado|domingo)";
        let month = r"(?:enero|febrero|marzo|abril|mayo|junio|julio|agosto|septiembre|octubre|noviembre|diciembre|ene|feb|mar|abr|may|jun|jul|ago|sep|sept|oct|nov|dic)";
        let num = r"(?:[0-9]{1,3}|un|uno|una|dos|tres|cuatro|cinco|seis|siete|ocho|nueve|diez|once|doce|trece|catorce|quince|dieciseis|diecisiete|dieciocho|diecinueve|veinte|treinta)";
        let mo = r"(?:este\s+mes|(?:el\s+)?mes\s+pasado|(?:el\s+)?mes\s+antepasado)";
        let part = r"(?:(?:a\s+)?principios|(?:a\s+)?mediados|(?:a\s+)?finales|fin)";
        let tod = r"(?:(?:por\s+la\s+)?(?:manana|tarde|noche))";
        let pattern = format!(
            r"(?ix)
          (?-u:\b)(?P<half_mo_ago>hace\s+(?:medio\s+mes|quince\s+dias))(?-u:\b)
        | (?-u:\b)(?P<half_yr_ago>hace\s+(?:medio\s+ano|seis\s+meses))(?-u:\b)
        | (?-u:\b)(?P<couple_ago>hace\s+(?:un\s+)?par\s+de\s+dias)(?-u:\b)
        | (?-u:\b)hace\s+(?P<ago_n>{num})\s+(?P<ago_unit>dias?|semanas?|mes(?:es)?|anos?)(?-u:\b)
        | (?-u:\b)(?:en\s+los\s+|en\s+las\s+)?ultim[oa]s\s+(?P<recent_n>{num})\s+(?P<recent_unit>dias?|semanas?|mes(?:es)?)(?-u:\b)
        | (?-u:\b)(?P<rel_mo_part>{part})\s+(?:del\s+|de\s+)?(?P<rel_mo_for_part>{mo})(?-u:\b)
        | (?-u:\b)(?P<rel_mo1>{mo})(?:\s+el)?(?:\s+dia)?\s+(?P<rel_md1>[0-9]{{1,2}})(?-u:\b)
        | (?-u:\b)(?:el\s+)?(?:dia\s+)?(?P<rel_md2>[0-9]{{1,2}})\s+(?:del\s+|de\s+)?(?P<rel_mo2>{mo})(?-u:\b)
        | (?-u:\b)(?P<yhalf>primer[oa]?|segund[oa])\s+(?:semestre|mitad)(?:\s+(?:del\s+|de\s+)?(?P<yhalf_yr>este\s+ano|ano\s+pasado|[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<q_ord>primer[oa]?|segund[oa]|tercer[oa]?|cuart[oa]|[1-4][°o]?)\s+trimestre(?:\s+(?:de\s+)?(?P<q_ord_y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?:(?P<qy1>[0-9]{{4}})\s*[-/]?\s*)?q(?P<q_num>[1-4])(?:\s+(?P<qy2>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<rel_q>este\s+trimestre|(?:el\s+)?trimestre\s+pasado)(?-u:\b)
        | (?-u:\b)(?P<day_of_wk>{day})\s+de\s+esta\s+semana(?-u:\b)
        | (?-u:\b)(?P<day_of_last_wk>{day})\s+de\s+la\s+semana\s+pasada(?-u:\b)
        | (?-u:\b)(?P<wknd_p>este\s+fin\s+de\s+semana|(?:el\s+)?fin\s+de\s+semana\s+pasado)(?-u:\b)
        | (?-u:\b)(?:el\s+)?(?P<last_day>{day})\s+pasado(?-u:\b)
        | (?-u:\b)(?P<d>[0-9]{{1,2}})\s+de\s+(?P<m>{month})\.?(?:\s+(?:de\s+)?(?P<y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<mp>{part})\s+de\s+(?P<m_only>{month})\.?(?:\s+(?:de\s+)?(?P<my>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<m_yr_m>{month})\.?\s+(?:de\s+)?(?P<m_yr_y>[0-9]{{4}})(?-u:\b)
        | (?-u:\b)en\s+(?P<in_m>{month})(?-u:\b)
        | (?-u:\b)en\s+(?:el\s+ano\s+)?(?P<in_y>20[0-9]{{2}})(?-u:\b)
        | (?-u:\b)(?P<relative>anteayer(?:\s+{tod})?|ayer(?:\s+{tod})?|anoche|esta\s+manana|esta\s+tarde|esta\s+noche|hace\s+un\s+rato|hace\s+un\s+momento|hoy(?:\s+{tod})?|esta\s+semana|la\s+semana\s+antepasada|semana\s+antepasada|la\s+semana\s+pasada|semana\s+pasada|este\s+mes|el\s+mes\s+antepasado|mes\s+antepasado|el\s+mes\s+pasado|mes\s+pasado|este\s+ano|el\s+ano\s+antepasado|ano\s+antepasado|el\s+ano\s+pasado|ano\s+pasado)(?-u:\b)
        | (?-u:\b)(?:el\s+)?dia\s+(?P<short_d>[0-9]{{1,2}})(?-u:\b)
        | (?-u:\b)(?:el\s+)?(?P<bare_wd>{day})(?-u:\b)"
        );
        Regex::new(&pattern).expect("valid es historical grammar")
    })
}

fn es_part(raw: &str) -> &'static str {
    if raw.contains("principio") {
        "early"
    } else if raw.contains("mediado") {
        "mid"
    } else {
        "late"
    }
}

fn es_month_sub(raw: &str) -> u32 {
    if raw.contains("antepasado") {
        2
    } else if raw.contains("pasado") {
        1
    } else {
        0
    }
}

fn es_quarter_ord(raw: &str) -> Option<u32> {
    if raw.starts_with("primer") || raw.starts_with('1') {
        Some(1)
    } else if raw.starts_with("segund") || raw.starts_with('2') {
        Some(2)
    } else if raw.starts_with("tercer") || raw.starts_with('3') {
        Some(3)
    } else if raw.starts_with("cuart") || raw.starts_with('4') {
        Some(4)
    } else {
        None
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
        let u = if unit.starts_with("dia") {
            "day"
        } else if unit.starts_with("semana") {
            "week"
        } else if unit.starts_with("mes") {
            "month"
        } else if unit.starts_with("ano") {
            "year"
        } else {
            return None;
        };
        return past_duration(today, count, u);
    }
    if let Some(unit) = text("recent_unit") {
        let count = parse_word_number(text("recent_n")?)?;
        let u = if unit.starts_with("dia") {
            "day"
        } else if unit.starts_with("semana") {
            "week"
        } else if unit.starts_with("mes") {
            "month"
        } else {
            return None;
        };
        return recent_duration(today, count, u);
    }
    if let (Some(p), Some(mo)) = (text("rel_mo_part"), text("rel_mo_for_part")) {
        return past_month_offset(today, es_month_sub(mo), None, Some(es_part(p)));
    }
    if let (Some(mo), Some(d)) = (
        text("rel_mo1").or_else(|| text("rel_mo2")),
        text("rel_md1").or_else(|| text("rel_md2")),
    ) {
        return past_month_offset(today, es_month_sub(mo), Some(d.parse().ok()?), None);
    }
    if let Some(h) = text("yhalf") {
        let (y, cur) = match text("yhalf_yr") {
            Some("ano pasado") => (today.year() - 1, false),
            Some("este ano") | None => (today.year(), true),
            Some(other) => {
                let parsed = other.parse::<i32>().ok()?;
                (parsed, parsed == today.year())
            }
        };
        let win = half_year_window(y, h.starts_with("primer"))?;
        return if cur {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(ord) = text("q_ord") {
        let q = es_quarter_ord(ord)?;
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
        return past_quarter_offset(today, u32::from(rq.contains("pasado")));
    }
    if let Some(wd) = text("day_of_wk") {
        return week(today, 0, Some(wd));
    }
    if let Some(wd) = text("day_of_last_wk") {
        return week(today, 1, Some(wd));
    }
    if let Some(p) = text("wknd_p") {
        return week(today, u64::from(p.contains("pasado")), Some("末"));
    }
    if let Some(wd) = text("last_day") {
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
        return past_month_only(today, month, y_opt, Some(es_part(mp)));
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
        "hoy" | "esta manana" | "esta tarde" | "esta noche" | "hace un rato"
        | "hace un momento" => prev(0),
        "ayer" | "anoche" => prev(1),
        "anteayer" => prev(2),
        "esta semana" => week(today, 0, None),
        "la semana pasada" | "semana pasada" => week(today, 1, None),
        "la semana antepasada" | "semana antepasada" => week(today, 2, None),
        "este mes" => past_month_offset(today, 0, None, None),
        "el mes pasado" | "mes pasado" => past_month_offset(today, 1, None, None),
        "el mes antepasado" | "mes antepasado" => past_month_offset(today, 2, None, None),
        "este ano" => clamp_to_today(calendar_year(today.year())?, today),
        "el ano pasado" | "ano pasado" => calendar_year(today.year() - 1),
        "el ano antepasado" | "ano antepasado" => calendar_year(today.year() - 2),
        other if other.starts_with("hoy ") => prev(0),
        other if other.starts_with("ayer ") => prev(1),
        other if other.starts_with("anteayer ") => prev(2),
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

struct EsValidityGrammar {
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

fn validity_grammar() -> &'static EsValidityGrammar {
    static GRAMMAR: OnceLock<EsValidityGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:lunes|martes|miercoles|jueves|viernes|sabado|domingo)";
        let month = r"(?:enero|febrero|marzo|abril|mayo|junio|julio|agosto|septiembre|octubre|noviembre|diciembre|ene|feb|mar|abr|may|jun|jul|ago|sep|sept|oct|nov|dic)";
        let num = r"(?:[0-9]{1,4}|un|uno|una|dos|tres|cuatro|cinco|seis|siete|ocho|nueve|diez|once|doce|trece|catorce|quince|dieciseis|diecisiete|dieciocho|diecinueve|veinte|treinta)";
        let part = r"(?:(?:a\s+)?principios|(?:a\s+)?mediados|(?:a\s+)?finales|fin)";
        let rel_mo = r"(?:este\s+mes|(?:el\s+)?proximo\s+mes|(?:el\s+)?mes\s+que\s+viene)";
        EsValidityGrammar {
            week_day: Regex::new(&format!(
                r"^(?:(?P<period>este|proximo)\s+(?P<d1>{day})|(?P<d2>{day})\s+(?P<period2>proximo|que\s+viene|de\s+la\s+proxima\s+semana|de\s+la\s+semana\s+que\s+viene|de\s+esta\s+semana)|(?P<bare>{day}))$"
            ))
            .expect("valid es_week_day"),
            offset: Regex::new(&format!(
                r"^(?:proxim[oa]s\s+)?(?P<n>{num})\s+(?P<unit>dias?|semanas?|mes(?:es)?|trimestres?|anos?)(?:\s+despues)?$"
            ))
            .expect("valid es_offset"),
            rel_month_day: Regex::new(&format!(
                r"^(?:(?P<p1>{rel_mo})(?:\s+el)?(?:\s+dia)?\s+(?P<d1>[0-9]{{1,2}})|(?:el\s+)?(?:dia\s+)?(?P<d2>[0-9]{{1,2}})\s+(?:del\s+|de\s+)?(?P<p2>{rel_mo}))$"
            ))
            .expect("valid es_rel_month_day"),
            rel_month_part: Regex::new(&format!(
                r"^(?P<mp>{part})\s+(?:del\s+|de\s+)?(?P<mo>{rel_mo})$"
            ))
            .expect("valid es_rel_month_part"),
            quarter_ord: Regex::new(
                r"^(?P<q>primer[oa]?|segund[oa]|tercer[oa]?|cuart[oa]|[1-4][°o]?)\s+trimestre(?:\s+(?:de\s+)?(?P<y>[0-9]{4}))?$",
            )
            .expect("valid es_quarter_ord"),
            year_half: Regex::new(
                r"^(?P<h>primer[oa]?|segund[oa])\s+(?:semestre|mitad)(?:\s+(?:del\s+|de\s+)?(?P<y>este\s+ano|proximo\s+ano|ano\s+que\s+viene|[0-9]{4}))?$",
            )
            .expect("valid es_year_half"),
            year_part: Regex::new(
                r"^(?P<p>(?:a\s+)?principios|(?:a\s+)?mediados|(?:a\s+)?finales|fin)\s+(?:del\s+|de\s+)?(?P<y>este\s+ano|proximo\s+ano|ano\s+que\s+viene|[0-9]{4})$",
            )
            .expect("valid es_year_part"),
            day_month: Regex::new(&format!(
                r"^(?P<d>[0-9]{{1,2}})\s+de\s+(?P<m>{month})\.?(?:\s+(?:de\s+)?(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid es_day_month"),
            month_only: Regex::new(&format!(
                r"^(?:(?P<mp>{part})\s+de\s+)?(?P<m>{month})\.?(?:\s+(?:de\s+)?(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid es_month_only"),
            bare_day: Regex::new(r"^(?:el\s+)?dia\s+(?P<d>[0-9]{1,2})$")
                .expect("valid es_bare_day"),
        }
    })
}

pub(crate) fn parse_validity(
    folded: &str,
    today: NaiveDate,
    anchor: NaiveDate,
) -> Option<NaiveDate> {
    match folded {
        "hoy" | "esta manana" | "esta tarde" | "esta noche" | "fin del dia" | "fin de dia"
        | "todo el dia" => {
            return Some(today);
        }
        "pasado manana" => return today.checked_add_days(Days::new(2)),
        "manana" | "manana por la manana" | "manana por la tarde" | "manana por la noche"
        | "manana manana" | "manana tarde" | "manana noche" => {
            return today.checked_add_days(Days::new(1));
        }
        "esta semana" | "este fin de semana" | "fin de semana" | "fin de esta semana" => {
            return future_week_day(today, 0, None);
        }
        "la proxima semana"
        | "proxima semana"
        | "la semana que viene"
        | "semana que viene"
        | "el proximo fin de semana"
        | "proximo fin de semana"
        | "fin de semana que viene"
        | "fin de la proxima semana" => return future_week_day(today, 1, None),
        "este mes"
        | "fin de mes"
        | "a fin de mes"
        | "a finales de mes"
        | "finales de mes"
        | "fin del mes"
        | "a fin del mes"
        | "al final del mes" => {
            return month_end(today.year(), today.month());
        }
        "principios de mes" | "a principios de mes" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 10)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 10);
        }
        "mediados de mes" | "a mediados de mes" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 20)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 20);
        }
        "el proximo mes"
        | "proximo mes"
        | "el mes que viene"
        | "mes que viene"
        | "a fin del proximo mes"
        | "a finales del proximo mes"
        | "a fin del mes que viene"
        | "a finales del mes que viene" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return month_end(next.year(), next.month());
        }
        "este trimestre" | "fin de trimestre" | "fin del trimestre" => {
            return future_rel_quarter(today, 0);
        }
        "el proximo trimestre" | "proximo trimestre" | "trimestre que viene" => {
            return future_rel_quarter(today, 1);
        }
        "este ano"
        | "fin de ano"
        | "a fin de ano"
        | "a finales de ano"
        | "finales de ano"
        | "fin del ano"
        | "a fin del ano"
        | "al final del ano" => {
            return NaiveDate::from_ymd_opt(today.year(), 12, 31);
        }
        "el proximo ano" | "proximo ano" | "el ano que viene" | "ano que viene" => {
            return NaiveDate::from_ymd_opt(today.year() + 1, 12, 31);
        }
        "medio mes" | "quince dias" => return today.checked_add_days(Days::new(15)),
        "medio ano" | "seis meses" => return today.checked_add_months(Months::new(6)),
        "un par de dias" | "par de dias" => return today.checked_add_days(Days::new(2)),
        "unos dias" | "algunos dias" | "pocos dias" => return today.checked_add_days(Days::new(7)),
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
        let weeks = if period.contains("proximo")
            || period.contains("proxima")
            || period.contains("que viene")
        {
            1
        } else {
            0
        };
        return future_week_day(today, weeks, Some(wd));
    }
    if let Some(c) = g.offset.captures(folded) {
        let count = parse_word_number(&c["n"])?;
        let unit = match &c["unit"] {
            u if u.starts_with("dia") => "day",
            u if u.starts_with("semana") => "week",
            u if u.starts_with("mes") => "month",
            u if u.starts_with("trimestre") => "quarter",
            u if u.starts_with("ano") => "year",
            _ => return None,
        };
        return future_duration(today, count, unit);
    }
    if let Some(c) = g.rel_month_day.captures(folded) {
        let p = c.name("p1").or_else(|| c.name("p2"))?.as_str();
        let dom: u32 = c.name("d1").or_else(|| c.name("d2"))?.as_str().parse().ok()?;
        let base = if p.contains("proximo") || p.contains("que viene") {
            today.with_day(1)?.checked_add_months(Months::new(1))?
        } else {
            today.with_day(1)?
        };
        return NaiveDate::from_ymd_opt(base.year(), base.month(), dom);
    }
    if let Some(c) = g.rel_month_part.captures(folded) {
        let mo = &c["mo"];
        let base = if mo.contains("proximo") || mo.contains("que viene") {
            today.with_day(1)?.checked_add_months(Months::new(1))?
        } else {
            today.with_day(1)?
        };
        return month_part_end(base.year(), base.month(), Some(es_part(&c["mp"])));
    }
    if let Some(c) = g.quarter_ord.captures(folded) {
        let q = es_quarter_ord(&c["q"])?;
        let y_opt = c.name("y").and_then(|m| m.as_str().parse().ok());
        return future_abs_quarter(anchor, q, y_opt);
    }
    if let Some(c) = g.year_half.captures(folded) {
        let yr = match c.name("y").map(|m| m.as_str()) {
            Some("proximo ano") | Some("ano que viene") => today.year() + 1,
            Some("este ano") | None => today.year(),
            Some(other) => other.parse().ok()?,
        };
        return if c["h"].starts_with("primer") {
            NaiveDate::from_ymd_opt(yr, 6, 30)
        } else {
            NaiveDate::from_ymd_opt(yr, 12, 31)
        };
    }
    if let Some(c) = g.year_part.captures(folded) {
        let yr = match &c["y"] {
            "este ano" => today.year(),
            "proximo ano" | "ano que viene" => today.year() + 1,
            other => other.parse().ok()?,
        };
        return match es_part(&c["p"]) {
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
        let part = c.name("mp").map(|m| es_part(m.as_str()));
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
