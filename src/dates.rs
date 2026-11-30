//! Date words are extracted from this query only. The model supplies a literal
//! date phrase; this module resolves it against the clock at tool execution.
use crate::error::{Error, Result};
use chrono::{TimeZone, Utc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateWindow {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

#[derive(Clone)]
pub struct Calendar {
    grammar: Regex,
}
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};

// Ordered alternatives consume the entire expression ("去年十一月三日", not "去年").
fn grammar() -> Result<Regex> {
    let numeral = r"(?:[0-9]{1,2}|[零〇一二两三四五六七八九十]{1,3})";
    let year = r"(?:[0-9]{4}|[零〇一二三四五六七八九]{4})";
    let english_day = r"(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday)";
    let german_day = r"(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonntag)";
    let english_week = r"(?:week\s+before\s+last|last\s+week)";
    let german_week = r"(?:vorletzte[nr]?\s+woche|letzte[nr]?\s+woche)";
    let grammar = format!(
        r"(?ix)
      (?P<iso_year>[0-9]{{4}})(?P<s1>[-/.])(?P<iso_month>[0-9]{{1,2}})(?P<s2>[-/.])(?P<iso_day>[0-9]{{1,2}})
    | (?P<year>去年|{year}\s*年)(?:\s*(?:的\s*)?(?P<month>{numeral})\s*月份?(?:\s*(?:的\s*)?(?P<date>{numeral})\s*(?:日|号)?)?)?
    | (?P<m>{numeral})\s*月份?\s*(?:的\s*)?(?P<d>{numeral})\s*(?:日|号)?
    | (?P<week>上上?|上)(?:个)?(?:星期|礼拜|周)(?:(?:\s*的\s*)?(?:星期|礼拜|周)?(?P<weekday>[一二三四五六日天1-7]|末))?
    | (?P<monthword>上上?)(?:个)?月份?(?:\s*(?:的\s*)?(?P<md>{numeral})\s*(?:号|日))?
    | (?-u:\b)(?P<en_week_first>{english_week})\s+(?:on\s+)?(?P<en_day_after>{english_day})(?-u:\b)
    | (?-u:\b)(?P<en_day_first>{english_day})\s+(?:of\s+)?(?P<en_week_after>{english_week})(?-u:\b)
    | (?-u:\b)(?P<de_week_first>{german_week})\s+(?:am\s+)?(?P<de_day_after>{german_day})(?-u:\b)
    | (?-u:\b)(?P<de_day_first>{german_day})\s+(?:der\s+)?(?P<de_week_after>{german_week})(?-u:\b)
    | (?-u:\b)last\s+(?P<en_last_day>{english_day})(?-u:\b)
    | (?-u:\b)letzte[nr]?\s+(?P<de_last_day>{german_day})(?-u:\b)
    | (?P<relative>大前天|前天|昨天|昨日|今天|今日|
        (?-u:\b)(?:day\s+before\s+yesterday|yesterday|today|week\s+before\s+last|last\s+week|last\s+month|last\s+year|
        vorgestern|gestern|heute|vorletzte\s+woche|letzte\s+woche|letzten\s+monat|letztes\s+jahr)(?-u:\b))
    | (?P<short>{numeral})\s*(?:日|号)"
    );
    Regex::new(&grammar).map_err(|_| Error::Invalid("invalid_date_grammar"))
}

fn digit(ch: char) -> Option<u32> {
    match ch {
        '零' | '〇' => Some(0),
        '一' => Some(1),
        '二' | '两' => Some(2),
        '三' => Some(3),
        '四' => Some(4),
        '五' => Some(5),
        '六' => Some(6),
        '七' => Some(7),
        '八' => Some(8),
        '九' => Some(9),
        _ => ch.to_digit(10),
    }
}
fn number(s: &str) -> Option<u32> {
    if let Some((tens, ones)) = s.split_once('十') {
        let component = |s: &str, default| {
            if s.is_empty() {
                Some(default)
            } else {
                let mut chars = s.chars();
                let n = digit(chars.next()?)?;
                (n > 0 && chars.next().is_none()).then_some(n)
            }
        };
        return Some(10 * component(tens, 1)? + component(ones, 0)?);
    }
    // Years (二〇二四) use positional digits; month/day may be numeric too.
    s.chars()
        .try_fold(0u32, |v, ch| v.checked_mul(10)?.checked_add(digit(ch)?))
}
fn day(d: NaiveDate) -> DateWindow {
    DateWindow { start: d, end: d }
}
fn month_start_window(start: NaiveDate) -> Option<DateWindow> {
    Some(DateWindow {
        start,
        end: start.checked_add_months(Months::new(1))?.pred_opt()?,
    })
}
fn calendar_year(y: i32) -> Option<DateWindow> {
    Some(DateWindow {
        start: NaiveDate::from_ymd_opt(y, 1, 1)?,
        end: NaiveDate::from_ymd_opt(y, 12, 31)?,
    })
}
fn week(today: NaiveDate, n: u64, weekday: Option<&str>) -> Option<DateWindow> {
    let monday = today.checked_sub_days(Days::new(
        7 * n + u64::from(today.weekday().num_days_from_monday()),
    ))?;
    let offset = |d| monday.checked_add_days(Days::new(d));
    match weekday {
        None => Some(DateWindow {
            start: monday,
            end: offset(6)?,
        }),
        Some("末") => Some(DateWindow {
            start: offset(5)?,
            end: offset(6)?,
        }),
        Some(s) => Some(day(offset(weekday_offset(s)?)?)),
    }
}
fn weekday_offset(name: &str) -> Option<u64> {
    let offset = match name.to_lowercase().as_str() {
        "monday" | "montag" => 0,
        "tuesday" | "dienstag" => 1,
        "wednesday" | "mittwoch" => 2,
        "thursday" | "donnerstag" => 3,
        "friday" | "freitag" => 4,
        "saturday" | "samstag" => 5,
        "sunday" | "sonntag" | "日" | "天" => 6,
        other => u64::from(number(other)?.checked_sub(1)?),
    };
    (offset < 7).then_some(offset)
}
fn range_separator(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "到" | "至" | "~" | "～" | "-" | "–" | "to" | "bis"
    )
}

fn parse(c: &Captures<'_>, today: NaiveDate, range_start: Option<NaiveDate>) -> Option<DateWindow> {
    let text = |name| c.name(name).map(|m| m.as_str());
    let n = |name| number(text(name)?);
    if let Some(y) = text("iso_year") {
        if text("s1") != text("s2") {
            return None;
        }
        return Some(day(NaiveDate::from_ymd_opt(
            y.parse().ok()?,
            n("iso_month")?,
            n("iso_day")?,
        )?));
    }
    if let Some(y) = text("year") {
        let year = if y == "去年" {
            today.year() - 1
        } else {
            i32::try_from(number(y.strip_suffix('年')?.trim())?).ok()?
        };
        return match (text("month"), text("date")) {
            (Some(_), Some(_)) => {
                Some(day(NaiveDate::from_ymd_opt(year, n("month")?, n("date")?)?))
            }
            (Some(_), None) => month_start_window(NaiveDate::from_ymd_opt(year, n("month")?, 1)?),
            _ => calendar_year(year),
        };
    }
    if text("m").is_some() {
        let (month, dom) = (n("m")?, n("d")?);
        if let Some(start) = range_start {
            let year = start.year() + i32::from((month, dom) < (start.month(), start.day()));
            return Some(day(NaiveDate::from_ymd_opt(year, month, dom)?));
        }
        // No explicit year: take the most recent real occurrence, including leap day.
        return (0..=8)
            .find_map(|offset| {
                NaiveDate::from_ymd_opt(today.year() - offset, month, dom).filter(|d| *d <= today)
            })
            .map(day);
    }
    if text("short").is_some() {
        return Some(day(range_start?.with_day(n("short")?)?));
    }
    if let Some(prefix) = text("week") {
        return week(today, if prefix == "上上" { 2 } else { 1 }, text("weekday"));
    }
    if let Some(prefix) = text("monthword") {
        let start = today
            .with_day(1)?
            .checked_sub_months(Months::new(if prefix == "上上" { 2 } else { 1 }))?;
        return if text("md").is_some() {
            Some(day(start.with_day(n("md")?)?))
        } else {
            month_start_window(start)
        };
    }
    for (period, weekday) in [
        ("en_week_first", "en_day_after"),
        ("en_week_after", "en_day_first"),
        ("de_week_first", "de_day_after"),
        ("de_week_after", "de_day_first"),
    ] {
        if let Some(period) = text(period) {
            let previous = if period.to_lowercase().starts_with("week")
                || period.to_lowercase().starts_with("vor")
            {
                2
            } else {
                1
            };
            return week(today, previous, text(weekday));
        }
    }
    if let Some(weekday) = text("en_last_day").or_else(|| text("de_last_day")) {
        let current = u64::from(today.weekday().num_days_from_monday());
        let delta = (current + 7 - weekday_offset(weekday)?) % 7;
        return Some(day(today.checked_sub_days(Days::new(if delta == 0 {
            7
        } else {
            delta
        }))?));
    }
    let relative = text("relative")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let prev = |n| Some(day(today.checked_sub_days(Days::new(n))?));
    match relative.as_str() {
        "今天" | "今日" | "today" | "heute" => prev(0),
        "昨天" | "昨日" | "yesterday" | "gestern" => prev(1),
        "前天" | "day before yesterday" | "vorgestern" => prev(2),
        "大前天" => prev(3),
        "last week" | "letzte woche" => week(today, 1, None),
        "week before last" | "vorletzte woche" => week(today, 2, None),
        "last month" | "letzten monat" => {
            month_start_window(today.with_day(1)?.checked_sub_months(Months::new(1))?)
        }
        "last year" | "letztes jahr" => calendar_year(today.year() - 1),
        _ => None,
    }
}

struct Mention<'a> {
    phrase: &'a str,
    window: DateWindow,
}

// Return the exact user-authored spans as well as their calendar bounds. A
// substring like "去年" in "去年五月" must never authorize reading the whole year.
fn mentions<'a>(grammar: &Regex, q: &'a str, today: NaiveDate) -> Option<Vec<Mention<'a>>> {
    let mut found = Vec::<(usize, usize, DateWindow)>::new();
    for c in grammar.captures_iter(q) {
        let m = c.get(0)?;
        let (before, after) = (&q[..m.start()], &q[m.end()..]);
        let ends_in_number = |ch: char| digit(ch).is_some() || ch == '十';
        if before.ends_with(ends_in_number)
            || after.starts_with(ends_in_number)
            || before.ends_with('上') && m.as_str().starts_with('上')
        {
            return None;
        }
        let suffix = after.trim_start().trim_start_matches('的').trim_start();
        if (c.name("year").is_some() || c.name("monthword").is_some()) && suffix.starts_with("某月")
            || c.name("month").is_some() && suffix.starts_with("某日")
        {
            return None;
        }
        let range_start = found
            .last()
            .filter(|(_, end, _)| range_separator(&q[*end..m.start()]))
            .map(|(_, _, w)| w.start);
        found.push((m.start(), m.end(), parse(&c, today, range_start)?));
    }
    let mut spans = Vec::new();
    let mut index = 0;
    while index < found.len() {
        let (a, b, left) = found[index];
        if let Some((right_a, right_b, right)) = found.get(index + 1) {
            if range_separator(&q[b..*right_a]) {
                spans.push(Mention {
                    phrase: q[a..*right_b].trim(),
                    window: DateWindow {
                        start: left.start,
                        end: right.end,
                    },
                });
                index += 2;
                continue;
            }
        }
        spans.push(Mention {
            phrase: q[a..b].trim(),
            window: left,
        });
        index += 1;
    }
    if spans.iter().any(|m| {
        m.window.start > m.window.end
            || m.window.end > today
            || (m.window.end - m.window.start).num_days() > 366
    }) {
        return None;
    }
    Some(spans)
}

impl Calendar {
    pub fn new() -> Result<Self> {
        Ok(Self {
            grammar: grammar()?,
        })
    }

    /// Model dates must quote complete current-query spans. Several disjoint dates
    /// remain several ranges; the gap is never silently widened into a single range.
    pub fn resolve(
        &self,
        query: &str,
        terms: &[String],
        today: NaiveDate,
    ) -> Result<Vec<DateWindow>> {
        if terms.len() > 4 {
            return Err(Error::ModelOutput);
        }
        if terms.is_empty() {
            // Empty dates mean today, never an unbounded scan. Explicit dates
            // may be omitted only when every recognized span resolves to today.
            let spans = mentions(&self.grammar, query, today).ok_or(Error::ModelOutput)?;
            return if spans.iter().all(|m| m.window == day(today)) {
                Ok(vec![day(today)])
            } else {
                Err(Error::ModelOutput)
            };
        }
        let spans = mentions(&self.grammar, query, today).ok_or(Error::ModelOutput)?;
        let mut result = Vec::new();
        for term in terms {
            if term.is_empty()
                || term.len() > 128
                || term.trim() != term
                || term.chars().any(char::is_control)
            {
                return Err(Error::ModelOutput);
            }
            let window = spans
                .iter()
                .find(|m| m.phrase == term)
                .map(|m| m.window)
                .ok_or(Error::ModelOutput)?;
            if !result.contains(&window) {
                result.push(window);
            }
        }
        Ok(result)
    }
}

impl DateWindow {
    /// Exclusive upper bound is the next local midnight, not start + 24h.
    pub fn millis(self, timezone: chrono_tz::Tz) -> Result<(i64, i64)> {
        let start = self.start.and_hms_opt(0, 0, 0).ok_or(Error::ModelOutput)?;
        let end = self
            .end
            .succ_opt()
            .and_then(|v| v.and_hms_opt(0, 0, 0))
            .ok_or(Error::ModelOutput)?;
        let start = timezone
            .from_local_datetime(&start)
            .earliest()
            .ok_or(Error::ModelOutput)?;
        let end = timezone
            .from_local_datetime(&end)
            .earliest()
            .ok_or(Error::ModelOutput)?;
        Ok((
            start.with_timezone(&Utc).timestamp_millis(),
            end.with_timezone(&Utc).timestamp_millis(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn check(today: &str, phrase: &str, start: &str, end: &str) {
        let calendar = Calendar::new().unwrap();
        let query = format!("请找{phrase}讨论的旅行地点");
        let windows = calendar
            .resolve(&query, &[phrase.into()], date(today))
            .unwrap();
        assert_eq!(
            windows,
            vec![DateWindow {
                start: date(start),
                end: date(end)
            }]
        );
    }
    #[test]
    fn leap_calendar_and_multilingual_dates() {
        for (phrase, start, end) in [
            ("昨天", "2024-02-29", "2024-02-29"),
            ("前天", "2024-02-28", "2024-02-28"),
            ("大前天", "2024-02-27", "2024-02-27"),
            ("上周", "2024-02-19", "2024-02-25"),
            ("上上周四", "2024-02-15", "2024-02-15"),
            ("上上个星期天", "2024-02-18", "2024-02-18"),
            ("上月", "2024-02-01", "2024-02-29"),
            ("上个月二十九号", "2024-02-29", "2024-02-29"),
            ("去年", "2023-01-01", "2023-12-31"),
            ("去年十一月三日", "2023-11-03", "2023-11-03"),
            ("2024年2月20日到22日", "2024-02-20", "2024-02-22"),
            ("二〇二四年二月二十日到二十二日", "2024-02-20", "2024-02-22"),
            ("yesterday", "2024-02-29", "2024-02-29"),
            ("last week", "2024-02-19", "2024-02-25"),
            ("week before last", "2024-02-12", "2024-02-18"),
            ("last month", "2024-02-01", "2024-02-29"),
            ("letzte Woche", "2024-02-19", "2024-02-25"),
            ("vorletzte Woche", "2024-02-12", "2024-02-18"),
            ("2024-02-20 to 2024-02-22", "2024-02-20", "2024-02-22"),
            ("今天", "2024-03-01", "2024-03-01"),
        ] {
            check("2024-03-01", phrase, start, end);
        }
        check(
            "2026-01-05",
            "去年十二月三十一日到一月二日",
            "2025-12-31",
            "2026-01-02",
        );
    }
    #[test]
    fn dates_are_complete_original_spans_and_disjoint_ranges_remain_disjoint() {
        let calendar = Calendar::new().unwrap();
        let today = date("2026-11-25");
        for (query, term) in [
            ("去年十一月三日去哪", "去年"),
            ("去年十一月三日去哪", "去年十一月"),
            ("上周的周四去哪", "上周"),
            ("上上周去哪", "上周"),
            ("之前提到的地方", "昨天"),
            ("昨天去哪", "2026-11-24"),
            ("昨天去哪", "昨天; cat /etc/passwd"),
        ] {
            assert!(calendar.resolve(query, &[term.into()], today).is_err());
        }
        let windows = calendar
            .resolve("昨天和前天的记录", &["昨天".into(), "前天".into()], today)
            .unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].start, date("2026-11-24"));
        assert_eq!(windows[1].start, date("2026-11-23"));
        assert!(calendar
            .resolve("昨天的记录", &["昨天".into(), "去年".into()], today)
            .is_err());
    }
    #[test]
    fn english_and_german_weekdays_never_widen_to_the_whole_week() {
        let calendar = Calendar::new().unwrap();
        let today = date("2026-11-25");
        for (phrase, broad, expected) in [
            ("last week Friday", "last week", "2026-11-20"),
            ("last week on Friday", "last week", "2026-11-20"),
            ("Friday of last week", "last week", "2026-11-20"),
            ("week before last Monday", "week before last", "2026-11-09"),
            ("letzte Woche Freitag", "letzte Woche", "2026-11-20"),
            ("letzte Woche am Freitag", "letzte Woche", "2026-11-20"),
            ("Freitag letzte Woche", "letzte Woche", "2026-11-20"),
            ("vorletzte Woche Dienstag", "vorletzte Woche", "2026-11-10"),
        ] {
            assert!(calendar.resolve(phrase, &[broad.into()], today).is_err());
            assert_eq!(
                calendar.resolve(phrase, &[phrase.into()], today).unwrap(),
                vec![day(date(expected))]
            );
            assert!(calendar.resolve(phrase, &[], today).is_err());
        }
        check("2026-11-25", "last Monday", "2026-11-23", "2026-11-23");
        check("2026-11-25", "letzten Mittwoch", "2026-11-18", "2026-11-18");
    }
    #[test]
    fn rejects_invalid_calendar_and_future() {
        let calendar = Calendar::new().unwrap();
        for phrase in [
            "2024-02-31",
            "2023-02-29",
            "2025-01-01",
            "上个月三十号",
            "去年十三月",
            "去年十一月三十二日",
            "上上上周",
            "2022-01-01到2024-01-01",
            "2024-02-20到2024-02-18",
        ] {
            assert!(
                calendar
                    .resolve(phrase, &[phrase.into()], date("2024-03-01"))
                    .is_err(),
                "{phrase}"
            );
        }
    }
    #[test]
    fn daylight_saving_days_have_correct_exclusive_boundaries() {
        let timezone = "America/New_York".parse().unwrap();
        for (day, hours) in [("2026-03-08", 23), ("2026-11-01", 25)] {
            let window = DateWindow {
                start: date(day),
                end: date(day),
            };
            let (since, until) = window.millis(timezone).unwrap();
            assert_eq!(until - since, hours * 60 * 60 * 1000);
        }
    }
    #[test]
    fn today_default_respects_local_midnight_and_dst_and_rejects_missing_past() {
        let calendar = Calendar::new().unwrap();
        let today = date("2026-03-08");
        for query in ["会议", "今天会议", "today meeting", "heute Termin"] {
            let window = calendar.resolve(query, &[], today).unwrap();
            assert_eq!(window, vec![day(today)]);
            let (start, end) = window[0].millis(chrono_tz::America::New_York).unwrap();
            assert_eq!(end - start, 23 * 60 * 60 * 1000);
        }
        for query in ["今天和昨天会议", "上月5号会议", "2026-02-30会议"] {
            assert!(calendar.resolve(query, &[], today).is_err());
        }
    }
}
