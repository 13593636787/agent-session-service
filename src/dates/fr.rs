use super::common::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};
use std::sync::OnceLock;

fn historical_grammar() -> &'static Regex {
    static GRAMMAR: OnceLock<Regex> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:lundi|mardi|mercredi|jeudi|vendredi|samedi|dimanche)";
        let month = r"(?:janvier|fevrier|mars|avril|mai|juin|juillet|aout|septembre|octobre|novembre|decembre|janv|fevr|avr|juil|sept|oct|nov|dec)";
        let num = r"(?:[0-9]{1,3}|un|une|deux|trois|quatre|cinq|six|sept|huit|neuf|dix|onze|douze|treize|quatorze|quinze|seize|dix-sept|dix-huit|dix-neuf|vingt|trente)";
        let mo = r"(?:ce\s+mois(?:-ci)?|(?:le\s+)?mois\s+dernier)";
        let part = r"(?:(?:au\s+|en\s+)?debut|(?:a\s+la\s+)?mi|(?:a\s+la\s+|en\s+)?fin)";
        let tod = r"(?:matin|apres-midi|soir|nuit)";
        let pattern = format!(
            r"(?ix)
          (?-u:\b)(?P<half_mo_ago>il\s+y\s+a\s+(?:un\s+demi-mois|quinze\s+jours))(?-u:\b)
        | (?-u:\b)(?P<half_yr_ago>il\s+y\s+a\s+(?:six\s+mois|un\s+demi-an))(?-u:\b)
        | (?-u:\b)(?P<couple_ago>il\s+y\s+a\s+(?:quelques|deux\s+ou\s+trois)\s+jours)(?-u:\b)
        | (?-u:\b)il\s+y\s+a\s+(?P<ago_n>{num})\s+(?P<ago_unit>jours?|semaines?|mois|ans?|annees?)(?-u:\b)
        | (?-u:\b)(?:ces|les)\s+(?P<recent_n>{num})\s+dernier(?:s|es)?\s+(?P<recent_unit>jours?|semaines?|mois)(?-u:\b)
        | (?-u:\b)(?:au\s+cours\s+des|durant\s+les|pendant\s+les)\s+(?P<recent_n2>{num})\s+dernier(?:s|es)?\s+(?P<recent_unit2>jours?|semaines?|mois)(?-u:\b)
        | (?-u:\b)(?P<rel_mo_part>{part})(?:\s+|-)(?:du\s+|de\s+)?(?P<rel_mo_for_part>{mo})(?-u:\b)
        | (?-u:\b)(?P<rel_mo1>{mo})(?:\s+le)?\s+(?P<rel_md1>[0-9]{{1,2}})(?:er)?(?-u:\b)
        | (?-u:\b)(?:le\s+)?(?P<rel_md2>[0-9]{{1,2}})(?:er)?\s+(?:du\s+|de\s+)?(?P<rel_mo2>{mo})(?-u:\b)
        | (?-u:\b)(?P<yhalf>premier|premiere|second|seconde|deuxieme|1er|2e)\s+(?:semestre|moitie)(?:\s+(?:de\s+)?(?P<yhalf_yr>cette\s+annee|l'an\s+dernier|l'annee\s+derniere|[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<q_ord>premier|deuxieme|troisieme|quatrieme|1er|[2-4]e)\s+trimestre(?:\s+(?:de\s+)?(?P<q_ord_y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?:(?P<qy1>[0-9]{{4}})\s*[-/]?\s*)?q(?P<q_num>[1-4])(?:\s+(?P<qy2>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<rel_q>ce\s+trimestre|(?:le\s+)?trimestre\s+dernier)(?-u:\b)
        | (?-u:\b)(?P<day_of_wk>{day})\s+de\s+cette\s+semaine(?-u:\b)
        | (?-u:\b)(?P<day_of_last_wk>{day})\s+de\s+la\s+semaine\s+derniere(?-u:\b)
        | (?-u:\b)(?P<wknd_p>ce\s+week-?end|(?:le\s+)?week-?end\s+dernier)(?-u:\b)
        | (?-u:\b)(?P<last_day>{day})\s+dernier(?-u:\b)
        | (?-u:\b)(?P<d>[0-9]{{1,2}})(?:er)?\s+(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<mp>{part})(?:\s+|-)(?:de\s+|d')?(?P<m_only>{month})\.?(?:\s+(?P<my>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<m_yr_m>{month})\.?\s+(?P<m_yr_y>[0-9]{{4}})(?-u:\b)
        | (?-u:\b)(?:en|au\s+mois\s+d[e'])\s*(?P<in_m>{month})(?-u:\b)
        | (?-u:\b)en\s+(?P<in_y>20[0-9]{{2}})(?-u:\b)
        | (?-u:\b)(?P<relative>avant-hier(?:\s+{tod})?|hier(?:\s+{tod})?|aujourd'hui(?:\s+{tod})?|aujourdhui(?:\s+{tod})?|ce\s+matin|cet\s+apres-midi|ce\s+soir|cette\s+nuit|tout\s+a\s+l'heure|a\s+l'instant|cette\s+semaine|la\s+semaine\s+d'avant|la\s+semaine\s+derniere|semaine\s+derniere|ce\s+mois-ci|ce\s+mois|le\s+mois\s+d'avant|le\s+mois\s+dernier|mois\s+dernier|cette\s+annee|l'an\s+dernier|an\s+dernier|l'annee\s+derniere|annee\s+derniere)(?-u:\b)
        | (?-u:\b)le\s+(?P<short_d>[0-9]{{1,2}})(?:er)?(?-u:\b)
        | (?-u:\b)(?P<bare_wd>{day})(?-u:\b)"
        );
        Regex::new(&pattern).expect("valid fr historical grammar")
    })
}

fn fr_part(raw: &str) -> &'static str {
    if raw.contains("debut") {
        "early"
    } else if raw.contains("mi") {
        "mid"
    } else {
        "late"
    }
}

fn fr_quarter_ord(raw: &str) -> Option<u32> {
    match raw {
        "premier" | "1er" => Some(1),
        "deuxieme" | "2e" => Some(2),
        "troisieme" | "3e" => Some(3),
        "quatrieme" | "4e" => Some(4),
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
        let u = if unit.starts_with("jour") {
            "day"
        } else if unit.starts_with("semaine") {
            "week"
        } else if unit == "mois" {
            "month"
        } else if unit.starts_with("an") {
            "year"
        } else {
            return None;
        };
        return past_duration(today, count, u);
    }
    if let Some(unit) = text("recent_unit").or_else(|| text("recent_unit2")) {
        let count = parse_word_number(text("recent_n").or_else(|| text("recent_n2"))?)?;
        let u = if unit.starts_with("jour") {
            "day"
        } else if unit.starts_with("semaine") {
            "week"
        } else if unit == "mois" {
            "month"
        } else {
            return None;
        };
        return recent_duration(today, count, u);
    }
    if let (Some(p), Some(mo)) = (text("rel_mo_part"), text("rel_mo_for_part")) {
        let sub = u32::from(mo.contains("dernier"));
        return past_month_offset(today, sub, None, Some(fr_part(p)));
    }
    if let (Some(mo), Some(d)) = (
        text("rel_mo1").or_else(|| text("rel_mo2")),
        text("rel_md1").or_else(|| text("rel_md2")),
    ) {
        let sub = u32::from(mo.contains("dernier"));
        return past_month_offset(today, sub, Some(d.parse().ok()?), None);
    }
    if let Some(h) = text("yhalf") {
        let (y, cur) = match text("yhalf_yr") {
            Some("l'an dernier") | Some("l'annee derniere") => (today.year() - 1, false),
            Some("cette annee") | None => (today.year(), true),
            Some(other) => {
                let parsed = other.parse::<i32>().ok()?;
                (parsed, parsed == today.year())
            }
        };
        let win = half_year_window(y, h.starts_with("prem") || h == "1er")?;
        return if cur {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(ord) = text("q_ord") {
        let q = fr_quarter_ord(ord)?;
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
        return past_quarter_offset(today, u32::from(rq.contains("dernier")));
    }
    if let Some(wd) = text("day_of_wk") {
        return week(today, 0, Some(wd));
    }
    if let Some(wd) = text("day_of_last_wk") {
        return week(today, 1, Some(wd));
    }
    if let Some(p) = text("wknd_p") {
        return week(today, u64::from(p.contains("dernier")), Some("末"));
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
        return past_month_only(today, month, y_opt, Some(fr_part(mp)));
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
        "aujourd'hui" | "aujourdhui" | "ce matin" | "cet apres-midi" | "ce soir" | "cette nuit"
        | "tout a l'heure" | "a l'instant" => prev(0),
        "hier" => prev(1),
        "avant-hier" => prev(2),
        "cette semaine" => week(today, 0, None),
        "la semaine derniere" | "semaine derniere" => week(today, 1, None),
        "la semaine d'avant" => week(today, 2, None),
        "ce mois-ci" | "ce mois" => past_month_offset(today, 0, None, None),
        "le mois dernier" | "mois dernier" => past_month_offset(today, 1, None, None),
        "le mois d'avant" => past_month_offset(today, 2, None, None),
        "cette annee" => clamp_to_today(calendar_year(today.year())?, today),
        "l'an dernier" | "an dernier" | "l'annee derniere" | "annee derniere" => {
            calendar_year(today.year() - 1)
        }
        other if other.starts_with("aujourd'hui ") || other.starts_with("aujourdhui ") => prev(0),
        other if other.starts_with("hier ") => prev(1),
        other if other.starts_with("avant-hier ") => prev(2),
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

struct FrValidityGrammar {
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

fn validity_grammar() -> &'static FrValidityGrammar {
    static GRAMMAR: OnceLock<FrValidityGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:lundi|mardi|mercredi|jeudi|vendredi|samedi|dimanche)";
        let month = r"(?:janvier|fevrier|mars|avril|mai|juin|juillet|aout|septembre|octobre|novembre|decembre|janv|fevr|avr|juil|sept|oct|nov|dec)";
        let num = r"(?:[0-9]{1,4}|un|une|deux|trois|quatre|cinq|six|sept|huit|neuf|dix|onze|douze|treize|quatorze|quinze|seize|dix-sept|dix-huit|dix-neuf|vingt|trente)";
        let part = r"(?:(?:au\s+|en\s+)?debut|(?:a\s+la\s+)?mi|(?:a\s+la\s+|en\s+)?fin)";
        let rel_mo = r"(?:ce\s+mois(?:-ci)?|(?:le\s+)?mois\s+prochain)";
        FrValidityGrammar {
            week_day: Regex::new(&format!(
                r"^(?:(?P<period>ce|prochain)\s+(?P<d1>{day})|(?P<d2>{day})\s+(?P<period2>prochain|de\s+la\s+semaine\s+prochaine|de\s+cette\s+semaine)|(?P<bare>{day}))$"
            ))
            .expect("valid fr_week_day"),
            offset: Regex::new(&format!(
                r"^(?:prochains?\s+|prochaines?\s+)?(?P<n>{num})\s+(?P<unit>jours?|semaines?|mois|trimestres?|ans?|annees?)(?:\s+plus\s+tard)?$"
            ))
            .expect("valid fr_offset"),
            rel_month_day: Regex::new(&format!(
                r"^(?:(?P<p1>{rel_mo})(?:\s+le)?\s+(?P<d1>[0-9]{{1,2}})(?:er)?|(?:le\s+)?(?P<d2>[0-9]{{1,2}})(?:er)?\s+(?:du\s+|de\s+)?(?P<p2>{rel_mo}))$"
            ))
            .expect("valid fr_rel_month_day"),
            rel_month_part: Regex::new(&format!(
                r"^(?P<mp>{part})(?:\s+|-)(?:du\s+|de\s+)?(?P<mo>{rel_mo})$"
            ))
            .expect("valid fr_rel_month_part"),
            quarter_ord: Regex::new(
                r"^(?P<q>premier|deuxieme|troisieme|quatrieme|1er|[2-4]e)\s+trimestre(?:\s+(?:de\s+)?(?P<y>[0-9]{4}))?$",
            )
            .expect("valid fr_quarter_ord"),
            year_half: Regex::new(
                r"^(?P<h>premier|premiere|second|seconde|deuxieme|1er|2e)\s+(?:semestre|moitie)(?:\s+(?:de\s+)?(?P<y>cette\s+annee|l'an\s+prochain|l'annee\s+prochaine|[0-9]{4}))?$",
            )
            .expect("valid fr_year_half"),
            year_part: Regex::new(
                r"^(?P<p>(?:au\s+|en\s+)?debut|(?:a\s+la\s+)?mi|(?:a\s+la\s+|en\s+)?fin)(?:\s+|-)(?:de\s+|d')?(?P<y>cette\s+annee|l'an\s+prochain|l'annee\s+prochaine|[0-9]{4})$",
            )
            .expect("valid fr_year_part"),
            day_month: Regex::new(&format!(
                r"^(?P<d>[0-9]{{1,2}})(?:er)?\s+(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid fr_day_month"),
            month_only: Regex::new(&format!(
                r"^(?:(?P<mp>{part})(?:\s+|-)(?:de\s+|du\s+|d')?)?(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid fr_month_only"),
            bare_day: Regex::new(r"^(?:le\s+)?(?P<d>[0-9]{1,2})er$").expect("valid fr_bare_day"),
        }
    })
}

pub(crate) fn parse_validity(
    folded: &str,
    today: NaiveDate,
    anchor: NaiveDate,
) -> Option<NaiveDate> {
    match folded {
        "aujourd'hui" | "aujourdhui" | "ce matin" | "cet apres-midi" | "ce soir" | "cette nuit"
        | "fin de journee" | "fin de la journee" | "toute la journee" => return Some(today),
        "demain" | "demain matin" | "demain apres-midi" | "demain soir" | "demain nuit" => {
            return today.checked_add_days(Days::new(1));
        }
        "apres-demain" | "apres demain" => return today.checked_add_days(Days::new(2)),
        "cette semaine" | "ce week-end" | "ce weekend" | "week-end" | "weekend"
        | "fin de semaine" | "fin de la semaine" => return future_week_day(today, 0, None),
        "la semaine prochaine"
        | "semaine prochaine"
        | "le week-end prochain"
        | "week-end prochain"
        | "weekend prochain"
        | "fin de semaine prochaine"
        | "fin de la semaine prochaine" => return future_week_day(today, 1, None),
        "ce mois"
        | "ce mois-ci"
        | "fin du mois"
        | "fin de mois"
        | "en fin de mois"
        | "a la fin du mois" => {
            return month_end(today.year(), today.month());
        }
        "debut du mois" | "debut de mois" | "en debut de mois" | "au debut du mois" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 10)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 10);
        }
        "mi-mois" | "milieu du mois" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 20)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 20);
        }
        "le mois prochain" | "mois prochain" | "fin du mois prochain" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return month_end(next.year(), next.month());
        }
        "ce trimestre" | "fin de trimestre" | "fin du trimestre" => {
            return future_rel_quarter(today, 0);
        }
        "le trimestre prochain" | "trimestre prochain" => return future_rel_quarter(today, 1),
        "cette annee"
        | "fin d'annee"
        | "en fin d'annee"
        | "fin de l'annee"
        | "a la fin de l'annee" => {
            return NaiveDate::from_ymd_opt(today.year(), 12, 31);
        }
        "l'an prochain" | "an prochain" | "l'annee prochaine" | "annee prochaine" => {
            return NaiveDate::from_ymd_opt(today.year() + 1, 12, 31);
        }
        "un demi-mois" | "demi-mois" | "quinze jours" => {
            return today.checked_add_days(Days::new(15));
        }
        "six mois" | "un demi-an" => return today.checked_add_months(Months::new(6)),
        "quelques jours" => return today.checked_add_days(Days::new(7)),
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
        let weeks = if period.contains("prochain") { 1 } else { 0 };
        return future_week_day(today, weeks, Some(wd));
    }
    if let Some(c) = g.offset.captures(folded) {
        let count = parse_word_number(&c["n"])?;
        let unit = match &c["unit"] {
            u if u.starts_with("jour") => "day",
            u if u.starts_with("semaine") => "week",
            "mois" => "month",
            u if u.starts_with("trimestre") => "quarter",
            u if u.starts_with("an") => "year",
            _ => return None,
        };
        return future_duration(today, count, unit);
    }
    if let Some(c) = g.rel_month_day.captures(folded) {
        let p = c.name("p1").or_else(|| c.name("p2"))?.as_str();
        let dom: u32 = c.name("d1").or_else(|| c.name("d2"))?.as_str().parse().ok()?;
        let base = if p.contains("prochain") {
            today.with_day(1)?.checked_add_months(Months::new(1))?
        } else {
            today.with_day(1)?
        };
        return NaiveDate::from_ymd_opt(base.year(), base.month(), dom);
    }
    if let Some(c) = g.rel_month_part.captures(folded) {
        let base = if c["mo"].contains("prochain") {
            today.with_day(1)?.checked_add_months(Months::new(1))?
        } else {
            today.with_day(1)?
        };
        return month_part_end(base.year(), base.month(), Some(fr_part(&c["mp"])));
    }
    if let Some(c) = g.quarter_ord.captures(folded) {
        let q = fr_quarter_ord(&c["q"])?;
        let y_opt = c.name("y").and_then(|m| m.as_str().parse().ok());
        return future_abs_quarter(anchor, q, y_opt);
    }
    if let Some(c) = g.year_half.captures(folded) {
        let yr = match c.name("y").map(|m| m.as_str()) {
            Some("l'an prochain") | Some("l'annee prochaine") => today.year() + 1,
            Some("cette annee") | None => today.year(),
            Some(other) => other.parse().ok()?,
        };
        return if c["h"].starts_with("prem") || &c["h"] == "1er" {
            NaiveDate::from_ymd_opt(yr, 6, 30)
        } else {
            NaiveDate::from_ymd_opt(yr, 12, 31)
        };
    }
    if let Some(c) = g.year_part.captures(folded) {
        let yr = match &c["y"] {
            "cette annee" => today.year(),
            "l'an prochain" | "l'annee prochaine" => today.year() + 1,
            other => other.parse().ok()?,
        };
        return match fr_part(&c["p"]) {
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
        let part = c.name("mp").map(|m| fr_part(m.as_str()));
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
