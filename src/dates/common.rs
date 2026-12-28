use crate::error::{Error, Result};
use crate::lang::Lang;
use chrono::{Datelike, Days, Months, NaiveDate, TimeZone, Utc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateWindow {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

fn resolve_day_start_tz(date: NaiveDate, timezone: chrono_tz::Tz) -> Result<i64> {
    for hour in 0..=3 {
        let Some(naive) = date.and_hms_opt(hour, 0, 0) else {
            continue;
        };
        if let Some(dt) = timezone.from_local_datetime(&naive).earliest() {
            return Ok(dt.with_timezone(&Utc).timestamp_millis());
        }
    }
    Err(Error::ModelOutput)
}

fn resolve_day_start_local(date: NaiveDate) -> Result<i64> {
    for hour in 0..=3 {
        let Some(naive) = date.and_hms_opt(hour, 0, 0) else {
            continue;
        };
        if let Some(dt) = chrono::Local.from_local_datetime(&naive).earliest() {
            return Ok(dt.timestamp_millis());
        }
    }
    Err(Error::ModelOutput)
}

impl DateWindow {
    pub fn millis(self, timezone: chrono_tz::Tz) -> Result<(i64, i64)> {
        let end_date = self.end.succ_opt().ok_or(Error::ModelOutput)?;
        Ok((
            resolve_day_start_tz(self.start, timezone)?,
            resolve_day_start_tz(end_date, timezone)?,
        ))
    }

    pub fn millis_local(self) -> Result<(i64, i64)> {
        let end_date = self.end.succ_opt().ok_or(Error::ModelOutput)?;
        Ok((
            resolve_day_start_local(self.start)?,
            resolve_day_start_local(end_date)?,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawSpan {
    pub orig_start: usize,
    pub orig_end: usize,
    pub window: DateWindow,
}

pub(crate) fn fold_latin_with_map(input: &str) -> (String, Vec<(usize, usize)>) {
    let mut out = String::with_capacity(input.len());
    let mut spans = Vec::with_capacity(input.len());
    for (start, ch) in input.char_indices() {
        let end = start + ch.len_utf8();
        let mapped = match ch {
            '’' | '‘' => '\'',
            '–' | '—' => '-',
            other => other,
        };
        let mut buf = [0u8; 4];
        let folded = crate::text_norm::fold_for_search(mapped.encode_utf8(&mut buf));
        for fc in folded.chars() {
            out.push(fc);
            spans.push((start, end));
        }
    }
    (out, spans)
}

pub(crate) fn map_norm_span(
    norm: &str,
    char_map: &[(usize, usize)],
    n_start: usize,
    n_end: usize,
) -> Option<(usize, usize)> {
    let c_start = norm[..n_start].chars().count();
    let c_end = norm[..n_end].chars().count();
    if c_start >= c_end || c_end > char_map.len() {
        return None;
    }
    Some((char_map[c_start].0, char_map[c_end - 1].1))
}

pub(crate) fn day(d: NaiveDate) -> DateWindow {
    DateWindow { start: d, end: d }
}

pub(crate) fn month_start_window(start: NaiveDate) -> Option<DateWindow> {
    Some(DateWindow {
        start,
        end: start.checked_add_months(Months::new(1))?.pred_opt()?,
    })
}

pub(crate) fn month_part_window(start: NaiveDate, part: &str) -> Option<DateWindow> {
    let full = month_start_window(start)?;
    if part.starts_with('某') {
        return Some(full);
    }
    match part {
        "初" | "上旬" | "early" => Some(DateWindow {
            start,
            end: start.with_day(10)?,
        }),
        "中" | "中旬" | "mid" => Some(DateWindow {
            start: start.with_day(11)?,
            end: start.with_day(20)?,
        }),
        "底" | "末" | "下旬" | "late" => Some(DateWindow {
            start: start.with_day(21)?,
            end: full.end,
        }),
        _ => None,
    }
}

pub(crate) fn quarter_window(year: i32, quarter: u32) -> Option<DateWindow> {
    let (sm, em) = match quarter {
        1 => (1, 3),
        2 => (4, 6),
        3 => (7, 9),
        4 => (10, 12),
        _ => return None,
    };
    Some(DateWindow {
        start: NaiveDate::from_ymd_opt(year, sm, 1)?,
        end: month_end(year, em)?,
    })
}

pub(crate) fn half_year_window(year: i32, first_half: bool) -> Option<DateWindow> {
    if first_half {
        Some(DateWindow {
            start: NaiveDate::from_ymd_opt(year, 1, 1)?,
            end: NaiveDate::from_ymd_opt(year, 6, 30)?,
        })
    } else {
        Some(DateWindow {
            start: NaiveDate::from_ymd_opt(year, 7, 1)?,
            end: NaiveDate::from_ymd_opt(year, 12, 31)?,
        })
    }
}

pub(crate) fn past_month_offset(
    today: NaiveDate,
    sub: u32,
    dom: Option<u32>,
    part: Option<&str>,
) -> Option<DateWindow> {
    let start = today.with_day(1)?.checked_sub_months(Months::new(sub))?;
    if let Some(d) = dom {
        return Some(day(start.with_day(d)?));
    }
    let win = match part {
        Some(p) => month_part_window(start, p)?,
        None => month_start_window(start)?,
    };
    if sub == 0 {
        clamp_to_today(win, today)
    } else {
        Some(win)
    }
}

pub(crate) fn past_month_only(
    today: NaiveDate,
    month: u32,
    year_opt: Option<i32>,
    part: Option<&str>,
) -> Option<DateWindow> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let year = year_opt.unwrap_or_else(|| {
        if month <= today.month() {
            today.year()
        } else {
            today.year() - 1
        }
    });
    let start = NaiveDate::from_ymd_opt(year, month, 1)?;
    let win = match part {
        Some(p) => month_part_window(start, p)?,
        None => month_start_window(start)?,
    };
    if year == today.year() && month == today.month() {
        clamp_to_today(win, today)
    } else {
        Some(win)
    }
}

pub(crate) fn past_quarter_offset(today: NaiveDate, sub: u32) -> Option<DateWindow> {
    let total = today.year() * 4 + ((today.month() - 1) / 3) as i32 - i32::try_from(sub).ok()?;
    let year = total.div_euclid(4);
    let q = u32::try_from(total.rem_euclid(4) + 1).ok()?;
    let win = quarter_window(year, q)?;
    if sub == 0 {
        clamp_to_today(win, today)
    } else {
        Some(win)
    }
}

pub(crate) fn past_abs_quarter(
    today: NaiveDate,
    quarter: u32,
    year_opt: Option<i32>,
) -> Option<DateWindow> {
    if let Some(y) = year_opt {
        let win = quarter_window(y, quarter)?;
        return if y == today.year() {
            clamp_to_today(win, today)
        } else {
            Some(win)
        };
    }
    let cur_win = quarter_window(today.year(), quarter)?;
    if cur_win.start <= today {
        clamp_to_today(cur_win, today)
    } else {
        quarter_window(today.year() - 1, quarter)
    }
}

pub(crate) fn past_short_day(
    today: NaiveDate,
    dom: u32,
    range_start: Option<NaiveDate>,
) -> Option<DateWindow> {
    if let Some(start) = range_start {
        return Some(day(start.with_day(dom)?));
    }
    let this_month = today.with_day(1)?;
    if let Some(d) = this_month.with_day(dom).filter(|d| *d <= today) {
        return Some(day(d));
    }
    let prev_month = this_month.checked_sub_months(Months::new(1))?;
    Some(day(prev_month.with_day(dom)?))
}

pub(crate) fn bare_past_weekday(today: NaiveDate, weekday: &str) -> Option<DateWindow> {
    let target = weekday_offset(weekday)?;
    let current = u64::from(today.weekday().num_days_from_monday());
    let delta = if target <= current {
        current - target
    } else {
        current + 7 - target
    };
    Some(day(today.checked_sub_days(Days::new(delta))?))
}

pub(crate) fn future_bare_day(anchor: NaiveDate, dom: u32) -> Option<NaiveDate> {
    let base = anchor.with_day(1)?;
    (0..=12).find_map(|off| {
        base.checked_add_months(Months::new(off))?
            .with_day(dom)
            .filter(|d| *d >= anchor)
    })
}

pub(crate) fn future_rel_quarter(today: NaiveDate, offset: u32) -> Option<NaiveDate> {
    let cur_q = (today.month() - 1) / 3;
    let total_q = cur_q + offset;
    let year = today.year() + (total_q / 4) as i32;
    let q = (total_q % 4) + 1;
    quarter_end(year, q)
}

pub(crate) fn future_abs_quarter(
    anchor: NaiveDate,
    q: u32,
    year_opt: Option<i32>,
) -> Option<NaiveDate> {
    if let Some(y) = year_opt {
        return quarter_end(y, q);
    }
    (0..=1).find_map(|off| quarter_end(anchor.year() + off, q).filter(|d| *d >= anchor))
}

pub(crate) fn clamp_to_today(window: DateWindow, today: NaiveDate) -> Option<DateWindow> {
    if window.start > today {
        return None;
    }
    Some(DateWindow {
        start: window.start,
        end: window.end.min(today),
    })
}

pub(crate) fn calendar_year(y: i32) -> Option<DateWindow> {
    Some(DateWindow {
        start: NaiveDate::from_ymd_opt(y, 1, 1)?,
        end: NaiveDate::from_ymd_opt(y, 12, 31)?,
    })
}

pub(crate) fn week(today: NaiveDate, n: u64, weekday: Option<&str>) -> Option<DateWindow> {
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

pub(crate) fn prev_weekday_strict(today: NaiveDate, weekday: &str) -> Option<DateWindow> {
    let current = u64::from(today.weekday().num_days_from_monday());
    let delta = (current + 7 - weekday_offset(weekday)?) % 7;
    Some(day(today.checked_sub_days(Days::new(if delta == 0 {
        7
    } else {
        delta
    }))?))
}

pub(crate) fn past_month_day(
    today: NaiveDate,
    month: u32,
    dom: u32,
    range_start: Option<NaiveDate>,
) -> Option<DateWindow> {
    if let Some(start) = range_start {
        let year = start.year() + i32::from((month, dom) < (start.month(), start.day()));
        return Some(day(NaiveDate::from_ymd_opt(year, month, dom)?));
    }
    (0..=8)
        .find_map(|offset| {
            NaiveDate::from_ymd_opt(today.year() - offset, month, dom).filter(|d| *d <= today)
        })
        .map(day)
}

pub(crate) fn weekday_offset(name: &str) -> Option<u64> {
    let folded = crate::text_norm::fold_for_search(name.trim());
    let offset = match folded.as_str() {
        "monday" | "mon" | "montag" | "lunedi" | "lundi" | "lunes" => 0,
        "tuesday" | "tue" | "tues" | "dienstag" | "martedi" | "mardi" | "martes" => 1,
        "wednesday" | "wed" | "mittwoch" | "mercoledi" | "mercredi" | "miercoles" => 2,
        "thursday" | "thu" | "thur" | "thurs" | "donnerstag" | "giovedi" | "jeudi" | "jueves" => 3,
        "friday" | "fri" | "freitag" | "venerdi" | "vendredi" | "viernes" => 4,
        "saturday" | "sat" | "samstag" | "sabato" | "samedi" | "sabado" => 5,
        "sunday" | "sun" | "sonntag" | "domenica" | "dimanche" | "domingo" | "日" | "天" => 6,
        other => u64::from(super::zh::number(other)?.checked_sub(1)?),
    };
    (offset < 7).then_some(offset)
}

pub(crate) fn parse_word_number(token: &str) -> Option<u32> {
    let folded = crate::text_norm::fold_for_search(token.trim());
    if let Ok(v) = folded.parse::<u32>() {
        return (v > 0).then_some(v);
    }
    match folded.as_str() {
        "a" | "an" | "one" | "ein" | "eine" | "einen" | "einem" | "einer" | "un" | "uno"
        | "una" | "une" => Some(1),
        "two" | "couple" | "zwei" | "paar" | "due" | "paio" | "deux" | "dos" | "par" => Some(2),
        "three" | "drei" | "tre" | "trois" | "tres" => Some(3),
        "four" | "vier" | "quattro" | "quatre" | "cuatro" => Some(4),
        "five" | "funf" | "fuenf" | "cinque" | "cinq" | "cinco" => Some(5),
        "six" | "sechs" | "sei" | "seis" => Some(6),
        "seven" | "sieben" | "sette" | "sept" | "siete" => Some(7),
        "eight" | "acht" | "otto" | "huit" | "ocho" => Some(8),
        "nine" | "neun" | "nove" | "neuf" | "nueve" => Some(9),
        "ten" | "zehn" | "dieci" | "dix" | "diez" => Some(10),
        "eleven" | "elf" | "undici" | "onze" | "once" => Some(11),
        "twelve" | "zwolf" | "zwoelf" | "dodici" | "douze" | "doce" => Some(12),
        "thirteen" | "dreizehn" | "tredici" | "treize" | "trece" => Some(13),
        "fourteen" | "vierzehn" | "quattordici" | "quatorze" | "catorce" => Some(14),
        "fifteen" | "funfzehn" | "fuenfzehn" | "quindici" | "quinze" | "quince" => Some(15),
        "sixteen" | "sechzehn" | "sedici" | "seize" | "dieciseis" => Some(16),
        "seventeen" | "siebzehn" | "diciassette" | "dix-sept" | "diecisiete" => Some(17),
        "eighteen" | "achtzehn" | "diciotto" | "dix-huit" | "dieciocho" => Some(18),
        "nineteen" | "neunzehn" | "diciannove" | "dix-neuf" | "diecinueve" => Some(19),
        "twenty" | "zwanzig" | "venti" | "vingt" | "veinte" => Some(20),
        "thirty" | "dreissig" | "trenta" | "trente" | "treinta" => Some(30),
        _ => None,
    }
}

pub(crate) fn parse_named_month(name: &str) -> Option<u32> {
    let folded = crate::text_norm::fold_for_search(name.trim().trim_end_matches('.'));
    match folded.as_str() {
        "jan" | "january" | "januar" | "gennaio" | "gen" | "janvier" | "enero" | "ene" => Some(1),
        "feb" | "february" | "februar" | "febbraio" | "fevrier" | "fev" | "febrero" => Some(2),
        "mar" | "march" | "marz" | "maerz" | "marzo" | "mars" => Some(3),
        "apr" | "april" | "aprile" | "avril" | "avr" | "abril" | "abr" => Some(4),
        "may" | "mai" | "maggio" | "mag" | "mayo" => Some(5),
        "jun" | "june" | "juni" | "giugno" | "giu" | "juin" | "junio" => Some(6),
        "jul" | "july" | "juli" | "luglio" | "lug" | "juillet" | "juil" | "julio" => Some(7),
        "aug" | "august" | "agosto" | "ago" | "aout" => Some(8),
        "sep" | "sept" | "september" | "settembre" | "set" | "septembre" | "septiembre" => Some(9),
        "oct" | "october" | "oktober" | "okt" | "ottobre" | "ott" | "octobre" | "octubre" => {
            Some(10)
        }
        "nov" | "november" | "novembre" | "noviembre" => Some(11),
        "dec" | "december" | "dezember" | "dez" | "dicembre" | "dic" | "decembre"
        | "diciembre" => Some(12),
        _ => None,
    }
}

pub(crate) fn disambiguate_dmy_mdy(a: u32, b: u32, prefers_dmy: bool) -> Option<(u32, u32)> {
    if a == 0 || b == 0 || a > 31 || b > 31 {
        return None;
    }
    if a > 12 && b <= 12 {
        Some((b, a))
    } else if b > 12 && a <= 12 {
        Some((a, b))
    } else if a <= 12 && b <= 12 {
        if prefers_dmy {
            Some((b, a))
        } else {
            Some((a, b))
        }
    } else {
        None
    }
}

pub(crate) fn range_separator(s: &str) -> bool {
    let folded = crate::text_norm::fold_for_search(s);
    let collapsed = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(
        collapsed.as_str(),
        "到" | "至"
            | "~"
            | "～"
            | "-"
            | "–"
            | "—"
            | "to"
            | "bis"
            | "bis zum"
            | "a"
            | "al"
            | "alla"
            | "fino a"
            | "fino al"
            | "au"
            | "jusqu'a"
            | "jusqu'au"
            | "hasta"
            | "hasta el"
    )
}

pub(crate) fn is_today_alias(term: &str) -> bool {
    matches!(
        crate::text_norm::fold_for_search(term.trim()).as_str(),
        "今天" | "今日" | "today" | "heute" | "oggi" | "aujourd'hui" | "aujourdhui" | "hoy"
    )
}

pub(crate) fn strip_subday_suffix(s: &str) -> String {
    let s = s.trim();
    for suffix in [
        "大清早", "一大早", "后半夜", "前半夜", "清早", "清晨", "早晨", "早上", "早间", "凌晨",
        "半夜", "午夜", "子夜", "深夜", "夜里", "夜间", "夜晚", "上午", "正午", "晌午", "午间",
        "中午", "午后", "下午", "黄昏", "傍晚", "晚上", "晚间", "入夜", "黎明", "拂晓", "破晓",
        "一整天", "全天", "整天", "白天",
    ] {
        if let Some(rest) = s.strip_suffix(suffix) {
            let rest = rest.trim().strip_suffix('的').unwrap_or(rest).trim();
            if !rest.is_empty() {
                return rest.to_owned();
            }
        }
    }
    let folded = crate::text_norm::fold_for_search(s);
    for suffix in [
        " in the early morning",
        " in the late afternoon",
        " in the morning",
        " in the afternoon",
        " in the evening",
        " early morning",
        " late afternoon",
        " late night",
        " por la madrugada",
        " por la manana",
        " por la tarde",
        " por la noche",
        " de la madrugada",
        " de la manana",
        " de la tarde",
        " de la noche",
        " apres-midi",
        " morning",
        " midday",
        " noon",
        " afternoon",
        " evening",
        " midnight",
        " night",
        " am morgen",
        " am vormittag",
        " am mittag",
        " am nachmittag",
        " am abend",
        " fruhmorgens",
        " fruehmorgens",
        " morgens",
        " morgen",
        " fruh",
        " frueh",
        " vormittags",
        " vormittag",
        " mittags",
        " mittag",
        " nachmittags",
        " nachmittag",
        " abends",
        " abend",
        " nachts",
        " nacht",
        " mitternacht",
        " di mattina",
        " del mattino",
        " del pomeriggio",
        " di sera",
        " di notte",
        " mattina",
        " mattino",
        " mezzogiorno",
        " pomeriggio",
        " serata",
        " sera",
        " mezzanotte",
        " notte",
        " du matin",
        " au matin",
        " matinee",
        " matin",
        " midi",
        " soiree",
        " soir",
        " minuit",
        " nuit",
        " madrugada",
        " manana",
        " mediodia",
        " tarde",
        " medianoche",
        " noche",
    ] {
        if let Some(rest) = folded.strip_suffix(suffix) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest.to_owned();
            }
        }
    }
    folded
}

pub(crate) fn month_end(year: i32, month: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(year, month, 1)?
        .checked_add_months(Months::new(1))?
        .pred_opt()
}

pub(crate) fn month_part_end(year: i32, month: u32, part: Option<&str>) -> Option<NaiveDate> {
    match part {
        Some("初" | "上旬" | "early") => NaiveDate::from_ymd_opt(year, month, 10),
        Some("中" | "中旬" | "mid") => NaiveDate::from_ymd_opt(year, month, 20),
        Some("下旬" | "底" | "末" | "late") | None => month_end(year, month),
        _ => None,
    }
}

pub(crate) fn quarter_end(year: i32, quarter: u32) -> Option<NaiveDate> {
    match quarter {
        1 => NaiveDate::from_ymd_opt(year, 3, 31),
        2 => NaiveDate::from_ymd_opt(year, 6, 30),
        3 => NaiveDate::from_ymd_opt(year, 9, 30),
        4 => NaiveDate::from_ymd_opt(year, 12, 31),
        _ => None,
    }
}

pub(crate) fn future_month_day(anchor: NaiveDate, month: u32, dom: u32) -> Option<NaiveDate> {
    (0..=8).find_map(|offset| {
        NaiveDate::from_ymd_opt(anchor.year() + offset, month, dom).filter(|d| *d >= anchor)
    })
}

pub(crate) fn future_month_period(
    anchor: NaiveDate,
    month: u32,
    part: Option<&str>,
) -> Option<NaiveDate> {
    (0..=2).find_map(|offset| {
        month_part_end(anchor.year() + offset, month, part).filter(|d| *d >= anchor)
    })
}

pub(crate) fn future_weekday(anchor: NaiveDate, target_offset: u64) -> Option<NaiveDate> {
    let current = u64::from(anchor.weekday().num_days_from_monday());
    let delta = if target_offset >= current {
        target_offset - current
    } else {
        target_offset + 7 - current
    };
    anchor.checked_add_days(Days::new(delta))
}

pub(crate) fn future_week_day(
    today: NaiveDate,
    weeks_ahead: u64,
    weekday: Option<u64>,
) -> Option<NaiveDate> {
    let monday = today
        .checked_sub_days(Days::new(u64::from(today.weekday().num_days_from_monday())))?
        .checked_add_days(Days::new(weeks_ahead * 7))?;
    monday.checked_add_days(Days::new(weekday.unwrap_or(6)))
}

pub(crate) fn future_duration(today: NaiveDate, count: u32, unit: &str) -> Option<NaiveDate> {
    if count == 0 {
        return None;
    }
    match unit {
        "day" => (count <= 3650)
            .then(|| today.checked_add_days(Days::new(u64::from(count))))
            .flatten(),
        "week" => (count <= 520)
            .then(|| today.checked_add_days(Days::new(u64::from(count) * 7)))
            .flatten(),
        "month" => (count <= 120)
            .then(|| today.checked_add_months(Months::new(count)))
            .flatten(),
        "quarter" => (count <= 40)
            .then(|| today.checked_add_months(Months::new(count * 3)))
            .flatten(),
        "year" => (count <= 10)
            .then(|| today.checked_add_months(Months::new(count * 12)))
            .flatten(),
        _ => None,
    }
}

pub(crate) fn past_duration(today: NaiveDate, count: u32, unit: &str) -> Option<DateWindow> {
    if count == 0 {
        return None;
    }
    match unit {
        "day" => Some(day(today.checked_sub_days(Days::new(u64::from(count)))?)),
        "week" => week(today, u64::from(count), None),
        "month" => {
            let start = today.with_day(1)?.checked_sub_months(Months::new(count))?;
            month_start_window(start)
        }
        "year" => calendar_year(today.year() - i32::try_from(count).ok()?),
        _ => None,
    }
}

pub(crate) fn recent_duration(today: NaiveDate, count: u32, unit: &str) -> Option<DateWindow> {
    if count == 0 {
        return None;
    }
    let start = match unit {
        "day" => today.checked_sub_days(Days::new(u64::from(count - 1)))?,
        "week" => today.checked_sub_days(Days::new(u64::from(count) * 7 - 1))?,
        "month" => today.checked_sub_months(Months::new(count))?,
        _ => return None,
    };
    Some(DateWindow { start, end: today })
}

pub(crate) fn prefers_dmy(lang: Option<Lang>) -> bool {
    lang.is_none_or(Lang::prefers_dmy)
}
