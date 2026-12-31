use std::collections::BTreeSet;
mod common;
mod de;
mod en;
mod es;
mod fr;
mod it;
mod zh;

pub use common::DateWindow;
pub use zh::normalize_date_text;

use crate::error::{Error, Result};
use crate::lang::Lang;
use chrono::{Datelike, Days, NaiveDate};
use common::*;
use regex::Regex;
use std::sync::OnceLock;

#[derive(Clone, Default)]
pub struct Calendar;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackDateExtraction {
    pub date_terms: Vec<String>,
    pub windows: Vec<DateWindow>,
    pub stripped_query: String,
}

struct CommonHistoricalGrammar {
    iso: Regex,
    dmy_or_mdy: Regex,
    dot_dm: Regex,
}

fn common_historical_grammar() -> &'static CommonHistoricalGrammar {
    static GRAMMAR: OnceLock<CommonHistoricalGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| CommonHistoricalGrammar {
        iso: Regex::new(
            r"(?P<y>[0-9]{4})(?P<s1>[-/.])(?P<m>[0-9]{1,2})(?P<s2>[-/.])(?P<d>[0-9]{1,2})",
        )
        .expect("valid iso grammar"),
        dmy_or_mdy: Regex::new(
            r"(?P<a>[0-9]{1,2})(?P<s1>[./-])(?P<b>[0-9]{1,2})(?P<s2>[./-])(?P<y>[0-9]{4})",
        )
        .expect("valid dmy/mdy grammar"),
        dot_dm: Regex::new(r"(?P<d>[0-9]{1,2})\.(?P<m>[0-9]{1,2})\.")
            .expect("valid dot_dm grammar"),
    })
}

fn has_adjacent_digit(text: &str, start: usize, end: usize) -> bool {
    let before = &text[..start];
    let after = &text[end..];
    before.ends_with(|c: char| c.is_ascii_digit())
        || after.starts_with(|c: char| c.is_ascii_digit())
}

fn collect_iso_and_numeric(
    query: &str,
    today: NaiveDate,
    lang: Option<Lang>,
    strict: bool,
) -> std::result::Result<Vec<RawSpan>, ()> {
    let g = common_historical_grammar();
    let mut out = Vec::new();
    for c in g.iso.captures_iter(query) {
        let Some(m) = c.get(0) else {
            continue;
        };
        if has_adjacent_digit(query, m.start(), m.end()) {
            if strict {
                return Err(());
            }
            continue;
        }
        if c["s1"] != c["s2"] {
            if strict {
                return Err(());
            }
            continue;
        }
        let parsed = (|| -> Option<NaiveDate> {
            NaiveDate::from_ymd_opt(
                c["y"].parse().ok()?,
                c["m"].parse().ok()?,
                c["d"].parse().ok()?,
            )
        })();
        let Some(d) = parsed else {
            if strict {
                return Err(());
            }
            continue;
        };
        out.push(RawSpan {
            orig_start: m.start(),
            orig_end: m.end(),
            window: day(d),
        });
    }
    let dmy = prefers_dmy(lang);
    for c in g.dmy_or_mdy.captures_iter(query) {
        let Some(m) = c.get(0) else {
            continue;
        };
        if has_adjacent_digit(query, m.start(), m.end()) || c["s1"] != c["s2"] {
            continue;
        }
        let use_dmy = &c["s1"] == "." || dmy;
        let parsed = (|| -> Option<NaiveDate> {
            let a: u32 = c["a"].parse().ok()?;
            let b: u32 = c["b"].parse().ok()?;
            let y: i32 = c["y"].parse().ok()?;
            let (month, dom) = disambiguate_dmy_mdy(a, b, use_dmy)?;
            NaiveDate::from_ymd_opt(y, month, dom)
        })();
        if let Some(d) = parsed {
            out.push(RawSpan {
                orig_start: m.start(),
                orig_end: m.end(),
                window: day(d),
            });
        }
    }
    for c in g.dot_dm.captures_iter(query) {
        let Some(m) = c.get(0) else {
            continue;
        };
        let before = &query[..m.start()];
        let after = &query[m.end()..];
        let before_low = before.to_ascii_lowercase();
        if has_adjacent_digit(query, m.start(), m.end())
            || before.ends_with(['.', 'v', 'V'])
            || before_low.ends_with("ver")
            || before_low.ends_with("version ")
            || after.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        {
            continue;
        }
        let parsed = (|| -> Option<DateWindow> {
            let dom: u32 = c["d"].parse().ok()?;
            let month: u32 = c["m"].parse().ok()?;
            past_month_day(today, month, dom, None)
        })();
        if let Some(win) = parsed {
            out.push(RawSpan {
                orig_start: m.start(),
                orig_end: m.end(),
                window: win,
            });
        }
    }
    Ok(out)
}

struct LatinSubdayGrammar {
    first_unit: Regex,
    next_unit: Regex,
    range_unit: Regex,
}

fn latin_subday_grammar() -> &'static LatinSubdayGrammar {
    static GRAMMAR: OnceLock<LatinSubdayGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let tod_any = r"(?:(?:in\s+the\s+|at\s+|am\s+|di\s+|nel\s+|nella\s+|del\s+|della\s+|la\s+|il\s+|au\s+|le\s+|du\s+|dans\s+l'|dans\s+la\s+|por\s+la\s+|de\s+la\s+)?(?:early\s+morning|late\s+afternoon|late\s+night|morning|midday|noon|afternoon|evening|night|midnight|all\s+day|fruhmorgens|fruehmorgens|morgens|morgen|fruh|frueh|vormittags|vormittag|mittags|mittag|nachmittags|nachmittag|abends|abend|nachts|nacht|mitternacht|ganztagig|ganztaegig|mattina|mattino|mezzogiorno|pomeriggio|sera|serata|notte|mezzanotte|tutto\s+il\s+giorno|matinee|matin|midi|apres-midi|soiree|soir|nuit|minuit|toute\s+la\s+journee|madrugada|manana|mediodia|tarde|noche|medianoche|todo\s+el\s+dia))(?-u:\b)";
        let tod_safe_range = r"(?:(?:in\s+the\s+|at\s+|am\s+|di\s+|nel\s+|nella\s+|del\s+|della\s+|la\s+|il\s+|au\s+|le\s+|du\s+|dans\s+l'|dans\s+la\s+|por\s+la\s+|de\s+la\s+)?(?:early\s+morning|late\s+afternoon|late\s+night|morning|midday|noon|afternoon|evening|night|midnight|vormittags|vormittag|mittags|mittag|nachmittags|nachmittag|abends|abend|nachts|nacht|mitternacht|mattina|mattino|mezzogiorno|pomeriggio|sera|serata|notte|mezzanotte|matinee|matin|midi|apres-midi|soiree|soir|nuit|minuit|madrugada|mediodia|tarde|noche|medianoche))(?-u:\b)";
        let clock = r"(?:(?:(?:from|at|around|about|um|gegen|alle|verso\s+le|dalle|a\s+las?|sobre\s+las?|hacia\s+las?|von|de|a|vers)\s+)?(?:(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?\s*(?:a\.?m\.?|p\.?m\.?|o'clock|uhr)|(?:2[0-4]|[01]?[0-9])\s*h(?:\s*[0-5][0-9])?|(?:2[0-4]|[01]?[0-9]):[0-5][0-9](?::[0-5][0-9])?)(?-u:\b)|(?:at|around|about|alle|verso\s+le|a\s+las?|sobre\s+las?|hacia\s+las?)\s+(?:2[0-4]|[01]?[0-9])(?-u:\b))";
        let clock_bare_range = r"(?:(?:(?:at|around|about|um|gegen|alle|verso\s+le|a\s+las?|a|vers)\s+)?(?:(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?\s*(?:a\.?m\.?|p\.?m\.?|o'clock|uhr)|(?:2[0-4]|[01]?[0-9])\s*h(?:\s*[0-5][0-9])?|(?:2[0-4]|[01]?[0-9]):[0-5][0-9](?::[0-5][0-9])?)(?-u:\b)|(?:at|alle|a\s+las?|bis|to)\s+(?:2[0-4]|[01]?[0-9])(?-u:\b))";
        LatinSubdayGrammar {
            first_unit: Regex::new(&format!(r"(?i)^\s+(?:{clock}|{tod_any})"))
                .expect("valid latin first_unit"),
            next_unit: Regex::new(&format!(r"(?i)^\s+(?:{clock}|{tod_any})"))
                .expect("valid latin next_unit"),
            range_unit: Regex::new(&format!(
                r"(?i)^(?:\s*(?:-|~|–|—)\s*|\s+(?:to|bis|alle|al|au|a)\s+)(?:{clock_bare_range}|{tod_safe_range})"
            ))
            .expect("valid latin range_unit"),
        }
    })
}

fn match_leading_latin_subday(raw_tail: &str) -> Option<usize> {
    if raw_tail.is_empty() {
        return None;
    }
    let (folded, char_map) = fold_latin_with_map(raw_tail);
    let g = latin_subday_grammar();
    let first = g.first_unit.find(&folded)?;
    let mut end = first.end();
    if let Some(m) = g.next_unit.find(&folded[end..]) {
        end += m.end();
    }
    if let Some(m) = g.range_unit.find(&folded[end..]) {
        end += m.end();
        if let Some(m2) = g.next_unit.find(&folded[end..]) {
            end += m2.end();
        }
    }
    let (_, orig_end) = map_norm_span(&folded, &char_map, 0, end)?;
    Some(orig_end)
}

fn extend_single_day_spans(query: &str, raw: &mut [RawSpan]) {
    for span in raw.iter_mut() {
        if span.window.start != span.window.end || span.orig_end >= query.len() {
            continue;
        }
        let phrase = query[span.orig_start..span.orig_end].trim();
        if matches!(phrase, "刚才" | "刚刚") {
            continue;
        }
        let tail = &query[span.orig_end..];
        if let Some(ext) = zh::match_leading_subday_in_raw(tail) {
            if ext > 0 {
                span.orig_end += ext;
                continue;
            }
        }
        if let Some(ext) = match_leading_latin_subday(tail) {
            if ext > 0 {
                span.orig_end += ext;
            }
        }
    }
}

fn collect_all_historical(
    query: &str,
    today: NaiveDate,
    lang: Option<Lang>,
    strict: bool,
) -> std::result::Result<Vec<RawSpan>, ()> {
    let mut raw = collect_iso_and_numeric(query, today, lang, strict)?;
    raw.extend(zh::collect_historical(query, today, strict)?);
    let (folded, char_map) = fold_latin_with_map(query);
    let order: [Lang; 5] = match lang {
        Some(Lang::De) => [Lang::De, Lang::En, Lang::It, Lang::Fr, Lang::Es],
        Some(Lang::It) => [Lang::It, Lang::En, Lang::Fr, Lang::Es, Lang::De],
        Some(Lang::Fr) => [Lang::Fr, Lang::En, Lang::It, Lang::Es, Lang::De],
        Some(Lang::Es) => [Lang::Es, Lang::En, Lang::It, Lang::Fr, Lang::De],
        _ => [Lang::En, Lang::De, Lang::It, Lang::Fr, Lang::Es],
    };
    for l in order {
        let mut spans = match l {
            Lang::En => en::collect_historical(&folded, &char_map, today, strict)?,
            Lang::De => de::collect_historical(&folded, &char_map, today, strict)?,
            Lang::It => it::collect_historical(&folded, &char_map, today, strict)?,
            Lang::Fr => fr::collect_historical(&folded, &char_map, today, strict)?,
            Lang::Es => es::collect_historical(&folded, &char_map, today, strict)?,
            Lang::ZhHans => Vec::new(),
        };
        if l == Lang::En && lang == Some(Lang::Fr) {
            spans.retain(|s| {
                !query[s.orig_start..s.orig_end]
                    .trim()
                    .eq_ignore_ascii_case("mon")
            });
        }
        raw.extend(spans);
    }

    extend_single_day_spans(query, &mut raw);
    raw.sort_by(|a, b| {
        a.orig_start
            .cmp(&b.orig_start)
            .then_with(|| b.orig_end.cmp(&a.orig_end))
    });
    let mut deduped: Vec<RawSpan> = Vec::with_capacity(raw.len());
    for span in raw {
        if let Some(last) = deduped.last() {
            if span.orig_start < last.orig_end {
                continue;
            }
        }
        deduped.push(span);
    }
    Ok(deduped)
}

struct Mention<'a> {
    phrase: &'a str,
    window: DateWindow,
}

fn mentions<'a>(
    query: &'a str,
    today: NaiveDate,
    lang: Option<Lang>,
) -> Option<Vec<Mention<'a>>> {
    let found = collect_all_historical(query, today, lang, true).ok()?;
    let mut spans = Vec::new();
    let mut index = 0;
    while index < found.len() {
        let left = found[index];
        if let Some(right) = found.get(index + 1) {
            if range_separator(&query[left.orig_end..right.orig_start]) {
                spans.push(Mention {
                    phrase: query[left.orig_start..right.orig_end].trim(),
                    window: DateWindow {
                        start: left.window.start,
                        end: right.window.end,
                    },
                });
                index += 2;
                continue;
            }
        }
        spans.push(Mention {
            phrase: query[left.orig_start..left.orig_end].trim(),
            window: left.window,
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
        Ok(Self)
    }

    pub fn extract_fallback_dates(&self, query: &str, today: NaiveDate) -> FallbackDateExtraction {
        self.extract_fallback_dates_for_lang(query, today, crate::lang::detect_text_lang(query))
    }

    pub fn extract_recall_dates(&self, query: &str, today: NaiveDate) -> FallbackDateExtraction {
        self.extract_recall_dates_for_lang(query, today, crate::lang::detect_text_lang(query))
    }

    pub fn extract_recall_dates_for_lang(
        &self,
        query: &str,
        today: NaiveDate,
        lang: Option<Lang>,
    ) -> FallbackDateExtraction {
        let mut hist_spans = collect_all_historical(query, today, lang, false)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| {
                s.window.start <= s.window.end
                    && (s.window.end - s.window.start).num_days() <= 366
                    && (s.window.end - today).num_days() <= 366
            })
            .collect::<Vec<_>>();

        let g = future_fallback_grammar();
        let future_window = |phrase: &str, resolved_end: NaiveDate| -> Option<DateWindow> {
            let delta = (resolved_end - today).num_days();
            if !(0..=366).contains(&delta) {
                return None;
            }
            let folded_p = crate::text_norm::fold_for_search(phrase.trim());
            let win = if is_whole_month_future_phrase(phrase) {
                let first =
                    NaiveDate::from_ymd_opt(resolved_end.year(), resolved_end.month(), 1)
                        .unwrap_or(resolved_end);
                DateWindow {
                    start: first,
                    end: resolved_end,
                }
            } else if is_weekend_phrase(phrase) {
                let sat = resolved_end
                    .checked_sub_days(Days::new(1))
                    .unwrap_or(resolved_end);
                DateWindow {
                    start: sat,
                    end: resolved_end,
                }
            } else if is_whole_week_future_phrase(phrase) {
                let mon = resolved_end
                    .checked_sub_days(Days::new(6))
                    .unwrap_or(resolved_end);
                DateWindow {
                    start: mon,
                    end: resolved_end,
                }
            } else if phrase.contains("内")
                || phrase.contains("未来")
                || phrase.contains("这两天")
                || phrase.contains("这几天")
                || folded_p.starts_with("within ")
                || folded_p.starts_with("for the next ")
                || folded_p.starts_with("over the next ")
                || folded_p.starts_with("in the next ")
                || folded_p.starts_with("innerhalb ")
                || folded_p.starts_with("d'ici ")
                || folded_p.starts_with("entro ")
            {
                DateWindow {
                    start: today,
                    end: resolved_end,
                }
            } else {
                DateWindow {
                    start: resolved_end,
                    end: resolved_end,
                }
            };
            (win.start <= win.end && (win.end - win.start).num_days() <= 366).then_some(win)
        };

        let mut future_spans = Vec::<RawSpan>::new();
        if crate::text_norm::contains_cjk(query) {
            static ZH_REC_FUTURE: OnceLock<Regex> = OnceLock::new();
            let zh_re = ZH_REC_FUTURE.get_or_init(|| {
                Regex::new(&format!(
                    r"(?:{}|(?:下下|下|本|这)(?:个)?月|今天)",
                    g.zh_future.as_str()
                ))
                .expect("valid zh recall future regex")
            });
            for m in zh_re.find_iter(query) {
                let matched = m.as_str().trim();
                if matched.is_empty() || has_recurring_prefix(&query[..m.start()]) {
                    continue;
                }
                if let Ok(resolved) = resolve_validity_date_at_for_lang(matched, today, lang) {
                    if let Ok(d) = NaiveDate::parse_from_str(&resolved, "%Y/%m/%d") {
                        if let Some(win) = future_window(matched, d) {
                            let mut end = m.end();
                            if win.start == win.end && end < query.len() {
                                if let Some(ext) = zh::match_leading_subday_in_raw(&query[end..]) {
                                    end += ext;
                                }
                            }
                            future_spans.push(RawSpan {
                                orig_start: m.start(),
                                orig_end: end,
                                window: win,
                            });
                        }
                    }
                }
            }
        }
        let (folded, char_map) = fold_latin_with_map(query);
        for m in g.latin_future.find_iter(&folded) {
            let matched_folded = m.as_str();
            let prefix = folded[..m.start()].trim_end();
            if matched_folded.starts_with("morgen")
                && (prefix.ends_with("guten")
                    || prefix.ends_with("schonen")
                    || prefix.ends_with("schoenen")
                    || prefix.ends_with("heute")
                    || prefix.ends_with("am")
                    || prefix.ends_with("diesen"))
            {
                continue;
            }
            if matched_folded.starts_with("manana")
                && (prefix.ends_with("por la")
                    || prefix.ends_with("de la")
                    || prefix.ends_with("en la")
                    || prefix.ends_with("esta"))
            {
                continue;
            }
            let Some((orig_start, mut orig_end)) =
                map_norm_span(&folded, &char_map, m.start(), m.end())
            else {
                continue;
            };
            let orig_phrase = query[orig_start..orig_end].trim();
            if orig_phrase.is_empty() || has_recurring_prefix(&query[..orig_start]) {
                continue;
            }
            if let Ok(resolved) = resolve_validity_date_at_for_lang(orig_phrase, today, lang) {
                if let Ok(d) = NaiveDate::parse_from_str(&resolved, "%Y/%m/%d") {
                    if let Some(win) = future_window(orig_phrase, d) {
                        if win.start == win.end && orig_end < query.len() {
                            if let Some(ext) = match_leading_latin_subday(&query[orig_end..]) {
                                orig_end += ext;
                            }
                        }
                        future_spans.push(RawSpan {
                            orig_start,
                            orig_end,
                            window: win,
                        });
                    }
                }
            }
        }

        for fs in future_spans {
            hist_spans.retain(|hs| {
                let overlaps = hs.orig_start < fs.orig_end && hs.orig_end > fs.orig_start;
                if !overlaps {
                    return true;
                }
                let fs_len = fs.orig_end.saturating_sub(fs.orig_start);
                let hs_len = hs.orig_end.saturating_sub(hs.orig_start);
                hs_len > fs_len && hs.window.end < today
            });
            let blocked = hist_spans
                .iter()
                .any(|hs| hs.orig_start <= fs.orig_start && hs.orig_end >= fs.orig_end);
            if !blocked {
                hist_spans.push(fs);
            }
        }
        hist_spans.sort_by(|a, b| {
            a.orig_start
                .cmp(&b.orig_start)
                .then_with(|| b.orig_end.cmp(&a.orig_end))
        });
        let mut deduped = Vec::<RawSpan>::with_capacity(hist_spans.len());
        for sp in hist_spans {
            if let Some(last) = deduped.last() {
                if sp.orig_start < last.orig_end {
                    continue;
                }
            }
            deduped.push(sp);
        }
        if deduped.is_empty() {
            return FallbackDateExtraction {
                date_terms: Vec::new(),
                windows: Vec::new(),
                stripped_query: query.trim().to_owned(),
            };
        }

        let mut merged = Vec::<RawSpan>::new();
        let mut idx = 0;
        while idx < deduped.len() {
            let left = deduped[idx];
            if let Some(&right) = deduped.get(idx + 1) {
                if range_separator(&query[left.orig_end..right.orig_start])
                    && left.window.start <= right.window.end
                    && (right.window.end - left.window.start).num_days() <= 366
                {
                    merged.push(RawSpan {
                        orig_start: left.orig_start,
                        orig_end: right.orig_end,
                        window: DateWindow {
                            start: left.window.start,
                            end: right.window.end,
                        },
                    });
                    idx += 2;
                    continue;
                }
            }
            merged.push(left);
            idx += 1;
        }

        let mut remove_ranges: Vec<(usize, usize)> = merged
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
        let mut date_terms = Vec::new();
        let mut windows = Vec::new();
        for sp in merged {
            let phrase = query[sp.orig_start..sp.orig_end].trim().to_owned();
            if phrase.is_empty() {
                continue;
            }
            if !date_terms
                .iter()
                .any(|t: &String| t.eq_ignore_ascii_case(&phrase))
                && date_terms.len() < 4
            {
                date_terms.push(phrase);
            }
            if !windows.contains(&sp.window) && windows.len() < 4 {
                windows.push(sp.window);
            }
        }
        FallbackDateExtraction {
            date_terms,
            windows,
            stripped_query: stripped.trim().to_owned(),
        }
    }

    pub fn extract_fallback_dates_for_lang(
        &self,
        query: &str,
        today: NaiveDate,
        lang: Option<Lang>,
    ) -> FallbackDateExtraction {
        let raw_matches = collect_all_historical(query, today, lang, false)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| {
                s.window.start <= s.window.end
                    && s.window.end <= today
                    && (s.window.end - s.window.start).num_days() <= 366
            })
            .collect::<Vec<_>>();

        let mut merged = Vec::<RawSpan>::new();
        let mut idx = 0;
        while idx < raw_matches.len() {
            let left = raw_matches[idx];
            if let Some(&right) = raw_matches.get(idx + 1) {
                if range_separator(&query[left.orig_end..right.orig_start]) {
                    let combined = DateWindow {
                        start: left.window.start,
                        end: right.window.end,
                    };
                    if combined.start <= combined.end
                        && combined.end <= today
                        && (combined.end - combined.start).num_days() <= 366
                    {
                        merged.push(RawSpan {
                            orig_start: left.orig_start,
                            orig_end: right.orig_end,
                            window: combined,
                        });
                        idx += 2;
                        continue;
                    }
                }
            }
            merged.push(left);
            idx += 1;
        }

        struct Candidate {
            orig_start: usize,
            orig_end: usize,
            orig_phrase: String,
            norm_phrase: String,
            window: DateWindow,
        }
        let mut candidates = Vec::with_capacity(merged.len());
        for span in merged {
            let orig_phrase = query[span.orig_start..span.orig_end].trim().to_owned();
            if orig_phrase.is_empty() {
                continue;
            }
            let norm_phrase = normalize_date_text(&orig_phrase);
            candidates.push(Candidate {
                orig_start: span.orig_start,
                orig_end: span.orig_end,
                orig_phrase,
                norm_phrase,
                window: span.window,
            });
        }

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

        let mut kept = Vec::new();
        for (i, cand) in candidates.iter().enumerate() {
            let a_orig_len = cand.orig_phrase.chars().count();
            let a_norm_len = cand.norm_phrase.chars().count();
            let a_orig_low = crate::text_norm::fold_for_search(&cand.orig_phrase);
            let a_norm_low = crate::text_norm::fold_for_search(&cand.norm_phrase);
            let contained_by_longer = candidates.iter().enumerate().any(|(j, other)| {
                if i == j {
                    return false;
                }
                let b_orig_len = other.orig_phrase.chars().count();
                let b_norm_len = other.norm_phrase.chars().count();
                (b_orig_len > a_orig_len
                    && crate::text_norm::fold_for_search(&other.orig_phrase).contains(&a_orig_low))
                    || (b_norm_len > a_norm_len
                        && crate::text_norm::fold_for_search(&other.norm_phrase)
                            .contains(&a_norm_low))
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

    pub fn resolve(
        &self,
        query: &str,
        terms: &[String],
        today: NaiveDate,
    ) -> Result<Vec<DateWindow>> {
        self.resolve_for_lang(query, terms, today, crate::lang::detect_text_lang(query))
    }

    pub fn resolve_for_lang(
        &self,
        query: &str,
        terms: &[String],
        today: NaiveDate,
        lang: Option<Lang>,
    ) -> Result<Vec<DateWindow>> {
        if terms.len() > 4 {
            return Err(Error::ModelOutput);
        }
        let spans = mentions(query, today, lang).ok_or(Error::ModelOutput)?;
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
            let folded_term = crate::text_norm::fold_for_search(&norm_term);
            let vg = validity_common_grammar();
            let window = spans
                .iter()
                .find(|m| {
                    let norm_phrase = normalize_date_text(m.phrase);
                    let folded_phrase = crate::text_norm::fold_for_search(&norm_phrase);
                    let no_clock_folded = strip_clock_only(&folded_phrase, vg).to_owned();
                    let no_clock_no_de = no_clock_folded.replace('的', "");
                    let no_subday_raw = strip_clock_and_tod(&folded_phrase, vg);
                    let no_subday_folded = strip_subday_suffix(no_subday_raw);
                    folded_phrase == folded_term
                        || no_clock_folded == folded_term
                        || no_clock_no_de == folded_term
                        || no_subday_folded == folded_term
                        || strip_subday_suffix(&norm_phrase) == folded_term
                })
                .map(|m| m.window)
                .or_else(|| {
                    (is_today_alias(&norm_term) && spans.iter().any(|m| m.window == day(today)))
                        .then_some(day(today))
                })
                .or_else(|| {
                    let folded_query =
                        crate::text_norm::fold_for_search(&normalize_date_text(query));
                    if !folded_query.contains(&folded_term) {
                        return None;
                    }
                    let parsed = mentions(term, today, lang)?;
                    if parsed.len() != 1 {
                        return None;
                    }
                    let parsed_folded =
                        crate::text_norm::fold_for_search(&normalize_date_text(parsed[0].phrase));
                    (parsed_folded == folded_term
                        && spans.iter().any(|m| m.window == parsed[0].window))
                    .then_some(parsed[0].window)
                })
                .ok_or(Error::ModelOutput)?;
            if !result.contains(&window) {
                result.push(window);
            }
        }
        Ok(result)
    }
}

struct ValidityCommonGrammar {
    past_offset_guard: Regex,
    range_split: Regex,
    clock_and_tod_suffix: Regex,
    clock_tail_suffix: Regex,
    iso_date: Regex,
    iso_year_month: Regex,
    iso_year_only: Regex,
    iso_quarter: Regex,
    dot_numeric_date: Regex,
    slash_numeric_date: Regex,
}

fn validity_common_grammar() -> &'static ValidityCommonGrammar {
    static GRAMMAR: OnceLock<ValidityCommonGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let zh_tod = zh::ZH_VALIDITY_TOD_PATTERN;
        let zh_clk = zh::ZH_CLOCK_TAIL_PATTERN;
        let zh_unit = format!(r"(?:{zh_tod}\s*(?:的\s*)?{zh_clk}|{zh_tod}|{zh_clk})");
        let zh_range = format!(r"{zh_unit}(?:\s*(?:到|至|~|～|-|和|与|及|、)\s*{zh_unit})*");
        let zh_clk_range = format!(
            r"{zh_clk}(?:\s*(?:到|至|~|～|-|和|与|及|、)\s*(?:{zh_tod}\s*(?:的\s*)?)?{zh_clk})*"
        );
        let lat_clk = r"(?:(?:(?:from|at|around|about)\s+)?(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?\s*(?:a\.?m\.?|p\.?m\.?|o'clock)|(?:at|around|about)\s+(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?|(?:(?:um|gegen|von)\s+)?(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?\s*uhr|(?:um|gegen)\s+(?:2[0-4]|[01]?[0-9]):[0-5][0-9]|(?:alle|verso\s+le|dalle)\s+(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?|(?:(?:a|vers|de)\s+)?(?:2[0-4]|[01]?[0-9])\s*h(?:\s*[0-5][0-9])?|(?:a|vers)\s+(?:2[0-4]|[01]?[0-9]):[0-5][0-9]|(?:a\s+las?|sobre\s+las?|hacia\s+las?)\s+(?:2[0-4]|[01]?[0-9])(?::[0-5][0-9])?|(?:2[0-4]|[01]?[0-9]):[0-5][0-9](?::[0-5][0-9])?)";
        let lat_tod = r"(?:(?:in\s+the\s+|at\s+)?(?:early\s+morning|late\s+afternoon|late\s+night|morning|midday|noon|afternoon|evening|night|midnight|all\s+day)|(?:am\s+)?(?:fruhmorgens|fruehmorgens|morgens|morgen|fruh|frueh|vormittags|vormittag|mittags|mittag|nachmittags|nachmittag|abends|abend|nachts|nacht|mitternacht|ganztagig|ganztaegig)|(?:di\s+|nel\s+|nella\s+|del\s+|della\s+|la\s+|il\s+)?(?:mattina|mattino|mezzogiorno|pomeriggio|sera|serata|notte|mezzanotte|tutto\s+il\s+giorno)|(?:au\s+|le\s+|du\s+|dans\s+l'|dans\s+la\s+)?(?:matinee|matin|midi|apres-midi|soiree|soir|nuit|minuit|toute\s+la\s+journee)|(?:por\s+la\s+|de\s+la\s+)?(?:madrugada|manana|mediodia|tarde|noche|medianoche|todo\s+el\s+dia))";
        let num_lat = r"(?:[0-9]{1,4}|ein|eine|einen|einem|einer|zwei|drei|vier|funf|fuenf|sechs|sieben|acht|neun|zehn|elf|zwolf|zwoelf|un|uno|una|une|due|deux|dos|tre|trois|tres|quattro|quatre|cuatro|cinque|cinq|cinco|sei|six|seis|sette|sept|siete|otto|huit|ocho|nove|neuf|nueve|dieci|dix|diez|undici|onze|once|dodici|douze|doce)";
        ValidityCommonGrammar {
            past_offset_guard: Regex::new(&format!(
                r"(?i)(?:^(?:[0-9]{{1,4}}\s*(?:个)?(?:天|日|周|星期|礼拜|月|季度|年)|半(?:个)?月|半年)(?:之前|以前|前)$|^vor\s+{num_lat}\s+(?:tag(?:e|en)?|woche[n]?|monat(?:e|en)?|quartal(?:e|en)?|jahr(?:e|en)?)\b|\b(?:days?|weeks?|months?|years?|hours?|minutes?)\s+ago$|\bfa$|^il\s+y\s+a\s+{num_lat}\b|^hace\s+{num_lat}\b|\b(?:yesterday|gestern|vorgestern|vorvorgestern|ieri|l'altro\s+ieri|hier|avant-hier|ayer|anteayer|anoche|scors[oa]|dernier(?:e)?|(?:semana|mes|ano|lunes|martes|miercoles|jueves|viernes|sabado|domingo)\s+pasad[oa])\b)"
            ))
            .expect("valid past_offset_guard"),
            range_split: Regex::new(
                r"(?i)\s*(?:到|至|~|～|–|—|\s+to\s+|\s+bis\s+(?:zum\s+)?|\s+al\s+|\s+au\s+|\s+jusqu'au\s+|\s+jusqu'a\s+|\s+fino\s+al?\s+|\s+hasta\s+(?:el\s+)?|\s+a\s+|\s+-\s+)\s*",
            )
            .expect("valid range_split"),
            clock_and_tod_suffix: Regex::new(&format!(
                r"(?i)(?:\s*(?:的\s*)?{zh_range}|\s+{lat_clk}(?:(?:\s*(?:-|~|–|—)\s*|\s+(?:to|bis|alle|al|au|a)\s+){lat_clk})?|\s+{lat_tod}|t(?:2[0-4]|[01]?[0-9]):[0-5][0-9](?::[0-5][0-9])?)$"
            ))
            .expect("valid clock_and_tod_suffix"),
            clock_tail_suffix: Regex::new(&format!(
                r"(?i)(?:\s*(?:的\s*)?{zh_clk_range}|\s+{lat_clk}(?:(?:\s*(?:-|~|–|—)\s*|\s+(?:to|bis|alle|al|au|a)\s+){lat_clk})?|t(?:2[0-4]|[01]?[0-9]):[0-5][0-9](?::[0-5][0-9])?)$"
            ))
            .expect("valid clock_tail_suffix"),
            iso_date: Regex::new(
                r"^(?P<y>[0-9]{4})(?P<s1>[-/.])(?P<m>[0-9]{1,2})(?P<s2>[-/.])(?P<d>[0-9]{1,2})$",
            )
            .expect("valid iso_date"),
            iso_year_month: Regex::new(r"^(?P<y>[0-9]{4})[-/.](?P<m>[0-9]{1,2})$")
                .expect("valid iso_year_month"),
            iso_year_only: Regex::new(r"^(?P<y>[0-9]{4})$").expect("valid iso_year_only"),
            iso_quarter: Regex::new(
                r"(?i)^(?:(?P<y1>[0-9]{4})\s*[-/]?\s*)?q(?P<q>[1-4])(?:\s*[-/]?\s*(?P<y2>[0-9]{4}))?$",
            )
            .expect("valid iso_quarter"),
            dot_numeric_date: Regex::new(
                r"^(?P<d>[0-9]{1,2})\.\s*(?P<m>[0-9]{1,2})\.?(?:\s*(?P<y>[0-9]{4}))?$",
            )
            .expect("valid dot_numeric_date"),
            slash_numeric_date: Regex::new(
                r"^(?P<a>[0-9]{1,2})(?P<s1>[/-])(?P<b>[0-9]{1,2})(?:(?P<s2>[/-])(?P<y>[0-9]{4}))?$",
            )
            .expect("valid slash_numeric_date"),
        }
    })
}

fn strip_validity_wrappers(raw: &str, g: &ValidityCommonGrammar) -> Option<String> {
    let mut s = raw
        .trim()
        .trim_end_matches(['。', '.', '！', '!', '？', '?', '，', ','])
        .trim()
        .to_owned();
    if s.is_empty() {
        return Some(String::new());
    }
    let folded_check = crate::text_norm::fold_for_search(&s);
    if g.past_offset_guard.is_match(&folded_check) {
        return None;
    }

    loop {
        let trimmed = s.trim();
        let folded = crate::text_norm::fold_for_search(trimmed);
        let mut stripped = None;
        for prefix in [
            "截止到",
            "截至到",
            "截止至",
            "截至至",
            "截止",
            "截至",
            "直到",
            "直至",
            "大概",
            "大约",
            "预计",
            "从",
            "到",
            "至",
            "在",
            "于",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let rest = rest.trim();
                if !rest.is_empty() {
                    stripped = Some(rest.to_owned());
                    break;
                }
            }
        }
        if stripped.is_none() {
            for prefix in [
                "within the next ",
                "in the next ",
                "for the next ",
                "over the next ",
                "no later than ",
                "at the latest ",
                "at the ",
                "starting ",
                "effective ",
                "around ",
                "about ",
                "due by ",
                "due on ",
                "innerhalb der nachsten ",
                "innerhalb der naechsten ",
                "fur die nachsten ",
                "fuer die naechsten ",
                "innerhalb von ",
                "spatestes ",
                "spatestens ",
                "spaetestens ",
                "ab dem ",
                "gegen ",
                "ungefahr ",
                "ungefaehr ",
                "durante los proximos ",
                "durante las proximas ",
                "en los proximos ",
                "en las proximas ",
                "en un plazo de ",
                "a mas tardar ",
                "como maximo ",
                "alrededor de ",
                "aproximadamente ",
                "a partir del ",
                "a partir de ",
                "pour les prochains ",
                "pour les prochaines ",
                "dans les prochains ",
                "dans les prochaines ",
                "au plus tard le ",
                "au plus tard ",
                "a partir du ",
                "a partir de ",
                "environ ",
                "vers ",
                "sous ",
                "per i prossimi ",
                "per le prossime ",
                "nei prossimi ",
                "nelle prossime ",
                "al piu tardi ",
                "a partire dal ",
                "a partire da ",
                "circa ",
                "verso ",
                "dentro de ",
                "antes del ",
                "antes de la ",
                "antes de ",
                "hasta el ",
                "hasta la ",
                "hasta ",
                "desde el ",
                "desde la ",
                "desde ",
                "para el ",
                "para la ",
                "para ",
                "jusqu'au ",
                "jusqu'a la ",
                "jusqu'a ",
                "d'ici le ",
                "d'ici la ",
                "d'ici ",
                "avant le ",
                "avant la ",
                "avant ",
                "dans ",
                "fino alla ",
                "fino allo ",
                "fino al ",
                "fino a ",
                "entro il ",
                "entro la ",
                "entro ",
                "dalla ",
                "dallo ",
                "dal ",
                "tra ",
                "fra ",
                "bis zum ",
                "bis zur ",
                "bis am ",
                "up to ",
                "before ",
                "through ",
                "until ",
                "within ",
                "vor dem ",
                "from ",
                "till ",
                "thru ",
                "for ",
                "bis ",
                "von ",
                "del ",
                "by ",
                "in ",
                "on ",
                "am ",
                "ab ",
                "vor ",
                "en ",
                "du ",
                "da ",
                "el ",
                "il ",
                "le ",
                "la ",
            ] {
                if let Some(rest) = folded.strip_prefix(prefix) {
                    let rest = rest.trim();
                    if !rest.is_empty() {
                        if prefix == "vor " && g.past_offset_guard.is_match(&folded) {
                            return None;
                        }
                        stripped = Some(rest.to_owned());
                        break;
                    }
                }
            }
        }
        match stripped {
            Some(next) => s = next,
            None => break,
        }
    }

    loop {
        let trimmed = s.trim();
        let folded = crate::text_norm::fold_for_search(trimmed);
        if g.past_offset_guard.is_match(&folded) {
            return None;
        }
        let mut stripped = None;
        for suffix in [
            "为止", "以内", "之内", "以前", "之前", "结束", "左右", "前后", "内", "前", "止", "许",
        ] {
            if let Some(rest) = trimmed.strip_suffix(suffix) {
                let rest = rest.trim();
                if !rest.is_empty() {
                    stripped = Some(rest.to_owned());
                    break;
                }
            }
        }
        match stripped {
            Some(next) => s = next,
            None => break,
        }
    }

    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let folded_end = crate::text_norm::fold_for_search(&collapsed);
    if g.past_offset_guard.is_match(&folded_end) {
        return None;
    }
    Some(collapsed)
}

fn strip_clock_only<'a>(s: &'a str, g: &ValidityCommonGrammar) -> &'a str {
    let mut cur = s.trim();
    loop {
        if let Some(m) = g.clock_tail_suffix.find(cur) {
            let prefix = cur[..m.start()].trim();
            let prefix = prefix.strip_suffix('的').unwrap_or(prefix).trim();
            if !prefix.is_empty() {
                cur = prefix;
                continue;
            }
        }
        break;
    }
    cur
}

fn strip_clock_and_tod<'a>(s: &'a str, g: &ValidityCommonGrammar) -> &'a str {
    let mut cur = s.trim();
    loop {
        if let Some(m) = g.clock_and_tod_suffix.find(cur) {
            let prefix = cur[..m.start()].trim();
            let prefix = prefix.strip_suffix('的').unwrap_or(prefix).trim();
            if !prefix.is_empty() {
                cur = prefix;
                continue;
            }
        }
        if let Some(m) = g.clock_tail_suffix.find(cur) {
            let prefix = cur[..m.start()].trim();
            let prefix = prefix.strip_suffix('的').unwrap_or(prefix).trim();
            if !prefix.is_empty() {
                cur = prefix;
                continue;
            }
        }
        break;
    }
    cur
}

fn parse_validity_single(
    raw: &str,
    today: NaiveDate,
    range_start: Option<NaiveDate>,
    lang: Option<Lang>,
    g: &ValidityCommonGrammar,
) -> Option<NaiveDate> {
    let s = strip_validity_wrappers(raw, g)?;
    if s.is_empty() {
        return None;
    }
    let anchor = range_start.unwrap_or(today);
    let folded_full = crate::text_norm::fold_for_search(&s);

    if let Some(d) = en::parse_validity(&folded_full, today, anchor)
        .or_else(|| de::parse_validity(&folded_full, today, anchor))
        .or_else(|| it::parse_validity(&folded_full, today, anchor))
        .or_else(|| fr::parse_validity(&folded_full, today, anchor))
        .or_else(|| es::parse_validity(&folded_full, today, anchor))
    {
        return Some(d);
    }

    let core_raw = strip_clock_and_tod(&s, g);
    let core_stripped = strip_clock_and_tod(&folded_full, g);
    let core_folded = crate::text_norm::fold_for_search(core_raw);
    if g.past_offset_guard.is_match(&core_folded) || g.past_offset_guard.is_match(core_stripped) {
        return None;
    }

    if let Some(c) = g.iso_date.captures(core_raw) {
        if c["s1"] != c["s2"] {
            return None;
        }
        return NaiveDate::from_ymd_opt(
            c["y"].parse().ok()?,
            c["m"].parse().ok()?,
            c["d"].parse().ok()?,
        );
    }
    if let Some(c) = g.iso_year_month.captures(core_raw) {
        return month_end(c["y"].parse().ok()?, c["m"].parse().ok()?);
    }
    if let Some(c) = g.iso_year_only.captures(core_raw) {
        return NaiveDate::from_ymd_opt(c["y"].parse().ok()?, 12, 31);
    }
    if let Some(c) = g.iso_quarter.captures(core_raw) {
        let q: u32 = c["q"].parse().ok()?;
        let y_opt = c
            .name("y1")
            .or_else(|| c.name("y2"))
            .and_then(|m| m.as_str().parse::<i32>().ok());
        return future_abs_quarter(anchor, q, y_opt);
    }
    if let Some(c) = g.dot_numeric_date.captures(core_raw) {
        let dom: u32 = c["d"].parse().ok()?;
        let month: u32 = c["m"].parse().ok()?;
        return if let Some(y) = c.name("y") {
            NaiveDate::from_ymd_opt(y.as_str().parse().ok()?, month, dom)
        } else {
            future_month_day(anchor, month, dom)
        };
    }
    if let Some(c) = g.slash_numeric_date.captures(core_raw) {
        if let Some(s2) = c.name("s2") {
            if &c["s1"] != s2.as_str() {
                return None;
            }
        }
        let a: u32 = c["a"].parse().ok()?;
        let b: u32 = c["b"].parse().ok()?;
        let (month, dom) = disambiguate_dmy_mdy(a, b, prefers_dmy(lang))?;
        return if let Some(y) = c.name("y") {
            NaiveDate::from_ymd_opt(y.as_str().parse().ok()?, month, dom)
        } else {
            future_month_day(anchor, month, dom)
        };
    }

    if zh::is_pure_zh_clock(core_raw) {
        return Some(today);
    }

    if crate::text_norm::contains_cjk(core_raw) {
        if let Some(d) = zh::parse_validity(core_raw, today, anchor) {
            return Some(d);
        }
    }

    let order: [Lang; 5] = match lang {
        Some(Lang::De) => [Lang::De, Lang::En, Lang::It, Lang::Fr, Lang::Es],
        Some(Lang::It) => [Lang::It, Lang::En, Lang::Fr, Lang::Es, Lang::De],
        Some(Lang::Fr) => [Lang::Fr, Lang::En, Lang::It, Lang::Es, Lang::De],
        Some(Lang::Es) => [Lang::Es, Lang::En, Lang::It, Lang::Fr, Lang::De],
        _ => [Lang::En, Lang::De, Lang::It, Lang::Fr, Lang::Es],
    };
    for l in order {
        let res = match l {
            Lang::En => en::parse_validity(core_stripped, today, anchor),
            Lang::De => de::parse_validity(core_stripped, today, anchor),
            Lang::It => it::parse_validity(core_stripped, today, anchor),
            Lang::Fr => fr::parse_validity(core_stripped, today, anchor),
            Lang::Es => es::parse_validity(core_stripped, today, anchor),
            Lang::ZhHans => None,
        };
        if res.is_some() {
            return res;
        }
    }
    None
}

pub fn resolve_validity_date_at(phrase: &str, today: NaiveDate) -> Result<String> {
    resolve_validity_date_at_for_lang(phrase, today, crate::lang::detect_text_lang(phrase))
}

pub fn resolve_validity_date_at_for_lang(
    phrase: &str,
    today: NaiveDate,
    lang: Option<Lang>,
) -> Result<String> {
    let trimmed = phrase
        .trim()
        .trim_end_matches(['。', '.', '！', '!', '？', '?', '，', ','])
        .trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let norm = normalize_date_text(trimmed);
    let g = validity_common_grammar();

    if let Some(date) = parse_validity_single(&norm, today, None, lang, g) {
        return Ok(date.format("%Y/%m/%d").to_string());
    }

    let split_pos = g
        .range_split
        .find(&norm)
        .map(|m| (m.start(), m.end()))
        .or_else(|| {
            let mut dash_positions = norm.match_indices('-').map(|(i, _)| i);
            let idx = dash_positions.next()?;
            if dash_positions.next().is_some() {
                return None;
            }
            Some((idx, idx + 1))
        });
    if let Some((sep_start, sep_end)) = split_pos {
        let left_raw = norm[..sep_start].trim();
        let right_raw = norm[sep_end..].trim();
        if !left_raw.is_empty() && !right_raw.is_empty() {
            if let Some(left) = parse_validity_single(left_raw, today, None, lang, g) {
                if let Some(right) = parse_validity_single(right_raw, today, Some(left), lang, g) {
                    if right >= left {
                        return Ok(right.format("%Y/%m/%d").to_string());
                    }
                }
            }
        }
    }

    Err(Error::ModelOutput)
}

pub fn validity_expired(validity_date: &str, today: NaiveDate) -> Result<bool> {
    if validity_date.trim().is_empty() {
        return Ok(false);
    }
    let date = NaiveDate::parse_from_str(validity_date.trim(), "%Y/%m/%d")
        .map_err(|_| Error::Invalid("invalid_validity_date"))?;
    Ok(date < today)
}

struct FutureFallbackGrammar {
    recurring_or_permanent: Regex,
    zh_future: Regex,
    latin_future: Regex,
}

fn future_fallback_grammar() -> &'static FutureFallbackGrammar {
    static GRAMMAR: OnceLock<FutureFallbackGrammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let num_lat = r"(?:[0-9]{1,3}|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|a|an|ein|eine|einen|einem|einer|zwei|drei|vier|funf|fuenf|sechs|sieben|acht|neun|zehn|elf|zwolf|zwoelf|un|uno|una|une|due|deux|dos|tre|trois|tres|quattro|quatre|cuatro|cinque|cinq|cinco|sei|six|seis|sette|sept|siete|otto|huit|ocho|nove|neuf|nueve|dieci|dix|diez)";
        let en_wd = r"(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday)";
        let de_wd = r"(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonnabend|sonntag)";
        let it_wd = r"(?:lunedi|martedi|mercoledi|giovedi|venerdi|sabato|domenica)";
        let fr_wd = r"(?:lundi|mardi|mercredi|jeudi|vendredi|samedi|dimanche)";
        let es_wd = r"(?:lunes|martes|miercoles|jueves|viernes|sabado|domingo)";
        let months_lat = r"(?:january|february|march|april|may|june|july|august|september|october|november|december|januar|februar|marz|maerz|mai|juni|juli|oktober|dezember|gennaio|febbraio|marzo|aprile|maggio|giugno|luglio|agosto|settembre|ottobre|novembre|dicembre|janvier|fevrier|mars|avril|juin|juillet|aout|septembre|octobre|novembre|decembre|enero|febrero|abril|mayo|junio|julio|septiembre|octubre|noviembre|diciembre)";
        FutureFallbackGrammar {
            recurring_or_permanent: Regex::new(
                r"(?i)(每天|每日|每周|每星期|每礼拜|每月|每个月|每年|每逢|每次|每晚|每早|平日|平时|通常|一般|经常|总是|固定|长期|永久|逢周[一二三四五六日天]|生日|周年|纪念日|保修|保质期|搬去|搬到|搬家到|移居|定居|常住|长住|入职|转正|改住|过敏|忌口|慢性|哮喘|糖尿病|高血压|从.{0,12}(?:起|开始)(?:长|常|每|吃|服|用|改|住|在)|\b(?:every\s+(?:day|morning|evening|night|week|weekend|month|year|monday|tuesday|wednesday|thursday|friday|saturday|sunday|other\s+day)|daily|weekly|monthly|yearly|annually|always|usually|regularly|normally|routine|habit|birthday|anniversary|warranty|moving\s+to|relocating\s+to|settling\s+in|starting\s+a\s+new\s+job|from\s+.{1,24}\s+onwards?|allerg(?:y|ic)|on\s+(?:mondays|tuesdays|wednesdays|thursdays|fridays|saturdays|sundays)|jeden|jede|jedes|jedem|taglich|taeglich|wochentlich|woechentlich|monatlich|jahrlich|jaehrlich|immer|normalerweise|regelmassig|regelmaessig|gewohnheit|geburtstag|jahrestag|garantie|umziehen|ziehe\s+(?:nach|um)|allergisch|allergie|montags|dienstags|mittwochs|donnerstags|freitags|samstags|sonntags|ogni|tutti\s+i|tutte\s+le|quotidian[oa]|settimanal[ei]|mensil[ei]|annual[ei]|sempre|di\s+solito|solitamente|regolarmente|abitudine|compleanno|anniversario|garanzia|trasfer(?:isco|iamo|irsi)|allergic[oa]|allergia|chaque|tous\s+les|toutes\s+les|quotidien(?:ne)?|hebdomadaire|mensuel(?:le)?|annuel(?:le)?|toujours|d'habitude|habituellement|regulierement|habitude|anniversaire|garantie|demenage|m'installe|allergique|allergie|cada|todos\s+los|todas\s+las|los\s+(?:lunes|martes|miercoles|jueves|viernes|sabados|domingos)|diari[oa]|semanal|mensual|anual|siempre|normalmente|habitualmente|regularmente|suelo|costumbre|cumpleanos|aniversario|garantia|mudo|mudamos|mudarse|alergic[oa]|alergia)\b)",
            )
            .expect("valid recurring_or_permanent"),
            zh_future: Regex::new(&format!(
                r"(?:大后晚|大后夜|大后天|大后日|后早|后晨|后午|后晚|后夜|后天|后日|明早|明晨|明午|明晚|明夜|明天|明日|今早|今晨|今午|今晚|今夜|今天(?:的)?(?:{}|[0-9零〇一二两三四五六七八九十]{{1,3}}[点时]|[0-9]{{1,2}}[:：][0-9]{{2}}|前|截止|到期)|(?:下下|下|本|这)(?:个)?(?:周|星期|礼拜)(?:的)?(?:周|星期|礼拜)?[一二三四五六日天1-7末]|(?:下下|下|本|这)(?:个)?周末|(?:下下|下|本|这)(?:个)?月份?(?:的)?(?:[0-9一二三四五六七八九十]{{1,3}}[日号]|初|上旬|中旬|中|下旬|底|末)|月底|下周|下星期|下礼拜|[0-9一二两三四五六七八九十]{{1,3}}(?:个)?(?:天|日|周|星期|礼拜|月)(?:后|之后|以内|之内|内)|[0-9]{{4}}[-/.年][0-9]{{1,2}}[-/.月][0-9]{{1,2}}[日号]?)",
                zh::ZH_VALIDITY_TOD_PATTERN
            ))
            .expect("valid zh_future"),
            latin_future: Regex::new(&format!(
                r"(?i)\b(?:day\s+after\s+tomorrow|tomorrow|tonight|this\s+(?:evening|afternoon|weekend|{en_wd})|next\s+(?:week|weekend|month|{en_wd})|(?:in|within|for\s+the\s+next)\s+{num_lat}\s+(?:days?|weeks?|months?)|(?:by\s+the\s+|at\s+the\s+)?end\s+of\s+(?:this|the|next)\s+month|by\s+(?:today|tomorrow|{en_wd}|{months_lat}\s+[0-9]{{1,2}}(?:st|nd|rd|th)?)|due\s+today|ubermorgen|uebermorgen|morgen(?:\s+(?:fruh|frueh|vormittag|nachmittag|abend))?|heute\s+(?:abend|nachmittag)|bis\s+heute|dieses\s+wochenende|nachstes\s+wochenende|naechstes\s+wochenende|nachste\s+woche|naechste\s+woche|nachsten\s+monat|naechsten\s+monat|ende\s+(?:dieses|des|nachsten|naechsten)\s+monats|ende\s+des\s+monats|monatsende|in\s+{num_lat}\s+(?:tag(?:e|en)?|woche[n]?|monat(?:e|en)?)|(?:diesen|nachsten|naechsten|am)\s+{de_wd}|dopodomani|domani(?:\s+(?:mattina|pomeriggio|sera))?|stasera|oggi\s+pomeriggio|entro\s+oggi|questo\s+(?:fine\s+settimana|weekend|{it_wd})|(?:la\s+)?prossima\s+settimana|prossimo\s+(?:fine\s+settimana|weekend|mese|{it_wd})|{it_wd}\s+prossimo|fine\s+(?:del\s+|di\s+questo\s+|del\s+prossimo\s+)?mese|(?:tra|fra)\s+{num_lat}\s+(?:giorn[oi]|settiman[ae]|mes[ei])|apres-demain|demain(?:\s+(?:matin|apres-midi|soir))?|ce\s+soir|cet\s+apres-midi|ce\s+week-?end|ce\s+{fr_wd}|(?:la\s+)?semaine\s+prochaine|(?:le\s+)?week-?end\s+prochain|(?:le\s+)?mois\s+prochain|{fr_wd}\s+prochain|fin\s+(?:du\s+|de\s+ce\s+|du\s+mois\s+prochain|de\s+mois)|dans\s+{num_lat}\s+(?:jours?|semaines?|mois)|pasado\s+manana|manana(?:\s+por\s+la\s+(?:manana|tarde|noche))?|esta\s+(?:noche|tarde)|este\s+(?:fin\s+de\s+semana|{es_wd})|(?:la\s+)?proxima\s+semana|(?:la\s+)?semana\s+que\s+viene|(?:el\s+)?proximo\s+(?:fin\s+de\s+semana|mes|{es_wd})|{es_wd}\s+(?:proximo|que\s+viene)|fin(?:al)?\s+de\s+(?:este\s+|el\s+)?mes|a\s+fin\s+de\s+mes|dentro\s+de\s+{num_lat}\s+(?:dias?|semanas?|meses)|en\s+{num_lat}\s+(?:dias?|semanas?|meses)|[0-9]{{4}}[-/.][0-9]{{1,2}}[-/.][0-9]{{1,2}})\b"
            ))
            .expect("valid latin_future"),
        }
    })
}

pub fn format_reference_date(date: NaiveDate) -> String {
    format!("{} ({})", date.format("%Y-%m-%d"), date.format("%A"))
}

fn strip_session_header_lines(raw: &str) -> String {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[')
            && trimmed.ends_with(']')
            && (trimmed.contains("Session") || trimmed.contains("Date:"))
        {
            continue;
        }
        out.push(line);
    }
    out.join("\n")
}

fn has_recurring_prefix(prefix: &str) -> bool {
    let trimmed = prefix.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    for zh_pref in ["每", "逢", "每周", "每星期", "每礼拜", "每天", "每月", "每年", "每逢", "各"] {
        if trimmed.ends_with(zh_pref) {
            return true;
        }
    }
    let folded = crate::text_norm::fold_for_search(trimmed);
    let words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if let Some(&last) = words.last() {
        if matches!(
            last,
            "every"
                | "each"
                | "per"
                | "jeden"
                | "jede"
                | "jedes"
                | "jedem"
                | "alle"
                | "immer"
                | "ogni"
                | "chaque"
                | "cada"
                | "los"
                | "las"
        ) {
            return true;
        }
    }
    if words.len() >= 2 {
        let pair = (words[words.len() - 2], words[words.len() - 1]);
        if matches!(
            pair,
            ("tutti", "i")
                | ("tutte", "le")
                | ("tous", "les")
                | ("toutes", "les")
                | ("todos", "los")
                | ("todas", "las")
                | ("every", "other")
        ) {
            return true;
        }
    }
    false
}

fn is_already_explicit_iso(phrase: &str) -> bool {
    static ISO_RE: OnceLock<Regex> = OnceLock::new();
    let re = ISO_RE.get_or_init(|| {
        Regex::new(r"^[0-9]{4}[-/.][0-9]{1,2}[-/.][0-9]{1,2}$").expect("valid iso check")
    });
    re.is_match(phrase.trim())
}

fn is_bare_unmodified_weekday(phrase: &str) -> bool {
    static WD_RE: OnceLock<Regex> = OnceLock::new();
    let re = WD_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?:on|am|il|le|el)\s+)?(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday|mon|tue|tues|wed|thu|thur|thurs|fri|sat|sun|montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonnabend|sonntag|lunedi|martedi|mercoledi|giovedi|venerdi|sabato|domenica|lundi|mardi|mercredi|jeudi|vendredi|samedi|dimanche|lunes|martes|miercoles|jueves|viernes|sabado|domingo|周[一二三四五六日天1-7]|星期[一二三四五六日天1-7]|礼拜[一二三四五六日天1-7])$",
        )
        .expect("valid bare weekday regex")
    });
    let trimmed = phrase.trim();
    let folded = crate::text_norm::fold_for_search(trimmed);
    if re.is_match(&folded) || re.is_match(trimmed) {
        return true;
    }
    let vg = validity_common_grammar();
    let raw_buf = strip_subday_suffix(strip_clock_and_tod(trimmed, vg));
    let folded_buf = strip_subday_suffix(strip_clock_and_tod(&folded, vg));
    re.is_match(raw_buf.trim()) || re.is_match(folded_buf.trim())
}

fn clause_has_recurring_cue(text: &str, start: usize, end: usize) -> bool {
    let is_sep = |idx: usize, ch: char| -> bool {
        if matches!(ch, '，' | ',' | '。' | '；' | ';' | '！' | '!' | '？' | '?' | '\n') {
            return true;
        }
        if ch == '.' {
            let next_idx = idx + ch.len_utf8();
            return text[next_idx..]
                .chars()
                .next()
                .is_none_or(|next| !next.is_alphanumeric());
        }
        false
    };
    let left = text[..start]
        .char_indices()
        .rev()
        .find(|&(idx, ch)| is_sep(idx, ch))
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    let right = text[end..]
        .char_indices()
        .find(|&(off, ch)| is_sep(end + off, ch))
        .map_or(text.len(), |(off, _)| end + off);
    let clause = &text[left..right];
    let g = future_fallback_grammar();
    let clause_folded = crate::text_norm::fold_for_search(clause);
    g.recurring_or_permanent.is_match(clause) || g.recurring_or_permanent.is_match(&clause_folded)
}

fn is_whole_month_future_phrase(phrase: &str) -> bool {
    let folded = crate::text_norm::fold_for_search(phrase.trim());
    if phrase.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    if matches!(
        phrase.trim(),
        "下个月" | "下月" | "下下个月" | "下下月" | "这个月" | "本月"
    ) {
        return true;
    }
    matches!(
        folded.as_str(),
        "next month"
            | "this month"
            | "nachsten monat"
            | "naechsten monat"
            | "diesen monat"
            | "prossimo mese"
            | "il prossimo mese"
            | "questo mese"
            | "mois prochain"
            | "le mois prochain"
            | "ce mois"
            | "proximo mes"
            | "el proximo mes"
            | "este mes"
    )
}

fn is_whole_week_future_phrase(phrase: &str) -> bool {
    let folded = crate::text_norm::fold_for_search(phrase.trim());
    if matches!(
        phrase.trim(),
        "下周" | "下星期" | "下礼拜" | "下下周" | "下下星期" | "下下礼拜" | "本周" | "这周"
    ) {
        return true;
    }
    matches!(
        folded.as_str(),
        "next week"
            | "this week"
            | "week after next"
            | "nachste woche"
            | "naechste woche"
            | "diese woche"
            | "prossima settimana"
            | "la prossima settimana"
            | "questa settimana"
            | "semaine prochaine"
            | "la semaine prochaine"
            | "cette semaine"
            | "proxima semana"
            | "la proxima semana"
            | "semana que viene"
            | "la semana que viene"
            | "esta semana"
    )
}

fn is_weekend_phrase(phrase: &str) -> bool {
    let folded = crate::text_norm::fold_for_search(phrase.trim());
    phrase.contains("周末")
        || folded.contains("weekend")
        || folded.contains("week-end")
        || folded.contains("wochenende")
        || folded.contains("fine settimana")
        || folded.contains("fin de semana")
}

fn format_future_hint(phrase: &str, resolved_end: NaiveDate) -> String {
    if is_whole_month_future_phrase(phrase) {
        return resolved_end.format("%Y-%m").to_string();
    }
    if is_weekend_phrase(phrase) {
        if let Some(sat) = resolved_end.checked_sub_days(Days::new(1)) {
            return format!(
                "{}..{}",
                sat.format("%Y-%m-%d"),
                resolved_end.format("%Y-%m-%d")
            );
        }
    }
    if is_whole_week_future_phrase(phrase) {
        if let Some(mon) = resolved_end.checked_sub_days(Days::new(6)) {
            return format!(
                "{}..{}",
                mon.format("%Y-%m-%d"),
                resolved_end.format("%Y-%m-%d")
            );
        }
    }
    resolved_end.format("%Y-%m-%d").to_string()
}

fn format_historical_hint(phrase: &str, window: DateWindow) -> String {
    if window.start == window.end {
        return window.start.format("%Y-%m-%d").to_string();
    }
    let folded = crate::text_norm::fold_for_search(phrase.trim());
    if (window.start.month() == 1
        && window.start.day() == 1
        && window.end.month() == 12
        && window.end.day() == 31
        && window.start.year() == window.end.year())
        || matches!(
            folded.as_str(),
            "this year"
                | "last year"
                | "今年"
                | "去年"
                | "前年"
                | "dieses jahr"
                | "letztes jahr"
                | "quest'anno"
                | "l'anno scorso"
                | "cette annee"
                | "l'an dernier"
                | "l'annee derniere"
                | "este ano"
                | "el ano pasado"
        )
    {
        return format!("{}", window.start.year());
    }
    let is_full_month = window.start.day() == 1
        && month_end(window.start.year(), window.start.month()) == Some(window.end);
    if is_full_month
        || matches!(
            folded.as_str(),
            "this month"
                | "last month"
                | "本月"
                | "这个月"
                | "上个月"
                | "上月"
                | "diesen monat"
                | "letzten monat"
                | "questo mese"
                | "il mese scorso"
                | "ce mois"
                | "le mois dernier"
                | "este mes"
                | "el mes pasado"
        )
    {
        return window.start.format("%Y-%m").to_string();
    }
    format!(
        "{}..{}",
        window.start.format("%Y-%m-%d"),
        window.end.format("%Y-%m-%d")
    )
}

pub fn resolve_extraction_date_hints(
    texts: &[&str],
    today: NaiveDate,
    lang: Option<Lang>,
) -> std::collections::BTreeMap<String, String> {
    let g = future_fallback_grammar();
    let mut hints = std::collections::BTreeMap::<String, String>::new();
    let mut seen_folded = std::collections::BTreeSet::<String>::new();
    for raw_text in texts {
        let clean = strip_session_header_lines(raw_text);
        if clean.trim().is_empty() {
            continue;
        }
        let mut future_ranges: Vec<(usize, usize)> = Vec::new();
        if crate::text_norm::contains_cjk(&clean) {
            static ZH_EXT_FUTURE: OnceLock<Regex> = OnceLock::new();
            let zh_ext_re = ZH_EXT_FUTURE.get_or_init(|| {
                Regex::new(&format!(
                    r"(?:{}|(?:下下|下|本|这)(?:个)?月)",
                    g.zh_future.as_str()
                ))
                .expect("valid zh extraction future regex")
            });
            for m in zh_ext_re.find_iter(&clean) {
                if hints.len() >= 8 {
                    break;
                }
                let matched = m.as_str().trim();
                if matched.is_empty()
                    || is_already_explicit_iso(matched)
                    || is_bare_unmodified_weekday(matched)
                    || has_recurring_prefix(&clean[..m.start()])
                    || clause_has_recurring_cue(&clean, m.start(), m.end())
                {
                    continue;
                }
                if let Ok(resolved) = resolve_validity_date_at_for_lang(matched, today, lang) {
                    if let Ok(d) = NaiveDate::parse_from_str(&resolved, "%Y/%m/%d") {
                        let key_fold = crate::text_norm::fold_for_search(matched);
                        future_ranges.push((m.start(), m.end()));
                        if seen_folded.insert(key_fold) {
                            hints.insert(matched.to_owned(), format_future_hint(matched, d));
                        }
                    }
                }
            }
        }
        let (folded, char_map) = fold_latin_with_map(&clean);
        for m in g.latin_future.find_iter(&folded) {
            if hints.len() >= 8 {
                break;
            }
            let matched_folded = m.as_str();
            let prefix = folded[..m.start()].trim_end();
            if matched_folded.starts_with("morgen")
                && (prefix.ends_with("guten")
                    || prefix.ends_with("schonen")
                    || prefix.ends_with("schoenen")
                    || prefix.ends_with("heute")
                    || prefix.ends_with("am")
                    || prefix.ends_with("diesen"))
            {
                continue;
            }
            if matched_folded.starts_with("manana")
                && (prefix.ends_with("por la")
                    || prefix.ends_with("de la")
                    || prefix.ends_with("en la")
                    || prefix.ends_with("esta"))
            {
                continue;
            }
            let Some((orig_start, orig_end)) = map_norm_span(&folded, &char_map, m.start(), m.end())
            else {
                continue;
            };
            let orig_phrase = clean[orig_start..orig_end].trim();
            if orig_phrase.is_empty()
                || is_already_explicit_iso(orig_phrase)
                || is_bare_unmodified_weekday(orig_phrase)
                || has_recurring_prefix(&clean[..orig_start])
                || clause_has_recurring_cue(&clean, orig_start, orig_end)
            {
                continue;
            }
            if let Ok(resolved) = resolve_validity_date_at_for_lang(orig_phrase, today, lang) {
                if let Ok(d) = NaiveDate::parse_from_str(&resolved, "%Y/%m/%d") {
                    let key_fold = crate::text_norm::fold_for_search(orig_phrase);
                    future_ranges.push((orig_start, orig_end));
                    if seen_folded.insert(key_fold) {
                        hints.insert(orig_phrase.to_owned(), format_future_hint(orig_phrase, d));
                    }
                }
            }
        }
        if let Ok(hist_spans) = collect_all_historical(&clean, today, lang, false) {
            for span in hist_spans {
                if hints.len() >= 8 {
                    break;
                }
                if future_ranges
                    .iter()
                    .any(|&(fs, fe)| span.orig_start < fe && span.orig_end > fs)
                {
                    continue;
                }
                let orig_phrase = clean[span.orig_start..span.orig_end].trim();
                let key_fold = crate::text_norm::fold_for_search(orig_phrase);
                if orig_phrase.is_empty()
                    || matches!(key_fold.as_str(), "刚才" | "刚刚" | "just now")
                    || is_already_explicit_iso(orig_phrase)
                    || is_bare_unmodified_weekday(orig_phrase)
                    || has_recurring_prefix(&clean[..span.orig_start])
                    || clause_has_recurring_cue(&clean, span.orig_start, span.orig_end)
                {
                    continue;
                }
                if span.window.start <= span.window.end
                    && span.window.end <= today
                    && (span.window.end - span.window.start).num_days() <= 366
                    && seen_folded.insert(key_fold)
                {
                    hints.insert(
                        orig_phrase.to_owned(),
                        format_historical_hint(orig_phrase, span.window),
                    );
                }
            }
        }
        static SEASON_RE: OnceLock<Regex> = OnceLock::new();
        static DUR_AGO_RE: OnceLock<Regex> = OnceLock::new();
        #[allow(clippy::regex_creation_in_loops)]
        let season_re = SEASON_RE.get_or_init(|| {
            Regex::new(r"(?i)(?:(last|this|next)\s+(spring|summer|fall|autumn|winter)|(去年|今年|明年)(春天|春季|夏天|夏季|秋天|秋季|冬天|冬季))")
                .expect("valid season_re")
        });
        for c in season_re.captures_iter(&clean) {
            if hints.len() >= 8 {
                break;
            }
            let phrase = c.get(0).map_or("", |m| m.as_str()).trim();
            let key_fold = crate::text_norm::fold_for_search(phrase);
            if !seen_folded.insert(key_fold) {
                continue;
            }
            let (rel, sname) = if let (Some(r), Some(s)) = (c.get(1), c.get(2)) {
                (r.as_str().to_ascii_lowercase(), s.as_str().to_ascii_lowercase())
            } else {
                let r = match c.get(3).map_or("", |m| m.as_str()) {
                    "去年" => "last",
                    "明年" => "next",
                    _ => "this",
                };
                let s = match c.get(4).map_or("", |m| m.as_str()) {
                    "春天" | "春季" => "spring",
                    "夏天" | "夏季" => "summer",
                    "秋天" | "秋季" => "autumn",
                    _ => "winter",
                };
                (r.to_owned(), s.to_owned())
            };
            let y = match rel.as_str() {
                "last" => today.year() - 1,
                "next" => today.year() + 1,
                _ => today.year(),
            };
            let range = match sname.as_str() {
                "spring" => format!("{y:04}-03..{y:04}-05"),
                "summer" => format!("{y:04}-06..{y:04}-08"),
                "fall" | "autumn" => format!("{y:04}-09..{y:04}-11"),
                _ => format!("{y:04}-12..{:04}-02", y + 1),
            };
            hints.insert(phrase.to_owned(), range);
        }
        #[allow(clippy::regex_creation_in_loops)]
        let dur_re = DUR_AGO_RE.get_or_init(|| {
            Regex::new(r"(?i)\bfor\s+(\d{1,2})\s+(days?|weeks?|months?|years?)\b")
                .expect("valid dur_re")
        });
        for c in dur_re.captures_iter(&clean) {
            if hints.len() >= 8 {
                break;
            }
            let phrase = c.get(0).map_or("", |m| m.as_str()).trim();
            let key_fold = crate::text_norm::fold_for_search(phrase);
            if !seen_folded.insert(key_fold) {
                continue;
            }
            if let Ok(n) = c[1].parse::<i64>() {
                let unit = c[2].to_ascii_lowercase();
                let start = if unit.starts_with("day") {
                    today - chrono::Duration::days(n)
                } else if unit.starts_with("week") {
                    today - chrono::Duration::days(n * 7)
                } else if unit.starts_with("month") {
                    today - chrono::Duration::days(n * 30)
                } else {
                    today - chrono::Duration::days(n * 365)
                };
                hints.insert(
                    phrase.to_owned(),
                    format!("for {} {} as of {}, since ~{}", n, &c[2], today.format("%Y-%m-%d"), start.format("%Y-%m-%d")),
                );
            }
        }
    }
    hints
}


fn month_last_day(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next.and_then(|d| d.pred_opt())
        .map_or(28, |d| d.day())
}

pub fn extract_event_time_metadata(text: &str) -> (String, String, String) {
    static RANGE_YMD_RE: OnceLock<Regex> = OnceLock::new();
    static RANGE_YM_RE: OnceLock<Regex> = OnceLock::new();
    static POINT_YMD_RE: OnceLock<Regex> = OnceLock::new();
    static POINT_YM_RE: OnceLock<Regex> = OnceLock::new();
    static ONGOING_RE: OnceLock<Regex> = OnceLock::new();
    static BIRTH_YEAR_RE: OnceLock<Regex> = OnceLock::new();
    static YEAR_CTX_RE: OnceLock<Regex> = OnceLock::new();
    static RECUR_RE: OnceLock<Regex> = OnceLock::new();

    let ongoing = ONGOING_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:since|as\s+of|starting\s+from)\s+(?:19|20)\d{2}\b|\bfrom\s+(?:19|20)\d{2}(?:[-/]\d{1,2}(?:[-/]\d{1,2})?)?\s+onwards?\b|自\s*(?:19|20)\d{2}|从\s*(?:19|20)\d{2}[^，,。.;；\n]{0,16}(?:起|开始|以来|至今)|(?:19|20)\d{2}(?:[-/年]\d{1,2}(?:[-/月]\d{1,2}[日号]?)?|年)?\s*(?:起|开始|以来))",
        )
        .expect("valid ongoing_re")
    });

    let range_ymd = RANGE_YMD_RE.get_or_init(|| {
        Regex::new(r"\b(19\d{2}|20\d{2})-(\d{2})-(\d{2})\s*(?:\.\.|to|–|-)\s*(19\d{2}|20\d{2})-(\d{2})-(\d{2})\b")
            .expect("valid range_ymd")
    });
    if let Some(c) = range_ymd.captures(text) {
        let s = format!("{}-{}-{}", &c[1], &c[2], &c[3]);
        let e = format!("{}-{}-{}", &c[4], &c[5], &c[6]);
        if NaiveDate::parse_from_str(&s, "%Y-%m-%d").is_ok()
            && NaiveDate::parse_from_str(&e, "%Y-%m-%d").is_ok()
        {
            return (s, e, "range".into());
        }
    }
    let range_ym = RANGE_YM_RE.get_or_init(|| {
        Regex::new(r"\b(19\d{2}|20\d{2})-(\d{2})\s*\.\.\s*(19\d{2}|20\d{2})-(\d{2})\b")
            .expect("valid range_ym")
    });
    if let Some(c) = range_ym.captures(text) {
        if let (Ok(y1), Ok(m1), Ok(y2), Ok(m2)) = (
            c[1].parse::<i32>(),
            c[2].parse::<u32>(),
            c[3].parse::<i32>(),
            c[4].parse::<u32>(),
        ) {
            if (1..=12).contains(&m1) && (1..=12).contains(&m2) {
                let s = format!("{y1:04}-{m1:02}-01");
                let e = format!("{y2:04}-{m2:02}-{:02}", month_last_day(y2, m2));
                return (s, e, "range".into());
            }
        }
    }
    let point_ymd = POINT_YMD_RE.get_or_init(|| {
        Regex::new(r"\b(19\d{2}|20\d{2})-(\d{2})-(\d{2})\b").expect("valid point_ymd")
    });
    if let Some(c) = point_ymd.captures(text) {
        let s = format!("{}-{}-{}", &c[1], &c[2], &c[3]);
        if NaiveDate::parse_from_str(&s, "%Y-%m-%d").is_ok() {
            if ongoing.is_match(text) {
                return (s, String::new(), "duration_since".into());
            }
            return (s.clone(), s, "point".into());
        }
    }
    let point_ym = POINT_YM_RE.get_or_init(|| {
        Regex::new(r"\b(19\d{2}|20\d{2})-(\d{2})\b").expect("valid point_ym")
    });
    if let Some(c) = point_ym.captures(text) {
        if let (Ok(y), Ok(m)) = (c[1].parse::<i32>(), c[2].parse::<u32>()) {
            if (1..=12).contains(&m) {
                let s = format!("{y:04}-{m:02}-01");
                if ongoing.is_match(text) {
                    return (s, String::new(), "duration_since".into());
                }
                let e = format!("{y:04}-{m:02}-{:02}", month_last_day(y, m));
                return (s, e, "range".into());
            }
        }
    }
    let recur = RECUR_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\bevery\s+(?:day|morning|evening|night|week|month|monday|tuesday|wednesday|thursday|friday|saturday|sunday|weekday|weekend)\b|\b(?:daily|weekly|monthly|jeden|jedes|tous\s+les|ogni|cada|todos\s+los)\b|每(?:天|日|周|星期|礼拜|月))")
            .expect("valid recur")
    });
    if recur.is_match(text) {
        return (String::new(), String::new(), "recurring".into());
    }
    let birth_year = BIRTH_YEAR_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\bborn\s+in\s+(?:19|20)\d{2}\b|(?:19|20)\d{2}\s*年\s*(?:出生|生于|生人))")
            .expect("valid birth_year_re")
    });
    if birth_year.is_match(text) {
        return (String::new(), String::new(), "standing".into());
    }
    let year_ctx = YEAR_CTX_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\b(?P<kw>in|since|from|as\s+of|during|summer|winter|spring|fall|autumn)\s+(?P<y1>19\d{2}|20\d{2})\b|(?P<zh_since>自|从)?\s*(?P<y2>19\d{2}|20\d{2})年)")
            .expect("valid year_ctx")
    });
    if let Some(c) = year_ctx.captures(text) {
        let y_str = c
            .name("y1")
            .or_else(|| c.name("y2"))
            .map_or("", |m| m.as_str());
        if let Ok(y) = y_str.parse::<i32>() {
            let kw_since = c.name("kw").is_some_and(|k| {
                let low = k.as_str().to_ascii_lowercase();
                low == "since" || low == "from" || low.starts_with("as")
            });
            if kw_since || c.name("zh_since").is_some() || ongoing.is_match(text) {
                return (format!("{y:04}-01-01"), String::new(), "duration_since".into());
            }
            return (format!("{y:04}-01-01"), format!("{y:04}-12-31"), "range".into());
        }
    }
    (String::new(), String::new(), String::new())
}

fn month_names_multilingual(m: u32) -> &'static [&'static str] {
    match m {
        1 => &["january", "jan", "1月", "一月", "januar", "gennaio", "janvier", "enero"],
        2 => &["february", "feb", "2月", "二月", "februar", "febbraio", "fevrier", "febrero"],
        3 => &["march", "mar", "3月", "三月", "marz", "marzo", "mars"],
        4 => &["april", "apr", "4月", "四月", "aprile", "avril", "abril"],
        5 => &["may", "5月", "五月", "mai", "maggio", "mayo"],
        6 => &["june", "jun", "6月", "六月", "juni", "giugno", "juin", "junio"],
        7 => &["july", "jul", "7月", "七月", "juli", "luglio", "juillet", "julio"],
        8 => &["august", "aug", "8月", "八月", "agosto", "aout"],
        9 => &["september", "sep", "sept", "9月", "九月", "settembre", "septembre", "septiembre"],
        10 => &["october", "oct", "10月", "十月", "oktober", "ottobre", "octobre", "octubre"],
        11 => &["november", "nov", "11月", "十一月", "novembre", "noviembre"],
        12 => &["december", "dec", "12月", "十二月", "dezember", "dicembre", "decembre", "diciembre"],
        _ => &[],
    }
}

pub fn synthesize_date_tokens(start_ymd: &str, end_ymd: &str) -> Vec<String> {
    let Ok(s) = NaiveDate::parse_from_str(start_ymd, "%Y-%m-%d") else {
        return Vec::new();
    };
    let e = NaiveDate::parse_from_str(end_ymd, "%Y-%m-%d").unwrap_or(s).max(s);
    let mut out = BTreeSet::<String>::new();
    let span_days = (e - s).num_days();
    out.insert(format!("{:04}", s.year()));
    if e.year() != s.year() {
        out.insert(format!("{:04}", e.year()));
    }
    if span_days == 0 {
        let y = s.year();
        let m = s.month();
        let d = s.day();
        out.insert(format!("{y:04}{m:02}"));
        out.insert(format!("{y:04}{m:02}{d:02}"));
        for &mn in month_names_multilingual(m) {
            out.insert(mn.to_owned());
            if mn.is_ascii() && mn.len() >= 3 {
                out.insert(format!("{mn}{y:04}"));
                out.insert(format!("{mn}{d}"));
                out.insert(format!("{d}{mn}"));
                out.insert(format!("{mn}{d:02}"));
            }
        }
        out.insert(format!("{y:04}年{m}月"));
        out.insert(format!("{m}月{d}日"));
        out.insert(format!("{m}月{d}号"));
    } else if span_days <= 370 {
        let mut cur_y = s.year();
        let mut cur_m = s.month();
        let mut months_seen = Vec::new();
        for _ in 0..13 {
            months_seen.push((cur_y, cur_m));
            if cur_y == e.year() && cur_m == e.month() {
                break;
            }
            if cur_m == 12 {
                cur_y += 1;
                cur_m = 1;
            } else {
                cur_m += 1;
            }
        }
        if months_seen.len() <= 4 {
            for &(y, m) in &months_seen {
                out.insert(format!("{y:04}{m:02}"));
                for &mn in month_names_multilingual(m) {
                    out.insert(mn.to_owned());
                    if mn.is_ascii() && mn.len() >= 3 {
                        out.insert(format!("{mn}{y:04}"));
                    }
                }
                out.insert(format!("{y:04}年{m}月"));
            }
        }
        if (50..=110).contains(&span_days) {
            let sm = s.month();
            let season: &[&str] = match sm {
                3..=5 => &["spring", "春天", "春季", "fruehling", "printemps", "primavera"],
                6..=8 => &["summer", "夏天", "夏季", "sommer", "ete", "estate", "verano"],
                9..=11 => &["autumn", "fall", "秋天", "秋季", "herbst", "automne", "autunno", "otono"],
                _ => &["winter", "冬天", "冬季", "hiver", "inverno", "invierno"],
            };
            for &sw in season {
                out.insert(sw.to_owned());
            }
        }
    }
    out.into_iter().collect()
}

pub fn extract_query_date_tokens(query: &str) -> Vec<String> {
    static MD_EN_RE: OnceLock<Regex> = OnceLock::new();
    static DM_EN_RE: OnceLock<Regex> = OnceLock::new();
    static ZH_MD_RE: OnceLock<Regex> = OnceLock::new();
    let folded = crate::text_norm::fold_for_search(query);
    let mut out = BTreeSet::<String>::new();
    let month_idx = |w: &str| -> Option<u32> {
        (1..=12).find(|&m| month_names_multilingual(m).contains(&w))
    };
    let md_re = MD_EN_RE.get_or_init(|| {
        Regex::new(r"\b([a-z]{3,10})\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s+(19\d{2}|20\d{2}))?\b")
            .expect("valid md_re")
    });
    for c in md_re.captures_iter(&folded) {
        if let (Some(m), Ok(d)) = (month_idx(&c[1]), c[2].parse::<u32>()) {
            if (1..=31).contains(&d) {
                let mn = month_names_multilingual(m)[0];
                out.insert(format!("{mn}{d}"));
                out.insert(format!("{d}{mn}"));
                if let Some(ym) = c.get(3) {
                    out.insert(format!("{}{:02}{:02}", ym.as_str(), m, d));
                    out.insert(format!("{mn}{}", ym.as_str()));
                }
            }
        }
    }
    let dm_re = DM_EN_RE.get_or_init(|| {
        Regex::new(r"\b(\d{1,2})(?:st|nd|rd|th)?\s+(?:of\s+)?([a-z]{3,10})(?:,?\s+(19\d{2}|20\d{2}))?\b")
            .expect("valid dm_re")
    });
    for c in dm_re.captures_iter(&folded) {
        if let (Ok(d), Some(m)) = (c[1].parse::<u32>(), month_idx(&c[2])) {
            if (1..=31).contains(&d) {
                let mn = month_names_multilingual(m)[0];
                out.insert(format!("{mn}{d}"));
                out.insert(format!("{d}{mn}"));
                if let Some(ym) = c.get(3) {
                    out.insert(format!("{}{:02}{:02}", ym.as_str(), m, d));
                    out.insert(format!("{mn}{}", ym.as_str()));
                }
            }
        }
    }
    let zh_re = ZH_MD_RE.get_or_init(|| {
        Regex::new(r"(?:(19\d{2}|20\d{2})年)?(\d{1,2})月(\d{1,2})[日号]").expect("valid zh_md_re")
    });
    for c in zh_re.captures_iter(&folded) {
        if let (Ok(m), Ok(d)) = (c[2].parse::<u32>(), c[3].parse::<u32>()) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                out.insert(format!("{m}月{d}日"));
                out.insert(format!("{m}月{d}号"));
                if let Some(ym) = c.get(1) {
                    out.insert(format!("{}{:02}{:02}", ym.as_str(), m, d));
                }
            }
        }
    }
    out.into_iter().collect()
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

    #[test]
    fn validity_phrases_support_rich_multilingual_today_and_future_expressions() {
        let today = date("2026-12-01");
        for (phrase, expected) in [
            ("今天", "2026/12/01"),
            ("今日", "2026/12/01"),
            ("今晚", "2026/12/01"),
            ("今天下午", "2026/12/01"),
            ("今晚8点前", "2026/12/01"),
            ("下午", "2026/12/01"),
            ("明天", "2026/12/02"),
            ("明早", "2026/12/02"),
            ("明天上午9点半", "2026/12/02"),
            ("后天", "2026/12/03"),
            ("后天晚上", "2026/12/03"),
            ("大后天", "2026/12/04"),
            ("这两天", "2026/12/03"),
            ("过两天", "2026/12/03"),
            ("这几天", "2026/12/08"),
            ("3天内", "2026/12/04"),
            ("三天后", "2026/12/04"),
            ("未来5天", "2026/12/06"),
            ("两周内", "2026/12/15"),
            ("未来两周", "2026/12/15"),
            ("半个月内", "2026/12/16"),
            ("半个月后", "2026/12/16"),
            ("1个月内", "2027/01/01"),
            ("三个月后", "2027/03/01"),
            ("半年内", "2027/06/01"),
            ("1年内", "2027/12/01"),
            ("本周", "2026/12/06"),
            ("周末", "2026/12/06"),
            ("这周末", "2026/12/06"),
            ("下周末", "2026/12/13"),
            ("下周日", "2026/12/13"),
            ("下礼拜天", "2026/12/13"),
            ("下周的星期三", "2026/12/09"),
            ("周五", "2026/12/04"),
            ("周五前", "2026/12/04"),
            ("周二", "2026/12/01"),
            ("周一", "2026/12/07"),
            ("15号", "2026/12/15"),
            ("1号", "2026/12/01"),
            ("31日", "2026/12/31"),
            ("月底", "2026/12/31"),
            ("本月底前", "2026/12/31"),
            ("下月底", "2027/01/31"),
            ("下个月上旬", "2027/01/10"),
            ("下月中旬", "2027/01/20"),
            ("下个月十五号", "2027/01/15"),
            ("12月25日", "2026/12/25"),
            ("1月5号", "2027/01/05"),
            ("3月", "2027/03/31"),
            ("3月上旬", "2027/03/10"),
            ("本季度", "2026/12/31"),
            ("下个季度", "2027/03/31"),
            ("明年第一季度", "2027/03/31"),
            ("年底", "2026/12/31"),
            ("今年底", "2026/12/31"),
            ("明年", "2027/12/31"),
            ("明年上半年", "2027/06/30"),
            ("明年底", "2027/12/31"),
            ("后年3月", "2028/03/31"),
            ("二〇二七年二月二十八日", "2027/02/28"),
            ("截止到下周五为止", "2026/12/11"),
            ("从今天到周五", "2026/12/04"),
            ("12月20日到25日", "2026/12/25"),
            ("12月28号至1月3号", "2027/01/03"),
            ("12月20日-25日", "2026/12/25"),
            ("2026/12/05-2026/12/18", "2026/12/18"),
            ("today", "2026/12/01"),
            ("tonight", "2026/12/01"),
            ("EOD", "2026/12/01"),
            ("tomorrow", "2026/12/02"),
            ("tomorrow at 9am", "2026/12/02"),
            ("day after tomorrow", "2026/12/03"),
            ("this week", "2026/12/06"),
            ("this weekend", "2026/12/06"),
            ("next week", "2026/12/13"),
            ("week after next", "2026/12/20"),
            ("this Friday", "2026/12/04"),
            ("next Friday", "2026/12/11"),
            ("Friday of next week", "2026/12/11"),
            ("Friday", "2026/12/04"),
            ("this month", "2026/12/31"),
            ("end of month", "2026/12/31"),
            ("next month", "2027/01/31"),
            ("next quarter", "2027/03/31"),
            ("this year", "2026/12/31"),
            ("next year", "2027/12/31"),
            ("in 3 days", "2026/12/04"),
            ("within two weeks", "2026/12/15"),
            ("for the next 2 months", "2027/02/01"),
            ("until Dec 25", "2026/12/25"),
            ("25th of December 2026", "2026/12/25"),
            ("March", "2027/03/31"),
            ("from Monday to Friday", "2026/12/11"),
            ("heute", "2026/12/01"),
            ("heute Morgen", "2026/12/01"),
            ("heute Abend", "2026/12/01"),
            ("morgen", "2026/12/02"),
            ("morgen früh", "2026/12/02"),
            ("morgen um 10 Uhr", "2026/12/02"),
            ("übermorgen", "2026/12/03"),
            ("diese Woche", "2026/12/06"),
            ("dieses Wochenende", "2026/12/06"),
            ("nächste Woche", "2026/12/13"),
            ("übernächste Woche", "2026/12/20"),
            ("nächsten Freitag", "2026/12/11"),
            ("Freitag nächster Woche", "2026/12/11"),
            ("Freitag", "2026/12/04"),
            ("diesen Monat", "2026/12/31"),
            ("bis Ende des Monats", "2026/12/31"),
            ("nächsten Monat", "2027/01/31"),
            ("dieses Jahr", "2026/12/31"),
            ("nächstes Jahr", "2027/12/31"),
            ("in 3 Tagen", "2026/12/04"),
            ("in zwei Wochen", "2026/12/15"),
            ("bis zum 25.12.", "2026/12/25"),
            ("25. Dezember", "2026/12/25"),
            ("3. Januar 2027", "2027/01/03"),
            ("von heute bis Freitag", "2026/12/04"),
            ("oggi", "2026/12/01"),
            ("stamattina", "2026/12/01"),
            ("stasera", "2026/12/01"),
            ("domani", "2026/12/02"),
            ("domani alle 10", "2026/12/02"),
            ("dopodomani", "2026/12/03"),
            ("questa settimana", "2026/12/06"),
            ("questo fine settimana", "2026/12/06"),
            ("la prossima settimana", "2026/12/13"),
            ("venerdì prossimo", "2026/12/11"),
            ("venerdi", "2026/12/04"),
            ("fine mese", "2026/12/31"),
            ("il prossimo mese", "2027/01/31"),
            ("l'anno prossimo", "2027/12/31"),
            ("tra 3 giorni", "2026/12/04"),
            ("fra due settimane", "2026/12/15"),
            ("entro il 25 dicembre", "2026/12/25"),
            ("3 gennaio 2027", "2027/01/03"),
            ("aujourd'hui", "2026/12/01"),
            ("ce soir", "2026/12/01"),
            ("demain", "2026/12/02"),
            ("demain matin", "2026/12/02"),
            ("après-demain", "2026/12/03"),
            ("apres-demain", "2026/12/03"),
            ("cette semaine", "2026/12/06"),
            ("ce week-end", "2026/12/06"),
            ("la semaine prochaine", "2026/12/13"),
            ("vendredi prochain", "2026/12/11"),
            ("fin du mois", "2026/12/31"),
            ("le mois prochain", "2027/01/31"),
            ("l'an prochain", "2027/12/31"),
            ("dans 3 jours", "2026/12/04"),
            ("d'ici deux semaines", "2026/12/15"),
            ("jusqu'au 25 décembre", "2026/12/25"),
            ("3 janvier 2027", "2027/01/03"),
            ("hoy", "2026/12/01"),
            ("esta mañana", "2026/12/01"),
            ("esta noche", "2026/12/01"),
            ("mañana", "2026/12/02"),
            ("manana", "2026/12/02"),
            ("pasado mañana", "2026/12/03"),
            ("esta semana", "2026/12/06"),
            ("este fin de semana", "2026/12/06"),
            ("la semana que viene", "2026/12/13"),
            ("la próxima semana", "2026/12/13"),
            ("viernes próximo", "2026/12/11"),
            ("a finales de mes", "2026/12/31"),
            ("el próximo mes", "2027/01/31"),
            ("el año que viene", "2027/12/31"),
            ("dentro de 3 días", "2026/12/04"),
            ("en dos semanas", "2026/12/15"),
            ("hasta el 25 de diciembre", "2026/12/25"),
            ("3 de enero de 2027", "2027/01/03"),
        ] {
            assert_eq!(
                resolve_validity_date_at(phrase, today).unwrap_or_else(|e| {
                    panic!("expected phrase `{phrase}` to resolve to `{expected}`, got {e:?}")
                }),
                expected,
                "phrase `{phrase}`"
            );
        }

        assert_eq!(
            resolve_validity_date_at_for_lang("05/12/2026", today, Some(Lang::Fr)).unwrap(),
            "2026/12/05"
        );
        assert_eq!(
            resolve_validity_date_at_for_lang("12/05/2026", today, Some(Lang::En)).unwrap(),
            "2026/12/05"
        );

        for rejected in [
            "昨天",
            "前天",
            "上周",
            "上个月",
            "去年",
            "3天前",
            "两天之前",
            "yesterday",
            "last week",
            "3 days ago",
            "gestern",
            "letzte Woche",
            "vor 3 Tagen",
            "ieri",
            "l'altro ieri",
            "3 giorni fa",
            "la settimana scorsa",
            "hier",
            "avant-hier",
            "il y a 3 jours",
            "la semaine dernière",
            "ayer",
            "anteayer",
            "hace 3 días",
            "la semana pasada",
            "某个时候",
            "以后再说",
            "某个不合法的日期词",
        ] {
            assert!(
                resolve_validity_date_at(rejected, today).is_err(),
                "phrase `{rejected}` should be rejected"
            );
        }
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
            ("ieri", "2024-02-29", "2024-02-29"),
            ("l'altro ieri", "2024-02-28", "2024-02-28"),
            ("la settimana scorsa", "2024-02-19", "2024-02-25"),
            ("il mese scorso", "2024-02-01", "2024-02-29"),
            ("hier", "2024-02-29", "2024-02-29"),
            ("avant-hier", "2024-02-28", "2024-02-28"),
            ("la semaine dernière", "2024-02-19", "2024-02-25"),
            ("le mois dernier", "2024-02-01", "2024-02-29"),
            ("ayer", "2024-02-29", "2024-02-29"),
            ("anteayer", "2024-02-28", "2024-02-28"),
            ("la semana pasada", "2024-02-19", "2024-02-25"),
            ("el mes pasado", "2024-02-01", "2024-02-29"),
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
        for query in [
            "会议",
            "今天会议",
            "today meeting",
            "heute Termin",
            "oggi riunione",
            "aujourd'hui réunion",
            "hoy reunión",
        ] {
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
            ("3 giorni fa", "2026-11-30", "2026-11-30"),
            ("due settimane fa", "2026-11-16", "2026-11-22"),
            ("stamattina", "2026-12-03", "2026-12-03"),
            ("ieri sera", "2026-12-02", "2026-12-02"),
            ("il y a 3 jours", "2026-11-30", "2026-11-30"),
            ("il y a deux semaines", "2026-11-16", "2026-11-22"),
            ("ce matin", "2026-12-03", "2026-12-03"),
            ("hier soir", "2026-12-02", "2026-12-02"),
            ("hace 3 días", "2026-11-30", "2026-11-30"),
            ("hace dos semanas", "2026-11-16", "2026-11-22"),
            ("esta mañana", "2026-12-03", "2026-12-03"),
            ("ayer por la tarde", "2026-12-02", "2026-12-02"),
        ] {
            check("2026-12-03", phrase, start, end);
        }
        let calendar = Calendar::new().unwrap();
        let today = date("2026-12-03");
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
                .resolve(
                    "What happened yesterday afternoon?",
                    &["yesterday".into()],
                    today
                )
                .unwrap(),
            vec![day(date("2026-12-02"))]
        );
        assert_eq!(
            calendar
                .resolve("Qu'a-t-on dit hier soir ?", &["hier".into()], today)
                .unwrap(),
            vec![day(date("2026-12-02"))]
        );
        assert_eq!(
            calendar
                .resolve("¿Qué dijimos ayer por la tarde?", &["ayer".into()], today)
                .unwrap(),
            vec![day(date("2026-12-02"))]
        );
        assert_eq!(
            calendar
                .resolve("Cosa abbiamo detto stamattina?", &["oggi".into()], today)
                .unwrap(),
            vec![day(date("2026-12-03"))]
        );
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

        let ex_fr = calendar.extract_fallback_dates_for_lang(
            "Qu'a-t-on discuté hier soir sur le filtre à eau ?",
            today,
            Some(Lang::Fr),
        );
        assert_eq!(ex_fr.windows, vec![day(date("2026-12-02"))]);
        assert!(ex_fr.stripped_query.contains("filtre"));
        assert!(!ex_fr.stripped_query.to_lowercase().contains("hier"));
    }

    #[test]
    fn single_day_subday_periods_and_clock_times_historical_and_guards() {
        let calendar = Calendar::new().unwrap();
        let today = date("2026-12-17");

        for (query, expected_term, start, end, expected_stripped_sub) in [
            ("今天下午聊的装修方案", "今天下午", "2026-12-17", "2026-12-17", "装修方案"),
            ("今天上午九点说的报价", "今天上午九点", "2026-12-17", "2026-12-17", "报价"),
            ("今天凌晨两点停电记录", "今天凌晨两点", "2026-12-17", "2026-12-17", "停电记录"),
            ("今天傍晚六点一刻聊了啥", "今天傍晚六点一刻", "2026-12-17", "2026-12-17", "聊了啥"),
            ("今天14：30的会议纪要", "今天14：30", "2026-12-17", "2026-12-17", "会议纪要"),
            ("上周三上午说的快递单号", "上周三上午", "2026-12-09", "2026-12-09", "快递单号"),
            ("上周三上午九点半讨论的合同", "上周三上午九点半", "2026-12-09", "2026-12-09", "合同"),
            ("上周三凌晨三点报警原因", "上周三凌晨三点", "2026-12-09", "2026-12-09", "报警原因"),
            ("上周三的上午九点开会内容", "上周三的上午九点", "2026-12-09", "2026-12-09", "开会内容"),
            ("上周五傍晚六点钟聊的餐厅", "上周五傍晚六点钟", "2026-12-11", "2026-12-11", "餐厅"),
            ("上周五八点三刻说的行程", "上周五八点三刻", "2026-12-11", "2026-12-11", "行程"),
            ("上周五八点左右提到的机票", "上周五八点左右", "2026-12-11", "2026-12-11", "机票"),
            ("上月五号上午聊的宽带套餐", "上月五号上午", "2026-11-05", "2026-11-05", "宽带套餐"),
            ("上月5号凌晨两点零五分日志", "上月5号凌晨两点零五分", "2026-11-05", "2026-11-05", "日志"),
            ("上月3号下午14时30分账单", "上月3号下午14时30分", "2026-11-03", "2026-11-03", "账单"),
            ("11月5号上午9点到11点半会议", "11月5号上午9点到11点半", "2026-11-05", "2026-11-05", "会议"),
            ("2026-11-05 14:30 的巡检记录", "2026-11-05 14:30", "2026-11-05", "2026-11-05", "巡检记录"),
            ("2026-11-05T14:30巡检记录", "2026-11-05T14:30", "2026-11-05", "2026-11-05", "巡检记录"),
            ("昨天上午到下午的通话", "昨天上午到下午", "2026-12-16", "2026-12-16", "通话"),
            ("上周三上午和下午的安排", "上周三上午和下午", "2026-12-09", "2026-12-09", "安排"),
            ("昨天早上8点和下午3点测的血压", "昨天早上8点和下午3点", "2026-12-16", "2026-12-16", "血压"),
            ("今早七点半说的药名", "今早七点半", "2026-12-17", "2026-12-17", "药名"),
            ("昨晚九点多聊的电影", "昨晚九点多", "2026-12-16", "2026-12-16", "电影"),
            ("昨早八点说的快递", "昨早八点", "2026-12-16", "2026-12-16", "快递"),
            ("三天前下午两点聊的预算", "三天前下午两点", "2026-12-14", "2026-12-14", "预算"),
            ("昨天上午到今天下午的记录", "昨天上午到今天下午", "2026-12-16", "2026-12-17", "记录"),
            ("11月5号上午到8号下午的账单", "11月5号上午到8号下午", "2026-11-05", "2026-11-08", "账单"),
        ] {
            let ex = calendar.extract_fallback_dates_for_lang(query, today, Some(Lang::ZhHans));
            assert_eq!(
                ex.windows,
                vec![DateWindow {
                    start: date(start),
                    end: date(end),
                }],
                "fallback window mismatch for `{query}` (terms={:?})",
                ex.date_terms
            );
            assert_eq!(
                ex.date_terms,
                vec![expected_term.to_string()],
                "fallback date_terms mismatch for `{query}`"
            );
            assert!(
                ex.stripped_query.contains(expected_stripped_sub),
                "stripped_query `{}` missing `{expected_stripped_sub}` for `{query}`",
                ex.stripped_query
            );
            assert_eq!(
                calendar
                    .resolve_for_lang(query, &[expected_term.into()], today, Some(Lang::ZhHans))
                    .unwrap(),
                vec![DateWindow {
                    start: date(start),
                    end: date(end),
                }],
                "resolve_for_lang full term failed for `{query}`"
            );
        }

        let multi_disjoint = calendar.extract_fallback_dates_for_lang(
            "上周三上午和上周五下午的会议记录",
            today,
            Some(Lang::ZhHans),
        );
        assert_eq!(
            multi_disjoint.windows,
            vec![day(date("2026-12-09")), day(date("2026-12-11"))]
        );

        let q = "上周三上午九点半讨论的装修方案";
        for term in ["上周三上午九点半", "上周三上午9点半", "上周三上午", "上周三"] {
            assert_eq!(
                calendar
                    .resolve_for_lang(q, &[term.into()], today, Some(Lang::ZhHans))
                    .unwrap(),
                vec![day(date("2026-12-09"))],
                "granularity term `{term}` should resolve"
            );
        }
        assert!(
            calendar
                .resolve_for_lang(q, &["上周".into()], today, Some(Lang::ZhHans))
                .is_err(),
            "must not widen specific weekday to whole week"
        );
        assert_eq!(
            calendar
                .resolve_for_lang(
                    "上周三的上午九点半讨论的方案",
                    &["上周三上午".into()],
                    today,
                    Some(Lang::ZhHans),
                )
                .unwrap(),
            vec![day(date("2026-12-09"))]
        );

        let g1 = calendar.extract_fallback_dates_for_lang("今天上午一点都不冷", today, Some(Lang::ZhHans));
        assert_eq!(g1.date_terms, vec!["今天上午".to_string()]);
        assert!(g1.stripped_query.contains("一点都不冷"), "got `{}`", g1.stripped_query);

        let g2 = calendar.extract_fallback_dates_for_lang("上周三一点儿没下雨", today, Some(Lang::ZhHans));
        assert_eq!(g2.date_terms, vec!["上周三".to_string()]);
        assert!(g2.stripped_query.contains("一点儿没下雨"), "got `{}`", g2.stripped_query);

        let g3 = calendar.extract_fallback_dates_for_lang("昨天下午2点500块怎么花的", today, Some(Lang::ZhHans));
        assert_eq!(g3.date_terms, vec!["昨天下午2点".to_string()]);
        assert!(g3.stripped_query.contains("500块"), "got `{}`", g3.stripped_query);

        let g4 = calendar.extract_fallback_dates_for_lang("昨天下午2点50块停车费", today, Some(Lang::ZhHans));
        assert_eq!(g4.date_terms, vec!["昨天下午2点".to_string()]);
        assert!(g4.stripped_query.contains("50块"), "got `{}`", g4.stripped_query);

        let g5 = calendar.extract_fallback_dates_for_lang("上周三下午茶在哪喝的", today, Some(Lang::ZhHans));
        assert_eq!(g5.windows, vec![day(date("2026-12-09"))]);
        assert!(g5.stripped_query.contains("下午茶"), "got `{}`", g5.stripped_query);

        let g6 = calendar.extract_fallback_dates_for_lang("昨天喝的下午茶多少钱", today, Some(Lang::ZhHans));
        assert_eq!(g6.windows, vec![day(date("2026-12-16"))]);
        assert!(g6.stripped_query.contains("下午茶"), "got `{}`", g6.stripped_query);

        let g7 = calendar.extract_fallback_dates_for_lang("上周三三点建议是什么", today, Some(Lang::ZhHans));
        assert_eq!(g7.date_terms, vec!["上周三".to_string()]);
        assert!(g7.stripped_query.contains("三点建议"), "got `{}`", g7.stripped_query);

        let g8 = calendar.extract_fallback_dates_for_lang("昨天上午几点停电的", today, Some(Lang::ZhHans));
        assert_eq!(g8.date_terms, vec!["昨天上午".to_string()]);
        assert!(g8.stripped_query.contains("几点停电的"), "got `{}`", g8.stripped_query);

        for (lang, query, full_term, day_term, expected) in [
            (
                Lang::En,
                "What did we discuss last Wednesday morning at 9am?",
                "last Wednesday morning at 9am",
                "last Wednesday",
                "2026-12-16",
            ),
            (
                Lang::En,
                "What did we discuss last week Wednesday morning at 9am?",
                "last week Wednesday morning at 9am",
                "last week Wednesday",
                "2026-12-09",
            ),
            (
                Lang::En,
                "Notes from last Friday afternoon at 5pm",
                "last Friday afternoon at 5pm",
                "last Friday",
                "2026-12-11",
            ),
            (
                Lang::En,
                "Notes from yesterday 9am to 11am",
                "yesterday 9am to 11am",
                "yesterday",
                "2026-12-16",
            ),
            (
                Lang::De,
                "Was haben wir letzten Mittwoch Morgen um 8 Uhr besprochen?",
                "letzten Mittwoch Morgen um 8 Uhr",
                "letzten Mittwoch",
                "2026-12-16",
            ),
            (
                Lang::It,
                "Cosa abbiamo deciso mercoledì scorso mattina alle 9?",
                "mercoledì scorso mattina alle 9",
                "mercoledì scorso",
                "2026-12-16",
            ),
            (
                Lang::Fr,
                "Qu'a-t-on dit mercredi dernier matin à 9h30 ?",
                "mercredi dernier matin à 9h30",
                "mercredi dernier",
                "2026-12-16",
            ),
            (
                Lang::Es,
                "¿Qué dijimos el miércoles pasado por la mañana a las 9?",
                "el miércoles pasado por la mañana a las 9",
                "el miércoles pasado",
                "2026-12-16",
            ),
        ] {
            let ex = calendar.extract_fallback_dates_for_lang(query, today, Some(lang));
            assert_eq!(ex.windows, vec![day(date(expected))], "{lang:?} `{query}`");
            assert_eq!(
                calendar
                    .resolve_for_lang(query, &[full_term.into()], today, Some(lang))
                    .unwrap(),
                vec![day(date(expected))],
                "{lang:?} full_term `{full_term}`"
            );
            assert_eq!(
                calendar
                    .resolve_for_lang(query, &[day_term.into()], today, Some(lang))
                    .unwrap(),
                vec![day(date(expected))],
                "{lang:?} day_term `{day_term}`"
            );
        }
    }

    #[test]
    fn single_day_subday_periods_and_clock_times_future_validity() {
        let today = date("2026-12-17");
        for (phrase, lang, expected) in [
            ("今天下午", Some(Lang::ZhHans), "2026/12/17"),
            ("今天上午九点", Some(Lang::ZhHans), "2026/12/17"),
            ("今天凌晨两点", Some(Lang::ZhHans), "2026/12/17"),
            ("今天傍晚六点", Some(Lang::ZhHans), "2026/12/17"),
            ("今天下午3点半", Some(Lang::ZhHans), "2026/12/17"),
            ("今天14：30", Some(Lang::ZhHans), "2026/12/17"),
            ("今早八点", Some(Lang::ZhHans), "2026/12/17"),
            ("今晚九点一刻", Some(Lang::ZhHans), "2026/12/17"),
            ("下午2点到4点", Some(Lang::ZhHans), "2026/12/17"),
            ("15:00前", Some(Lang::ZhHans), "2026/12/17"),
            ("明天早上八点", Some(Lang::ZhHans), "2026/12/18"),
            ("明天早上八点钟", Some(Lang::ZhHans), "2026/12/18"),
            ("明天早上八点半左右", Some(Lang::ZhHans), "2026/12/18"),
            ("明天上午九点一刻", Some(Lang::ZhHans), "2026/12/18"),
            ("明天中午十二点", Some(Lang::ZhHans), "2026/12/18"),
            ("明天下午两点三刻", Some(Lang::ZhHans), "2026/12/18"),
            ("明天傍晚六点前", Some(Lang::ZhHans), "2026/12/18"),
            ("明天凌晨两点", Some(Lang::ZhHans), "2026/12/18"),
            ("明天14时30分", Some(Lang::ZhHans), "2026/12/18"),
            ("明天下午2点到4点", Some(Lang::ZhHans), "2026/12/18"),
            ("明天上午到下午", Some(Lang::ZhHans), "2026/12/18"),
            ("明早八点", Some(Lang::ZhHans), "2026/12/18"),
            ("明晚九点前后", Some(Lang::ZhHans), "2026/12/18"),
            ("后天凌晨两点半", Some(Lang::ZhHans), "2026/12/19"),
            ("大后天傍晚五点", Some(Lang::ZhHans), "2026/12/20"),
            ("下周四下午五点", Some(Lang::ZhHans), "2026/12/24"),
            ("下周四五点", Some(Lang::ZhHans), "2026/12/24"),
            ("下周四5点", Some(Lang::ZhHans), "2026/12/24"),
            ("下周二十点", Some(Lang::ZhHans), "2026/12/22"),
            ("下周四下午五点半左右", Some(Lang::ZhHans), "2026/12/24"),
            ("下周四的下午五点", Some(Lang::ZhHans), "2026/12/24"),
            ("下周四上午9点到11点", Some(Lang::ZhHans), "2026/12/24"),
            ("下个星期四晚上八点", Some(Lang::ZhHans), "2026/12/24"),
            ("下下周二中午十二点", Some(Lang::ZhHans), "2026/12/29"),
            ("本周五傍晚六点", Some(Lang::ZhHans), "2026/12/18"),
            ("周五下午三点", Some(Lang::ZhHans), "2026/12/18"),
            ("下月五号上午", Some(Lang::ZhHans), "2027/01/05"),
            ("下月五号上午九点", Some(Lang::ZhHans), "2027/01/05"),
            ("下个月5号凌晨三点", Some(Lang::ZhHans), "2027/01/05"),
            ("下月5号的下午3点半", Some(Lang::ZhHans), "2027/01/05"),
            ("下月五号上午9点至11点", Some(Lang::ZhHans), "2027/01/05"),
            ("下月五号傍晚六点前", Some(Lang::ZhHans), "2027/01/05"),
            ("12月25号晚上八点", Some(Lang::ZhHans), "2026/12/25"),
            ("2027年1月5号早上八点半", Some(Lang::ZhHans), "2027/01/05"),
            ("三天后上午九点", Some(Lang::ZhHans), "2026/12/20"),
            ("明天下午2点到后天上午10点", Some(Lang::ZhHans), "2026/12/19"),
            ("tomorrow morning at 8am", Some(Lang::En), "2026/12/18"),
            ("next Thursday at 5pm", Some(Lang::En), "2026/12/24"),
            ("next month on the 5th morning", Some(Lang::En), "2027/01/05"),
            ("next Thursday at 5 in the afternoon", Some(Lang::En), "2026/12/24"),
            ("tomorrow 9am to 11am", Some(Lang::En), "2026/12/18"),
            ("morgen früh um 8 Uhr", Some(Lang::De), "2026/12/18"),
            ("nächsten Donnerstag um 17 Uhr", Some(Lang::De), "2026/12/24"),
            ("nächsten Monat am 5. vormittags", Some(Lang::De), "2027/01/05"),
            ("domani mattina alle 8", Some(Lang::It), "2026/12/18"),
            ("giovedì prossimo alle 17", Some(Lang::It), "2026/12/24"),
            ("il 5 del prossimo mese mattina", Some(Lang::It), "2027/01/05"),
            ("demain matin à 8h", Some(Lang::Fr), "2026/12/18"),
            ("jeudi prochain à 17h30", Some(Lang::Fr), "2026/12/24"),
            ("le 5 du mois prochain matin", Some(Lang::Fr), "2027/01/05"),
            ("mañana por la mañana a las 8", Some(Lang::Es), "2026/12/18"),
            ("el próximo jueves a las 5 de la tarde", Some(Lang::Es), "2026/12/24"),
            ("el día 5 del próximo mes por la mañana", Some(Lang::Es), "2027/01/05"),
        ] {
            assert_eq!(
                resolve_validity_date_at_for_lang(phrase, today, lang).unwrap_or_else(|e| {
                    panic!("failed to resolve validity `{phrase}`: {e:?}")
                }),
                expected,
                "validity mismatch for `{phrase}`"
            );
        }

        for rejected in [
            "昨天下午",
            "昨天早上八点",
            "上周三上午",
            "上月五号上午",
            "3天前上午8点",
            "yesterday morning",
            "last Wednesday at 9am",
            "3 days ago morning",
            "gestern um 8 Uhr",
            "hier matin à 9h",
            "ayer a las 8",
        ] {
            assert!(
                resolve_validity_date_at(rejected, today).is_err(),
                "past subday phrase `{rejected}` must be rejected"
            );
        }

    }

    #[test]
    fn validity_phrases_preserve_this_morning_and_german_tod_phrases() {
        let today = date("2026-12-03");
        for (phrase, expected) in [
            ("this morning", "2026/12/03"),
            ("this afternoon", "2026/12/03"),
            ("this evening", "2026/12/03"),
            ("this night", "2026/12/03"),
            ("tomorrow morning", "2026/12/04"),
            ("tomorrow evening", "2026/12/04"),
            ("heute Morgen", "2026/12/03"),
            ("heute Abend", "2026/12/03"),
            ("morgen früh", "2026/12/04"),
            ("morgen Abend", "2026/12/04"),
        ] {
            assert_eq!(
                resolve_validity_date_at(phrase, today).unwrap(),
                expected,
                "failed to resolve `{phrase}`"
            );
        }
    }
}
