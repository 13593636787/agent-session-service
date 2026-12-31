use super::common::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};
use std::sync::OnceLock;

fn historical_grammar() -> &'static Regex {
    static GRAMMAR: OnceLock<Regex> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let full_day = r"(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday)";
        let day = r"(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday|mon|tue|tues|wed|thu|thur|thurs|fri|sat|sun)";
        let month = r"(?:january|february|march|april|may|june|july|august|september|october|november|december|jan|feb|mar|apr|jun|jul|aug|sep|sept|oct|nov|dec)";
        let num = r"(?:[0-9]{1,3}|a|an|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|thirteen|fourteen|fifteen|sixteen|seventeen|eighteen|nineteen|twenty|thirty)";
        let wk = r"(?:(?:the\s+)?week\s+before\s+last|last\s+week|this\s+week)";
        let mo = r"(?:(?:the\s+)?month\s+before\s+last|last\s+month|this\s+month)";
        let part = r"(?:early|beginning\s+of|start\s+of|mid|middle\s+of|late|end\s+of)";
        let tod = r"(?:early\s+morning|morning|afternoon|evening|late\s+night|night)";
        let pattern = format!(
            r"(?ix)
          (?-u:\b)(?P<half_mo_ago>(?:a\s+)?(?:half\s+(?:a\s+)?month|fortnight)\s+ago)(?-u:\b)
        | (?-u:\b)(?P<half_yr_ago>half\s+(?:a\s+)?year\s+ago)(?-u:\b)
        | (?-u:\b)(?P<couple_ago>(?:a\s+)?couple\s+(?:of\s+)?days?\s+ago)(?-u:\b)
        | (?-u:\b)(?P<ago_n>{num})\s+(?P<ago_unit>days?|weeks?|months?|years?)\s+ago(?-u:\b)
        | (?-u:\b)(?:in\s+the\s+|over\s+the\s+)?(?:last|past)\s+(?P<recent_half_mo>half\s+(?:a\s+)?month|fortnight)(?-u:\b)
        | (?-u:\b)(?:in\s+the\s+|over\s+the\s+)?(?:last|past)\s+(?P<recent_half_yr>half\s+(?:a\s+)?year)(?-u:\b)
        | (?-u:\b)(?:in\s+the\s+|over\s+the\s+)?(?:last|past)\s+(?P<recent_n>{num})\s+(?P<recent_unit>days?|weeks?|months?)(?-u:\b)
        | (?-u:\b)(?P<rel_mo_part>{part})(?:\s+|-)(?:of\s+)?(?P<rel_mo_for_part>{mo})(?-u:\b)
        | (?-u:\b)(?P<rel_mo1>{mo})(?:\s+on)?(?:\s+the)?\s+(?P<rel_md1>[0-9]{{1,2}})(?:st|nd|rd|th)(?-u:\b)
        | (?-u:\b)(?:the\s+)?(?P<rel_md2>[0-9]{{1,2}})(?:st|nd|rd|th)?\s+of\s+(?P<rel_mo2>{mo})(?-u:\b)
        | (?-u:\b)(?P<yhalf>first|second|1st|2nd)\s+half\s+of\s+(?P<yhalf_yr>this\s+year|last\s+year|[0-9]{{4}})(?-u:\b)
        | (?-u:\b)(?P<q_ord>first|second|third|fourth|1st|2nd|3rd|4th)\s+quarter(?:\s+(?:of\s+)?(?P<q_ord_y>this\s+year|last\s+year|[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?:(?P<qy1>[0-9]{{4}})\s*[-/]?\s*)?q(?P<q_num>[1-4])(?:\s+(?:of\s+)?(?P<qy2>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<rel_q>this|last)\s+quarter(?-u:\b)
        | (?-u:\b)(?P<week_first>{wk})\s+(?:on\s+)?(?P<day_after>{day})(?-u:\b)
        | (?-u:\b)(?P<day_first>{day})\s+(?:of\s+)?(?P<week_after>{wk})(?-u:\b)
        | (?-u:\b)(?P<wknd_p>this|last|past)\s+weekend(?-u:\b)
        | (?-u:\b)last\s+(?P<last_day>{day})(?-u:\b)
        | (?-u:\b)(?P<m1>{month})\.?\s+(?P<d1>[0-9]{{1,2}})(?:st|nd|rd|th)?(?:,?\s*(?P<y1>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<d2>[0-9]{{1,2}})(?:st|nd|rd|th)?\s+(?:of\s+)?(?P<m2>{month})\.?(?:,?\s*(?P<y2>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<mp>{part})(?:\s+|-)(?P<m_only>{month})\.?(?:,?\s*(?P<my>[0-9]{{4}}))?(?-u:\b)
        | (?-u:\b)(?P<m_yr_m>{month})\.?\s+(?P<m_yr_y>[0-9]{{4}})(?-u:\b)
        | (?-u:\b)(?:in|during)\s+(?P<in_m>{month})(?-u:\b)
        | (?-u:\b)(?:in|during)\s+(?:the\s+year\s+)?(?P<in_y>20[0-9]{{2}})(?-u:\b)
        | (?-u:\b)(?P<relative>(?:the\s+)?day\s+before\s+yesterday(?:\s+{tod})?|yesterday(?:\s+{tod})?|last\s+night|today(?:\s+{tod})?|tonight|this\s+{tod}|just\s+now|this\s+week|(?:the\s+)?week\s+before\s+last|last\s+week|this\s+month|(?:the\s+)?month\s+before\s+last|last\s+month|this\s+year|(?:the\s+)?year\s+before\s+last|last\s+year)(?-u:\b)
        | (?-u:\b)(?:on\s+)?the\s+(?P<short_d>[0-9]{{1,2}})(?:st|nd|rd|th)(?-u:\b)
        | (?-u:\b)(?:on\s+(?P<bare_wd_on>{day})|(?P<bare_wd>{full_day}))(?-u:\b)"
        );
        Regex::new(&pattern).expect("valid en historical grammar")
    })
}

fn en_part(raw: &str) -> &'static str {
    let s = raw.trim();
    if s.starts_with("early") || s.starts_with("begin") || s.starts_with("start") {
        "early"
    } else if s.starts_with("mid") {
        "mid"
    } else {
        "late"
    }
}

fn en_month_sub(raw: &str) -> u32 {
    if raw.contains("before last") {
        2
    } else if raw.contains("last") {
        1
    } else {
        0
    }
}

fn en_quarter_ord(raw: &str) -> Option<u32> {
    match raw {
        "first" | "1st" => Some(1),
        "second" | "2nd" => Some(2),
        "third" | "3rd" => Some(3),
        "fourth" | "4th" => Some(4),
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
        let u = match unit {
            "day" | "days" => "day",
            "week" | "weeks" => "week",
            "month" | "months" => "month",
            "year" | "years" => "year",
            _ => return None,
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
        let u = match unit {
            "day" | "days" => "day",
            "week" | "weeks" => "week",
            "month" | "months" => "month",
            _ => return None,
        };
        return recent_duration(today, count, u);
    }
    if let (Some(p), Some(mo)) = (text("rel_mo_part"), text("rel_mo_for_part")) {
        return past_month_offset(today, en_month_sub(mo), None, Some(en_part(p)));
    }
    if let (Some(mo), Some(d)) = (
        text("rel_mo1").or_else(|| text("rel_mo2")),
        text("rel_md1").or_else(|| text("rel_md2")),
    ) {
        return past_month_offset(today, en_month_sub(mo), Some(d.parse().ok()?), None);
    }
    if let (Some(h), Some(yr)) = (text("yhalf"), text("yhalf_yr")) {
        let (y, cur) = match yr {
            "this year" => (today.year(), true),
            "last year" => (today.year() - 1, false),
            other => {
                let parsed = other.parse::<i32>().ok()?;
                (parsed, parsed == today.year())
            }
        };
        let win = half_year_window(y, h == "first" || h == "1st")?;
        return if cur {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(ord) = text("q_ord") {
        let q = en_quarter_ord(ord)?;
        let y_opt = match text("q_ord_y") {
            Some("this year") => Some(today.year()),
            Some("last year") => Some(today.year() - 1),
            Some(other) => other.parse().ok(),
            None => None,
        };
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
        return past_quarter_offset(today, u32::from(rq == "last"));
    }
    for (period, wd) in [("week_first", "day_after"), ("week_after", "day_first")] {
        if let Some(p) = text(period) {
            let prev = if p.contains("before last") {
                2
            } else if p.contains("last") {
                1
            } else {
                0
            };
            return week(today, prev, text(wd));
        }
    }
    if let Some(p) = text("wknd_p") {
        return week(today, u64::from(p != "this"), Some("末"));
    }
    if let Some(wd) = text("last_day") {
        return prev_weekday_strict(today, wd);
    }
    if let (Some(m), Some(d)) = (
        text("m1").or_else(|| text("m2")),
        text("d1").or_else(|| text("d2")),
    ) {
        let month = parse_named_month(m)?;
        let dom: u32 = d.parse().ok()?;
        if let Some(y) = text("y1").or_else(|| text("y2")) {
            return Some(day(NaiveDate::from_ymd_opt(y.parse().ok()?, month, dom)?));
        }
        return past_month_day(today, month, dom, range_start);
    }
    if let (Some(mp), Some(m)) = (text("mp"), text("m_only")) {
        let month = parse_named_month(m)?;
        let y_opt = text("my").and_then(|v| v.parse().ok());
        return past_month_only(today, month, y_opt, Some(en_part(mp)));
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
    if let Some(bw) = text("bare_wd").or_else(|| text("bare_wd_on")) {
        return bare_past_weekday(today, bw);
    }
    let rel = text("relative")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let prev = |n| Some(day(today.checked_sub_days(Days::new(n))?));
    match rel.as_str() {
        "today" | "tonight" | "just now" => prev(0),
        "yesterday" | "last night" => prev(1),
        "day before yesterday" | "the day before yesterday" => prev(2),
        "this week" => week(today, 0, None),
        "last week" => week(today, 1, None),
        "week before last" | "the week before last" => week(today, 2, None),
        "this month" => past_month_offset(today, 0, None, None),
        "last month" => past_month_offset(today, 1, None, None),
        "month before last" | "the month before last" => past_month_offset(today, 2, None, None),
        "this year" => clamp_to_today(calendar_year(today.year())?, today),
        "last year" => calendar_year(today.year() - 1),
        "year before last" | "the year before last" => calendar_year(today.year() - 2),
        other if other.starts_with("today ") || other.starts_with("this ") => prev(0),
        other if other.starts_with("yesterday ") => prev(1),
        other
            if other.starts_with("day before yesterday ")
                || other.starts_with("the day before yesterday ") =>
        {
            prev(2)
        }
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

struct EnValidityGrammar {
    week_day: Regex,
    offset: Regex,
    rel_month_day: Regex,
    rel_month_part: Regex,
    quarter_ord: Regex,
    year_half: Regex,
    year_part: Regex,
    month_day: Regex,
    day_month: Regex,
    month_only: Regex,
    bare_day: Regex,
}

fn validity_grammar() -> &'static EnValidityGrammar {
    static GRAMMAR: OnceLock<EnValidityGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let day = r"(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday|mon|tue|tues|wed|thu|thur|thurs|fri|sat|sun)";
        let month = r"(?:january|february|march|april|may|june|july|august|september|october|november|december|jan|feb|mar|apr|jun|jul|aug|sep|sept|oct|nov|dec)";
        let num = r"(?:[0-9]{1,4}|a|an|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|thirteen|fourteen|fifteen|sixteen|seventeen|eighteen|nineteen|twenty|thirty)";
        let part = r"(?:early|beginning\s+of|start\s+of|mid|middle\s+of|late|end\s+of)";
        let rel_mo = r"(?:this\s+month|next\s+month|(?:the\s+)?month\s+after\s+next)";
        EnValidityGrammar {
            week_day: Regex::new(&format!(
                r"^(?:(?P<period>this|next|(?:the\s+)?week\s+after\s+next|next\s+week|this\s+week)\s+(?:on\s+)?(?P<d1>{day})|(?P<d2>{day})\s+(?:of\s+)?(?P<period2>(?:the\s+)?week\s+after\s+next|next\s+week|this\s+week)|(?P<bare>{day}))$"
            ))
            .expect("valid en_week_day"),
            offset: Regex::new(&format!(
                r"^(?:next\s+)?(?P<n>{num})\s+(?P<unit>days?|weeks?|months?|quarters?|years?)(?:\s+(?:from\s+now|later|ahead))?$"
            ))
            .expect("valid en_offset"),
            rel_month_day: Regex::new(&format!(
                r"^(?:(?P<p1>{rel_mo})(?:\s+on)?(?:\s+the)?\s+(?P<d1>[0-9]{{1,2}})(?:st|nd|rd|th)?|(?:on\s+)?(?:the\s+)?(?P<d2>[0-9]{{1,2}})(?:st|nd|rd|th)?\s+(?:of\s+)?(?P<p2>{rel_mo}))$"
            ))
            .expect("valid en_rel_month_day"),
            rel_month_part: Regex::new(&format!(
                r"^(?P<mp>{part})(?:\s+|-)(?:of\s+)?(?P<mo>{rel_mo})$"
            ))
            .expect("valid en_rel_month_part"),
            quarter_ord: Regex::new(
                r"^(?P<q>first|second|third|fourth|1st|2nd|3rd|4th)\s+quarter(?:\s+(?:of\s+)?(?P<y>this\s+year|next\s+year|[0-9]{4}))?$",
            )
            .expect("valid en_quarter_ord"),
            year_half: Regex::new(
                r"^(?P<h>first|second|1st|2nd)\s+half(?:\s+of)?\s+(?P<y>this\s+year|next\s+year|[0-9]{4})$",
            )
            .expect("valid en_year_half"),
            year_part: Regex::new(
                r"^(?P<p>early|beginning\s+of|start\s+of|mid|middle\s+of|late|end\s+of)(?:\s+|-)(?P<y>this\s+year|next\s+year|[0-9]{4})$",
            )
            .expect("valid en_year_part"),
            month_day: Regex::new(&format!(
                r"^(?P<m>{month})\.?\s+(?P<d>[0-9]{{1,2}})(?:st|nd|rd|th)?(?:,?\s*(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid en_month_day"),
            day_month: Regex::new(&format!(
                r"^(?:the\s+)?(?P<d>[0-9]{{1,2}})(?:st|nd|rd|th)?\s+(?:of\s+)?(?P<m>{month})\.?(?:,?\s*(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid en_day_month"),
            month_only: Regex::new(&format!(
                r"^(?:(?P<mp>{part})(?:\s+|-))?(?P<m>{month})\.?(?:\s+(?P<y>[0-9]{{4}}))?$"
            ))
            .expect("valid en_month_only"),
            bare_day: Regex::new(r"^(?:the\s+)?(?P<d>[0-9]{1,2})(?:st|nd|rd|th)$")
                .expect("valid en_bare_day"),
        }
    })
}

pub(crate) fn parse_validity(
    folded: &str,
    today: NaiveDate,
    anchor: NaiveDate,
) -> Option<NaiveDate> {
    match folded {
        "today" | "tonight" | "eod" | "end of day" | "end of today" | "this morning"
        | "this afternoon" | "this evening" | "this night" | "all day" => return Some(today),
        "tomorrow" | "tomorrow morning" | "tomorrow afternoon" | "tomorrow evening"
        | "tomorrow night" => return today.checked_add_days(Days::new(1)),
        "day after tomorrow" | "the day after tomorrow" | "overmorrow" => {
            return today.checked_add_days(Days::new(2));
        }
        "this week" | "eow" | "end of week" | "end of this week" | "this weekend" | "weekend" => {
            return future_week_day(today, 0, None);
        }
        "next week" | "next weekend" | "end of next week" => return future_week_day(today, 1, None),
        "week after next" | "the week after next" | "weekend after next" => {
            return future_week_day(today, 2, None);
        }
        "this month" | "eom" | "end of month" | "end of this month" => {
            return month_end(today.year(), today.month());
        }
        "next month" | "end of next month" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return month_end(next.year(), next.month());
        }
        "month after next" | "the month after next" => {
            let next = today.with_day(1)?.checked_add_months(Months::new(2))?;
            return month_end(next.year(), next.month());
        }
        "this quarter" | "eoq" | "end of quarter" | "end of this quarter" => {
            return future_rel_quarter(today, 0);
        }
        "next quarter" | "end of next quarter" => return future_rel_quarter(today, 1),
        "quarter after next" | "the quarter after next" => return future_rel_quarter(today, 2),
        "this year" | "eoy" | "end of year" | "end of this year" => {
            return NaiveDate::from_ymd_opt(today.year(), 12, 31);
        }
        "next year" | "end of next year" => {
            return NaiveDate::from_ymd_opt(today.year() + 1, 12, 31);
        }
        "year after next" | "the year after next" => {
            return NaiveDate::from_ymd_opt(today.year() + 2, 12, 31);
        }
        "half a month" | "a fortnight" | "fortnight" => return today.checked_add_days(Days::new(15)),
        "half a year" => return today.checked_add_months(Months::new(6)),
        "a couple days" | "a couple of days" | "couple days" | "couple of days" => {
            return today.checked_add_days(Days::new(2));
        }
        "a few days" | "next few days" | "few days" => return today.checked_add_days(Days::new(7)),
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
        let weeks = if period.contains("after next") {
            2
        } else if period.starts_with("next") {
            1
        } else {
            0
        };
        return future_week_day(today, weeks, Some(wd));
    }
    if let Some(c) = g.offset.captures(folded) {
        let count = parse_word_number(&c["n"])?;
        let unit = match &c["unit"] {
            u if u.starts_with("day") => "day",
            u if u.starts_with("week") => "week",
            u if u.starts_with("month") => "month",
            u if u.starts_with("quarter") => "quarter",
            u if u.starts_with("year") => "year",
            _ => return None,
        };
        return future_duration(today, count, unit);
    }
    if let Some(c) = g.rel_month_day.captures(folded) {
        let p = c.name("p1").or_else(|| c.name("p2"))?.as_str();
        let dom: u32 = c.name("d1").or_else(|| c.name("d2"))?.as_str().parse().ok()?;
        let add = if p.contains("after next") {
            2
        } else if p.contains("next") {
            1
        } else {
            0
        };
        let base = today.with_day(1)?.checked_add_months(Months::new(add))?;
        return NaiveDate::from_ymd_opt(base.year(), base.month(), dom);
    }
    if let Some(c) = g.rel_month_part.captures(folded) {
        let add = if c["mo"].contains("after next") {
            2
        } else if c["mo"].contains("next") {
            1
        } else {
            0
        };
        let base = today.with_day(1)?.checked_add_months(Months::new(add))?;
        return month_part_end(base.year(), base.month(), Some(en_part(&c["mp"])));
    }
    if let Some(c) = g.quarter_ord.captures(folded) {
        let q = en_quarter_ord(&c["q"])?;
        let y_opt = match c.name("y").map(|m| m.as_str()) {
            Some("this year") => Some(today.year()),
            Some("next year") => Some(today.year() + 1),
            Some(other) => other.parse().ok(),
            None => None,
        };
        return future_abs_quarter(anchor, q, y_opt);
    }
    if let Some(c) = g.year_half.captures(folded) {
        let yr = match &c["y"] {
            "this year" => today.year(),
            "next year" => today.year() + 1,
            other => other.parse().ok()?,
        };
        return if &c["h"] == "first" || &c["h"] == "1st" {
            NaiveDate::from_ymd_opt(yr, 6, 30)
        } else {
            NaiveDate::from_ymd_opt(yr, 12, 31)
        };
    }
    if let Some(c) = g.year_part.captures(folded) {
        let yr = match &c["y"] {
            "this year" => today.year(),
            "next year" => today.year() + 1,
            other => other.parse().ok()?,
        };
        return match en_part(&c["p"]) {
            "early" => NaiveDate::from_ymd_opt(yr, 1, 31),
            "mid" => NaiveDate::from_ymd_opt(yr, 6, 30),
            _ => NaiveDate::from_ymd_opt(yr, 12, 31),
        };
    }
    if let Some(c) = g
        .month_day
        .captures(folded)
        .or_else(|| g.day_month.captures(folded))
    {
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
        let part = c.name("mp").map(|m| en_part(m.as_str()));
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
