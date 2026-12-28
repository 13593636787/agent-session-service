use super::common::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};
use std::sync::OnceLock;

fn historical_grammar() -> &'static Regex {
    static GRAMMAR: OnceLock<Regex> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonntag)";
        let month = r"(?:januar|februar|marz|maerz|april|mai|juni|juli|august|september|oktober|november|dezember|jan|feb|apr|jun|jul|aug|sep|sept|okt|nov|dez)";
        let num = r"(?:[0-9]{1,3}|ein|eine|einen|einem|einer|zwei|drei|vier|funf|fuenf|sechs|sieben|acht|neun|zehn|elf|zwolf|zwoelf|dreizehn|vierzehn|funfzehn|fuenfzehn|sechzehn|siebzehn|achtzehn|neunzehn|zwanzig|dreissig)";
        let wk = r"(?:vorletzte[nr]?\s+woche|letzte[nr]?\s+woche|diese[r]?\s+woche)";
        let mo = r"(?:vorletzte[nrs]?\s+monats?|letzte[nrs]?\s+monats?|diese[nrs]?\s+monats?)";
        let part = r"(?:anfang|mitte|ende)";
        let tod = r"(?:morgen|fruh|frueh|vormittag|mittag|nachmittag|abend|nacht)";
        let pattern = format!(
            r"(?ix)
          (?-u:\b)(?P<half_mo_ago>vor\s+(?:einem\s+)?halben\s+monat)(?-u:\b)
        | (?-u:\b)(?P<half_yr_ago>vor\s+(?:einem\s+)?halben\s+jahr)(?-u:\b)
        | (?-u:\b)(?P<couple_ago>vor\s+(?:ein\s+)?paar\s+tagen)(?-u:\b)
        | (?-u:\b)vor\s+(?P<ago_n>{num})\s+(?P<ago_unit>tag(?:en)?|wochen?|monat(?:en)?|jahr(?:en)?)(?-u:\b)
        | (?-u:\b)(?:in\s+den\s+|im\s+)?letzten\s+(?P<recent_half_mo>halben\s+monat)(?-u:\b)
        | (?-u:\b)(?:in\s+den\s+|im\s+)?letzten\s+(?P<recent_half_yr>halben\s+jahr)(?-u:\b)
        | (?-u:\b)(?:in\s+den\s+)?(?:letzten|vergangenen)\s+(?P<recent_n>{num})\s+(?P<recent_unit>tag(?:en)?|wochen?|monat(?:en)?)(?-u:\b)
        | (?-u:\b)(?P<rel_mo_part>{part})\s+(?:des\s+)?(?P<rel_mo_for_part>{mo})(?-u:\b)
        | (?-u:\b)(?P<rel_mo1>{mo})(?:\s+am)?\s+(?P<rel_md1>[0-9]{{1,2}})\.(?-u:\b)
        | (?-u:\b)(?:am\s+)?(?P<rel_md2>[0-9]{{1,2}})\.\s+(?:des\s+)?(?P<rel_mo2>{mo})(?-u:\b)
        | (?-u:\b)(?P<yhalf>erste[ns]?|zweite[ns]?|1\.|2\.)\s+(?:halfte|haelfte|halbjahr)(?:\s+(?:des\s+jahres\s+)?(?P<yhalf_yr>dieses\s+jahres|letzten\s+jahres|[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<q_ord>erste[ns]?|zweite[ns]?|dritte[ns]?|vierte[ns]?|[1-4]\.)\s+quartal(?:\s+(?P<q_ord_y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?:(?P<qy1>[0-9]{{4}})\s*[-/]?\s*)?q(?P<q_num>[1-4])(?:\s+(?P<qy2>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<rel_q>diese[ms]?|letzte[nsm]?)\s+quartal(?-u:\b)
        | (?-u:\b)(?P<week_first>{wk})\s+(?:am\s+)?(?P<day_after>{day})(?-u:\b)
        | (?-u:\b)(?P<day_first>{day})\s+(?:der\s+)?(?P<week_after>{wk})(?-u:\b)
        | (?-u:\b)(?P<wknd_p>diese[ms]?|letzte[nsm]?|vergangene[nsm]?)\s+wochenende(?-u:\b)
        | (?-u:\b)letzte[nr]?\s+(?P<last_day>{day})(?-u:\b)
        | (?-u:\b)(?P<d>[0-9]{{1,2}})\.\s*(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<mp>{part})\s+(?P<m_only>{month})\.?(?:\s+(?P<my>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<m_yr_m>{month})\.?\s+(?P<m_yr_y>[0-9]{{4}})(?-u:\b)
        | (?-u:\b)im\s+(?P<in_m>{month})(?-u:\b)
        | (?-u:\b)im\s+jahr(?:e)?\s+(?P<in_y>20[0-9]{{2}})(?-u:\b)
        | (?-u:\b)(?P<relative>vorvorgestern(?:\s+{tod})?|vorgestern(?:\s+{tod})?|gestern(?:\s+{tod})?|heute(?:\s+{tod})?|gerade\s+eben|vorhin|diese\s+woche|vorletzte\s+woche|letzte\s+woche|diese[nr]?\s+monat|vorletzte[nr]?\s+monat|letzte[nr]?\s+monat|dieses\s+jahr|vorletztes\s+jahr|letztes\s+jahr)(?-u:\b)
        | (?-u:\b)am\s+(?P<short_d>[0-9]{{1,2}})\.(?:\s|$)
        | (?-u:\b)(?:am\s+)?(?P<bare_wd>{day})(?-u:\b)"
        );
        Regex::new(&pattern).expect("valid de historical grammar")
    })
}

fn de_part(raw: &str) -> &'static str {
    match raw.trim() {
        "anfang" => "early",
        "mitte" => "mid",
        _ => "late",
    }
}

fn de_month_sub(raw: &str) -> u32 {
    if raw.starts_with("vorletz") {
        2
    } else if raw.starts_with("letz") {
        1
    } else {
        0
    }
}

fn de_quarter_ord(raw: &str) -> Option<u32> {
    if raw.starts_with("erst") || raw == "1." {
        Some(1)
    } else if raw.starts_with("zweit") || raw == "2." {
        Some(2)
    } else if raw.starts_with("dritt") || raw == "3." {
        Some(3)
    } else if raw.starts_with("viert") || raw == "4." {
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
        let u = if unit.starts_with("tag") {
            "day"
        } else if unit.starts_with("woche") {
            "week"
        } else if unit.starts_with("monat") {
            "month"
        } else if unit.starts_with("jahr") {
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
        let u = if unit.starts_with("tag") {
            "day"
        } else if unit.starts_with("woche") {
            "week"
        } else if unit.starts_with("monat") {
            "month"
        } else {
            return None;
        };
        return recent_duration(today, count, u);
    }
    if let (Some(p), Some(mo)) = (text("rel_mo_part"), text("rel_mo_for_part")) {
        return past_month_offset(today, de_month_sub(mo), None, Some(de_part(p)));
    }
    if let (Some(mo), Some(d)) = (
        text("rel_mo1").or_else(|| text("rel_mo2")),
        text("rel_md1").or_else(|| text("rel_md2")),
    ) {
        return past_month_offset(today, de_month_sub(mo), Some(d.parse().ok()?), None);
    }
    if let Some(h) = text("yhalf") {
        let (y, cur) = match text("yhalf_yr") {
            Some("letzten jahres") => (today.year() - 1, false),
            Some("dieses jahres") | None => (today.year(), true),
            Some(other) => {
                let parsed = other.parse::<i32>().ok()?;
                (parsed, parsed == today.year())
            }
        };
        let win = half_year_window(y, h.starts_with("erst") || h == "1.")?;
        return if cur {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(ord) = text("q_ord") {
        let q = de_quarter_ord(ord)?;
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
        return past_quarter_offset(today, u32::from(rq.starts_with("letz")));
    }
    for (period, wd) in [("week_first", "day_after"), ("week_after", "day_first")] {
        if let Some(p) = text(period) {
            let prev = if p.starts_with("vor") {
                2
            } else if p.starts_with("letz") {
                1
            } else {
                0
            };
            return week(today, prev, text(wd));
        }
    }
    if let Some(p) = text("wknd_p") {
        return week(today, u64::from(!p.starts_with("dies")), Some("末"));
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
        return past_month_only(today, month, y_opt, Some(de_part(mp)));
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
        "heute" | "gerade eben" | "vorhin" => prev(0),
        "gestern" => prev(1),
        "vorgestern" => prev(2),
        "vorvorgestern" => prev(3),
        "diese woche" => week(today, 0, None),
        "letzte woche" => week(today, 1, None),
        "vorletzte woche" => week(today, 2, None),
        "diesen monat" | "dieser monat" => past_month_offset(today, 0, None, None),
        "letzten monat" | "letzter monat" => past_month_offset(today, 1, None, None),
        "vorletzten monat" | "vorletzter monat" => past_month_offset(today, 2, None, None),
        "dieses jahr" => clamp_to_today(calendar_year(today.year())?, today),
        "letztes jahr" => calendar_year(today.year() - 1),
        "vorletztes jahr" => calendar_year(today.year() - 2),
        other if other.starts_with("heute ") => prev(0),
        other if other.starts_with("gestern ") => prev(1),
        other if other.starts_with("vorgestern ") => prev(2),
        other if other.starts_with("vorvorgestern ") => prev(3),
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

struct DeValidityGrammar {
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

fn validity_grammar() -> &'static DeValidityGrammar {
    static GRAMMAR: OnceLock<DeValidityGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonntag)";
        let month = r"(?:januar|februar|marz|maerz|april|mai|juni|juli|august|september|oktober|november|dezember|jan|feb|apr|jun|jul|aug|sep|sept|okt|nov|dez)";
        let num = r"(?:[0-9]{1,4}|ein|eine|einen|einem|einer|zwei|drei|vier|funf|fuenf|sechs|sieben|acht|neun|zehn|elf|zwolf|zwoelf|dreizehn|vierzehn|funfzehn|fuenfzehn|sechzehn|siebzehn|achtzehn|neunzehn|zwanzig|dreissig)";
        let part = r"(?:anfang|mitte|ende)";
        let rel_mo = r"(?:diese[nrs]?\s+monats?|(?:nachste|naechste)[nrs]?\s+monats?|(?:ubernachste|uebernaechste)[nrs]?\s+monats?)";
        DeValidityGrammar {
            week_day: Regex::new(&format!(
                r"^(?:(?P<period>diese[nr]?|nachste[nr]?|naechste[nr]?|(?:ubernachste|uebernaechste)[nr]?\s+woche|(?:nachste|naechste)[nr]?\s+woche|diese[r]?\s+woche)\s+(?:am\s+)?(?P<d1>{day})|(?P<d2>{day})\s+(?:der\s+)?(?P<period2>(?:ubernachste|uebernaechste)[nr]?\s+woche|(?:nachste|naechste)[nr]?\s+woche|diese[r]?\s+woche)|(?P<bare>{day}))$"
            ))
            .expect("valid de_week_day"),
            offset: Regex::new(&format!(
                r"^(?:(?:nachste|naechste)[nr]?\s+)?(?P<n>{num})\s+(?P<unit>tag(?:e|en)?|woche[n]?|monat(?:e|en)?|quartal(?:e|en)?|jahr(?:e|en)?)(?:\s+(?:spater|spaeter))?$"
            ))
            .expect("valid de_offset"),
            rel_month_day: Regex::new(&format!(
                r"^(?:(?P<p1>{rel_mo})(?:\s+am)?\s+(?P<d1>[0-9]{{1,2}})\.?|(?:am\s+)?(?P<d2>[0-9]{{1,2}})\.?\s+(?:des\s+)?(?P<p2>{rel_mo}))$"
            ))
            .expect("valid de_rel_month_day"),
            rel_month_part: Regex::new(&format!(
                r"^(?P<mp>{part})\s+(?:des\s+)?(?P<mo>{rel_mo})$"
            ))
            .expect("valid de_rel_month_part"),
            quarter_ord: Regex::new(
                r"^(?P<q>erste[ns]?|zweite[ns]?|dritte[ns]?|vierte[ns]?|[1-4]\.)\s+quartal(?:\s+(?P<y>[0-9]{4}))?$",
            )
            .expect("valid de_quarter_ord"),
            year_half: Regex::new(
                r"^(?P<h>erste[ns]?|zweite[ns]?|1\.|2\.)\s+(?:halfte|haelfte|halbjahr)(?:\s+(?:des\s+jahres\s+)?(?P<y>dieses\s+jahres|nachsten\s+jahres|naechsten\s+jahres|[0-9]{4}))?$",
            )
            .expect("valid de_year_half"),
            year_part: Regex::new(
                r"^(?P<p>anfang|mitte|ende)\s+(?:des\s+jahres\s+)?(?P<y>dieses\s+jahres|nachsten\s+jahres|naechsten\s+jahres|[0-9]{4})$",
            )
            .expect("valid de_year_part"),
            day_month: Regex::new(&format!(
                r"^(?P<d>[0-9]{{1,2}})\.\s*(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid de_day_month"),
            month_only: Regex::new(&format!(
                r"^(?:(?P<mp>{part})\s+)?(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid de_month_only"),
            bare_day: Regex::new(r"^(?P<d>[0-9]{1,2})\.$").expect("valid de_bare_day"),
        }
    })
}

pub(crate) fn parse_validity(
    folded: &str,
    today: NaiveDate,
    anchor: NaiveDate,
) -> Option<NaiveDate> {
    match folded {
        "heute" | "heute morgen" | "heute fruh" | "heute frueh" | "heute vormittag"
        | "heute mittag" | "heute nachmittag" | "heute abend" | "heute nacht" | "ganztagig" => {
            return Some(today);
        }
        "morgen" | "morgen fruh" | "morgen frueh" | "morgen vormittag" | "morgen mittag"
        | "morgen nachmittag" | "morgen abend" | "morgen nacht" => {
            return today.checked_add_days(Days::new(1));
        }
        "ubermorgen" | "uebermorgen" => return today.checked_add_days(Days::new(2)),
        "uberubermorgen" | "ueberuebermorgen" => return today.checked_add_days(Days::new(3)),
        "diese woche" | "dieses wochenende" | "wochenende" | "ende der woche"
        | "ende dieser woche" => return future_week_day(today, 0, None),
        "nachste woche" | "naechste woche" | "nachstes wochenende" | "naechstes wochenende"
        | "ende nachster woche" | "ende naechster woche" => return future_week_day(today, 1, None),
        "ubernachste woche" | "uebernaechste woche" | "ubernachstes wochenende"
        | "uebernaechstes wochenende" => return future_week_day(today, 2, None),
        "diesen monat" | "dieser monat" | "ende des monats" | "ende diesen monats"
        | "ende dieses monats" | "monatsende" => return month_end(today.year(), today.month()),
        "anfang des monats" | "monatsanfang" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 10)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 10);
        }
        "mitte des monats" | "monatsmitte" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 20)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 20);
        }
        "nachsten monat" | "nachster monat" | "naechsten monat" | "naechster monat"
        | "ende nachsten monats" | "ende naechsten monats" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return month_end(next.year(), next.month());
        }
        "ubernachsten monat" | "ubernachster monat" | "uebernaechsten monat"
        | "uebernaechster monat" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(2))?;
            return month_end(next.year(), next.month());
        }
        "dieses quartal" | "ende des quartals" => return future_rel_quarter(today, 0),
        "nachstes quartal" | "naechstes quartal" => return future_rel_quarter(today, 1),
        "ubernachstes quartal" | "uebernaechstes quartal" => return future_rel_quarter(today, 2),
        "dieses jahr" | "ende des jahres" | "ende dieses jahres" | "jahresende" => {
            return NaiveDate::from_ymd_opt(today.year(), 12, 31);
        }
        "nachstes jahr" | "naechstes jahr" | "ende nachsten jahres" | "ende naechsten jahres" => {
            return NaiveDate::from_ymd_opt(today.year() + 1, 12, 31);
        }
        "ubernachstes jahr" | "uebernaechstes jahr" => {
            return NaiveDate::from_ymd_opt(today.year() + 2, 12, 31);
        }
        "ein halber monat" | "einen halben monat" | "einem halben monat" | "halben monat" => {
            return today.checked_add_days(Days::new(15));
        }
        "ein halbes jahr" | "halbes jahr" | "einem halben jahr" | "halben jahr" => {
            return today.checked_add_months(Months::new(6));
        }
        "ein paar tage" | "ein paar tagen" | "paar tage" | "paar tagen" => {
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
        let weeks = if period.starts_with("ubernachste") || period.starts_with("uebernaechste") {
            2
        } else if period.starts_with("nachste") || period.starts_with("naechste") {
            1
        } else {
            0
        };
        return future_week_day(today, weeks, Some(wd));
    }
    if let Some(c) = g.offset.captures(folded) {
        let count = parse_word_number(&c["n"])?;
        let unit = match &c["unit"] {
            u if u.starts_with("tag") => "day",
            u if u.starts_with("woche") => "week",
            u if u.starts_with("monat") => "month",
            u if u.starts_with("quartal") => "quarter",
            u if u.starts_with("jahr") => "year",
            _ => return None,
        };
        return future_duration(today, count, unit);
    }
    if let Some(c) = g.rel_month_day.captures(folded) {
        let p = c.name("p1").or_else(|| c.name("p2"))?.as_str();
        let dom: u32 = c.name("d1").or_else(|| c.name("d2"))?.as_str().parse().ok()?;
        let add = if p.starts_with("ubernachst") || p.starts_with("uebernaechst") {
            2
        } else if p.starts_with("nachst") || p.starts_with("naechst") {
            1
        } else {
            0
        };
        let base = today.with_day(1)?.checked_add_months(Months::new(add))?;
        return NaiveDate::from_ymd_opt(base.year(), base.month(), dom);
    }
    if let Some(c) = g.rel_month_part.captures(folded) {
        let mo = &c["mo"];
        let add = if mo.starts_with("ubernachst") || mo.starts_with("uebernaechst") {
            2
        } else if mo.starts_with("nachst") || mo.starts_with("naechst") {
            1
        } else {
            0
        };
        let base = today.with_day(1)?.checked_add_months(Months::new(add))?;
        return month_part_end(base.year(), base.month(), Some(de_part(&c["mp"])));
    }
    if let Some(c) = g.quarter_ord.captures(folded) {
        let q = de_quarter_ord(&c["q"])?;
        let y_opt = c.name("y").and_then(|m| m.as_str().parse().ok());
        return future_abs_quarter(anchor, q, y_opt);
    }
    if let Some(c) = g.year_half.captures(folded) {
        let yr = match c.name("y").map(|m| m.as_str()) {
            Some("nachsten jahres") | Some("naechsten jahres") => today.year() + 1,
            Some("dieses jahres") | None => today.year(),
            Some(other) => other.parse().ok()?,
        };
        return if c["h"].starts_with("erst") || &c["h"] == "1." {
            NaiveDate::from_ymd_opt(yr, 6, 30)
        } else {
            NaiveDate::from_ymd_opt(yr, 12, 31)
        };
    }
    if let Some(c) = g.year_part.captures(folded) {
        let yr = match &c["y"] {
            "dieses jahres" => today.year(),
            "nachsten jahres" | "naechsten jahres" => today.year() + 1,
            other => other.parse().ok()?,
        };
        return match de_part(&c["p"]) {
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
        let part = c.name("mp").map(|m| de_part(m.as_str()));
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
