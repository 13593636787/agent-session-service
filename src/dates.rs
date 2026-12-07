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

/// Normalize Chinese numerals and weekday "日/天" in date text to ASCII digits
/// so downstream date grammar only needs to match Arabic numerals.
pub fn normalize_date_text(input: &str) -> String {
    normalize_date_text_with_map(input).0
}

fn normalize_date_text_with_map(input: &str) -> (String, Vec<(usize, usize)>) {
    let orig: Vec<(usize, char, usize)> = input
        .char_indices()
        .map(|(b, ch)| (b, ch, b + ch.len_utf8()))
        .collect();
    // First convert weekday "日"/"天" (only immediately after 周/星期/礼拜) to "7".
    let mut pre: Vec<(usize, char, usize)> = Vec::with_capacity(orig.len());
    let mut i = 0;
    while i < orig.len() {
        let (b_start, ch, b_end) = orig[i];
        if matches!(ch, '日' | '天') {
            let after_zhou = i >= 1 && orig[i - 1].1 == '周';
            let after_xingqi = i >= 2
                && ((orig[i - 2].1 == '星' && orig[i - 1].1 == '期')
                    || (orig[i - 2].1 == '礼' && orig[i - 1].1 == '拜'));
            if after_zhou || after_xingqi {
                pre.push((b_start, '7', b_end));
                i += 1;
                continue;
            }
        }
        pre.push((b_start, ch, b_end));
        i += 1;
    }

    // Convert contiguous Chinese numeral runs to Arabic digits while retaining
    // exact byte ranges in `input` for every emitted character.
    let mut out = String::with_capacity(input.len());
    let mut char_map = Vec::with_capacity(pre.len());
    let mut idx = 0;
    while idx < pre.len() {
        if is_cn_numeral(pre[idx].1) {
            let start = idx;
            while idx < pre.len() && is_cn_numeral(pre[idx].1) {
                idx += 1;
            }
            let run: String = pre[start..idx].iter().map(|(_, ch, _)| *ch).collect();
            if let Some(converted) = convert_cn_numeral_run(&run) {
                let span = (pre[start].0, pre[idx - 1].2);
                for ch in converted.chars() {
                    out.push(ch);
                    char_map.push(span);
                }
            } else {
                for &(b_start, ch, b_end) in &pre[start..idx] {
                    out.push(ch);
                    char_map.push((b_start, b_end));
                }
            }
        } else {
            let (b_start, ch, b_end) = pre[idx];
            out.push(ch);
            char_map.push((b_start, b_end));
            idx += 1;
        }
    }
    (out, char_map)
}

fn is_cn_numeral(ch: char) -> bool {
    matches!(
        ch,
        '零' | '〇' | '一' | '二' | '两' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十'
    )
}

fn convert_cn_numeral_run(run: &str) -> Option<String> {
    let len = run.chars().count();
    if len == 4 && !run.contains('十') && !run.contains('两') {
        let mut s = String::with_capacity(4);
        for ch in run.chars() {
            s.push(char::from_digit(digit(ch)?, 10)?);
        }
        return Some(s);
    }
    if len <= 3 {
        let value = number(run)?;
        if value <= 99 {
            return Some(value.to_string());
        }
    }
    None
}

// Ordered alternatives consume the entire expression ("去年11月3日", not "去年").
// Input is pre-normalized by `normalize_date_text`, so only Arabic digits appear.
fn grammar() -> Result<Regex> {
    let english_day = r"(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday)";
    let german_day = r"(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonntag)";
    let english_week = r"(?:week\s+before\s+last|last\s+week)";
    let german_week = r"(?:vorletzte[nr]?\s+woche|letzte[nr]?\s+woche)";
    let part = r"(?:初|上旬|中旬|中|下旬|底|末|某(?:天|日|号))";
    let zh_tod = r"(?:凌晨|清晨|早晨|早上|上午|中午|下午|傍晚|晚上|晚间|夜里|半夜)";
    let en_tod = r"(?:morning|afternoon|evening|night)";
    let de_tod = r"(?:morgen|vormittag|mittag|nachmittag|abend|nacht)";
    let grammar = format!(
        r"(?ix)
      (?P<iso_year>[0-9]{{4}})(?P<s1>[-/.])(?P<iso_month>[0-9]{{1,2}})(?P<s2>[-/.])(?P<iso_day>[0-9]{{1,2}})
    | (?P<year>今年|去年|前年|[0-9]{{4}}\s*年)(?:\s*(?:的\s*)?(?:(?P<year_half>上半年|下半年)|(?P<year_vague>某(?:个)?月份?(?:\s*(?:的\s*)?某(?:天|日|号))?)|(?P<month>[0-9]{{1,2}})\s*月份?(?:\s*(?:的\s*)?(?:(?P<date>[0-9]{{1,2}})\s*(?:日|号)?|(?P<ym_part>{part})))?))?
    | (?P<m>[0-9]{{1,2}})\s*月份?\s*(?:的\s*)?(?P<d>[0-9]{{1,2}})\s*(?:日|号)?
    | (?P<only_m>[0-9]{{1,2}})\s*月份?(?:\s*(?:的\s*)?(?P<om_part>{part}))?
    | (?P<monthword>这|本|当|上上?)(?:个)?月份?(?:\s*(?:的\s*)?(?:(?P<md>[0-9]{{1,2}})\s*(?:号|日)|(?P<mpart>{part})))?
    | (?P<week>这|本|上上?)(?:个)?(?:星期|礼拜|周)(?:(?:\s*的\s*)?(?:星期|礼拜|周)?(?P<weekday>[1-7]|末))?
    | (?P<ago_n>[0-9]{{1,3}})\s*(?:个)?(?P<ago_unit>天|日|周|星期|礼拜|月|年)前
    | (?P<half_month_ago>半(?:个)?月前)
    | (?P<half_year_ago>半年前)
    | (?P<past_couple_days>前2天)
    | (?:近|最近|过去)\s*(?P<recent_n>[0-9]{{1,3}})\s*(?:个)?(?P<recent_unit>天|日|周|星期|礼拜|月)
    | (?P<recent_half_month>(?:近|最近|过去)半(?:个)?月)
    | (?P<recent_half_year>(?:近|最近|过去)半年)
    | (?-u:\b)(?P<en_ago_n>[0-9]{{1,3}})\s+(?P<en_ago_unit>days?|weeks?|months?|years?)\s+ago(?-u:\b)
    | (?-u:\b)(?:in\s+the\s+)?(?:last|past)\s+(?P<en_recent_n>[0-9]{{1,3}})\s+(?P<en_recent_unit>days?|weeks?|months?)(?-u:\b)
    | (?-u:\b)vor\s+(?P<de_ago_n>[0-9]{{1,3}})\s+(?P<de_ago_unit>tag(?:en)?|wochen?|monat(?:en)?|jahr(?:en)?)(?-u:\b)
    | (?-u:\b)(?P<en_week_first>{english_week})\s+(?:on\s+)?(?P<en_day_after>{english_day})(?-u:\b)
    | (?-u:\b)(?P<en_day_first>{english_day})\s+(?:of\s+)?(?P<en_week_after>{english_week})(?-u:\b)
    | (?-u:\b)(?P<de_week_first>{german_week})\s+(?:am\s+)?(?P<de_day_after>{german_day})(?-u:\b)
    | (?-u:\b)(?P<de_day_first>{german_day})\s+(?:der\s+)?(?P<de_week_after>{german_week})(?-u:\b)
    | (?-u:\b)last\s+(?P<en_last_day>{english_day})(?-u:\b)
    | (?-u:\b)letzte[nr]?\s+(?P<de_last_day>{german_day})(?-u:\b)
    | (?P<relative_day>大前天|前天|前日|前儿个?|昨天|昨日|昨儿个?|今天|今日)(?:\s*(?:的\s*)?{zh_tod})?
    | (?P<relative>前晚|前夜|昨晚|昨夜|今早|今晨|今午|今晚|{zh_tod}|刚才|刚刚|
        (?-u:\b)(?:day\s+before\s+yesterday(?:\s+{en_tod})?|yesterday(?:\s+{en_tod})?|last\s+night|today(?:\s+{en_tod})?|this\s+{en_tod}|this\s+week|week\s+before\s+last|last\s+week|this\s+month|last\s+month|this\s+year|last\s+year|
        vorgestern(?:\s+{de_tod})?|gestern(?:\s+{de_tod})?|heute(?:\s+{de_tod})?|diese\s+woche|vorletzte\s+woche|letzte\s+woche|diesen\s+monat|letzten\s+monat|dieses\s+jahr|letztes\s+jahr)(?-u:\b))
    | (?P<bare_weekday>(?:星期|礼拜|周)(?P<bw_day>[1-7]))
    | (?P<short>[0-9]{{1,2}})\s*(?:日|号)"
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
fn month_part_window(start: NaiveDate, part: &str) -> Option<DateWindow> {
    let full = month_start_window(start)?;
    if part.starts_with('某') {
        return Some(full);
    }
    match part {
        "初" | "上旬" => Some(DateWindow {
            start,
            end: start.with_day(10)?,
        }),
        "中" | "中旬" => Some(DateWindow {
            start: start.with_day(11)?,
            end: start.with_day(20)?,
        }),
        "底" | "末" | "下旬" => Some(DateWindow {
            start: start.with_day(21)?,
            end: full.end,
        }),
        _ => None,
    }
}
fn clamp_to_today(window: DateWindow, today: NaiveDate) -> Option<DateWindow> {
    if window.start > today {
        return None;
    }
    Some(DateWindow {
        start: window.start,
        end: window.end.min(today),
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
        None => {
            let win = DateWindow {
                start: monday,
                end: offset(6)?,
            };
            if n == 0 {
                clamp_to_today(win, today)
            } else {
                Some(win)
            }
        }
        Some("末") => {
            let win = DateWindow {
                start: offset(5)?,
                end: offset(6)?,
            };
            if n == 0 {
                clamp_to_today(win, today)
            } else {
                Some(win)
            }
        }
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
        let (year, is_current_year) = match y {
            "今年" => (today.year(), true),
            "去年" => (today.year() - 1, false),
            "前年" => (today.year() - 2, false),
            other => {
                let parsed = i32::try_from(number(other.strip_suffix('年')?.trim())?).ok()?;
                (parsed, parsed == today.year())
            }
        };
        if let Some(half) = text("year_half") {
            let win = match half {
                "上半年" => DateWindow {
                    start: NaiveDate::from_ymd_opt(year, 1, 1)?,
                    end: NaiveDate::from_ymd_opt(year, 6, 30)?,
                },
                "下半年" => DateWindow {
                    start: NaiveDate::from_ymd_opt(year, 7, 1)?,
                    end: NaiveDate::from_ymd_opt(year, 12, 31)?,
                },
                _ => return None,
            };
            return if is_current_year {
                clamp_to_today(win, today)
            } else {
                Some(win)
            };
        }
        if text("year_vague").is_some() {
            let win = calendar_year(year)?;
            return if is_current_year {
                clamp_to_today(win, today)
            } else {
                Some(win)
            };
        }
        return match (text("month"), text("date"), text("ym_part")) {
            (Some(_), Some(_), _) => {
                Some(day(NaiveDate::from_ymd_opt(year, n("month")?, n("date")?)?))
            }
            (Some(_), None, Some(part)) => {
                let start = NaiveDate::from_ymd_opt(year, n("month")?, 1)?;
                let win = month_part_window(start, part)?;
                if is_current_year {
                    clamp_to_today(win, today)
                } else {
                    Some(win)
                }
            }
            (Some(_), None, None) => {
                let win = month_start_window(NaiveDate::from_ymd_opt(year, n("month")?, 1)?)?;
                if is_current_year {
                    clamp_to_today(win, today)
                } else {
                    Some(win)
                }
            }
            _ => {
                let win = calendar_year(year)?;
                if is_current_year {
                    clamp_to_today(win, today)
                } else {
                    Some(win)
                }
            }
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
    if text("only_m").is_some() {
        let month = n("only_m")?;
        if !(1..=12).contains(&month) {
            return None;
        }
        let year = if month <= today.month() {
            today.year()
        } else {
            today.year() - 1
        };
        let start = NaiveDate::from_ymd_opt(year, month, 1)?;
        let win = match text("om_part") {
            Some(part) => month_part_window(start, part)?,
            None => month_start_window(start)?,
        };
        return if year == today.year() && month == today.month() {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(prefix) = text("monthword") {
        let sub = match prefix {
            "这" | "本" | "当" => 0,
            "上" => 1,
            "上上" => 2,
            _ => return None,
        };
        let start = today.with_day(1)?.checked_sub_months(Months::new(sub))?;
        if text("md").is_some() {
            return Some(day(start.with_day(n("md")?)?));
        }
        let win = match text("mpart") {
            Some(part) => month_part_window(start, part)?,
            None => month_start_window(start)?,
        };
        return if sub == 0 {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    if let Some(prefix) = text("week") {
        let offset = match prefix {
            "这" | "本" => 0,
            "上" => 1,
            "上上" => 2,
            _ => return None,
        };
        return week(today, offset, text("weekday"));
    }
    if let Some(unit) = text("ago_unit") {
        let count = n("ago_n")?;
        if count == 0 {
            return None;
        }
        return match unit {
            "天" | "日" => Some(day(today.checked_sub_days(Days::new(u64::from(count)))?)),
            "周" | "星期" | "礼拜" => week(today, u64::from(count), None),
            "月" => {
                let start = today.with_day(1)?.checked_sub_months(Months::new(count))?;
                month_start_window(start)
            }
            "年" => calendar_year(today.year() - i32::try_from(count).ok()?),
            _ => None,
        };
    }
    if text("half_month_ago").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_days(Days::new(16))?,
            end: today.checked_sub_days(Days::new(14))?,
        });
    }
    if text("half_year_ago").is_some() {
        let start = today.with_day(1)?.checked_sub_months(Months::new(6))?;
        return month_start_window(start);
    }
    if text("past_couple_days").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_days(Days::new(3))?,
            end: today.checked_sub_days(Days::new(1))?,
        });
    }
    if let Some(unit) = text("recent_unit") {
        let count = n("recent_n")?;
        if count == 0 {
            return None;
        }
        let start = match unit {
            "天" | "日" => today.checked_sub_days(Days::new(u64::from(count - 1)))?,
            "周" | "星期" | "礼拜" => {
                today.checked_sub_days(Days::new(u64::from(count) * 7 - 1))?
            }
            "月" => today.checked_sub_months(Months::new(count))?,
            _ => return None,
        };
        return Some(DateWindow { start, end: today });
    }
    if text("recent_half_month").is_some() {
        let start = today.checked_sub_days(Days::new(15))?;
        return Some(DateWindow { start, end: today });
    }
    if text("recent_half_year").is_some() {
        let start = today.checked_sub_months(Months::new(6))?;
        return Some(DateWindow { start, end: today });
    }
    if let Some(unit) = text("en_ago_unit") {
        let count = n("en_ago_n")?;
        if count == 0 {
            return None;
        }
        return match unit.to_ascii_lowercase().as_str() {
            "day" | "days" => Some(day(today.checked_sub_days(Days::new(u64::from(count)))?)),
            "week" | "weeks" => week(today, u64::from(count), None),
            "month" | "months" => {
                let start = today.with_day(1)?.checked_sub_months(Months::new(count))?;
                month_start_window(start)
            }
            "year" | "years" => calendar_year(today.year() - i32::try_from(count).ok()?),
            _ => None,
        };
    }
    if let Some(unit) = text("en_recent_unit") {
        let count = n("en_recent_n")?;
        if count == 0 {
            return None;
        }
        let start = match unit.to_ascii_lowercase().as_str() {
            "day" | "days" => today.checked_sub_days(Days::new(u64::from(count - 1)))?,
            "week" | "weeks" => today.checked_sub_days(Days::new(u64::from(count) * 7 - 1))?,
            "month" | "months" => today.checked_sub_months(Months::new(count))?,
            _ => return None,
        };
        return Some(DateWindow { start, end: today });
    }
    if let Some(unit) = text("de_ago_unit") {
        let count = n("de_ago_n")?;
        if count == 0 {
            return None;
        }
        let lower = unit.to_ascii_lowercase();
        return if lower.starts_with("tag") {
            Some(day(today.checked_sub_days(Days::new(u64::from(count)))?))
        } else if lower.starts_with("woche") {
            week(today, u64::from(count), None)
        } else if lower.starts_with("monat") {
            let start = today.with_day(1)?.checked_sub_months(Months::new(count))?;
            month_start_window(start)
        } else if lower.starts_with("jahr") {
            calendar_year(today.year() - i32::try_from(count).ok()?)
        } else {
            None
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
    if let Some(bw) = text("bw_day") {
        let target = weekday_offset(bw)?;
        let current = u64::from(today.weekday().num_days_from_monday());
        let delta = if target <= current {
            current - target
        } else {
            current + 7 - target
        };
        return Some(day(today.checked_sub_days(Days::new(delta))?));
    }
    if text("short").is_some() {
        let dom = n("short")?;
        if let Some(start) = range_start {
            return Some(day(start.with_day(dom)?));
        }
        let this_month = today.with_day(1)?;
        if let Some(d) = this_month.with_day(dom).filter(|d| *d <= today) {
            return Some(day(d));
        }
        let prev_month = this_month.checked_sub_months(Months::new(1))?;
        return Some(day(prev_month.with_day(dom)?));
    }
    let prev = |n| Some(day(today.checked_sub_days(Days::new(n))?));
    if let Some(rday) = text("relative_day") {
        return match rday {
            "今天" | "今日" => prev(0),
            "昨天" | "昨日" | "昨儿" | "昨儿个" => prev(1),
            "前天" | "前日" | "前儿" | "前儿个" => prev(2),
            "大前天" => prev(3),
            _ => None,
        };
    }
    let relative = text("relative")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    match relative.as_str() {
        "今早" | "今晨" | "今午" | "今晚" | "凌晨" | "清晨" | "早晨" | "早上" | "上午" | "中午"
        | "下午" | "傍晚" | "晚上" | "晚间" | "夜里" | "半夜" | "刚才" | "刚刚" | "today"
        | "heute" => prev(0),
        "昨晚" | "昨夜" | "last night" | "yesterday" | "gestern" => prev(1),
        "前晚" | "前夜" | "day before yesterday" | "vorgestern" => prev(2),
        "this week" | "diese woche" => week(today, 0, None),
        "last week" | "letzte woche" => week(today, 1, None),
        "week before last" | "vorletzte woche" => week(today, 2, None),
        "this month" | "diesen monat" => {
            clamp_to_today(month_start_window(today.with_day(1)?)?, today)
        }
        "last month" | "letzten monat" => {
            month_start_window(today.with_day(1)?.checked_sub_months(Months::new(1))?)
        }
        "this year" | "dieses jahr" => clamp_to_today(calendar_year(today.year())?, today),
        "last year" | "letztes jahr" => calendar_year(today.year() - 1),
        other
            if other.starts_with("today ")
                || other.starts_with("this ")
                || other.starts_with("heute ") =>
        {
            prev(0)
        }
        other if other.starts_with("yesterday ") || other.starts_with("gestern ") => prev(1),
        other
            if other.starts_with("day before yesterday ") || other.starts_with("vorgestern ") =>
        {
            prev(2)
        }
        _ => None,
    }
}

struct Mention<'a> {
    phrase: &'a str,
    window: DateWindow,
}

// Return the exact user-authored spans as well as their calendar bounds. A
// substring like "去年" in "去年5月" must never authorize reading the whole year.
fn mentions<'a>(grammar: &Regex, q: &'a str, today: NaiveDate) -> Option<Vec<Mention<'a>>> {
    let mut found = Vec::<(usize, usize, DateWindow)>::new();
    for c in grammar.captures_iter(q) {
        let m = c.get(0)?;
        let (before, after) = (&q[..m.start()], &q[m.end()..]);
        let is_ascii_digit = |ch: char| ch.is_ascii_digit();
        if (m.as_str().starts_with(is_ascii_digit) && before.ends_with(is_ascii_digit))
            || (m.as_str().ends_with(is_ascii_digit) && after.starts_with(is_ascii_digit))
            || (before.ends_with('上') && m.as_str().starts_with('上'))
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

fn is_today_alias(term: &str) -> bool {
    matches!(
        term.trim().to_lowercase().as_str(),
        "今天" | "今日" | "today" | "heute"
    )
}

fn strip_subday_suffix(s: &str) -> &str {
    let s = s.trim();
    for suffix in [
        "凌晨", "清晨", "早晨", "早上", "上午", "中午", "下午", "傍晚", "晚上", "晚间", "夜里",
        "半夜",
    ] {
        if let Some(rest) = s.strip_suffix(suffix) {
            let rest = rest.trim().strip_suffix('的').unwrap_or(rest).trim();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    let lower = s.to_ascii_lowercase();
    for suffix in [
        " morning",
        " afternoon",
        " evening",
        " night",
        " morgen",
        " vormittag",
        " mittag",
        " nachmittag",
        " abend",
        " nacht",
    ] {
        if lower.ends_with(suffix) && s.len() > suffix.len() {
            return s[..s.len() - suffix.len()].trim();
        }
    }
    s
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackDateExtraction {
    pub date_terms: Vec<String>,
    pub windows: Vec<DateWindow>,
    pub stripped_query: String,
}

impl Calendar {
    pub fn new() -> Result<Self> {
        Ok(Self {
            grammar: grammar()?,
        })
    }

    /// Deterministically extract date phrases directly from `query` for fallback
    /// context search: keeps only the longest phrase when one matched date phrase
    /// contains another (e.g. "上上周" over "上周", "上月5号" over "上月"), resolves
    /// them to absolute calendar windows, and returns the original query with all
    /// matched date spans stripped out.
    pub fn extract_fallback_dates(&self, query: &str, today: NaiveDate) -> FallbackDateExtraction {
        let (norm_query, char_map) = normalize_date_text_with_map(query);
        let mut raw_matches = Vec::<(usize, usize, DateWindow)>::new();
        for c in self.grammar.captures_iter(&norm_query) {
            let Some(m) = c.get(0) else {
                continue;
            };
            let (before, after) = (&norm_query[..m.start()], &norm_query[m.end()..]);
            let is_ascii_digit = |ch: char| ch.is_ascii_digit();
            if (m.as_str().starts_with(is_ascii_digit) && before.ends_with(is_ascii_digit))
                || (m.as_str().ends_with(is_ascii_digit) && after.starts_with(is_ascii_digit))
                || (before.ends_with('上') && m.as_str().starts_with('上'))
            {
                continue;
            }
            let range_start = raw_matches
                .last()
                .filter(|(_, end, _)| range_separator(&norm_query[*end..m.start()]))
                .map(|(_, _, w)| w.start);
            let Some(window) = parse(&c, today, range_start) else {
                continue;
            };
            if window.start > window.end
                || window.end > today
                || (window.end - window.start).num_days() > 366
            {
                continue;
            }
            raw_matches.push((m.start(), m.end(), window));
        }
        // Merge explicit date ranges ("A 到 B") when valid.
        let mut norm_spans = Vec::<(usize, usize, DateWindow)>::new();
        let mut idx = 0;
        while idx < raw_matches.len() {
            let (a, b, left) = raw_matches[idx];
            if let Some(&(ra, rb, right)) = raw_matches.get(idx + 1) {
                if range_separator(&norm_query[b..ra]) {
                    let combined = DateWindow {
                        start: left.start,
                        end: right.end,
                    };
                    if combined.start <= combined.end
                        && combined.end <= today
                        && (combined.end - combined.start).num_days() <= 366
                    {
                        norm_spans.push((a, rb, combined));
                        idx += 2;
                        continue;
                    }
                }
            }
            norm_spans.push((a, b, left));
            idx += 1;
        }
        struct Candidate {
            orig_start: usize,
            orig_end: usize,
            orig_phrase: String,
            norm_phrase: String,
            window: DateWindow,
        }
        let mut candidates = Vec::with_capacity(norm_spans.len());
        for (n_start, n_end, window) in norm_spans {
            let c_start = norm_query[..n_start].chars().count();
            let c_end = norm_query[..n_end].chars().count();
            if c_start >= c_end || c_end > char_map.len() {
                continue;
            }
            let orig_start = char_map[c_start].0;
            let orig_end = char_map[c_end - 1].1;
            let orig_phrase = query[orig_start..orig_end].trim().to_owned();
            let norm_phrase = norm_query[n_start..n_end].trim().to_owned();
            if orig_phrase.is_empty() {
                continue;
            }
            candidates.push(Candidate {
                orig_start,
                orig_end,
                orig_phrase,
                norm_phrase,
                window,
            });
        }
        // Remove all matched date spans from the original query (replacing with space).
        let mut remove_ranges: Vec<(usize, usize)> = candidates
            .iter()
            .map(|c| (c.orig_start, c.orig_end))
            .collect();
        remove_ranges.sort_unstable();
        let mut merged_ranges: Vec<(usize, usize)> = Vec::new();
        for (start, end) in remove_ranges {
            if let Some(last) = merged_ranges.last_mut() {
                if start <= last.1 {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            merged_ranges.push((start, end));
        }
        let mut stripped = String::with_capacity(query.len());
        let mut cursor = 0usize;
        for (start, end) in merged_ranges {
            if start > cursor {
                stripped.push_str(&query[cursor..start]);
            }
            stripped.push(' ');
            cursor = end;
        }
        if cursor < query.len() {
            stripped.push_str(&query[cursor..]);
        }

        // Containment deduplication: if one matched date phrase is strictly contained
        // inside a longer matched date phrase (e.g. "上周" in "上上周", "上月" in "上月5号"),
        // keep only the longer one.
        let mut kept = Vec::new();
        for (i, cand) in candidates.iter().enumerate() {
            let a_orig_len = cand.orig_phrase.chars().count();
            let a_norm_len = cand.norm_phrase.chars().count();
            let a_orig_low = cand.orig_phrase.to_lowercase();
            let a_norm_low = cand.norm_phrase.to_lowercase();
            let contained_by_longer = candidates.iter().enumerate().any(|(j, other)| {
                if i == j {
                    return false;
                }
                let b_orig_len = other.orig_phrase.chars().count();
                let b_norm_len = other.norm_phrase.chars().count();
                (b_orig_len > a_orig_len
                    && other.orig_phrase.to_lowercase().contains(&a_orig_low))
                    || (b_norm_len > a_norm_len
                        && other.norm_phrase.to_lowercase().contains(&a_norm_low))
            });
            if !contained_by_longer {
                kept.push(cand);
            }
        }
        let mut date_terms = Vec::new();
        let mut windows = Vec::new();
        for cand in kept {
            if !date_terms
                .iter()
                .any(|t: &String| t.eq_ignore_ascii_case(&cand.orig_phrase))
                && date_terms.len() < 4
            {
                date_terms.push(cand.orig_phrase.clone());
            }
            if !windows.contains(&cand.window) && windows.len() < 4 {
                windows.push(cand.window);
            }
        }
        FallbackDateExtraction {
            date_terms,
            windows,
            stripped_query: stripped.trim().to_owned(),
        }
    }

    /// Model dates must quote complete current-query spans (after Chinese-to-Arabic
    /// numeral normalization), except that inferred "今天" is accepted when the query
    /// contains a same-day expression (e.g. "上午", "刚才"). Empty `terms` means an
    /// unbounded global search ordered by time, unless the query explicitly names a
    /// non-today date that the model omitted.
    pub fn resolve(
        &self,
        query: &str,
        terms: &[String],
        today: NaiveDate,
    ) -> Result<Vec<DateWindow>> {
        if terms.len() > 4 {
            return Err(Error::ModelOutput);
        }
        let norm_query = normalize_date_text(query);
        let spans = mentions(&self.grammar, &norm_query, today).ok_or(Error::ModelOutput)?;
        if terms.is_empty() {
            return if spans.iter().all(|m| m.window == day(today)) {
                Ok(Vec::new())
            } else {
                Err(Error::ModelOutput)
            };
        }
        let mut result = Vec::new();
        for term in terms {
            if term.is_empty()
                || term.len() > 128
                || term.trim() != term
                || term.chars().any(char::is_control)
            {
                return Err(Error::ModelOutput);
            }
            let norm_term = normalize_date_text(term);
            let window = spans
                .iter()
                .find(|m| {
                    m.phrase.eq_ignore_ascii_case(&norm_term)
                        || strip_subday_suffix(m.phrase).eq_ignore_ascii_case(&norm_term)
                })
                .map(|m| m.window)
                .or_else(|| {
                    (is_today_alias(&norm_term) && spans.iter().any(|m| m.window == day(today)))
                        .then_some(day(today))
                })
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

/// Resolve a model-extracted validity phrase to its inclusive expiry date.
/// Unlike context search, validity may point into the future. The returned
/// value is stable storage data rather than a relative phrase.
pub fn resolve_validity_date(phrase: &str) -> Result<String> {
    let today = chrono::Local::now().date_naive();
    resolve_validity_date_at(phrase, today)
}

pub fn resolve_validity_date_at(phrase: &str, today: NaiveDate) -> Result<String> {
    let phrase = phrase
        .trim()
        .trim_end_matches(['。', '.', '！', '!', '？', '?'])
        .trim();
    if phrase.is_empty() {
        return Ok(String::new());
    }
    let phrase = phrase
        .strip_suffix('内')
        .or_else(|| phrase.strip_suffix("之前"))
        .or_else(|| phrase.strip_suffix("前"))
        .unwrap_or(phrase)
        .trim();
    let date = if let Some(caps) = Regex::new(
        r"^(?P<y>[0-9]{4})[年/.-](?P<m>[0-9]{1,2})[月/.-](?P<d>[0-9]{1,2})(?:日|号)?$",
    )
    .map_err(|_| Error::Invalid("invalid_date_grammar"))?
    .captures(phrase)
    {
        NaiveDate::from_ymd_opt(
            caps["y"].parse().map_err(|_| Error::ModelOutput)?,
            caps["m"].parse().map_err(|_| Error::ModelOutput)?,
            caps["d"].parse().map_err(|_| Error::ModelOutput)?,
        )
        .ok_or(Error::ModelOutput)?
    } else if let Some(caps) = Regex::new(
        r"^(?P<prefix>这|本|下|下下)(?:个)?(?:月|月份)(?:(?P<d>[0-9]{1,2}|[一二两三四五六七八九十]{1,3})(?:日|号))?$",
    )
    .map_err(|_| Error::Invalid("invalid_date_grammar"))?
    .captures(phrase)
    {
        let prefix = &caps["prefix"];
        let offset = match prefix {
            "这" | "本" => 0,
            "下" => 1,
            "下下" => 2,
            _ => return Err(Error::ModelOutput),
        };
        let month = today
            .with_day(1)
            .and_then(|date| date.checked_add_months(Months::new(offset)))
            .ok_or(Error::ModelOutput)?;
        if let Some(day_text) = caps.name("d") {
            let day = number(day_text.as_str()).ok_or(Error::ModelOutput)?;
            month.with_day(day).ok_or(Error::ModelOutput)?
        } else {
            month
                .checked_add_months(Months::new(1))
                .and_then(|date| date.pred_opt())
                .ok_or(Error::ModelOutput)?
        }
    } else if let Some(caps) = Regex::new(
        r"^(?P<prefix>这|本|下|下下)(?:个)?(?:周|星期|礼拜)(?:(?P<weekday>[一二三四五六日天1-7]|末))?$",
    )
    .map_err(|_| Error::Invalid("invalid_date_grammar"))?
    .captures(phrase)
    {
        let prefix = &caps["prefix"];
        let weeks = match prefix {
            "这" | "本" => 0,
            "下" => 1,
            "下下" => 2,
            _ => return Err(Error::ModelOutput),
        };
        let monday = today
            .checked_sub_days(Days::new(u64::from(today.weekday().num_days_from_monday())))
            .and_then(|date| date.checked_add_days(Days::new(weeks * 7)))
            .ok_or(Error::ModelOutput)?;
        if let Some(weekday) = caps.name("weekday") {
            if weekday.as_str() == "末" {
                monday.checked_add_days(Days::new(6)).ok_or(Error::ModelOutput)?
            } else {
                monday
                    .checked_add_days(Days::new(weekday_offset(weekday.as_str()).ok_or(Error::ModelOutput)?))
                    .ok_or(Error::ModelOutput)?
            }
        } else {
            monday.checked_add_days(Days::new(6)).ok_or(Error::ModelOutput)?
        }
    } else if matches!(phrase.to_ascii_lowercase().as_str(), "next week" | "next month") {
        if phrase.eq_ignore_ascii_case("next week") {
            today
                .checked_sub_days(Days::new(u64::from(today.weekday().num_days_from_monday())))
                .and_then(|date| date.checked_add_days(Days::new(13)))
                .ok_or(Error::ModelOutput)?
        } else {
            today
                .with_day(1)
                .and_then(|date| date.checked_add_months(Months::new(2)))
                .and_then(|date| date.pred_opt())
                .ok_or(Error::ModelOutput)?
        }
    } else {
        return Err(Error::ModelOutput);
    };
    Ok(date.format("%Y/%m/%d").to_string())
}

pub fn validity_expired(validity_date: &str, today: NaiveDate) -> Result<bool> {
    if validity_date.trim().is_empty() {
        return Ok(false);
    }
    let date = NaiveDate::parse_from_str(validity_date.trim(), "%Y/%m/%d")
        .map_err(|_| Error::Invalid("invalid_validity_date"))?;
    Ok(date < today)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn validity_phrases_resolve_to_absolute_expiry_dates() {
        let today = date("2026-12-01");
        for (phrase, expected) in [
            ("这周", "2026/12/06"),
            ("下周", "2026/12/13"),
            ("下下周五", "2026/12/18"),
            ("下个月", "2027/01/31"),
            ("下月3号", "2027/01/03"),
            ("2026/12/31", "2026/12/31"),
        ] {
            assert_eq!(resolve_validity_date_at(phrase, today).unwrap(), expected);
        }
        assert_eq!(resolve_validity_date_at("", today).unwrap(), "");
        assert!(resolve_validity_date_at("某个时候", today).is_err());
        assert!(validity_expired("2026/11/30", today).unwrap());
        assert!(!validity_expired("2026/12/01", today).unwrap());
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
    fn empty_date_term_means_global_search_and_rejects_missing_past() {
        let calendar = Calendar::new().unwrap();
        let today = date("2026-03-08");
        for query in ["会议", "今天会议", "today meeting", "heute Termin"] {
            let window = calendar.resolve(query, &[], today).unwrap();
            assert!(window.is_empty(), "{query}");
        }
        for query in ["今天和昨天会议", "上月5号会议", "2026-02-30会议"] {
            assert!(calendar.resolve(query, &[], today).is_err());
        }
    }

    #[test]
    fn chinese_numerals_normalize_to_arabic_digits() {
        assert_eq!(normalize_date_text("上周五"), "上周5");
        assert_eq!(normalize_date_text("上上个星期天"), "上上个星期7");
        assert_eq!(normalize_date_text("上月十三号"), "上月13号");
        assert_eq!(normalize_date_text("去年十一月三日"), "去年11月3日");
        assert_eq!(
            normalize_date_text("二〇二四年二月二十日到二十二日"),
            "2024年2月20日到22日"
        );
        assert_eq!(normalize_date_text("三天前"), "3天前");
        assert_eq!(normalize_date_text("两周前"), "2周前");
        assert_eq!(normalize_date_text("三个月前"), "3个月前");
    }

    #[test]
    fn extended_colloquial_date_expressions_and_inferred_today() {
        for (phrase, start, end) in [
            ("三天前", "2026-11-30", "2026-11-30"),
            ("3天前", "2026-11-30", "2026-11-30"),
            ("昨晚", "2026-12-02", "2026-12-02"),
            ("最近3天", "2026-12-01", "2026-12-03"),
            ("近7天", "2026-11-27", "2026-12-03"),
            ("本周", "2026-11-30", "2026-12-03"),
            ("这周二", "2026-12-01", "2026-12-01"),
            ("周三", "2026-12-02", "2026-12-02"),
            ("周五", "2026-11-27", "2026-11-27"),
            ("上周末", "2026-11-28", "2026-11-29"),
            ("两周前", "2026-11-16", "2026-11-22"),
            ("本月", "2026-12-01", "2026-12-03"),
            ("本月初", "2026-12-01", "2026-12-03"),
            ("上个月某天", "2026-11-01", "2026-11-30"),
            ("上个月上旬", "2026-11-01", "2026-11-10"),
            ("上个月中旬", "2026-11-11", "2026-11-20"),
            ("上个月下旬", "2026-11-21", "2026-11-30"),
            ("上月十三号", "2026-11-13", "2026-11-13"),
            ("上上个月", "2026-10-01", "2026-10-31"),
            ("三个月前", "2026-09-01", "2026-09-30"),
            ("10月份", "2026-10-01", "2026-10-31"),
            ("今年", "2026-01-01", "2026-12-03"),
            ("今年上半年", "2026-01-01", "2026-06-30"),
            ("去年某月", "2025-01-01", "2025-12-31"),
            ("去年某月某天", "2025-01-01", "2025-12-31"),
            ("去年11月某天", "2025-11-01", "2025-11-30"),
            ("前年", "2024-01-01", "2024-12-31"),
            ("前年5月3日", "2024-05-03", "2024-05-03"),
        ] {
            check("2026-12-03", phrase, start, end);
        }
        let calendar = Calendar::new().unwrap();
        let today = date("2026-12-03");
        for query in [
            "上午说的会议几点开始？",
            "早上说的那首歌叫什么名字？",
            "刚才提到的餐厅在哪？",
        ] {
            assert_eq!(
                calendar.resolve(query, &["今天".into()], today).unwrap(),
                vec![day(today)],
                "{query}"
            );
        }
        // Without any same-day cue, fabricated "今天" is still rejected.
        assert!(calendar.resolve("会议", &["今天".into()], today).is_err());
    }

    #[test]
    fn time_of_day_suffixes_colloquial_and_multilingual_relative_dates() {
        for (phrase, start, end) in [
            ("昨天上午", "2026-12-02", "2026-12-02"),
            ("昨天下午", "2026-12-02", "2026-12-02"),
            ("前天晚上", "2026-12-01", "2026-12-01"),
            ("今天早上", "2026-12-03", "2026-12-03"),
            ("大前天凌晨", "2026-11-30", "2026-11-30"),
            ("昨儿", "2026-12-02", "2026-12-02"),
            ("昨儿个", "2026-12-02", "2026-12-02"),
            ("前儿", "2026-12-01", "2026-12-01"),
            ("前晚", "2026-12-01", "2026-12-01"),
            ("前两天", "2026-11-30", "2026-12-02"),
            ("半个月前", "2026-11-17", "2026-11-19"),
            ("近半个月", "2026-11-18", "2026-12-03"),
            ("3 days ago", "2026-11-30", "2026-11-30"),
            ("2 weeks ago", "2026-11-16", "2026-11-22"),
            ("last 3 days", "2026-12-01", "2026-12-03"),
            ("this morning", "2026-12-03", "2026-12-03"),
            ("yesterday afternoon", "2026-12-02", "2026-12-02"),
            ("last night", "2026-12-02", "2026-12-02"),
            ("vor 3 Tagen", "2026-11-30", "2026-11-30"),
            ("heute Morgen", "2026-12-03", "2026-12-03"),
            ("gestern Abend", "2026-12-02", "2026-12-02"),
        ] {
            check("2026-12-03", phrase, start, end);
        }
        let calendar = Calendar::new().unwrap();
        let today = date("2026-12-03");
        // Model stripping sub-day suffix on a single-day phrase still resolves cleanly.
        assert_eq!(
            calendar
                .resolve("昨天上午妈妈测的血压是多少？", &["昨天".into()], today)
                .unwrap(),
            vec![day(date("2026-12-02"))]
        );
        assert_eq!(
            calendar
                .resolve("前天晚上说的评审会几点？", &["前天".into()], today)
                .unwrap(),
            vec![day(date("2026-12-01"))]
        );
        assert_eq!(
            calendar
                .resolve("What happened yesterday afternoon?", &["yesterday".into()], today)
                .unwrap(),
            vec![day(date("2026-12-02"))]
        );
        // "前几天" remains a vague non-date phrase so empty date_term triggers global search.
        assert!(calendar
            .resolve("前几天说的保修卡放在哪了？", &[], today)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn extract_fallback_dates_dedups_contained_terms_and_strips_raw_query() {
        let calendar = Calendar::new().unwrap();
        let today = date("2026-12-03");

        let ex1 = calendar.extract_fallback_dates("上上周和上周的会议安排", today);
        assert_eq!(ex1.date_terms, vec!["上上周".to_string()]);
        assert_eq!(
            ex1.windows,
            vec![DateWindow {
                start: date("2026-11-16"),
                end: date("2026-11-22"),
            }]
        );
        assert!(!ex1.stripped_query.contains("上上周"));
        assert!(!ex1.stripped_query.contains("上周"));
        assert!(ex1.stripped_query.contains("会议安排"));

        let ex2 = calendar.extract_fallback_dates("上月和上月5号的账单明细", today);
        assert_eq!(ex2.date_terms, vec!["上月5号".to_string()]);
        assert_eq!(ex2.windows, vec![day(date("2026-11-05"))]);
        assert!(!ex2.stripped_query.contains("上月"));
        assert!(!ex2.stripped_query.contains("5号"));
        assert!(ex2.stripped_query.contains("账单明细"));

        let ex3 = calendar.extract_fallback_dates("三天前去三亚旅游预算多少", today);
        assert_eq!(ex3.date_terms, vec!["三天前".to_string()]);
        assert_eq!(ex3.windows, vec![day(date("2026-11-30"))]);
        assert_eq!(ex3.stripped_query, "去三亚旅游预算多少");

        let ex4 = calendar.extract_fallback_dates("昨天和今天的血压记录", today);
        assert_eq!(ex4.date_terms, vec!["昨天".to_string(), "今天".to_string()]);
        assert_eq!(
            ex4.windows,
            vec![day(date("2026-12-02")), day(date("2026-12-03"))]
        );
        assert!(ex4.stripped_query.contains("血压记录"));
        assert!(!ex4.stripped_query.contains("昨天"));
        assert!(!ex4.stripped_query.contains("今天"));

        let ex5 = calendar.extract_fallback_dates("没有任何日期的咖啡豆偏好", today);
        assert!(ex5.date_terms.is_empty());
        assert!(ex5.windows.is_empty());
        assert_eq!(ex5.stripped_query, "没有任何日期的咖啡豆偏好");
    }
}
