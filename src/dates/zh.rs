use super::common::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use regex::{Captures, Regex};
use std::sync::OnceLock;

pub fn normalize_date_text(input: &str) -> String {
    normalize_date_text_with_map(input).0
}

pub(crate) fn normalize_date_text_with_map(input: &str) -> (String, Vec<(usize, usize)>) {
    let orig: Vec<(usize, char, usize)> = input
        .char_indices()
        .map(|(b, ch)| (b, ch, b + ch.len_utf8()))
        .collect();
    let mut pre: Vec<(usize, char, usize)> = Vec::with_capacity(orig.len());
    let mut i = 0;
    while i < orig.len() {
        let (b_start, ch, b_end) = orig[i];
        if ch == '：' {
            pre.push((b_start, ':', b_end));
            i += 1;
            continue;
        }
        let after_zhou = i >= 1
            && orig[i - 1].1 == '周'
            && !(i >= 2 && (orig[i - 2].1.is_ascii_digit() || is_cn_numeral(orig[i - 2].1)));
        let after_xingqi = i >= 2
            && ((orig[i - 2].1 == '星' && orig[i - 1].1 == '期')
                || (orig[i - 2].1 == '礼' && orig[i - 1].1 == '拜'));
        if after_zhou || after_xingqi {
            let wd_digit = match ch {
                '一' | '1' => Some('1'),
                '二' | '2' => Some('2'),
                '三' | '3' => Some('3'),
                '四' | '4' => Some('4'),
                '五' | '5' => Some('5'),
                '六' | '6' => Some('6'),
                '日' | '天' | '7' => Some('7'),
                _ => None,
            };
            if let Some(dch) = wd_digit {
                pre.push((b_start, dch, b_end));
                if i + 1 < orig.len()
                    && (orig[i + 1].1.is_ascii_digit() || is_cn_numeral(orig[i + 1].1))
                {
                    pre.push((b_start, ' ', b_end));
                }
                i += 1;
                continue;
            }
        }
        pre.push((b_start, ch, b_end));
        i += 1;
    }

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

pub(crate) fn number(s: &str) -> Option<u32> {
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
    s.chars()
        .try_fold(0u32, |v, ch| v.checked_mul(10)?.checked_add(digit(ch)?))
}

pub(crate) const ZH_TOD_PATTERN: &str = r"(?:大清早|一大早|清早|清晨|早晨|早上|早间|凌晨|后半夜|前半夜|半夜|午夜|子夜|深夜|夜里|夜间|夜晚|上午|正午|晌午|午间|中午|午后|下午|黄昏|傍晚|晚上|晚间|入夜|黎明|拂晓|破晓|白天)";

pub(crate) const ZH_VALIDITY_TOD_PATTERN: &str = r"(?:大清早|一大早|清早|清晨|早晨|早上|早间|凌晨|后半夜|前半夜|半夜|午夜|子夜|深夜|夜里|夜间|夜晚|上午|正午|晌午|午间|中午|午后|下午|黄昏|傍晚|晚上|晚间|入夜|黎明|拂晓|破晓|全天|一整天|整天|白天)";

pub(crate) const ZH_CLOCK_TAIL_PATTERN: &str = r"(?:差\s*[0-5]?[0-9]\s*分(?:钟)?\s*(?:2[0-4]|[01]?[0-9])\s*[点时](?:钟)?(?:\s*(?:左右|前后|许))?|(?:2[0-4]|[01]?[0-9])\s*:\s*[0-5][0-9](?::[0-5][0-9])?(?:\s*(?:多钟?|来钟|左右|前后|许))?|(?:2[0-4]|[01]?[0-9])\s*[点时](?:\s*(?:半|整|[13]刻|差\s*[0-5]?[0-9]\s*分(?:钟)?|[0-5]?[0-9]\s*(?:分钟|分)|[0-5]?[0-9]|钟))?(?:\s*钟)?(?:\s*(?:多钟?|来钟|左右|前后|许))?)";

struct ZhSubdayGrammar {
    de_prefix: Regex,
    tod: Regex,
    clock_before: Regex,
    clock_colon: Regex,
    clock_hour: Regex,
    clock_explicit_tail: Regex,
    clock_bare_min: Regex,
    clock_approx: Regex,
    sep: Regex,
    pure_clock: Regex,
}

fn subday_grammar() -> &'static ZhSubdayGrammar {
    static GRAMMAR: OnceLock<ZhSubdayGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| ZhSubdayGrammar {
        de_prefix: Regex::new(r"^\s*(?:的\s*)?").expect("valid de_prefix"),
        tod: Regex::new(&format!(r"^{ZH_TOD_PATTERN}")).expect("valid zh tod"),
        clock_before: Regex::new(
            r"^差\s*[0-5]?[0-9]\s*分(?:钟)?\s*(?:2[0-4]|[01]?[0-9])\s*[点时](?:钟)?(?:\s*(?:左右|前后|许))?",
        )
        .expect("valid clock_before"),
        clock_colon: Regex::new(
            r"^(?:2[0-4]|[01]?[0-9])\s*:\s*[0-5][0-9](?::[0-5][0-9])?(?:\s*(?:多钟?|来钟|左右|前后|许))?",
        )
        .expect("valid clock_colon"),
        clock_hour: Regex::new(r"^(?P<h>2[0-4]|[01]?[0-9])\s*(?P<sep>[点时])")
            .expect("valid clock_hour"),
        clock_explicit_tail: Regex::new(
            r"^\s*(?:(?:半|整|[13]刻|差\s*[0-5]?[0-9]\s*分(?:钟)?|[0-5]?[0-9]\s*(?:分钟|分)|钟)(?:\s*钟)?)",
        )
        .expect("valid clock_explicit_tail"),
        clock_bare_min: Regex::new(r"^\s*[0-5]?[0-9]").expect("valid clock_bare_min"),
        clock_approx: Regex::new(r"^\s*(?:多钟?|来钟|左右|前后|许)").expect("valid clock_approx"),
        sep: Regex::new(r"^\s*(?:到|至|~|～|-|和|与|及|、)\s*").expect("valid zh subday sep"),
        pure_clock: Regex::new(&format!(
            r"^{ZH_CLOCK_TAIL_PATTERN}(?:\s*(?:到|至|~|～|-|和|与|及|、)\s*(?:{ZH_VALIDITY_TOD_PATTERN}\s*(?:的\s*)?)?{ZH_CLOCK_TAIL_PATTERN})*$"
        ))
        .expect("valid pure_clock"),
    })
}

fn is_non_time_minute_follower(after: &str) -> bool {
    let Some(ch) = after.chars().next() else {
        return false;
    };
    ch.is_ascii_digit()
        || matches!(
            ch,
            '元' | '块' | '毛' | '角' | '米' | '厘' | '毫' | '公' | '千' | '斤' | '克' | '个'
                | '件' | '次' | '人' | '页' | '天' | '月' | '年' | '号' | '日' | '%' | '折' | '倍'
                | '度' | '岁' | '楼' | '层' | '排' | '座' | '路' | '线' | '室' | '栋' | '幢' | '万'
                | '亿' | '点' | '时'
        )
}

fn is_enum_point_follower(after: &str) -> bool {
    [
        "意见", "建议", "要求", "原因", "理由", "问题", "注意", "说明", "体会", "想法", "原则",
        "总结", "变化", "改进", "心得", "区别", "不同", "好处", "优势", "缺点", "不足",
    ]
    .iter()
    .any(|w| after.starts_with(w))
}

fn match_leading_zh_tod(norm: &str, pos: usize) -> Option<usize> {
    let g = subday_grammar();
    let rest = &norm[pos..];
    let m = g.tod.find(rest)?;
    let end = pos + m.end();
    if m.as_str() == "下午" && norm[end..].starts_with('茶') {
        return None;
    }
    Some(end)
}

fn match_leading_zh_clock(
    norm: &str,
    orig: &str,
    char_map: &[(usize, usize)],
    pos: usize,
    has_tod: bool,
) -> Option<usize> {
    let g = subday_grammar();
    let rest = &norm[pos..];
    if let Some(m) = g.clock_before.find(rest) {
        return Some(pos + m.end());
    }
    if let Some(m) = g.clock_colon.find(rest) {
        return Some(pos + m.end());
    }
    let caps = g.clock_hour.captures(rest)?;
    let hour_end = pos + caps.get(0)?.end();
    let h = &caps["h"];
    let sep = &caps["sep"];
    let mut end = hour_end;
    let mut has_tail = false;
    if let Some(tm) = g.clock_explicit_tail.find(&norm[end..]) {
        end += tm.end();
        has_tail = true;
    } else if let Some(bm) = g.clock_bare_min.find(&norm[end..]) {
        let cand_end = end + bm.end();
        if !is_non_time_minute_follower(&norm[cand_end..]) {
            end = cand_end;
            has_tail = true;
        }
    }
    if let Some(am) = g.clock_approx.find(&norm[end..]) {
        end += am.end();
        has_tail = true;
    }
    if !has_tail {
        let after = &norm[end..];
        if sep == "点" && h == "1" {
            let orig_starts_yi = map_norm_span(norm, char_map, pos, hour_end)
                .map(|(s, e)| orig[s..e].starts_with('一'))
                .unwrap_or(false);
            if orig_starts_yi
                && after.chars().next().is_some_and(|ch| {
                    matches!(
                        ch,
                        '儿' | '都' | '也' | '不' | '没' | '点' | '小' | '轻' | '微' | '的' | '事'
                            | '东' | '心'
                    )
                })
            {
                return None;
            }
        }
        if !has_tod && sep == "点" && is_enum_point_follower(after) {
            return None;
        }
        if sep == "时"
            && after.chars().next().is_some_and(|ch| {
                matches!(
                    ch,
                    '候' | '间' | '刻' | '段' | '期' | '代' | '长' | '速' | '差' | '区' | '钟'
                        | '针' | '尚' | '令' | '节' | '局' | '势' | '事' | '光' | '分' | '常'
                )
            })
        {
            return None;
        }
    }
    Some(end)
}

fn match_leading_zh_subday_unit(
    norm: &str,
    orig: &str,
    char_map: &[(usize, usize)],
    pos: usize,
    allow_de: bool,
) -> Option<usize> {
    let g = subday_grammar();
    let start = if allow_de {
        pos + g
            .de_prefix
            .find(&norm[pos..])
            .map(|m| m.end())
            .unwrap_or(0)
    } else {
        pos + norm[pos..].len() - norm[pos..].trim_start().len()
    };
    if let Some(tod_end) = match_leading_zh_tod(norm, start) {
        let after_tod = tod_end
            + g.de_prefix
                .find(&norm[tod_end..])
                .map(|m| m.end())
                .unwrap_or(0);
        if let Some(clk_end) = match_leading_zh_clock(norm, orig, char_map, after_tod, true) {
            return Some(clk_end);
        }
        return Some(tod_end);
    }
    match_leading_zh_clock(norm, orig, char_map, start, false)
}

fn match_leading_zh_subday_suffix(
    norm: &str,
    orig: &str,
    char_map: &[(usize, usize)],
    pos: usize,
) -> Option<usize> {
    let g = subday_grammar();
    let mut end = match_leading_zh_subday_unit(norm, orig, char_map, pos, true)?;
    while let Some(sm) = g.sep.find(&norm[end..]) {
        let next_pos = end + sm.end();
        if let Some(next_end) = match_leading_zh_subday_unit(norm, orig, char_map, next_pos, false)
        {
            end = next_end;
        } else {
            break;
        }
    }
    Some(end)
}

pub(crate) fn match_leading_subday_in_raw(raw_tail: &str) -> Option<usize> {
    let lead_trim = raw_tail.strip_prefix('T').or_else(|| raw_tail.strip_prefix('t'));
    if let Some(after_t) = lead_trim {
        let g = subday_grammar();
        if let Some(m) = g.clock_colon.find(after_t) {
            return Some(1 + m.end());
        }
    }
    let (norm, char_map) = normalize_date_text_with_map(raw_tail);
    let end = match_leading_zh_subday_suffix(&norm, raw_tail, &char_map, 0)?;
    let (_, orig_end) = map_norm_span(&norm, &char_map, 0, end)?;
    Some(orig_end)
}

pub(crate) fn is_pure_zh_clock(norm: &str) -> bool {
    subday_grammar().pure_clock.is_match(norm.trim())
}

fn historical_grammar() -> &'static Regex {
    static GRAMMAR: OnceLock<Regex> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let part = r"(?:初|上旬|中旬|中|下旬|底|末|某(?:天|日|号))";
        let pattern = format!(
            r"(?x)
          (?P<year>今年|去年|前年|[0-9]{{4}}\s*年)(?:\s*(?:的\s*)?(?:(?P<year_half>上半年|下半年)|(?P<year_vague>某(?:个)?月份?(?:\s*(?:的\s*)?某(?:天|日|号))?)|(?P<month>[0-9]{{1,2}})\s*月份?(?:\s*(?:的\s*)?(?:(?P<date>[0-9]{{1,2}})\s*(?:日|号)?|(?P<ym_part>{part})))?))?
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
        | (?P<relative_day>大前天|前天|前日|前儿个?|昨天|昨日|昨儿个?|今天|今日)
        | (?P<relative>大前晚|前早|前晨|前午|前晚|前夜|昨早|昨晨|昨午|昨晚|昨夜|今早|今晨|今午|今晚|今夜|{ZH_TOD_PATTERN}|刚才|刚刚)
        | (?P<bare_weekday>(?:星期|礼拜|周)(?P<bw_day>[1-7]))
        | (?P<short>[0-9]{{1,2}})\s*(?:日|号)"
        );
        Regex::new(&pattern).expect("valid zh historical date grammar")
    })
}

fn parse_historical_capture(
    c: &Captures<'_>,
    today: NaiveDate,
    range_start: Option<NaiveDate>,
) -> Option<DateWindow> {
    let text = |name| c.name(name).map(|m| m.as_str());
    let n = |name| number(text(name)?);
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
        return past_month_day(today, n("m")?, n("d")?, range_start);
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
        let u = match unit {
            "天" | "日" => "day",
            "周" | "星期" | "礼拜" => "week",
            "月" => "month",
            "年" => "year",
            _ => return None,
        };
        return past_duration(today, count, u);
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
        let u = match unit {
            "天" | "日" => "day",
            "周" | "星期" | "礼拜" => "week",
            "月" => "month",
            _ => return None,
        };
        return recent_duration(today, count, u);
    }
    if text("recent_half_month").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_days(Days::new(15))?,
            end: today,
        });
    }
    if text("recent_half_year").is_some() {
        return Some(DateWindow {
            start: today.checked_sub_months(Months::new(6))?,
            end: today,
        });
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
    let prev = |d| Some(day(today.checked_sub_days(Days::new(d))?));
    if let Some(rday) = text("relative_day") {
        return match rday {
            "今天" | "今日" => prev(0),
            "昨天" | "昨日" | "昨儿" | "昨儿个" => prev(1),
            "前天" | "前日" | "前儿" | "前儿个" => prev(2),
            "大前天" => prev(3),
            _ => None,
        };
    }
    match text("relative")? {
        "今早" | "今晨" | "今午" | "今晚" | "今夜" | "大清早" | "一大早" | "清早" | "清晨"
        | "早晨" | "早上" | "早间" | "凌晨" | "后半夜" | "前半夜" | "半夜" | "午夜"
        | "子夜" | "深夜" | "夜里" | "夜间" | "夜晚" | "上午" | "正午" | "晌午"
        | "午间" | "中午" | "午后" | "下午" | "黄昏" | "傍晚" | "晚上" | "晚间"
        | "入夜" | "黎明" | "拂晓" | "破晓" | "白天" | "刚才" | "刚刚" => prev(0),
        "昨早" | "昨晨" | "昨午" | "昨晚" | "昨夜" => prev(1),
        "前早" | "前晨" | "前午" | "前晚" | "前夜" => prev(2),
        "大前晚" => prev(3),
        _ => None,
    }
}

pub(crate) fn collect_historical(
    query: &str,
    today: NaiveDate,
    strict: bool,
) -> std::result::Result<Vec<RawSpan>, ()> {
    if !crate::text_norm::contains_cjk(query) {
        return Ok(Vec::new());
    }
    let (norm, char_map) = normalize_date_text_with_map(query);
    let mut found = Vec::<(usize, usize, RawSpan)>::new();
    let mut last_norm_end = 0usize;
    for c in historical_grammar().captures_iter(&norm) {
        let Some(m) = c.get(0) else {
            continue;
        };
        if m.start() < last_norm_end {
            continue;
        }
        if let Some(rel) = c.name("relative") {
            let rel_str = rel.as_str();
            let unanchored_tod = matches!(
                rel_str,
                "大清早" | "一大早" | "清早" | "清晨" | "早晨" | "早上" | "早间"
                | "凌晨" | "后半夜" | "前半夜" | "半夜" | "午夜" | "子夜" | "深夜"
                | "夜里" | "夜间" | "夜晚" | "上午" | "正午" | "晌午" | "午间"
                | "中午" | "午后" | "下午" | "黄昏" | "傍晚" | "晚上" | "晚间"
                | "入夜" | "黎明" | "拂晓" | "破晓" | "白天"
            );
            if unanchored_tod {
                let after_rel = &norm[m.end()..];
                let before_rel = &norm[..m.start()];
                let compound_suffix = [
                    "茶", "模式", "睡眠", "节能", "静音", "护眼", "照明", "灯光", "拍照", "拍摄",
                    "施工", "值班", "班次", "营业", "高峰", "时段", "餐", "饭", "点心", "场",
                    "票", "霜", "膏", "礼服", "装", "班", "课", "校", "练", "跑", "风", "景",
                    "色", "空", "几点", "什么时候", "几时", "多久", "多少度",
                ]
                .iter()
                .any(|s| after_rel.starts_with(s));
                let recurring_prefix = ["每天", "每日", "每周", "每晚", "每早", "平时", "通常", "一般", "常规", "默认"]
                    .iter()
                    .any(|p| before_rel.ends_with(p));
                if compound_suffix || recurring_prefix {
                    continue;
                }
            }
        }
        let (before, after) = (&norm[..m.start()], &norm[m.end()..]);
        let is_ascii_digit = |ch: char| ch.is_ascii_digit();
        if (m.as_str().starts_with(is_ascii_digit) && before.ends_with(is_ascii_digit))
            || (m.as_str().ends_with(is_ascii_digit) && after.starts_with(is_ascii_digit))
            || (before.ends_with('上') && m.as_str().starts_with('上'))
        {
            if strict {
                return Err(());
            }
            continue;
        }
        if c.name("short").is_some() {
            let before_trim = before.trim_end();
            let after_trim = after.trim_start();
            let bad_prefix = before_trim
                .ends_with(|ch: char| ch.is_ascii_alphabetic() || ch == '-' || ch == '#')
                || [
                    "第", "地铁", "轻轨", "轨道", "公交", "型号", "编号", "车位", "房间",
                    "工位", "窗口", "柜台", "通道", "出口", "入口",
                ]
                .iter()
                .any(|p| before_trim.ends_with(p));
            let bad_suffix = [
                "电池", "线", "楼", "栋", "幢", "单元", "室", "房", "门", "院", "车位",
                "车厢", "站口", "出口", "入口", "航站楼", "登机口", "检票口", "汽油",
                "柴油", "字", "码", "尺码", "桌", "台", "床", "路", "巷", "弄", "街",
                "道", "口", "窗", "窗口", "柜", "箱", "仓", "井", "桥", "馆", "店",
                "铺", "牌", "员工", "选手", "技师", "客服",
            ]
            .iter()
            .any(|s| after_trim.starts_with(s));
            if bad_prefix || bad_suffix {
                if strict {
                    return Err(());
                }
                continue;
            }
        }
        let range_start = found
            .last()
            .filter(|(_, end, _)| range_separator(&norm[*end..m.start()]))
            .map(|(_, _, span)| span.window.start);
        let Some(window) = parse_historical_capture(&c, today, range_start) else {
            if strict {
                return Err(());
            }
            continue;
        };
        let mut norm_end = m.end();
        let is_moment = c
            .name("relative")
            .is_some_and(|r| matches!(r.as_str(), "刚才" | "刚刚"));
        if window.start == window.end && !is_moment {
            if let Some(ext_end) = match_leading_zh_subday_suffix(&norm, query, &char_map, norm_end)
            {
                norm_end = ext_end;
            }
        }
        let Some((orig_start, orig_end)) = map_norm_span(&norm, &char_map, m.start(), norm_end)
        else {
            continue;
        };
        last_norm_end = norm_end;
        found.push((
            m.start(),
            norm_end,
            RawSpan {
                orig_start,
                orig_end,
                window,
            },
        ));
    }
    Ok(found.into_iter().map(|(_, _, s)| s).collect())
}

struct ZhValidityGrammar {
    zh_year: Regex,
    zh_rel_quarter: Regex,
    zh_abs_quarter: Regex,
    zh_rel_month: Regex,
    zh_month_day: Regex,
    zh_month_only: Regex,
    zh_rel_week: Regex,
    zh_rel_weekend: Regex,
    zh_bare_weekday: Regex,
    zh_bare_day: Regex,
    zh_colloquial_few_days: Regex,
    zh_half_month: Regex,
    zh_half_year: Regex,
    zh_future_offset: Regex,
}

fn validity_grammar() -> &'static ZhValidityGrammar {
    static GRAMMAR: OnceLock<ZhValidityGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let part = r"(?:初|上旬|中旬|中|下旬|底|末)";
        ZhValidityGrammar {
            zh_year: Regex::new(&format!(
                r"(?i)^(?P<y>今年|本年|当年|明年|来年|次年|后年|大后年|[0-9]{{4}}\s*年)(?:\s*(?:的\s*)?(?:(?P<y_part>年初|年中|年底|年末|上半年|下半年|初|中|底|末)|(?:第)?(?P<q>[1-4])季度|q(?P<q_en>[1-4])|(?P<m>[0-9]{{1,2}})\s*月份?(?:\s*(?:的\s*)?(?:(?P<d>[0-9]{{1,2}})\s*(?:日|号)?|(?P<mp>{part})))?))?$"
            ))
            .expect("valid zh_year regex"),
            zh_rel_quarter: Regex::new(r"^(?P<prefix>这|本|当|下|下下|下下下)(?:个)?季度$")
                .expect("valid zh_rel_quarter regex"),
            zh_abs_quarter: Regex::new(r"(?i)^(?:(?:第)?(?P<q>[1-4])季度|q(?P<q_en>[1-4]))$")
                .expect("valid zh_abs_quarter regex"),
            zh_rel_month: Regex::new(&format!(
                r"^(?P<prefix>这|本|当|下|下下|下下下)(?:个)?月份?(?:\s*(?:的\s*)?(?:(?P<d>[0-9]{{1,2}})\s*(?:日|号)?|(?P<mp>{part})))?$"
            ))
            .expect("valid zh_rel_month regex"),
            zh_month_day: Regex::new(
                r"^(?P<m>[0-9]{1,2})\s*月份?\s*(?:的\s*)?(?P<d>[0-9]{1,2})\s*(?:日|号)?$",
            )
            .expect("valid zh_month_day regex"),
            zh_month_only: Regex::new(&format!(
                r"^(?P<m>[0-9]{{1,2}})\s*月份?(?:\s*(?:的\s*)?(?P<mp>{part}))?$"
            ))
            .expect("valid zh_month_only regex"),
            zh_rel_week: Regex::new(
                r"^(?P<prefix>这|本|当|下|下下|下下下)(?:个)?(?:周|星期|礼拜)(?:\s*(?:的\s*)?(?:周|星期|礼拜)?(?P<wd>[1-7]|末))?$",
            )
            .expect("valid zh_rel_week regex"),
            zh_rel_weekend: Regex::new(r"^(?P<prefix>这|本|当|下|下下|下下下)?(?:个)?周末$")
                .expect("valid zh_rel_weekend regex"),
            zh_bare_weekday: Regex::new(r"^(?:周|星期|礼拜)(?P<wd>[1-7])$")
                .expect("valid zh_bare_weekday regex"),
            zh_bare_day: Regex::new(r"^(?P<d>[0-9]{1,2})\s*(?:日|号)$")
                .expect("valid zh_bare_day regex"),
            zh_colloquial_few_days: Regex::new(
                r"^(?:这|近|未来|接下来|今后|往后|过|再过)?(?:的)?几(?:天|日)(?:后|之后|以后)?$",
            )
            .expect("valid zh_colloquial_few_days regex"),
            zh_half_month: Regex::new(
                r"^(?:这|近|最近|未来|接下来|今后|往后|过|再过)?(?:的)?半(?:个)?月(?:后|之后|以后)?$",
            )
            .expect("valid zh_half_month regex"),
            zh_half_year: Regex::new(
                r"^(?:这|近|最近|未来|接下来|今后|往后|过|再过)?(?:的)?半年(?:后|之后|以后)?$",
            )
            .expect("valid zh_half_year regex"),
            zh_future_offset: Regex::new(
                r"^(?:未来|接下来|今后|往后|近|最近|这|过|再过)?\s*(?:的\s*)?(?P<n>[0-9]{1,4})\s*(?:个)?(?P<unit>天|日|周|星期|礼拜|月|季度|年)(?:后|之后|以后)?$",
            )
            .expect("valid zh_future_offset regex"),
        }
    })
}

fn zh_future_offset_count(prefix: &str) -> Option<u32> {
    match prefix {
        "这" | "本" | "当" => Some(0),
        "下" => Some(1),
        "下下" => Some(2),
        "下下下" => Some(3),
        _ => None,
    }
}

pub(crate) fn parse_validity(core: &str, today: NaiveDate, anchor: NaiveDate) -> Option<NaiveDate> {
    let g = validity_grammar();
    if let Some(c) = g.zh_year.captures(core) {
        let year = match &c["y"] {
            "今年" | "本年" | "当年" => today.year(),
            "明年" | "来年" | "次年" => today.year() + 1,
            "后年" => today.year() + 2,
            "大后年" => today.year() + 3,
            other => other.strip_suffix('年')?.trim().parse::<i32>().ok()?,
        };
        if let Some(yp) = c.name("y_part") {
            return match yp.as_str() {
                "年初" | "初" => NaiveDate::from_ymd_opt(year, 1, 31),
                "年中" | "中" | "上半年" => NaiveDate::from_ymd_opt(year, 6, 30),
                "下半年" | "年底" | "年末" | "底" | "末" => NaiveDate::from_ymd_opt(year, 12, 31),
                _ => None,
            };
        }
        if let Some(q) = c.name("q").or_else(|| c.name("q_en")) {
            return quarter_end(year, q.as_str().parse().ok()?);
        }
        if let Some(m) = c.name("m") {
            let month: u32 = m.as_str().parse().ok()?;
            if let Some(d) = c.name("d") {
                return NaiveDate::from_ymd_opt(year, month, d.as_str().parse().ok()?);
            }
            return month_part_end(year, month, c.name("mp").map(|v| v.as_str()));
        }
        return NaiveDate::from_ymd_opt(year, 12, 31);
    }

    if let Some(c) = g.zh_rel_quarter.captures(core) {
        let offset = zh_future_offset_count(&c["prefix"])?;
        let cur_q = (today.month() - 1) / 3;
        let total_q = cur_q + offset;
        let year = today.year() + (total_q / 4) as i32;
        let q = (total_q % 4) + 1;
        return quarter_end(year, q);
    }
    if let Some(c) = g.zh_abs_quarter.captures(core) {
        let q: u32 = c
            .name("q")
            .or_else(|| c.name("q_en"))?
            .as_str()
            .parse()
            .ok()?;
        return (0..=1).find_map(|off| quarter_end(anchor.year() + off, q).filter(|d| *d >= anchor));
    }

    if let Some(c) = g.zh_rel_month.captures(core) {
        let offset = zh_future_offset_count(&c["prefix"])?;
        let first = today.with_day(1)?.checked_add_months(Months::new(offset))?;
        if let Some(d) = c.name("d") {
            return first.with_day(d.as_str().parse().ok()?);
        }
        return month_part_end(
            first.year(),
            first.month(),
            c.name("mp").map(|v| v.as_str()),
        );
    }

    match core {
        "年底" | "年末" | "本年底" | "本年末" => {
            return NaiveDate::from_ymd_opt(today.year(), 12, 31);
        }
        "月底" | "月末" | "本月底" | "本月末" => return month_end(today.year(), today.month()),
        "月初" | "本月初" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 10)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 10);
        }
        "月中" | "本月中" => {
            let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), 20)?;
            if cur >= today {
                return Some(cur);
            }
            let next = today.with_day(1)?.checked_add_months(Months::new(1))?;
            return NaiveDate::from_ymd_opt(next.year(), next.month(), 20);
        }
        _ => {}
    }

    if let Some(c) = g.zh_month_day.captures(core) {
        return future_month_day(anchor, c["m"].parse().ok()?, c["d"].parse().ok()?);
    }
    if let Some(c) = g.zh_month_only.captures(core) {
        return future_month_period(
            anchor,
            c["m"].parse().ok()?,
            c.name("mp").map(|v| v.as_str()),
        );
    }

    if let Some(c) = g.zh_rel_week.captures(core) {
        let weeks = u64::from(zh_future_offset_count(&c["prefix"])?);
        let wd = match c.name("wd").map(|m| m.as_str()) {
            None | Some("末") => None,
            Some(w) => Some(weekday_offset(w)?),
        };
        return future_week_day(today, weeks, wd);
    }
    if let Some(c) = g.zh_rel_weekend.captures(core) {
        let weeks = match c.name("prefix").map(|m| m.as_str()) {
            None => 0,
            Some(p) => u64::from(zh_future_offset_count(p)?),
        };
        return future_week_day(today, weeks, None);
    }
    if let Some(c) = g.zh_bare_weekday.captures(core) {
        return future_weekday(anchor, weekday_offset(&c["wd"])?);
    }
    if let Some(c) = g.zh_bare_day.captures(core) {
        let dom: u32 = c["d"].parse().ok()?;
        let base = anchor.with_day(1)?;
        return (0..=12).find_map(|off| {
            base.checked_add_months(Months::new(off))?
                .with_day(dom)
                .filter(|d| *d >= anchor)
        });
    }

    match core {
        "今天" | "今日" | "当天" | "当日" | "今儿" | "今儿个" | "今早" | "今晨" | "今午"
        | "今晚" | "今夜" | "本日" | "大清早" | "一大早" | "清早" | "清晨" | "早晨"
        | "早上" | "早间" | "凌晨" | "后半夜" | "前半夜" | "半夜" | "午夜" | "子夜"
        | "深夜" | "夜里" | "夜间" | "夜晚" | "上午" | "正午" | "晌午" | "午间"
        | "中午" | "午后" | "下午" | "黄昏" | "傍晚" | "晚上" | "晚间" | "入夜"
        | "黎明" | "拂晓" | "破晓" | "全天" | "一整天" | "整天" | "白天" => {
            return Some(today);
        }
        "明天" | "明日" | "次日" | "明儿" | "明儿个" | "明早" | "明晨" | "明午" | "明晚"
        | "明夜" => return today.checked_add_days(Days::new(1)),
        "后天" | "后日" | "后儿" | "后儿个" | "后早" | "后晨" | "后午" | "后晚" | "后夜" => {
            return today.checked_add_days(Days::new(2));
        }
        "大后天" | "大后日" | "大后晚" | "大后夜" => return today.checked_add_days(Days::new(3)),
        _ => {}
    }
    if is_pure_zh_clock(core) {
        return Some(today);
    }
    if g.zh_colloquial_few_days.is_match(core) {
        return today.checked_add_days(Days::new(7));
    }
    if g.zh_half_month.is_match(core) {
        return today.checked_add_days(Days::new(15));
    }
    if g.zh_half_year.is_match(core) {
        return today.checked_add_months(Months::new(6));
    }
    if let Some(c) = g.zh_future_offset.captures(core) {
        let count: u32 = c["n"].parse().ok()?;
        let unit = match &c["unit"] {
            "天" | "日" => "day",
            "周" | "星期" | "礼拜" => "week",
            "月" => "month",
            "季度" => "quarter",
            "年" => "year",
            _ => return None,
        };
        return future_duration(today, count, unit);
    }
    None
}
