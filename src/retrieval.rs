use crate::{
    contract::{
        MemoryEntry, Role, Turn, RECALL_TRIGGER_BYTES, RECALL_TRIGGER_ITEMS,
        RECALL_TRIGGER_TEXT_BYTES,
    },
    lang::Lang,
    memory,
};
use std::collections::{BTreeMap, BTreeSet};

const K1: f64 = 1.2;
pub(crate) const B_TEXT: f64 = 0.75;
pub(crate) const B_TRIGGERS: f64 = 0.25;
pub(crate) const TEXT_FIELD_WEIGHT: f64 = 0.75;
pub(crate) const TRIGGER_FIELD_WEIGHT: f64 = 0.45;
pub(crate) const KEY_FIELD_WEIGHT: f64 = 0.60;
pub(crate) const DATE_FIELD_WEIGHT: f64 = 0.40;
const B_KEY: f64 = 0.25;
const B_DATE: f64 = 0.15;
const FALLBACK_SCORE_BOOST: f64 = 0.12;
const FALLBACK_RELATIVE_CUTOFF: f64 = 0.45;
const FALLBACK_CONTEXT_RELATIVE_CUTOFF: f64 = 0.55;
const NORM_CUR_FLOOR: f64 = 0.18;
const NORM_CTX_FLOOR: f64 = 0.22;
const SINGLE_BIGRAM_WEAK_NORM_CEILING: f64 = 0.60;
const SINGLE_BIGRAM_CTX_RATIO: f64 = 1.8;
const CTX_W_USER: f64 = 1.0;
const CTX_B_USER: f64 = 0.75;
const CTX_W_ASST: f64 = 0.85;
const CTX_B_ASST: f64 = 0.75;
const CTX_W_TOOL: f64 = 0.50;
const CTX_B_TOOL: f64 = 0.25;
const CTX_INTERSECT_BOOST: f64 = 0.85;
const CTX_PRIMARY_BOOST: f64 = 0.35;
const CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS: usize = 6;
const CTX_PRONOUN_ZERO_INTERSECT_MIN_CTX_NORM: f64 = 0.50;

#[derive(Debug, Clone, Default)]
struct Bm25fDocDetail {
    raw_score: f64,
    norm_score: f64,
    matched_terms: usize,
    matched_non_cjk_bigram: bool,
    matched_primary_field: bool,
    matched_text_or_key: bool,
    matched_term_set: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct QueryDateContext {
    pub today: chrono::NaiveDate,
    pub windows: Vec<crate::dates::DateWindow>,
    pub stripped_query: String,
}

#[derive(Debug, Clone, Default)]
pub struct QueryRetrievalMode {
    pub is_enumeration: bool,
    pub is_disjunctive_comparison: bool,
    pub disjunctive_subqueries: Option<(String, String)>,
}

impl QueryRetrievalMode {
    pub fn as_str(&self) -> &'static str {
        if self.is_enumeration && self.is_disjunctive_comparison {
            "enum_comparison"
        } else if self.is_enumeration {
            "enumeration"
        } else if self.is_disjunctive_comparison {
            "comparison"
        } else {
            "standard"
        }
    }
}

fn is_valid_two_event_comparison_pair(a: &str, b: &str, lang: Option<Lang>) -> bool {
    let is_routine = |s: &str| {
        let low = crate::text_norm::fold_for_search(s);
        matches!(
            low.trim(),
            "bed"
                | "bedtime"
                | "sleep"
                | "work"
                | "lunch"
                | "dinner"
                | "breakfast"
                | "noon"
                | "midnight"
                | "school"
                | "class"
                | "睡觉"
                | "睡前"
                | "下班"
                | "上班"
                | "午饭"
                | "晚饭"
                | "早饭"
                | "中午"
        )
    };
    if is_routine(a) || is_routine(b) {
        return false;
    }
    let ta: BTreeSet<String> = tokens_for_lang(a, lang).into_iter().collect();
    let tb: BTreeSet<String> = tokens_for_lang(b, lang).into_iter().collect();
    ta.len() >= 2 && tb.len() >= 2
}

pub(crate) fn warmup_static_regexes() {
    let _ = classify_query_mode("which first a or b", Some(Lang::En));
    let _ = hard_safety_restriction_regex();
    let _ = standing_pref_tier2_regex();
    let _ = preference_domain_mask("food");
    let _ = crate::dates::extract_event_time_metadata("2026-01-01");
    let _ = crate::private_policy::rules();
}

pub fn classify_query_mode(query: &str, lang: Option<Lang>) -> QueryRetrievalMode {
    use regex::Regex;
    use std::sync::OnceLock;
    static ENUM_RE: OnceLock<Regex> = OnceLock::new();
    static COMP_RE: OnceLock<Regex> = OnceLock::new();
    static BETWEEN_EN_RE: OnceLock<Regex> = OnceLock::new();
    static BETWEEN_ZH_RE: OnceLock<Regex> = OnceLock::new();
    static ZH_PAIR_COMP_RE: OnceLock<Regex> = OnceLock::new();
    static ZH_HAISHI_RE: OnceLock<Regex> = OnceLock::new();
    static VS_SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    static OR_SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    static BEFORE_AFTER_EN_RE: OnceLock<Regex> = OnceLock::new();
    static BEFORE_AFTER_ZH_RE: OnceLock<Regex> = OnceLock::new();

    let enum_re = ENUM_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:",
            r"\b(?:how\s+many|how\s+often|list\s+all|all\s+the)\b",
            r"|\bwhat\s+(?:are\s+some|kinds?\s+of|types?\s+of|ways)\b",
            r"|\bwhat\s+(?:[a-z]{2,15}\s+)?[a-z]{3,}s\s+(?:has|have|did|does|do)\b",
            r"|(?:多少次|几次|有几|几个|哪些|有哪些|一共|总共|分别|列举|列出|都有什么|都去了|都做了|都买了|都看了)",
            r"|\b(?:wie\s+viele|wie\s+oft|alle\s+\w+\s+(?:aufzählen|nennen))\b",
            r"|\b(?:quanti|quante|quante\s+volte|elenca|tutti\s+i|tutte\s+le)\b",
            r"|\b(?:combien\s+de|combien\s+de\s+fois|tous\s+les|toutes\s+les)\b",
            r"|\b(?:cuántos|cuántas|cuantos|cuantas|cuántas\s+veces|cuantas\s+veces|todos\s+los|todas\s+las)\b",
            r")"
        ))
        .expect("valid enum_re")
    });
    let comp_re = COMP_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:",
            r"\b(?:which|what)\b.{0,80}\b(?:first|earlier|before|after|last|longer|shorter|older|newer|more\s+recent)\b.{0,120}\bor\b",
            r"|\bbetween\s+.{1,80}\s+and\b",
            r"|\b(?:which|would|does|did|do)\b.{0,60}\b(?:prefer|rather|more\s+interested|better|switch(?:ed)?\s+to|choose|chose|closer\s+to)\b.{0,80}\bor\b",
            r"|\b(?:compare|comparison|versus|vs\.?)(?:\b|\s)",
            r"|(?:哪一个先|哪个先|谁先|先.{1,30}还是|.{1,30}还是先|.{1,30}更早还是|哪一个更|哪个更|和.{1,30}之间|与.{1,30}之间|跟.{1,30}之间|(?:哪一个|哪个|谁|更喜欢|偏好).{0,20}还是|相比|对比)",
            r"|\b(?:welch\w+\s+.{0,40}(?:zuerst|lieber)|zwischen\s+.{1,40}\s+und\b|vergleich\w*)",
            r"|\b(?:qual\w*\s+.{0,40}prima|tra\s+.{1,40}\s+e\b|fra\s+.{1,40}\s+e\b|confront\w*)",
            r"|\b(?:(?:lequel|laquelle|lesquels).{0,40}(?:premier|préfèr)|entre\s+.{1,40}\s+et\b|comparer\b)",
            r"|\b(?:(?:cuál|cual).{0,40}primero|entre\s+.{1,40}\s+y\b|comparar\b)",
            r")"
        ))
        .expect("valid comp_re")
    });
    let between_en = BETWEEN_EN_RE.get_or_init(|| {
        Regex::new(r"(?i)^(.*?)\bbetween\s+(.{2,70}?)\s+and\s+(.{2,70}?)[?.!\s]*$")
            .expect("valid between_en")
    });
    let between_zh = BETWEEN_ZH_RE.get_or_init(|| {
        Regex::new(r"^(.*?)(?:和|与|跟)\s*([^，。？！?]{1,30})之间(.*)$").expect("valid between_zh")
    });
    let zh_pair_comp = ZH_PAIR_COMP_RE.get_or_init(|| {
        Regex::new(
            r"^(?:请问|帮我看看|你还记得|记不记得|在)?\s*([^，,。？！?]{1,36}?)(?:和|与|跟)\s*([^，,。？！?]{1,36}?)(?:当中|里面|里)?[，,\s]*(?:哪一个|哪个|谁)(.*?)[？?!。.\s]*$",
        )
        .expect("valid zh_pair_comp")
    });
    let zh_haishi = ZH_HAISHI_RE.get_or_init(|| {
        Regex::new(
            r"^(?:请问|帮我看看|你还记得|记不记得)?\s*(?:我|我们|用户)?(?:之前|以前|平时|到底|究竟)?(?:是)?(.{2,44}?)还是(.{2,44}?)(?:的)?(?:呢|吗|呀|啊)?[？?!。.\s]*$",
        )
        .expect("valid zh_haishi")
    });
    let vs_split = VS_SPLIT_RE.get_or_init(|| {
        Regex::new(r"(?i)^(.{2,90}?)\s+(?:vs\.?|versus)\s+(.{2,100}?)[?.!？。！\s]*$")
            .expect("valid vs_split")
    });
    let or_split = OR_SPLIT_RE.get_or_init(|| {
        Regex::new(r"(?i)^(.{4,140}?)(?:,\s*|\s+)(?:or|oder|ou|o)\s+(.{2,100}?)[?.!\s]*$")
            .expect("valid or_split")
    });
    let before_after_en = BEFORE_AFTER_EN_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:did|was|were|has|had)\s+(.{4,80}?)\s+(?:happen\s+|occur\s+|take\s+place\s+)?(?:before|after|earlier\s+than|later\s+than)\s+(.{4,80}?)[?.!\s]*$",
        )
        .expect("valid before_after_en")
    });
    let before_after_zh = BEFORE_AFTER_ZH_RE.get_or_init(|| {
        Regex::new(
            r"^(?:是|有没有)?(.{2,40}?)(?:比|在)(.{2,40}?)(?:更早|更晚|之前|之后)(?:吗|呢|发生)?[？?!。.\s]*$",
        )
        .expect("valid before_after_zh")
    });

    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let trimmed = query.trim();
    let is_enumeration = enum_re.is_match(trimmed);
    let mut is_disjunctive_comparison = comp_re.is_match(trimmed);
    let mut disjunctive_subqueries = None;
    if is_disjunctive_comparison {
        if let Some(caps) = between_en.captures(trimmed) {
            let prefix = caps.get(1).map_or("", |m| m.as_str()).trim();
            let a = caps.get(2).map_or("", |m| m.as_str()).trim();
            let b = caps.get(3).map_or("", |m| m.as_str()).trim();
            if !a.is_empty() && !b.is_empty() {
                disjunctive_subqueries = Some((
                    format!("{prefix} {a}").trim().to_owned(),
                    format!("{prefix} {b}").trim().to_owned(),
                ));
            }
        } else if let Some(caps) = between_zh.captures(trimmed) {
            let a = caps.get(1).map_or("", |m| m.as_str()).trim();
            let b = caps.get(2).map_or("", |m| m.as_str()).trim();
            let tail = caps.get(3).map_or("", |m| m.as_str()).trim();
            if !a.is_empty() && !b.is_empty() {
                disjunctive_subqueries = Some((
                    format!("{a} {tail}").trim().to_owned(),
                    format!("{b} {tail}").trim().to_owned(),
                ));
            }
        } else if let Some(caps) = zh_haishi.captures(trimmed) {
            let raw_a = caps.get(1).map_or("", |m| m.as_str()).trim();
            let raw_b = caps.get(2).map_or("", |m| m.as_str()).trim();
            let a = raw_a.strip_prefix('先').map_or(raw_a, str::trim);
            let b = raw_b.strip_prefix('先').map_or(raw_b, str::trim);
            if !a.is_empty() && !b.is_empty() {
                disjunctive_subqueries = Some((a.to_owned(), b.to_owned()));
            }
        } else if let Some(caps) = zh_pair_comp.captures(trimmed) {
            let a = caps.get(1).map_or("", |m| m.as_str()).trim();
            let b = caps.get(2).map_or("", |m| m.as_str()).trim();
            let tail = caps.get(3).map_or("", |m| m.as_str()).trim();
            if !a.is_empty() && !b.is_empty() {
                disjunctive_subqueries = Some((
                    format!("{a} {tail}").trim().to_owned(),
                    format!("{b} {tail}").trim().to_owned(),
                ));
            }
        } else if let Some(caps) = vs_split.captures(trimmed) {
            let left = caps.get(1).map_or("", |m| m.as_str()).trim();
            let right = caps.get(2).map_or("", |m| m.as_str()).trim();
            if !left.is_empty() && !right.is_empty() {
                let (frame, a_part) = if let Some(comma) = left.rfind([',', '，']) {
                    (left[..comma].trim(), left[comma + 1..].trim())
                } else {
                    ("", left)
                };
                let (b_part, tail) = if let Some(comma) = right.find([',', '，']) {
                    (right[..comma].trim(), right[comma + 1..].trim())
                } else {
                    (right, "")
                };
                if !a_part.is_empty() && !b_part.is_empty() {
                    let qa = format!("{frame} {a_part} {tail}").trim().to_owned();
                    let qb = format!("{frame} {b_part} {tail}").trim().to_owned();
                    disjunctive_subqueries = Some((qa, qb));
                }
            }
        } else if let Some(caps) = or_split.captures(trimmed) {
            let left = caps.get(1).map_or("", |m| m.as_str()).trim();
            let right = caps.get(2).map_or("", |m| m.as_str()).trim();
            if !left.is_empty() && !right.is_empty() {
                let (frame, a_part) = if let Some(comma) = left.rfind(',') {
                    (left[..comma].trim(), left[comma + 1..].trim())
                } else {
                    ("", left)
                };
                if !frame.is_empty() && !a_part.is_empty() {
                    disjunctive_subqueries =
                        Some((format!("{frame} {a_part}"), format!("{frame} {right}")));
                } else {
                    disjunctive_subqueries = Some((left.to_owned(), right.to_owned()));
                }
            }
        }
        if disjunctive_subqueries.is_none()
            && !trimmed.to_ascii_lowercase().contains("compare")
            && !trimmed.to_ascii_lowercase().contains("versus")
            && !trimmed.contains("相比")
            && !trimmed.contains("对比")
        {
            is_disjunctive_comparison = false;
        }
    } else if let Some(caps) = before_after_en.captures(trimmed) {
        let a = caps.get(1).map_or("", |m| m.as_str()).trim();
        let b = caps.get(2).map_or("", |m| m.as_str()).trim();
        if is_valid_two_event_comparison_pair(a, b, effective) {
            is_disjunctive_comparison = true;
            disjunctive_subqueries = Some((a.to_owned(), b.to_owned()));
        }
    } else if let Some(caps) = before_after_zh.captures(trimmed) {
        let a = caps.get(1).map_or("", |m| m.as_str()).trim();
        let b = caps.get(2).map_or("", |m| m.as_str()).trim();
        if is_valid_two_event_comparison_pair(a, b, effective) {
            is_disjunctive_comparison = true;
            disjunctive_subqueries = Some((a.to_owned(), b.to_owned()));
        }
    }
    QueryRetrievalMode {
        is_enumeration,
        is_disjunctive_comparison,
        disjunctive_subqueries,
    }
}


pub fn is_open_recommendation_advice_query(query: &str) -> bool {
    let low = crate::text_norm::fold_for_search(query);
    if low.is_empty() {
        return false;
    }
    if low.contains("last time")
        || low.contains("you recommended")
        || low.contains("you suggested")
        || low.contains("previously recommended")
        || low.contains("remind me")
        || low.contains("上次推荐")
        || low.contains("之前推荐")
        || low.contains("error:")
        || low.contains("warning:")
        || low.contains("traceback")
        || low.contains("stack trace")
        || low.contains("compiler error")
        || low.contains("compiler message")
        || low.contains("exception:")
        || low.contains("recommendation letter")
        || low.contains("letter of recommendation")
        || low.contains("推荐信")
    {
        return false;
    }
    if (low.contains("what do doctors recommend")
        || low.contains("what do guidelines recommend")
        || low.contains("what does the manual recommend"))
        && !crate::text_norm::matches_word_boundary(&low, "me")
        && !crate::text_norm::matches_word_boundary(&low, "my")
        && !crate::text_norm::matches_word_boundary(&low, "i")
    {
        return false;
    }
    const EN_CUES: &[&str] = &[
        "recommend",
        "recommendation",
        "recommendations",
        "suggest",
        "suggestion",
        "suggestions",
    ];
    if EN_CUES
        .iter()
        .any(|w| crate::text_norm::matches_word_boundary(&low, w))
    {
        return true;
    }
    const PHRASE_CUES: &[&str] = &[
        "options for me",
        "options would you",
        "options can you",
        "options you can",
        "options you would",
        "any tips on what",
        "any tips for",
        "tips on what to",
        "ideas for my",
        "what should i buy",
        "what should i get",
        "what should i choose",
        "what should i cook",
        "what should i bake",
        "what should i wear",
        "help me choose",
        "help me pick",
        "推荐",
        "有什么建议",
        "给点建议",
        "怎么挑",
        "怎么选",
        "买什么好",
        "选哪个好",
        "有什么忌口",
        "有啥忌口",
        "哪些忌口",
        "什么忌口",
        "有什么禁忌",
        "注意什么过敏",
        "有什么过敏",
        "饮食禁忌",
        "饮食注意",
        "点菜注意",
        "点餐注意",
        "做饭注意",
        "dietary restriction",
        "dietary restrictions",
        "food allergies",
        "food allergy",
        "foods to avoid",
        "ingredients to avoid",
        "empfehlen",
        "empfehlung",
        "vorschlag",
        "vorschlagen",
        "recommand",
        "conseill",
        "consigli",
        "suggerisc",
        "raccomand",
        "recomend",
        "sugerencia",
        "aconsej",
    ];
    if PHRASE_CUES.iter().any(|p| low.contains(p)) {
        return true;
    }
    let has_meal_or_health_ctx = [
        "点菜", "点餐", "做饭", "聚餐", "餐厅", "吃饭", "买菜", "零食", "饮食", "用药", "吃药",
        "dinner", "lunch", "meal", "menu", "cooking", "ordering food", "restaurant", "medication",
    ]
    .iter()
    .any(|k| low.contains(k));
    let has_caution_ask = [
        "忌口", "禁忌", "注意", "避开", "不能吃", "过敏",
        "watch out", "keep in mind", "be careful", "avoid", "allergic",
    ]
    .iter()
    .any(|k| low.contains(k));
    has_meal_or_health_ctx && has_caution_ask
}

fn hard_safety_restriction_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?:",
            r"过敏|忌口|禁用|禁食|乳糖不耐|素食|纯素|清真|无麸质|药物|用药|处方|哮喘|糖尿病|高血压|心脏病",
            r"|\b(?:allerg\w*|intoleran\w*|vegan\w*|vegetarian\w*|gluten[-\s]?free|dairy[-\s]?free|nut[-\s]?free|halal|kosher|celiac|asthma|diabetes|hypertension|glutenfrei\w*|laktoseintoleran\w*|senza\s+glutine|sans\s+gluten|sin\s+gluten)\b",
            r")",
        ))
        .expect("valid hard_safety_restriction_regex")
    })
}

fn standing_pref_tier2_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?:",
            r"\b(?:prefer\w*|aversion\w*|avoid\w*|dislik\w*|hate[sd]?|hating|allerg\w*|intoleran\w*|steer\s+clear|gluten[-\s]?free|dairy[-\s]?free|vegan\w*|vegetarian\w*|open[-\s]?source|one[-\s]?time|independent\s+brand\w*|smaller.{0,16}independent|sensitive\s+to|favourit\w*|favorit\w*|love[sd]?|loving|enjoy\w*|bevorzug\w*|meidet|prefere\w*|evite\w*|preferisc\w*|evita|prefier\w*)\b",
            r"|喜欢|偏好|讨厌|不喜欢|忌口|过敏|不耐受|避开|对.{1,8}敏感|敏感肌|只用|买断|无香",
            r")",
        ))
        .expect("valid standing_pref_tier2_regex")
    })
}

fn preference_domain_mask(folded: &str) -> u8 {
    use regex::Regex;
    use std::sync::OnceLock;
    static FOOD_RE: OnceLock<Regex> = OnceLock::new();
    static HEALTH_RE: OnceLock<Regex> = OnceLock::new();
    static TECH_RE: OnceLock<Regex> = OnceLock::new();
    static HOME_RE: OnceLock<Regex> = OnceLock::new();
    static MEDIA_RE: OnceLock<Regex> = OnceLock::new();
    static TRAVEL_RE: OnceLock<Regex> = OnceLock::new();

    if folded.is_empty() {
        return 0;
    }
    let food = FOOD_RE.get_or_init(|| {
        Regex::new(r"(?:餐|饭|菜|食|吃|喝|茶|咖啡|酒|甜点|烹饪|食谱|忌口|海鲜|坚果|花生|乳糖|素食|清真|\b(?:food|meal|dinner|lunch|breakfast|eat\w*|drink\w*|coffee|tea|restaurant|cafe|recipe|cook\w*|bak\w*|snack|diet\w*|allerg\w*|vegan\w*|vegetarian\w*|gluten|dairy|nut|nuts|peanut\w*|seafood|spicy)\b)")
            .expect("valid food_re")
    });
    let health = HEALTH_RE.get_or_init(|| {
        Regex::new(r"(?:护肤|皮肤|面霜|洗面|洗发|香精|无香|敏感肌|睡眠|健身|运动|瑜伽|药|\b(?:skin\w*|cream|lotion|cleanser|shampoo|fragrance|scent\w*|cosmetic\w*|workout|fitness|exercise|yoga|sleep|health|medical|symptom)\b)")
            .expect("valid health_re")
    });
    let tech = TECH_RE.get_or_init(|| {
        Regex::new(r"(?:软件|应用|工具|代码|编程|开源|订阅|买断|电脑|手机|键盘|路由器|服务器|\b(?:software|app|apps|tool\w*|editor|ide|plugin|open[-\s]?source|subscription|one[-\s]?time|laptop|phone|keyboard|monitor|tech|cloud|cli)\b)")
            .expect("valid tech_re")
    });
    let home = HOME_RE.get_or_init(|| {
        Regex::new(r"(?:家具|家电|装修|客厅|卧室|厨房|灯|空调|床垫|扫地|收纳|家居|\b(?:home|house|furniture|appliance\w*|sofa|mattress|lamp|lighting|vacuum|kitchenware|decor|interior)\b)")
            .expect("valid home_re")
    });
    let media = MEDIA_RE.get_or_init(|| {
        Regex::new(r"(?:电影|电视剧|音乐|歌|书|小说|播客|游戏|纪录片|\b(?:movie\w*|film\w*|show\w*|series|music|song\w*|album|book\w*|novel\w*|podcast\w*|game\w*|gaming|read\w*|watch\w*|listen\w*)\b)")
            .expect("valid media_re")
    });
    let travel = TRAVEL_RE.get_or_init(|| {
        Regex::new(r"(?:旅行|旅游|酒店|航班|机票|露营|徒步|度假|景点|出行|\b(?:travel\w*|trip\w*|vacation|hotel\w*|flight\w*|airline|camp\w*|hik\w*|outdoor\w*|itinerary|destination)\b)")
            .expect("valid travel_re")
    });
    let mut mask = 0u8;
    if food.is_match(folded) {
        mask |= 1 << 0;
    }
    if health.is_match(folded) {
        mask |= 1 << 1;
    }
    if tech.is_match(folded) {
        mask |= 1 << 2;
    }
    if home.is_match(folded) {
        mask |= 1 << 3;
    }
    if media.is_match(folded) {
        mask |= 1 << 4;
    }
    if travel.is_match(folded) {
        mask |= 1 << 5;
    }
    mask
}

fn standing_preference_tier(m: &MemoryEntry, bank_len: usize) -> Option<u8> {
    let low = crate::text_norm::fold_for_search(&m.text);
    if low.is_empty()
        || low.starts_with("assistant ")
        || low.starts_with("for the user")
        || low.starts_with("for user")
        || low.starts_with("as of ")
        || low.contains("is looking for a new")
        || low.contains("is seeking ")
        || low.starts_with("助手")
        || low.starts_with("针对用户")
    {
        return None;
    }
    if m.validity_date.is_empty() && hard_safety_restriction_regex().is_match(&low) {
        return Some(3);
    }
    if standing_pref_tier2_regex().is_match(&low) {
        return Some(2);
    }
    if !m.event_start_ymd.is_empty() {
        return None;
    }
    if low.contains("picked ") || low.contains("chose ") {
        return Some(1);
    }
    if bank_len <= 12
        && !low.contains("192.168.")
        && !low.contains("http://")
        && !low.contains("https://")
    {
        return Some(1);
    }
    None
}

fn supplement_standing_preferences_for_advice(
    query: &str,
    entries: &[MemoryEntry],
    selected: &mut Vec<MemoryEntry>,
    limit: usize,
    now: i64,
) -> usize {
    if selected.len() >= limit || !is_open_recommendation_advice_query(query) {
        return 0;
    }
    let q_mask = preference_domain_mask(&crate::text_norm::fold_for_search(query));
    let existing: BTreeSet<String> = selected.iter().map(|m| m.id.clone()).collect();
    struct PrefCand<'a> {
        hard_in_domain: bool,
        domain_rank: u8,
        domain_overlap: u32,
        tier: u8,
        entry: &'a MemoryEntry,
    }
    let mut cands: Vec<PrefCand<'_>> = entries
        .iter()
        .filter(|m| !existing.contains(&m.id))
        .filter_map(|m| {
            let tier = standing_preference_tier(m, entries.len())?;
            let m_mask = preference_domain_mask(&crate::text_norm::fold_for_search(&m.text));
            let overlap = if q_mask != 0 {
                (q_mask & m_mask).count_ones()
            } else {
                0
            };
            let domain_rank = if q_mask == 0 {
                1
            } else if overlap > 0 {
                2
            } else if m_mask == 0 {
                1
            } else {
                0
            };
            let hard_in_domain = tier == 3 && domain_rank > 0;
            Some(PrefCand {
                hard_in_domain,
                domain_rank,
                domain_overlap: overlap,
                tier,
                entry: m,
            })
        })
        .collect();
    if cands.is_empty() {
        return 0;
    }
    cands.sort_by(|a, b| {
        b.hard_in_domain
            .cmp(&a.hard_in_domain)
            .then_with(|| b.domain_rank.cmp(&a.domain_rank))
            .then_with(|| b.tier.cmp(&a.tier))
            .then_with(|| b.domain_overlap.cmp(&a.domain_overlap))
            .then_with(|| memory::compare(b.entry, a.entry, now))
            .then_with(|| a.entry.id.cmp(&b.entry.id))
    });
    let budget = 4usize.min(limit.saturating_sub(selected.len()));
    let mut added = 0usize;
    for cand in cands.into_iter().take(budget) {
        selected.push(cand.entry.clone());
        added += 1;
    }
    added
}

pub fn degraded_memory_limit(
    query: &str,
    lang: Option<Lang>,
    bank_size: usize,
    caller_max: Option<usize>,
) -> usize {
    if let Some(explicit) = caller_max {
        return explicit.clamp(1, 16);
    }
    let mode = classify_query_mode(query, lang);
    let mut base = if mode.is_enumeration || mode.is_disjunctive_comparison || bank_size >= 40 {
        12
    } else if bank_size >= 16 {
        10
    } else {
        3
    };
    if is_open_recommendation_advice_query(query) {
        base = base.max(6);
    }
    base.min(bank_size.max(1))
}

#[derive(Debug, Clone, Default)]
pub struct CandidatePoolTrace {
    pub bm25_channel_count: usize,
    pub context_channel_count: usize,
    pub score_channel_count: usize,
    pub small_bank_short_circuit: bool,
    pub cur_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub ctx_filler_clean: crate::text_norm::QueryFillerCleanResult,
}

#[derive(Debug, Clone)]
pub struct FallbackCandidateScoreTrace {
    pub id: String,
    pub cur_raw: f64,
    pub cur_norm: f64,
    pub ctx_raw: f64,
    pub ctx_norm: f64,
    pub hotness_u: f64,
    pub hybrid_score: f64,
    pub matched_cur_terms: usize,
    pub matched_ctx_terms: usize,
    pub kept: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FallbackRankTrace {
    pub branch: &'static str,
    pub bank_size: usize,
    pub idf_max: f64,
    pub norm_cur_floor: f64,
    pub norm_ctx_floor: f64,
    pub max_cur_raw: f64,
    pub max_cur_norm: f64,
    pub best_cur_matched_terms: usize,
    pub best_cur_only_single_cjk_bigram: bool,
    pub cur_clean_token_count: usize,
    pub max_ctx_raw: f64,
    pub max_ctx_norm: f64,
    pub best_ctx_matched_terms: usize,
    pub has_pronoun: bool,
    pub intersection_count: usize,
    pub single_bigram_override: bool,
    pub pronoun_zero_intersection_override: bool,
    pub single_bigram_ctx_ratio: f64,
    pub relative_cutoff_ratio: f64,
    pub top_hybrid_score: f64,
    pub effective_cutoff_score: f64,
    pub effective_limit: usize,
    pub pre_cutoff_count: usize,
    pub post_cutoff_count: usize,
    pub dropped_by_relative_cutoff: usize,
    pub cur_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub ctx_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub top_candidates: Vec<FallbackCandidateScoreTrace>,
    pub query_mode: &'static str,
    pub hop2_triggered: bool,
    pub hop2_added_count: usize,
    pub hop2_ids: BTreeSet<String>,
    pub reinforced_ids: BTreeSet<String>,
}

fn idf_max_for_bank(document_count: usize) -> f64 {
    if document_count == 0 {
        return 1.0;
    }
    (1.0 + (document_count as f64 - 0.5) / 1.5).ln().max(f64::EPSILON)
}

fn is_cjk_bigram(term: &str) -> bool {
    let mut chars = term.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(a), Some(b), None)
            if crate::text_norm::is_cjk_char(a) && crate::text_norm::is_cjk_char(b)
    )
}

pub(crate) fn tokens_for_lang(text: &str, lang: Option<Lang>) -> Vec<String> {
    crate::text_norm::bm25_tokens(text, lang)
}


fn tokens(text: &str) -> Vec<String> {
    tokens_for_lang(text, None)
}

fn average_length(docs: &[Vec<String>]) -> f64 {
    (docs.iter().map(Vec::len).sum::<usize>() as f64 / docs.len().max(1) as f64).max(1.0)
}

fn winsorized_average_length(docs: &[Vec<String>], cap: usize) -> f64 {
    (docs
        .iter()
        .map(|d| d.len().min(cap))
        .sum::<usize>() as f64
        / docs.len().max(1) as f64)
        .max(1.0)
}

fn average_trigger_length(trigger_docs: &[Vec<String>], entries: &[MemoryEntry]) -> f64 {
    let mut sum = 0usize;
    let mut count = 0usize;
    for (doc, entry) in trigger_docs.iter().zip(entries.iter()) {
        if entry.text.len() > crate::contract::MEMORY_TEXT_BYTES && doc.is_empty() {
            continue;
        }
        sum += doc.len();
        count += 1;
    }
    if count == 0 {
        return 1.0;
    }
    (sum as f64 / count as f64).max(1.0)
}

pub fn query_centered_preview(
    text: &str,
    query: &str,
    lang: Option<Lang>,
    max_bytes: usize,
) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let query_terms: BTreeSet<String> = tokens_for_lang(query, lang).into_iter().collect();
    let mut best_span: Option<(usize, usize, usize)> = None;
    if !query_terms.is_empty() {
        let mut offset = 0usize;
        for segment in text.split_inclusive('\n') {
            let trimmed = segment.trim();
            if !trimmed.is_empty() {
                let line_tokens: BTreeSet<String> =
                    tokens_for_lang(trimmed, lang).into_iter().collect();
                let hits = query_terms
                    .iter()
                    .filter(|term| line_tokens.contains(*term))
                    .count();
                if hits > 0
                    && best_span.is_none_or(|(_, _, prev_hits)| hits > prev_hits)
                {
                    best_span = Some((offset, offset + segment.len(), hits));
                }
            }
            offset += segment.len();
        }
    }
    let snap_floor = |mut pos: usize| -> usize {
        pos = pos.min(text.len());
        while pos > 0 && !text.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    };
    let snap_ceil = |mut pos: usize| -> usize {
        pos = pos.min(text.len());
        while pos < text.len() && !text.is_char_boundary(pos) {
            pos += 1;
        }
        pos
    };
    if let Some((hit_start, hit_end, _)) = best_span {
        if hit_start > 120 {
            let prefix_end = snap_floor(120);
            let prefix = text[..prefix_end].trim_end();
            let sep = "\n...\n";
            let remain = max_bytes.saturating_sub(prefix.len() + sep.len() + 3);
            if remain >= 64 {
                let hit_len = hit_end.saturating_sub(hit_start);
                let pad = remain.saturating_sub(hit_len) / 2;
                let win_start = snap_ceil(hit_start.saturating_sub(pad));
                let win_end = snap_floor(win_start.saturating_add(remain));
                let body = text[win_start..win_end].trim();
                if !body.is_empty() {
                    let tail = if win_end < text.len() { "..." } else { "" };
                    return format!("{prefix}{sep}{body}{tail}");
                }
            }
        }
    }
    let end = snap_floor(max_bytes);
    format!("{}...", text[..end].trim_end())
}

fn bm25_scores_docs(query: &str, docs: &[Vec<String>]) -> Vec<f64> {
    let query = tokens(query).into_iter().collect::<BTreeSet<_>>();
    let avg = average_length(docs);
    let frequencies = query
        .iter()
        .map(|term| (term, docs.iter().filter(|d| d.contains(term)).count()))
        .collect::<BTreeMap<_, _>>();
    let specific = frequencies
        .iter()
        .filter(|(_, df)| **df > 0 && **df * 2 <= docs.len())
        .map(|(term, _)| *term)
        .collect::<Vec<_>>();
    docs.iter()
        .map(|doc| {
            if (docs.len() >= 10 && specific.is_empty())
                || (!specific.is_empty() && !specific.iter().any(|term| doc.contains(term)))
            {
                return 0.0;
            }
            frequencies
                .iter()
                .map(|(term, df)| {
                    let tf = doc.iter().filter(|t| *t == *term).count() as f64;
                    let idf =
                        (1.0 + (docs.len() as f64 - *df as f64 + 0.5) / (*df as f64 + 0.5)).ln();
                    let normalized_tf = tf / (1.0 - B_TEXT + B_TEXT * doc.len() as f64 / avg);
                    idf * normalized_tf * (K1 + 1.0) / (normalized_tf + K1)
                })
                .sum()
        })
        .collect()
}

pub fn bm25_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    let docs = entries.iter().map(|m| tokens(&m.text)).collect::<Vec<_>>();
    bm25_scores_docs(query, &docs)
}

pub fn bm25_scores_for_texts_lang(
    query: &str,
    texts: &[String],
    lang: Option<Lang>,
) -> Vec<f64> {
    let document_count = texts.len();
    if document_count == 0 {
        return Vec::new();
    }
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let query_terms = tokens_for_lang(query, effective)
        .into_iter()
        .collect::<BTreeSet<_>>();
    if query_terms.is_empty() {
        return vec![0.0; document_count];
    }
    let docs = texts
        .iter()
        .map(|text| tokens_for_lang(text, effective))
        .collect::<Vec<_>>();
    let avg = average_length(&docs);
    let frequencies = query_terms
        .iter()
        .map(|term| (term, docs.iter().filter(|d| d.contains(term)).count()))
        .collect::<BTreeMap<_, _>>();
    docs.iter()
        .map(|doc| {
            frequencies
                .iter()
                .map(|(term, df)| {
                    if *df == 0 {
                        return 0.0;
                    }
                    let tf = doc.iter().filter(|t| *t == *term).count() as f64;
                    if tf == 0.0 {
                        return 0.0;
                    }
                    let idf = (1.0
                        + (document_count as f64 - *df as f64 + 0.5) / (*df as f64 + 0.5))
                        .ln();
                    let normalized_tf = tf / (1.0 - B_TEXT + B_TEXT * doc.len() as f64 / avg);
                    idf * normalized_tf * (K1 + 1.0) / (normalized_tf + K1)
                })
                .sum()
        })
        .collect()
}

pub fn bm25f_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    bm25f_scores_for_lang(query, entries, None)
}

fn bm25f_details_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
) -> Vec<Bm25fDocDetail> {
    bm25f_details_for_lang_with_overlay(query, entries, lang)
}

fn bm25f_details_for_lang_with_overlay(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
) -> Vec<Bm25fDocDetail> {
    bm25f_details_for_lang_with_overlay_and_corpus(query, entries, lang, None)
}

struct TokenizedBank {
    effective: Option<Lang>,
    text_docs: Vec<Vec<String>>,
    key_docs: Vec<Vec<String>>,
    date_docs: Vec<Vec<String>>,
    trigger_docs: Vec<Vec<String>>,
    primary_df: BTreeMap<String, usize>,
    doc_df: BTreeMap<String, usize>,
    entry_date_ranges: Vec<Option<(chrono::NaiveDate, chrono::NaiveDate)>>,
    proper_name_stems: BTreeSet<String>,
    avg_text: f64,
    avg_key: f64,
    avg_date: f64,
    avg_triggers: f64,
    document_count: usize,
    effective_doc_count: usize,
    idf_max: f64,
    is_partial: bool,
}

fn non_empty_avg_len(docs: &[Vec<String>], floor: f64) -> f64 {
    let mut sum = 0usize;
    let mut cnt = 0usize;
    for d in docs {
        if !d.is_empty() {
            sum += d.len();
            cnt += 1;
        }
    }
    if cnt == 0 {
        floor
    } else {
        (sum as f64 / cnt as f64).max(floor)
    }
}

fn alpha_high_df(
    df: usize,
    _document_count: usize,
    effective_doc_count: usize,
    _is_partial: bool,
) -> f64 {
    if effective_doc_count < 12 || df == 0 {
        return 1.0;
    }
    let rho = df as f64 / effective_doc_count as f64;
    if rho <= 0.25 {
        1.0
    } else if rho >= 0.85 {
        0.0
    } else {
        ((1.0 - rho) / 0.75).powf(1.5)
    }
}

fn alpha_trigger_df(doc_df: usize, effective_doc_count: usize) -> f64 {
    if effective_doc_count < 12 || doc_df == 0 {
        return 1.0;
    }
    let rho = doc_df as f64 / effective_doc_count as f64;
    if rho <= 0.12 {
        1.0
    } else if rho >= 0.50 {
        0.0
    } else {
        ((0.50 - rho) / 0.38).powf(1.5)
    }
}

fn is_titlecase_word(base: &str) -> bool {
    let mut chars = base.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest: Vec<char> = chars.collect();
    !rest.is_empty() && first.is_uppercase() && rest.iter().all(|c| c.is_lowercase())
}

fn collect_mid_sentence_proper_stems(
    entries: &[MemoryEntry],
    effective: Option<Lang>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let is_de_det = |w: &str| {
        matches!(
            w,
            "der"
                | "die"
                | "das"
                | "ein"
                | "eine"
                | "einen"
                | "einem"
                | "einer"
                | "eines"
                | "den"
                | "dem"
                | "des"
                | "kein"
                | "keine"
                | "keinen"
                | "keinem"
                | "im"
                | "am"
                | "zum"
                | "zur"
                | "beim"
                | "vom"
                | "ins"
                | "ans"
                | "mein"
                | "meine"
                | "sein"
                | "seine"
                | "ihr"
                | "ihre"
                | "unser"
                | "unsere"
        )
    };
    for m in entries {
        let is_de = effective == Some(Lang::De)
            || (effective.is_none() && crate::lang::detect_text_lang(&m.text) == Some(Lang::De));
        let mut prev_ended_sent = true;
        let mut prev_low = String::new();
        for raw_w in m.text.split_whitespace() {
            let ended = raw_w.ends_with(['.', '!', '?', ':', ';', '\n']);
            let clean = raw_w
                .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '\u{2019}');
            let base = clean
                .strip_suffix("'s")
                .or_else(|| clean.strip_suffix("\u{2019}s"))
                .unwrap_or(clean);
            let char_len = base.chars().count();
            if !prev_ended_sent
                && (4..=14).contains(&char_len)
                && is_titlecase_word(base)
                && !(is_de && is_de_det(&prev_low))
            {
                for st in tokens_for_lang(base, effective) {
                    if st.chars().count() >= 4 {
                        out.insert(st);
                    }
                }
            }
            prev_low = base.chars().flat_map(char::to_lowercase).collect();
            prev_ended_sent = ended;
        }
    }
    out
}

fn expand_proper_nickname_synonyms(
    raw_query: &str,
    bank: &TokenizedBank,
) -> Vec<(String, String)> {
    if bank.proper_name_stems.is_empty() {
        return Vec::new();
    }
    let is_de = bank.effective == Some(Lang::De);
    let query_has_uppercase = raw_query.chars().any(char::is_uppercase);
    let is_initial_stop = |low: &str| {
        matches!(
            low,
            "what"
                | "when"
                | "where"
                | "which"
                | "who"
                | "whom"
                | "whose"
                | "why"
                | "how"
                | "can"
                | "could"
                | "would"
                | "should"
                | "will"
                | "does"
                | "did"
                | "are"
                | "was"
                | "were"
                | "have"
                | "has"
                | "had"
                | "the"
                | "this"
                | "that"
                | "these"
                | "those"
                | "please"
                | "tell"
                | "give"
                | "list"
                | "show"
                | "find"
                | "plan"
                | "book"
                | "check"
                | "suggest"
                | "recommend"
                | "come"
                | "dove"
                | "quando"
                | "quale"
                | "quali"
                | "quanti"
                | "quante"
                | "quel"
                | "quelle"
                | "quels"
                | "quelles"
                | "quand"
                | "comment"
                | "combien"
                | "como"
                | "cuando"
                | "donde"
                | "cual"
                | "cuales"
                | "cuantos"
                | "cuantas"
                | "wann"
                | "warum"
                | "welche"
                | "welcher"
                | "welches"
                | "welchen"
                | "wie"
        )
    };
    let is_possessive_contraction = |low: &str| {
        matches!(
            low,
            "who"
                | "what"
                | "that"
                | "it"
                | "here"
                | "there"
                | "where"
                | "when"
                | "how"
                | "let"
                | "one"
                | "today"
                | "men"
                | "women"
                | "user"
        )
    };
    let is_common_non_name_word = |low: &str| {
        matches!(
            low,
            "bill"
                | "will"
                | "mark"
                | "rose"
                | "dawn"
                | "hope"
                | "grace"
                | "grant"
                | "frank"
                | "gene"
                | "ward"
                | "lane"
                | "dale"
                | "dean"
                | "cole"
                | "clay"
                | "drew"
                | "reed"
                | "wade"
                | "plan"
                | "book"
                | "show"
                | "list"
                | "find"
                | "help"
                | "work"
                | "home"
                | "time"
                | "year"
                | "week"
                | "trip"
                | "food"
                | "room"
                | "door"
                | "lock"
                | "lamp"
                | "desk"
                | "file"
                | "code"
                | "port"
                | "user"
                | "data"
                | "care"
                | "part"
                | "form"
                | "line"
                | "side"
                | "case"
                | "kind"
                | "type"
                | "sort"
                | "area"
                | "step"
                | "rule"
                | "goal"
                | "idea"
                | "item"
                | "note"
                | "page"
                | "post"
                | "site"
                | "team"
                | "tool"
                | "view"
        )
    };
    let words: Vec<&str> = raw_query.split_whitespace().collect();
    let mut pairs = Vec::new();
    for (idx, &raw_w) in words.iter().enumerate() {
        let clean = raw_w
            .trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '\u{2019}');
        let had_possessive = clean.ends_with("'s")
            || clean.ends_with("\u{2019}s")
            || clean.ends_with("'S")
            || clean.ends_with("\u{2019}S");
        let base = clean
            .strip_suffix("'s")
            .or_else(|| clean.strip_suffix("\u{2019}s"))
            .or_else(|| clean.strip_suffix("'S"))
            .or_else(|| clean.strip_suffix("\u{2019}S"))
            .unwrap_or(clean);
        let char_len = base.chars().count();
        if !(3..=5).contains(&char_len) || !base.chars().all(char::is_alphabetic) {
            continue;
        }
        let low = crate::text_norm::fold_for_search(base);
        if low.is_empty() || (had_possessive && is_possessive_contraction(&low)) {
            continue;
        }
        let title = is_titlecase_word(base);
        let eligible_form = if title {
            !(idx == 0 && !had_possessive && (is_de || is_initial_stop(&low)))
        } else if had_possessive {
            !crate::text_norm::is_latin_stopword(&low)
        } else {
            !query_has_uppercase
                && (4..=5).contains(&char_len)
                && !is_initial_stop(&low)
                && !crate::text_norm::is_latin_stopword(&low)
                && !is_common_non_name_word(&low)
        };
        if !eligible_form {
            continue;
        }
        let nick_stems = tokens_for_lang(base, bank.effective);
        let Some(nick_stem) = nick_stems.first() else {
            continue;
        };
        if !title && !had_possessive && bank.primary_df.get(nick_stem).copied().unwrap_or(0) > 0 {
            continue;
        }
        let df_nick = bank.doc_df.get(nick_stem).copied().unwrap_or(0);
        let low_chars = low.chars().count();
        let matches: Vec<&String> = bank
            .proper_name_stems
            .iter()
            .filter(|cand| {
                let cand_chars = cand.chars().count();
                cand.as_str() != nick_stem.as_str()
                    && cand.starts_with(&low)
                    && cand_chars >= low_chars + 2
                    && cand_chars <= low_chars + 6
            })
            .collect();
        if matches.len() == 1 {
            let cand = matches[0];
            let df_cand = bank.doc_df.get(cand).copied().unwrap_or(0);
            if df_cand > 0 && (df_nick == 0 || (df_nick <= 2 && df_cand >= 4 * df_nick)) {
                pairs.push((nick_stem.clone(), cand.clone()));
            }
        }
    }
    pairs
}

fn build_tokenized_bank(
    entries: &[MemoryEntry],
    effective: Option<Lang>,
    corpus_size: Option<usize>,
) -> TokenizedBank {
    let text_docs = entries
        .iter()
        .map(|m| tokens_for_lang(&m.text, effective))
        .collect::<Vec<_>>();
    let key_docs = entries
        .iter()
        .map(|m| {
            if m.memory_key.is_empty() {
                Vec::new()
            } else {
                tokens_for_lang(&m.memory_key, effective)
            }
        })
        .collect::<Vec<_>>();
    let mut entry_date_ranges = Vec::with_capacity(entries.len());
    let date_docs = entries
        .iter()
        .map(|m| {
            let (s, e) = if !m.event_start_ymd.is_empty() {
                (m.event_start_ymd.clone(), m.event_end_ymd.clone())
            } else if m.text.bytes().any(|b| b.is_ascii_digit()) {
                let (ds, de, _) = crate::dates::extract_event_time_metadata(&m.text);
                (ds, de)
            } else {
                (String::new(), String::new())
            };
            if s.is_empty() {
                entry_date_ranges.push(None);
                Vec::new()
            } else {
                let d_start = chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok();
                let d_end = if e.is_empty() {
                    d_start
                } else {
                    chrono::NaiveDate::parse_from_str(&e, "%Y-%m-%d")
                        .ok()
                        .or(d_start)
                };
                entry_date_ranges.push(d_start.zip(d_end).filter(|(a, b)| a <= b));
                let joined = crate::dates::synthesize_date_tokens(&s, &e).join(" ");
                tokens_for_lang(&joined, effective)
            }
        })
        .collect::<Vec<_>>();
    let trigger_docs = entries
        .iter()
        .map(|m| {
            let mut seen = BTreeSet::new();
            let mut dedup = Vec::new();
            for tok in m
                .recall_triggers
                .iter()
                .flat_map(|t| tokens_for_lang(t, effective))
            {
                if seen.insert(tok.clone()) {
                    dedup.push(tok);
                }
            }
            dedup
        })
        .collect::<Vec<_>>();
    let document_count = entries.len();
    let effective_doc_count = corpus_size.unwrap_or(document_count).max(document_count);
    let is_partial = corpus_size.is_some_and(|c| c > document_count);
    let mut primary_df = BTreeMap::<String, usize>::new();
    let mut doc_df = BTreeMap::<String, usize>::new();
    for i in 0..document_count {
        let mut uniq_prim = BTreeSet::<&str>::new();
        let mut uniq_all = BTreeSet::<&str>::new();
        for doc in [&text_docs[i], &key_docs[i], &date_docs[i]] {
            for t in doc {
                uniq_prim.insert(t.as_str());
                uniq_all.insert(t.as_str());
            }
        }
        for t in &trigger_docs[i] {
            uniq_all.insert(t.as_str());
        }
        for t in uniq_prim {
            *primary_df.entry(t.to_owned()).or_insert(0) += 1;
        }
        for t in uniq_all {
            *doc_df.entry(t.to_owned()).or_insert(0) += 1;
        }
    }
    let avg_text = winsorized_average_length(&text_docs, 128);
    let avg_key = non_empty_avg_len(&key_docs, 4.0);
    let avg_date = non_empty_avg_len(&date_docs, 6.0);
    let avg_triggers = average_trigger_length(&trigger_docs, entries);
    let proper_name_stems = collect_mid_sentence_proper_stems(entries, effective);
    let idf_max = idf_max_for_bank(effective_doc_count);
    TokenizedBank {
        effective,
        text_docs,
        key_docs,
        date_docs,
        trigger_docs,
        primary_df,
        doc_df,
        entry_date_ranges,
        proper_name_stems,
        avg_text,
        avg_key,
        avg_date,
        avg_triggers,
        document_count,
        effective_doc_count,
        idf_max,
        is_partial,
    }
}

fn score_weighted_terms_on_bank(
    weighted_terms: &BTreeMap<String, f64>,
    entries: &[MemoryEntry],
    bank: &TokenizedBank,
    apply_specific_gate: bool,
) -> Vec<Bm25fDocDetail> {
    if bank.document_count == 0 || weighted_terms.is_empty() {
        return vec![Bm25fDocDetail::default(); bank.document_count];
    }
    let frequencies = weighted_terms
        .iter()
        .map(|(term, &q_w)| {
            let doc_df = bank.doc_df.get(term).copied().unwrap_or(0);
            let prim_df = bank.primary_df.get(term).copied().unwrap_or(0);
            let gate_df = if prim_df > 0 { prim_df } else { doc_df };
            (term, doc_df, prim_df, gate_df, q_w)
        })
        .collect::<Vec<_>>();
    let specific = frequencies
        .iter()
        .filter(|(_, _, _, gate_df, _)| *gate_df > 0 && *gate_df * 2 <= bank.effective_doc_count)
        .map(|(term, _, _, _, _)| *term)
        .collect::<Vec<_>>();
    let all_universal = bank.effective_doc_count >= 10
        && frequencies
            .iter()
            .all(|(_, _, _, gate_df, _)| *gate_df == 0 || *gate_df == bank.effective_doc_count);
    let q_in_count = frequencies
        .iter()
        .filter(|(_, _, _, gate_df, _)| {
            *gate_df > 0
                && *gate_df < bank.effective_doc_count
                && alpha_high_df(
                    *gate_df,
                    bank.document_count,
                    bank.effective_doc_count,
                    bank.is_partial,
                ) > 0.0
        })
        .count();

    (0..bank.document_count)
        .map(|index| {
            let has_specific = !apply_specific_gate
                || specific.is_empty()
                || specific.iter().any(|term| {
                    bank.text_docs[index].contains(term)
                        || bank.key_docs[index].contains(term)
                        || bank.date_docs[index].contains(term)
                        || bank.trigger_docs[index].contains(term)
                });
            if all_universal || !has_specific {
                return Bm25fDocDetail::default();
            }
            let mut detail = Bm25fDocDetail::default();
            let mut matched_effective = 0usize;
            for &(term, doc_df, prim_df, _, q_w) in &frequencies {
                if doc_df == 0 {
                    continue;
                }
                let mut text_tf =
                    bank.text_docs[index].iter().filter(|t| *t == term).count() as f64;
                let mut key_tf =
                    bank.key_docs[index].iter().filter(|t| *t == term).count() as f64;
                let mut date_tf =
                    bank.date_docs[index].iter().filter(|t| *t == term).count() as f64;
                let mut trigger_tf = bank.trigger_docs[index]
                    .iter()
                    .filter(|t| *t == term)
                    .count() as f64;
                if text_tf == 0.0 && key_tf == 0.0 && date_tf == 0.0 && trigger_tf == 0.0 {
                    continue;
                }
                let is_primary_hit = text_tf > 0.0 || key_tf > 0.0 || date_tf > 0.0;
                let alpha_trig = alpha_trigger_df(doc_df, bank.effective_doc_count);
                let (eff_df, alpha) = if is_primary_hit {
                    let df_p = prim_df.max(1);
                    let alpha_p = alpha_high_df(
                        df_p,
                        bank.document_count,
                        bank.effective_doc_count,
                        bank.is_partial,
                    );
                    (df_p, alpha_p)
                } else {
                    (doc_df, alpha_trig)
                };
                if alpha <= 0.0 {
                    continue;
                }
                let rho = eff_df as f64 / bank.effective_doc_count.max(1) as f64;
                if bank.effective_doc_count >= 12 && rho > 0.30 {
                    text_tf = text_tf.min(1.0);
                    key_tf = key_tf.min(1.0);
                    date_tf = date_tf.min(1.0);
                    trigger_tf = trigger_tf.min(1.0);
                }
                let raw_text_ratio = bank.text_docs[index].len() as f64 / bank.avg_text;
                let text_ratio = if entries[index].text.len() > crate::contract::MEMORY_TEXT_BYTES {
                    raw_text_ratio.min(3.5)
                } else {
                    raw_text_ratio
                };
                let norm_text = text_tf / (1.0 - B_TEXT + B_TEXT * text_ratio);
                let norm_key = if key_tf > 0.0 {
                    key_tf / (1.0 - B_KEY + B_KEY * bank.key_docs[index].len() as f64 / bank.avg_key)
                } else {
                    0.0
                };
                let norm_date = if date_tf > 0.0 {
                    date_tf
                        / (1.0 - B_DATE
                            + B_DATE * bank.date_docs[index].len() as f64 / bank.avg_date)
                } else {
                    0.0
                };
                let trig_scale = if is_primary_hit {
                    (alpha_trig / alpha.max(1e-9)).min(1.0)
                } else {
                    1.0
                };
                let norm_trig = if trigger_tf > 0.0 && trig_scale > 0.0 {
                    trig_scale * trigger_tf
                        / (1.0 - B_TRIGGERS
                            + B_TRIGGERS * bank.trigger_docs[index].len() as f64
                                / bank.avg_triggers)
                } else {
                    0.0
                };
                let fielded_tf = TEXT_FIELD_WEIGHT * norm_text
                    + KEY_FIELD_WEIGHT * norm_key
                    + DATE_FIELD_WEIGHT * norm_date
                    + TRIGGER_FIELD_WEIGHT * norm_trig;
                if fielded_tf == 0.0 {
                    continue;
                }
                let idf = (1.0
                    + (bank.effective_doc_count as f64 - eff_df as f64 + 0.5)
                        / (eff_df as f64 + 0.5))
                    .ln()
                    * alpha;
                let tf_sat = fielded_tf * (K1 + 1.0) / (fielded_tf + K1);
                detail.raw_score += q_w * idf * tf_sat;
                detail.norm_score += q_w * (idf / bank.idf_max) * tf_sat;
                detail.matched_terms += 1;
                detail.matched_term_set.insert(term.clone());
                if is_primary_hit {
                    detail.matched_primary_field = true;
                }
                if text_tf > 0.0 || key_tf > 0.0 {
                    detail.matched_text_or_key = true;
                }
                if eff_df < bank.effective_doc_count {
                    matched_effective += 1;
                }
                if !is_cjk_bigram(term) {
                    detail.matched_non_cjk_bigram = true;
                }
            }
            if matched_effective >= 2 && q_in_count >= 2 {
                let cov = (matched_effective as f64 / q_in_count as f64).min(1.0);
                detail.raw_score *= 1.0 + 0.20 * cov;
            }
            detail
        })
        .collect()
}

fn resolve_default_query_date_context(
    query: &str,
    now: i64,
    lang: Option<Lang>,
) -> Option<QueryDateContext> {
    static CAL: std::sync::OnceLock<Option<crate::dates::Calendar>> = std::sync::OnceLock::new();
    let cal = CAL
        .get_or_init(|| crate::dates::Calendar::new().ok())
        .as_ref()?;
    let today = memory::today_for_retention(now);
    let ext = cal.extract_recall_dates_for_lang(query, today, lang);
    (!ext.windows.is_empty()).then_some(QueryDateContext {
        today,
        windows: ext.windows,
        stripped_query: ext.stripped_query,
    })
}

fn apply_query_date_window_overlap(
    details: &mut [Bm25fDocDetail],
    bank: &TokenizedBank,
    date_ctx: &QueryDateContext,
) {
    if date_ctx.windows.is_empty() || details.is_empty() {
        return;
    }
    let stripped_clean =
        crate::text_norm::strip_recall_followup_fillers(&date_ctx.stripped_query, bank.effective);
    let stripped_non_date_tokens: Vec<String> = if stripped_clean.emptied {
        Vec::new()
    } else {
        tokens_for_lang(&stripped_clean.cleaned_query, bank.effective)
    };
    let non_date_content_empty = stripped_non_date_tokens.is_empty();
    let in_bank_non_date_specific = stripped_non_date_tokens
        .iter()
        .filter(|t| {
            let p_df = bank.primary_df.get(*t).copied().unwrap_or(0);
            let g_df = if p_df > 0 {
                p_df
            } else {
                bank.doc_df.get(*t).copied().unwrap_or(0)
            };
            g_df > 0 && g_df * 2 <= bank.effective_doc_count
        })
        .count();

    for w in &date_ctx.windows {
        let span_days = (w.end - w.start).num_days();
        let is_narrow_window = span_days <= 14;
        let is_month_window = span_days <= 35;
        let df_win = bank
            .entry_date_ranges
            .iter()
            .filter(|r| r.is_some_and(|(ms, me)| ms <= w.end && me >= w.start))
            .count();
        if df_win == 0 {
            continue;
        }
        let alpha_win = alpha_high_df(
            df_win,
            bank.document_count,
            bank.effective_doc_count,
            bank.is_partial,
        );
        if alpha_win <= 0.0 {
            continue;
        }
        let idf = (1.0
            + (bank.effective_doc_count as f64 - df_win as f64 + 0.5) / (df_win as f64 + 0.5))
            .ln()
            * alpha_win;
        let tf_sat = DATE_FIELD_WEIGHT * (K1 + 1.0) / (DATE_FIELD_WEIGHT + K1);
        for (idx, detail) in details.iter_mut().enumerate() {
            let Some((ms, me)) = bank.entry_date_ranges[idx] else {
                continue;
            };
            if !(ms <= w.end && me >= w.start) {
                continue;
            }
            let already_had_lexical = detail.matched_terms > 0;
            let is_today_only = w.start == date_ctx.today && w.end == date_ctx.today;
            let weight = if is_today_only {
                if already_had_lexical || non_date_content_empty {
                    0.75
                } else {
                    0.0
                }
            } else if is_narrow_window {
                if already_had_lexical || non_date_content_empty || in_bank_non_date_specific == 0 {
                    1.0
                } else {
                    0.35
                }
            } else if is_month_window
                && (already_had_lexical || non_date_content_empty || in_bank_non_date_specific == 0)
            {
                0.85
            } else if already_had_lexical || non_date_content_empty {
                0.75
            } else {
                0.0
            };
            if weight <= 0.0 {
                continue;
            }
            detail.raw_score += weight * idf * tf_sat;
            detail.norm_score += weight * (idf / bank.idf_max) * tf_sat;
            detail.matched_primary_field = true;
            if !already_had_lexical {
                detail.matched_terms += 1;
                detail.matched_non_cjk_bigram = true;
            }
        }
    }
}

fn score_query_on_bank_with_dates(
    raw_query: &str,
    cleaned_query: &str,
    entries: &[MemoryEntry],
    bank: &TokenizedBank,
    apply_specific_gate: bool,
    date_ctx: Option<&QueryDateContext>,
) -> (Vec<Bm25fDocDetail>, BTreeSet<String>) {
    let mut query_terms = crate::text_norm::expand_query_terms_for_corpus(
        cleaned_query,
        bank.effective,
        &bank.doc_df,
        bank.effective_doc_count,
    )
    .into_iter()
    .collect::<BTreeSet<_>>();
    for dt in crate::dates::extract_query_date_tokens(raw_query) {
        for tok in tokens_for_lang(&dt, bank.effective) {
            if bank.doc_df.contains_key(&tok) {
                query_terms.insert(tok);
            }
        }
    }
    let is_advice_q = is_open_recommendation_advice_query(raw_query);
    let is_framing_stem = |s: &str| -> bool {
        matches!(
            s,
            "recommend"
                | "suggest"
                | "option"
                | "options"
                | "idea"
                | "ideas"
                | "tip"
                | "tips"
                | "look"
                | "looking"
                | "great"
                | "good"
                | "best"
                | "some"
        )
    };
    let nick_pairs = expand_proper_nickname_synonyms(raw_query, bank);
    let mut weighted = query_terms
        .iter()
        .map(|t| {
            let w = if is_advice_q && is_framing_stem(t.as_str()) {
                0.12
            } else if matches!(t.as_str(), "recommend" | "suggest") && query_terms.len() >= 3 {
                0.35
            } else {
                1.0
            };
            (t.clone(), w)
        })
        .collect::<BTreeMap<_, _>>();
    for (nick, full_stem) in nick_pairs {
        let df_nick = bank.doc_df.get(&nick).copied().unwrap_or(0);
        let df_full = bank.doc_df.get(&full_stem).copied().unwrap_or(0);
        query_terms.insert(full_stem.clone());
        weighted.entry(full_stem).or_insert(1.0);
        if df_nick > 0 && df_full > df_nick {
            let idf_nick = (1.0
                + (bank.effective_doc_count as f64 - df_nick as f64 + 0.5)
                    / (df_nick as f64 + 0.5))
                .ln();
            let idf_full = (1.0
                + (bank.effective_doc_count as f64 - df_full as f64 + 0.5)
                    / (df_full as f64 + 0.5))
                .ln();
            if idf_nick > 0.0 {
                weighted.insert(nick, (idf_full / idf_nick).clamp(0.15, 1.0));
            }
        }
    }
    let mut details = score_weighted_terms_on_bank(&weighted, entries, bank, apply_specific_gate);
    if let Some(dctx) = date_ctx {
        apply_query_date_window_overlap(&mut details, bank, dctx);
    }
    (details, query_terms)
}

fn score_query_on_bank(
    query: &str,
    entries: &[MemoryEntry],
    bank: &TokenizedBank,
    apply_specific_gate: bool,
) -> (Vec<Bm25fDocDetail>, BTreeSet<String>) {
    score_query_on_bank_with_dates(query, query, entries, bank, apply_specific_gate, None)
}

fn bm25f_details_for_lang_with_overlay_and_corpus(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> Vec<Bm25fDocDetail> {
    if entries.is_empty() {
        return Vec::new();
    }
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let bank = build_tokenized_bank(entries, effective, corpus_size);
    score_query_on_bank(query, entries, &bank, true).0
}

fn is_generic_bridge_term(term: &str) -> bool {
    if term.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let has_ascii_alpha = term.bytes().any(|b| b.is_ascii_alphabetic());
    let has_ascii_digit = term.bytes().any(|b| b.is_ascii_digit());
    if term.is_ascii() && term.len() < 3 && !(has_ascii_alpha && has_ascii_digit) {
        return true;
    }
    if matches!(
        term,
        "的" | "了" | "吗" | "呢" | "吧" | "啊" | "呀" | "着"
    ) {
        return true;
    }
    let mut ch = term.chars();
    if let (Some(c1), Some(c2), None) = (ch.next(), ch.next(), ch.next()) {
        if matches!(
            c1,
            '一'
                | '两'
                | '二'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
                | '几'
                | '这'
                | '那'
                | '每'
                | '某'
                | '上'
                | '下'
                | '半'
        ) && matches!(
            c2,
            '个' | '台' | '件' | '次' | '条' | '张' | '份' | '套' | '双' | '位' | '种' | '款'
        ) {
            return true;
        }
    }
    matches!(
        term,
        "user"
            | "peopl"
            | "person"
            | "time"
            | "year"
            | "month"
            | "week"
            | "day"
            | "today"
            | "yesterday"
            | "tomorrow"
            | "life"
            | "feel"
            | "felt"
            | "happi"
            | "good"
            | "great"
            | "nice"
            | "new"
            | "plan"
            | "thing"
            | "make"
            | "made"
            | "like"
            | "love"
            | "enjoy"
            | "want"
            | "need"
            | "also"
            | "recent"
            | "start"
            | "work"
            | "home"
            | "friend"
            | "famili"
            | "时间"
            | "最近"
            | "喜欢"
            | "平时"
            | "计划"
            | "安排"
            | "送了"
            | "买了"
            | "去了"
            | "来了"
            | "放在"
            | "住在"
            | "作为"
            | "是在"
            | "有的"
            | "和我"
            | "和你"
            | "和他"
            | "和她"
            | "给我"
            | "给你"
            | "给他"
            | "给她"
            | "把它"
            | "把这"
            | "把那"
            | "这个"
            | "那个"
            | "什么"
            | "怎么"
            | "可以"
            | "需要"
            | "自己"
            | "我们"
            | "他们"
    )
}

fn is_generic_room_or_zone_bridge(term: &str) -> bool {
    matches!(
        term,
        "书房"
            | "客厅"
            | "主卧"
            | "次卧"
            | "卧室"
            | "厨房"
            | "阳台"
            | "卫生间"
            | "浴室"
            | "走廊"
            | "玄关"
            | "车库"
            | "家里"
            | "家中"
            | "公司"
            | "学校"
            | "医院"
            | "超市"
            | "周末"
            | "早上"
            | "晚上"
            | "下午"
            | "上午"
            | "每天"
            | "kitchen"
            | "bedroom"
            | "bathroom"
            | "living"
            | "garage"
            | "garden"
            | "office"
            | "school"
            | "morning"
            | "evening"
            | "weekend"
    )
}

fn extract_proper_or_code_terms(text: &str, lang: Option<Lang>) -> BTreeSet<String> {
    let mut out = crate::text_norm::extract_alnum_identifiers(text);
    for (idx, word) in text.split_whitespace().enumerate() {
        let trimmed = word.trim_matches(|c: char| !c.is_alphanumeric());
        if idx > 0 && trimmed.chars().count() >= 3 {
            let mut chars = trimmed.chars();
            if let Some(first) = chars.next() {
                if first.is_uppercase() && chars.any(char::is_lowercase) {
                    for tok in tokens_for_lang(trimmed, lang) {
                        out.insert(tok);
                    }
                }
            }
        }
    }
    out
}

pub fn bm25f_scores_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
) -> Vec<f64> {
    bm25f_details_for_lang(query, entries, lang)
        .into_iter()
        .map(|d| d.raw_score)
        .collect()
}

pub fn bm25f_scores_for_lang_with_corpus(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> Vec<f64> {
    bm25f_details_for_lang_with_overlay_and_corpus(query, entries, lang, corpus_size)
    .into_iter()
    .map(|d| d.raw_score)
    .collect()
}

pub fn rank(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
) -> Vec<MemoryEntry> {
    rank_for_lang(query, entries, hybrid, now, limit, None)
}

pub fn rank_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
    lang: Option<Lang>,
) -> Vec<MemoryEntry> {
    rank_for_lang_with_corpus(query, entries, hybrid, now, limit, lang, None)
}

pub fn rank_for_lang_with_corpus(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> Vec<MemoryEntry> {
    let scores: Vec<f64> = bm25f_details_for_lang_with_overlay_and_corpus(query, entries, lang, corpus_size)
    .into_iter()
    .map(|d| d.raw_score)
    .collect();
    let mut ranked = entries
        .iter()
        .zip(scores)
        .filter_map(|(m, bm25)| {
            if bm25 <= 0.0 {
                return None;
            }
            let score = if hybrid {
                bm25 * (1.0 + FALLBACK_SCORE_BOOST * memory::normalized_hotness(m, now))
            } else {
                bm25
            };
            Some((m, score))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|(a, x), (b, y)| {
        y.total_cmp(x)
            .then_with(|| memory::compare(b, a, now))
            .then_with(|| a.id.cmp(&b.id))
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|(m, _)| m.clone())
        .collect()
}

pub fn rank_fallback_with_context_trace_for_lang(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    rank_fallback_with_context_trace_for_lang_with_corpus(
        query,
        context_query,
        entries,
        now,
        limit,
        lang,
        None,
    )
}

pub fn rank_fallback_with_context_trace_for_lang_with_corpus(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    rank_fallback_with_context_trace_for_lang_with_corpus_and_dates(
        query,
        context_query,
        entries,
        now,
        limit,
        lang,
        corpus_size,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn rank_fallback_with_context_trace_for_lang_with_corpus_and_dates(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
    explicit_date_ctx: Option<&QueryDateContext>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    rank_fallback_with_context_trace_for_lang_with_overlay_and_corpus_and_dates(
        query,
        context_query,
        entries,
        now,
        limit,
        lang,
        corpus_size,
        explicit_date_ctx,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_fallback_with_context_trace_for_lang_with_overlay_and_corpus_and_dates(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
    explicit_date_ctx: Option<&QueryDateContext>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let owned_date_ctx = if explicit_date_ctx.is_none() {
        resolve_default_query_date_context(query, now, effective)
    } else {
        None
    };
    let effective_date_ctx = explicit_date_ctx.or(owned_date_ctx.as_ref());
    let lexical_source = match effective_date_ctx {
        Some(dctx) => dctx.stripped_query.as_str(),
        None => query,
    };
    let cur_clean = crate::text_norm::strip_recall_followup_fillers(lexical_source, lang);
    let has_pronoun = crate::text_norm::has_implicit_pronoun(query, lang);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_clean = trimmed_ctx
        .map(|ctx| crate::text_norm::strip_recall_followup_fillers(ctx, lang))
        .unwrap_or_default();
    let effective_bank_size = corpus_size.unwrap_or(entries.len()).max(entries.len());
    let mut trace = FallbackRankTrace {
        branch: "empty",
        bank_size: effective_bank_size,
        idf_max: idf_max_for_bank(effective_bank_size),
        norm_cur_floor: NORM_CUR_FLOOR,
        norm_ctx_floor: NORM_CTX_FLOOR,
        has_pronoun,
        single_bigram_ctx_ratio: SINGLE_BIGRAM_CTX_RATIO,
        cur_filler_clean: cur_clean.clone(),
        ctx_filler_clean: ctx_clean.clone(),
        ..FallbackRankTrace::default()
    };
    if entries.is_empty() || limit == 0 {
        return (Vec::new(), trace);
    }
    let bank = build_tokenized_bank(entries, effective, corpus_size);
    let query_mode = classify_query_mode(query, effective);
    trace.query_mode = query_mode.as_str();

    let (cur_details, cur_query_terms) = if cur_clean.emptied {
        let mut details = vec![Bm25fDocDetail::default(); entries.len()];
        if let Some(dctx) = effective_date_ctx {
            apply_query_date_window_overlap(&mut details, &bank, dctx);
        }
        (details, BTreeSet::new())
    } else {
        score_query_on_bank_with_dates(
            query,
            &cur_clean.cleaned_query,
            entries,
            &bank,
            true,
            effective_date_ctx,
        )
    };
    let cur_clean_token_count = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang(&cur_clean.cleaned_query, lang)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    trace.cur_clean_token_count = cur_clean_token_count;
    let ctx_details = trimmed_ctx.map(|raw_ctx| {
        let effective_ctx = if ctx_clean.emptied {
            raw_ctx
        } else {
            ctx_clean.cleaned_query.as_str()
        };
        score_query_on_bank(effective_ctx, entries, &bank, true).0
    });

    if let Some(best_cur) = cur_details.iter().max_by(|a, b| {
        a.norm_score
            .total_cmp(&b.norm_score)
            .then_with(|| a.raw_score.total_cmp(&b.raw_score))
    }) {
        trace.max_cur_raw = best_cur.raw_score;
        trace.max_cur_norm = best_cur.norm_score;
        trace.best_cur_matched_terms = best_cur.matched_terms;
        trace.best_cur_only_single_cjk_bigram =
            best_cur.matched_terms == 1 && !best_cur.matched_non_cjk_bigram;
    }
    if let Some(ref ctx_vec) = ctx_details {
        if let Some(best_ctx) = ctx_vec.iter().max_by(|a, b| {
            a.norm_score
                .total_cmp(&b.norm_score)
                .then_with(|| a.raw_score.total_cmp(&b.raw_score))
        }) {
            trace.max_ctx_raw = best_ctx.raw_score;
            trace.max_ctx_norm = best_ctx.norm_score;
            trace.best_ctx_matched_terms = best_ctx.matched_terms;
        }
    }

    let intersection_count = if let Some(ref ctx_vec) = ctx_details {
        (0..entries.len())
            .filter(|&i| cur_details[i].raw_score > 0.0 && ctx_vec[i].norm_score >= NORM_CTX_FLOOR)
            .count()
    } else {
        0
    };
    trace.intersection_count = intersection_count;

    let weak_single_bigram = trace.best_cur_only_single_cjk_bigram
        && (trace.max_cur_norm < SINGLE_BIGRAM_WEAK_NORM_CEILING
            || (has_pronoun && cur_clean_token_count >= 3));
    let single_bigram_override = trace.max_cur_norm >= NORM_CUR_FLOOR
        && weak_single_bigram
        && (has_pronoun
            || (cur_clean_token_count <= 6
                && (cur_clean_token_count >= 2 || !cur_clean.matched_fillers.is_empty())))
        && intersection_count == 0
        && trace.max_ctx_norm >= NORM_CTX_FLOOR
        && trace.best_ctx_matched_terms >= 2
        && trace.max_ctx_norm >= SINGLE_BIGRAM_CTX_RATIO * trace.max_cur_norm;
    trace.single_bigram_override = single_bigram_override;

    let pronoun_zero_intersection_override = has_pronoun
        && intersection_count == 0
        && trace.max_cur_norm >= NORM_CUR_FLOOR
        && trace.max_cur_norm < 0.42
        && cur_clean_token_count <= CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS
        && trace.max_ctx_norm >= CTX_PRONOUN_ZERO_INTERSECT_MIN_CTX_NORM
        && trace.max_ctx_norm >= 1.6 * trace.max_cur_norm
        && trace.best_ctx_matched_terms >= 2;
    trace.pronoun_zero_intersection_override = pronoun_zero_intersection_override;

    let base_short_elliptical_fallback = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query)
    {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 1
    };
    let blocked_standalone_entity = !has_pronoun
        && cur_clean.matched_fillers.is_empty()
        && (!crate::text_norm::extract_alnum_identifiers(&cur_clean.cleaned_query).is_empty()
            || (effective != Some(Lang::De)
                && query
                    .split_whitespace()
                    .skip(1)
                    .any(|w| {
                        let clean = w.trim_matches(|c: char| !c.is_alphabetic());
                        clean.chars().count() >= 3 && is_titlecase_word(clean)
                    })));
    let is_short_elliptical_fallback =
        base_short_elliptical_fallback && !blocked_standalone_entity;
    let is_short_elliptical_intersect = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 2
    };
    let is_pure_noise = crate::private_policy::rules().is_ok_and(|p| p.noise_only(query));
    let allow_context_fallback = !is_pure_noise
        && (cur_clean.emptied
            || has_pronoun
            || is_short_elliptical_fallback
            || single_bigram_override
            || pronoun_zero_intersection_override);
    let ctx_norm_denom = trace.max_ctx_norm.max(1.0);
    let query_codes = if !has_pronoun && !is_short_elliptical_fallback && !cur_clean.emptied {
        crate::text_norm::extract_alnum_identifiers(&cur_clean.cleaned_query)
    } else {
        BTreeSet::new()
    };

    let is_wide_mode = query_mode.is_enumeration || query_mode.is_disjunctive_comparison;

    let (mut ranked, rel_cutoff, effective_limit, branch) = if trace.max_cur_norm >= NORM_CUR_FLOOR
        && !single_bigram_override
        && !pronoun_zero_intersection_override
    {
        if (has_pronoun || is_short_elliptical_intersect) && intersection_count > 0 {
            if let Some(ctx_vec) = ctx_details.as_ref() {
                let items = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, m)| {
                        let cur = &cur_details[i];
                        let ctx = &ctx_vec[i];
                        if cur.raw_score <= 0.0 || ctx.norm_score < NORM_CTX_FLOOR {
                            return None;
                        }
                        let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                        let hotness_u = memory::normalized_hotness(m, now);
                        let score = cur.raw_score
                            * (1.0 + CTX_INTERSECT_BOOST * ctx_ratio)
                            * (1.0 + FALLBACK_SCORE_BOOST * hotness_u);
                        Some((i, m, score, cur.clone(), ctx.clone(), hotness_u))
                    })
                    .collect::<Vec<_>>();
                (
                    items,
                    FALLBACK_RELATIVE_CUTOFF,
                    limit,
                    "current_context_intersect",
                )
            } else {
                (Vec::new(), FALLBACK_RELATIVE_CUTOFF, limit, "current_miss")
            }
        } else {
            let floor = if is_wide_mode { 0.22 } else { NORM_CUR_FLOOR };
            let allow_ctx_boost_in_primary = has_pronoun || is_short_elliptical_intersect;
            let items = entries
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    let cur = &cur_details[i];
                    let disjoint_code = !query_codes.is_empty()
                        && memory_has_disjoint_alnum_code(&query_codes, m);
                    let code_damping = if disjoint_code {
                        if cur.matched_terms < 2 {
                            return None;
                        }
                        0.45
                    } else {
                        1.0
                    };
                    if cur.raw_score <= 0.0 || cur.norm_score * code_damping < floor {
                        return None;
                    }
                    let ctx = ctx_details
                        .as_ref()
                        .map_or_else(Bm25fDocDetail::default, |v| v[i].clone());
                    let hotness_u = memory::normalized_hotness(m, now);
                    let base_raw = cur.raw_score * code_damping;
                    let score = if allow_ctx_boost_in_primary {
                        let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                        base_raw
                            * (1.0 + 0.15 * ctx_ratio)
                            * (1.0 + FALLBACK_SCORE_BOOST * hotness_u)
                    } else {
                        base_raw * (1.0 + FALLBACK_SCORE_BOOST * hotness_u)
                    };
                    Some((i, m, score, cur.clone(), ctx, hotness_u))
                })
                .collect::<Vec<_>>();
            let cutoff_ratio = if is_wide_mode {
                0.22
            } else {
                FALLBACK_RELATIVE_CUTOFF
            };
            (items, cutoff_ratio, limit, "current_primary")
        }
    } else if allow_context_fallback {
        if let Some(ref ctx_vec) = ctx_details {
            let items = entries
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    let ctx = &ctx_vec[i];
                    if ctx.norm_score < NORM_CTX_FLOOR || ctx.raw_score <= 0.0 {
                        return None;
                    }
                    let cur = cur_details[i].clone();
                    let b_eff = 0.5 * ctx.raw_score;
                    let hotness_u = memory::normalized_hotness(m, now);
                    let score = b_eff * (1.0 + FALLBACK_SCORE_BOOST * hotness_u);
                    Some((i, m, score, cur, ctx.clone(), hotness_u))
                })
                .collect::<Vec<_>>();
            (
                items,
                FALLBACK_CONTEXT_RELATIVE_CUTOFF,
                limit.min(2),
                "context_fallback",
            )
        } else {
            let mut advice_sel = Vec::new();
            if supplement_standing_preferences_for_advice(query, entries, &mut advice_sel, limit, now) > 0 {
                trace.branch = "standing_preference_profile";
                trace.post_cutoff_count = advice_sel.len();
                return (advice_sel, trace);
            }
            return (Vec::new(), trace);
        }
    } else {
        let mut advice_sel = Vec::new();
        if supplement_standing_preferences_for_advice(query, entries, &mut advice_sel, limit, now) > 0 {
            trace.branch = "standing_preference_profile";
            trace.post_cutoff_count = advice_sel.len();
            return (advice_sel, trace);
        }
        trace.branch = "current_miss";
        return (Vec::new(), trace);
    };

    trace.branch = branch;
    trace.relative_cutoff_ratio = rel_cutoff;
    trace.effective_limit = effective_limit;

    ranked.sort_by(|(_, a, x, _, _, _), (_, b, y, _, _, _)| {
        y.total_cmp(x)
            .then_with(|| memory::compare(b, a, now))
            .then_with(|| a.id.cmp(&b.id))
    });
    trace.pre_cutoff_count = ranked.len();
    let Some(&(_, _, top_score, _, _, _)) = ranked.first() else {
        let mut advice_sel = Vec::new();
        if supplement_standing_preferences_for_advice(query, entries, &mut advice_sel, limit, now) > 0 {
            trace.branch = "standing_preference_profile";
            trace.post_cutoff_count = advice_sel.len();
            return (advice_sel, trace);
        }
        trace.branch = "empty";
        return (Vec::new(), trace);
    };
    let cutoff = top_score * rel_cutoff;
    trace.top_hybrid_score = top_score;
    trace.effective_cutoff_score = cutoff;

    let salient_query_terms: BTreeSet<String> = cur_query_terms
        .iter()
        .filter(|t| {
            let p_df = bank.primary_df.get(*t).copied().unwrap_or(0);
            let df = if p_df > 0 {
                p_df
            } else {
                bank.doc_df.get(*t).copied().unwrap_or(0)
            };
            df > 0 && (bank.effective_doc_count < 12 || df * 4 <= bank.effective_doc_count)
        })
        .cloned()
        .collect();
    let is_open_advice = is_open_recommendation_advice_query(query);
    let top1_cur_ref = &ranked[0].3;
    let top1_covers_all_salient = !is_wide_mode
        && !is_open_advice
        && !salient_query_terms.is_empty()
        && salient_query_terms
            .iter()
            .all(|t| top1_cur_ref.matched_term_set.contains(t))
        && top1_cur_ref.matched_terms >= 2
        && top1_cur_ref.norm_score >= 0.72;
    let max_multi_slot_relax_additions: usize = if top1_covers_all_salient {
        3
    } else {
        usize::MAX
    };
    let mut multi_slot_relax_added = 0usize;
    let mut covered_salient: BTreeSet<String> = BTreeSet::new();

    let mut selected: Vec<MemoryEntry> = Vec::new();
    let mut selected_indices: Vec<usize> = Vec::new();
    let mut selected_ids: BTreeSet<String> = BTreeSet::new();
    let mut dropped_by_cutoff = 0usize;
    let mut top_candidates = Vec::new();
    for (idx, m, s, cur, ctx, hotness_u) in &ranked {
        let passes_cutoff = *s >= cutoff;
        let raw_multi_slot_relax = !passes_cutoff
            && branch == "current_primary"
            && effective_limit >= 6
            && *s >= top_score * 0.24
            && ((cur.matched_primary_field && cur.norm_score >= 0.20)
                || (cur.matched_terms >= 2 && cur.norm_score >= 0.24)
                || cur.norm_score >= 0.36);
        let multi_slot_relax =
            raw_multi_slot_relax && multi_slot_relax_added < max_multi_slot_relax_additions;
        let complementary_rescue = !passes_cutoff
            && !multi_slot_relax
            && branch == "current_primary"
            && !is_wide_mode
            && selected.len() < effective_limit
            && cur.norm_score >= 0.30
            && *s >= top_score * 0.22
            && cur
                .matched_term_set
                .iter()
                .any(|t| salient_query_terms.contains(t) && !covered_salient.contains(t));
        if !passes_cutoff && !multi_slot_relax && !complementary_rescue {
            dropped_by_cutoff += 1;
        }
        let kept = (passes_cutoff || multi_slot_relax || complementary_rescue)
            && selected.len() < effective_limit;
        if top_candidates.len() < 5 {
            top_candidates.push(FallbackCandidateScoreTrace {
                id: m.id.clone(),
                cur_raw: cur.raw_score,
                cur_norm: cur.norm_score,
                ctx_raw: ctx.raw_score,
                ctx_norm: ctx.norm_score,
                hotness_u: *hotness_u,
                hybrid_score: *s,
                matched_cur_terms: cur.matched_terms,
                matched_ctx_terms: ctx.matched_terms,
                kept,
            });
        }
        if kept {
            if multi_slot_relax {
                multi_slot_relax_added += 1;
            }
            for t in &cur.matched_term_set {
                if salient_query_terms.contains(t) {
                    covered_salient.insert(t.clone());
                }
            }
            selected.push((*m).clone());
            selected_indices.push(*idx);
            selected_ids.insert(m.id.clone());
        }
    }
    let primary_1hop_ids = selected_ids.clone();

    if branch == "current_primary"
        && query_mode.is_enumeration
        && bank.effective_doc_count <= 16
        && selected.len() < effective_limit
        && !selected_indices.is_empty()
    {
        let anchor_idx = selected_indices[0];
        let topic_high_df: Vec<&String> = cur_query_terms
            .iter()
            .filter(|t| {
                let df = bank.doc_df.get(*t).copied().unwrap_or(0);
                df * 2 > bank.effective_doc_count
                    && (bank.text_docs[anchor_idx].contains(*t)
                        || bank.trigger_docs[anchor_idx].contains(*t))
            })
            .collect();
        if !topic_high_df.is_empty() {
            for (i, m) in entries.iter().enumerate() {
                if selected.len() >= effective_limit {
                    break;
                }
                if selected_ids.contains(&m.id) {
                    continue;
                }
                if topic_high_df
                    .iter()
                    .any(|t| bank.text_docs[i].contains(*t) || bank.trigger_docs[i].contains(*t))
                {
                    selected.push(m.clone());
                    selected_indices.push(i);
                    selected_ids.insert(m.id.clone());
                }
            }
        }
    }

    if branch == "current_primary" && query_mode.is_disjunctive_comparison {
        if let Some((ref qa, ref qb)) = query_mode.disjunctive_subqueries {
            let da = score_query_on_bank(qa, entries, &bank, true).0;
            let db = score_query_on_bank(qb, entries, &bank, true).0;
            let mut rank_a: Vec<(usize, f64)> = da
                .iter()
                .enumerate()
                .filter(|(_, d)| d.norm_score >= 0.25 && d.raw_score > 0.0)
                .map(|(i, d)| (i, d.raw_score))
                .collect();
            let mut rank_b: Vec<(usize, f64)> = db
                .iter()
                .enumerate()
                .filter(|(_, d)| d.norm_score >= 0.25 && d.raw_score > 0.0)
                .map(|(i, d)| (i, d.raw_score))
                .collect();
            rank_a.sort_by(|x, y| y.1.total_cmp(&x.1));
            rank_b.sort_by(|x, y| y.1.total_cmp(&x.1));
            if !rank_a.is_empty() && !rank_b.is_empty() {
                let mut interleaved: Vec<MemoryEntry> = Vec::new();
                let mut inter_ids: BTreeSet<String> = BTreeSet::new();
                let per_side = (effective_limit / 2).clamp(2, 3);
                for slot in 0..per_side {
                    if let Some(&(ia, _)) = rank_a.get(slot) {
                        if interleaved.len() < effective_limit
                            && inter_ids.insert(entries[ia].id.clone())
                        {
                            interleaved.push(entries[ia].clone());
                        }
                    }
                    if let Some(&(ib, _)) = rank_b.get(slot) {
                        if interleaved.len() < effective_limit
                            && inter_ids.insert(entries[ib].id.clone())
                        {
                            interleaved.push(entries[ib].clone());
                        }
                    }
                }
                for m in selected {
                    if interleaved.len() >= effective_limit {
                        break;
                    }
                    if inter_ids.insert(m.id.clone()) {
                        interleaved.push(m);
                    }
                }
                selected = interleaved;
                selected_ids = inter_ids;
                selected_indices = selected
                    .iter()
                    .filter_map(|m| entries.iter().position(|e| e.id == m.id))
                    .collect();
            }
        }
    }

    if branch == "current_primary"
        && effective_limit >= 3
        && selected.len() < effective_limit
        && entries.len() >= 8
        && !selected_indices.is_empty()
    {
        let top1_idx = selected_indices[0];
        let top1_detail = &cur_details[top1_idx];
        let top1_anchored = top1_detail.norm_score >= 0.45
            && top1_detail.matched_terms > 0
            && top1_detail.matched_term_set.iter().any(|t| {
                let p_df = bank.primary_df.get(t).copied().unwrap_or(0);
                let df = if p_df > 0 {
                    p_df
                } else {
                    bank.doc_df.get(t).copied().unwrap_or(0)
                };
                df > 0
                    && (bank.effective_doc_count < 12
                        || df * 100 <= bank.effective_doc_count * 35)
            });
        let q_in_sal: BTreeSet<String> = cur_query_terms
            .iter()
            .filter(|t| {
                let p_df = bank.primary_df.get(*t).copied().unwrap_or(0);
                let df = if p_df > 0 {
                    p_df
                } else {
                    bank.doc_df.get(*t).copied().unwrap_or(0)
                };
                df > 0
                    && (bank.effective_doc_count < 12
                        || df * 100 <= bank.effective_doc_count * 30)
            })
            .cloned()
            .collect();
        let u_res: BTreeSet<String> = q_in_sal
            .iter()
            .filter(|t| !top1_detail.matched_term_set.contains(*t))
            .cloned()
            .collect();
        let raw_q_toks: BTreeSet<String> = tokens_for_lang(query, effective).into_iter().collect();
        let has_unanswered_query_term = cur_query_terms
            .iter()
            .any(|t| !top1_detail.matched_term_set.contains(t))
            || raw_q_toks.iter().any(|t| {
                !is_generic_bridge_term(t)
                    && !bank.text_docs[top1_idx].contains(t)
                    && !bank.trigger_docs[top1_idx].contains(t)
            });
        let allow_explicit_entity_hop = top1_detail.norm_score >= 0.55 && has_unanswered_query_term;
        if top1_anchored && (!u_res.is_empty() || allow_explicit_entity_hop) {
            let max_bridge_df = ((bank.effective_doc_count as f64) * 0.12).floor() as usize;
            let max_bridge_df = max_bridge_df.max(2);
            let top1_proper_set = extract_proper_or_code_terms(&entries[top1_idx].text, effective);
            let mut top1_explicit_entities = BTreeSet::<String>::new();
            let mut bridge_scores = BTreeMap::<String, f64>::new();
            let anchor_take = if u_res.is_empty() { 1 } else { 2 };
            for (pos, &anchor_i) in selected_indices.iter().take(anchor_take).enumerate() {
                if cur_details[anchor_i].norm_score < 0.45 {
                    continue;
                }
                let proper_set = extract_proper_or_code_terms(&entries[anchor_i].text, effective);
                let text_set: BTreeSet<&str> =
                    bank.text_docs[anchor_i].iter().map(String::as_str).collect();
                let trig_set: BTreeSet<&str> = bank.trigger_docs[anchor_i]
                    .iter()
                    .map(String::as_str)
                    .collect();
                for cand in text_set.union(&trig_set) {
                    let cand_str = *cand;
                    if cur_query_terms.contains(cand_str) || is_generic_bridge_term(cand_str) {
                        continue;
                    }
                    let df = bank.doc_df.get(cand_str).copied().unwrap_or(0);
                    if df < 2 || df > max_bridge_df {
                        continue;
                    }
                    if pos == 0 && allow_explicit_entity_hop && text_set.contains(cand_str) {
                        let p_df = bank.primary_df.get(cand_str).copied().unwrap_or(0);
                        if (2..=5).contains(&p_df)
                            && p_df <= max_bridge_df
                            && !is_generic_room_or_zone_bridge(cand_str)
                        {
                            top1_explicit_entities.insert(cand_str.to_owned());
                        }
                    }
                    let idf = (1.0
                        + (bank.effective_doc_count as f64 - df as f64 + 0.5) / (df as f64 + 0.5))
                        .ln();
                    let field_w = if text_set.contains(cand_str) {
                        1.25
                    } else {
                        0.0
                    } + if trig_set.contains(cand_str) {
                        0.75
                    } else {
                        0.0
                    };
                    let proper_w = if proper_set.contains(cand_str) {
                        1.35
                    } else {
                        1.0
                    };
                    let score = idf * field_w * proper_w;
                    let entry = bridge_scores.entry(cand_str.to_owned()).or_insert(0.0);
                    if score > *entry {
                        *entry = score;
                    }
                }
            }
            let mut ranked_bridges: Vec<(String, f64)> = bridge_scores.into_iter().collect();
            ranked_bridges.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let top_bridges: BTreeSet<String> = ranked_bridges
                .into_iter()
                .take(4)
                .map(|(t, _)| t)
                .collect();
            if !top_bridges.is_empty() {
                let mut q2_weights = BTreeMap::<String, f64>::new();
                for b in &top_bridges {
                    let w = if top1_explicit_entities.contains(b) {
                        1.20
                    } else {
                        1.0
                    };
                    q2_weights.insert(b.clone(), w);
                }
                for r in &u_res {
                    q2_weights.insert(r.clone(), 1.3);
                }
                let hop2_details = score_weighted_terms_on_bank(&q2_weights, entries, &bank, false);
                let mut hop2_cands: Vec<(usize, f64, bool)> = hop2_details
                    .iter()
                    .enumerate()
                    .filter_map(|(i, d)| {
                        if selected_ids.contains(&entries[i].id) {
                            return None;
                        }
                        let disjoint_code = !query_codes.is_empty()
                            && memory_has_disjoint_alnum_code(&query_codes, &entries[i]);
                        let code_damping = if disjoint_code {
                            if d.matched_terms < 2 {
                                return None;
                            }
                            0.45
                        } else {
                            1.0
                        };
                        let eff_norm = d.norm_score * code_damping;
                        let eff_raw = d.raw_score * code_damping;
                        let hits_bridge =
                            d.matched_term_set.iter().any(|t| top_bridges.contains(t));
                        let hits_residual = !u_res.is_empty()
                            && d.matched_term_set
                                .iter()
                                .any(|t| u_res.contains(t) || q_in_sal.contains(t));
                        if hits_bridge && hits_residual && eff_norm >= 0.55 {
                            return Some((i, eff_raw, true));
                        }
                        if allow_explicit_entity_hop && eff_norm >= 0.48 {
                            let primary_entity_hits: Vec<&String> = top_bridges
                                .iter()
                                .filter(|b| {
                                    top1_explicit_entities.contains(*b)
                                        && (bank.text_docs[i].contains(*b)
                                            || bank.key_docs[i].contains(*b))
                                })
                                .collect();
                            let hits_proper_or_code = primary_entity_hits
                                .iter()
                                .any(|b| top1_proper_set.contains(*b));
                            if hits_proper_or_code
                                || (primary_entity_hits.len() >= 2 && eff_norm >= 0.52)
                            {
                                return Some((i, eff_raw, false));
                            }
                        }
                        None
                    })
                    .collect();
                hop2_cands.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.total_cmp(&a.1)));
                let hop2_budget = 2usize.min(effective_limit.saturating_sub(selected.len()));
                let mut added = 0usize;
                let mut non_residual_added = 0usize;
                for (hi, _, has_res) in hop2_cands {
                    if added >= hop2_budget {
                        break;
                    }
                    if !has_res && non_residual_added >= 1 {
                        continue;
                    }
                    let m = entries[hi].clone();
                    if selected_ids.insert(m.id.clone()) {
                        trace.hop2_ids.insert(m.id.clone());
                        selected.push(m);
                        added += 1;
                        if !has_res {
                            non_residual_added += 1;
                        }
                    }
                }
                if added > 0 {
                    trace.hop2_triggered = true;
                    trace.hop2_added_count = added;
                }
            }
        }
    }

    supplement_standing_preferences_for_advice(query, entries, &mut selected, effective_limit, now);
    if matches!(branch, "current_primary" | "current_context_intersect") {
        let mut unboosted_cur_order: Vec<usize> = (0..entries.len())
            .filter(|&i| cur_details[i].raw_score > 0.0)
            .collect();
        unboosted_cur_order.sort_by(|&ia, &ib| {
            cur_details[ib]
                .raw_score
                .total_cmp(&cur_details[ia].raw_score)
                .then_with(|| {
                    cur_details[ib]
                        .norm_score
                        .total_cmp(&cur_details[ia].norm_score)
                })
                .then_with(|| entries[ia].id.cmp(&entries[ib].id))
        });
        let top1_cur_raw = unboosted_cur_order
            .first()
            .map_or(0.0, |&i| cur_details[i].raw_score);
        for (rank_cur, &doc_idx) in unboosted_cur_order.iter().take(2).enumerate() {
            let id = &entries[doc_idx].id;
            if !primary_1hop_ids.contains(id) || !selected_ids.contains(id) {
                continue;
            }
            let cur = &cur_details[doc_idx];
            let rank_ok = rank_cur == 0
                || (rank_cur == 1
                    && cur.raw_score >= 0.70 * top1_cur_raw
                    && cur.norm_score >= 0.55);
            let field_ok = cur.matched_primary_field && cur.norm_score >= 0.48;
            let terms_ok =
                cur.matched_terms >= 2 || (cur.matched_non_cjk_bigram && cur.norm_score >= 0.52);
            if rank_ok && field_ok && terms_ok {
                trace.reinforced_ids.insert(id.clone());
            }
        }
    }
    trace.post_cutoff_count = selected.len();
    trace.dropped_by_relative_cutoff = dropped_by_cutoff;
    trace.top_candidates = top_candidates;
    (selected, trace)
}

#[derive(Debug, Clone)]
pub struct ContextFallbackCandidateTrace {
    pub turn_id: String,
    pub cur_raw: f64,
    pub cur_norm: f64,
    pub ctx_raw: f64,
    pub ctx_norm: f64,
    pub hybrid_score: f64,
    pub matched_cur_terms: usize,
    pub matched_ctx_terms: usize,
    pub kept: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ContextFallbackRankTrace {
    pub branch: &'static str,
    pub thread_turn_count: usize,
    pub candidate_pool_size: usize,
    pub cur_channel_count: usize,
    pub ctx_channel_count: usize,
    pub intersection_count: usize,
    pub idf_max: f64,
    pub norm_cur_floor: f64,
    pub norm_ctx_floor: f64,
    pub has_pronoun: bool,
    pub cur_clean_token_count: usize,
    pub max_cur_raw: f64,
    pub max_cur_norm: f64,
    pub best_cur_matched_terms: usize,
    pub best_cur_only_single_cjk_bigram: bool,
    pub max_ctx_raw: f64,
    pub max_ctx_norm: f64,
    pub best_ctx_matched_terms: usize,
    pub single_bigram_override: bool,
    pub pronoun_zero_intersection_override: bool,
    pub relative_cutoff_ratio: f64,
    pub top_hybrid_score: f64,
    pub effective_cutoff_score: f64,
    pub effective_limit: usize,
    pub pre_cutoff_count: usize,
    pub post_cutoff_count: usize,
    pub dropped_by_relative_cutoff: usize,
    pub cur_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub ctx_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub top_candidates: Vec<ContextFallbackCandidateTrace>,
}

fn memory_has_disjoint_alnum_code(query_codes: &BTreeSet<String>, entry: &MemoryEntry) -> bool {
    if entry.is_kv_entry() || entry.text.len() > crate::contract::MEMORY_TEXT_BYTES {
        return false;
    }
    let mut doc_codes = crate::text_norm::extract_alnum_identifiers(&entry.text);
    for t in &entry.recall_triggers {
        doc_codes.extend(crate::text_norm::extract_alnum_identifiers(t));
    }
    !doc_codes.is_empty() && query_codes.is_disjoint(&doc_codes)
}

fn turn_has_disjoint_alnum_code(query_codes: &BTreeSet<String>, turn: &Turn) -> bool {
    let mut doc_codes = BTreeSet::new();
    for m in &turn.messages {
        if m.input.role == Role::Tool {
            continue;
        }
        doc_codes.extend(crate::text_norm::extract_alnum_identifiers(&m.input.content));
    }
    !doc_codes.is_empty() && query_codes.is_disjoint(&doc_codes)
}

fn non_empty_average_length(docs: &[Vec<String>], floor: f64) -> f64 {
    let mut sum = 0usize;
    let mut count = 0usize;
    for d in docs {
        if !d.is_empty() {
            sum += d.len();
            count += 1;
        }
    }
    if count == 0 {
        floor
    } else {
        (sum as f64 / count as f64).max(floor)
    }
}


fn bm25f_turn_details_for_lang_with_overlay(
    query: &str,
    turns: &[Turn],
    thread_turn_count: usize,
    lang: Option<Lang>,
) -> Vec<Bm25fDocDetail> {
    if turns.is_empty() {
        return Vec::new();
    }
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let query_terms = tokens_for_lang(query, effective)
        .into_iter()
        .collect::<BTreeSet<_>>();
    if query_terms.is_empty() {
        return vec![Bm25fDocDetail::default(); turns.len()];
    }
    let mut user_docs = Vec::with_capacity(turns.len());
    let mut asst_docs = Vec::with_capacity(turns.len());
    let mut tool_docs = Vec::with_capacity(turns.len());
    for turn in turns {
        let mut u = Vec::new();
        let mut a = Vec::new();
        let mut t = Vec::new();
        for m in &turn.messages {
            let toks = tokens_for_lang(&m.input.content, effective);
            match m.input.role {
                Role::User => u.extend(toks),
                Role::Assistant => a.extend(toks),
                Role::Tool => t.extend(toks),
            }
        }
        user_docs.push(u);
        asst_docs.push(a);
        tool_docs.push(t);
    }
    let avg_user = non_empty_average_length(&user_docs, 8.0);
    let avg_asst = non_empty_average_length(&asst_docs, 8.0);
    let avg_tool = non_empty_average_length(&tool_docs, 16.0);
    let effective_n = thread_turn_count.max(turns.len()).max(1);
    let idf_max = idf_max_for_bank(effective_n);
    let frequencies = query_terms
        .iter()
        .map(|term| {
            let df = (0..turns.len())
                .filter(|&i| {
                    user_docs[i].contains(term)
                        || asst_docs[i].contains(term)
                        || tool_docs[i].contains(term)
                })
                .count();
            (term, df)
        })
        .collect::<BTreeMap<_, _>>();

    (0..turns.len())
        .map(|i| {
            let mut detail = Bm25fDocDetail::default();
            for (term, df) in &frequencies {
                if *df == 0 {
                    continue;
                }
                let u_tf = user_docs[i].iter().filter(|t| *t == *term).count() as f64;
                let a_tf = asst_docs[i].iter().filter(|t| *t == *term).count() as f64;
                let t_tf = tool_docs[i].iter().filter(|t| *t == *term).count() as f64;
                let ntf_u = if u_tf == 0.0 {
                    0.0
                } else {
                    u_tf / (1.0 - CTX_B_USER + CTX_B_USER * user_docs[i].len() as f64 / avg_user)
                };
                let ntf_a = if a_tf == 0.0 {
                    0.0
                } else {
                    a_tf / (1.0 - CTX_B_ASST + CTX_B_ASST * asst_docs[i].len() as f64 / avg_asst)
                };
                let ntf_t = if t_tf == 0.0 {
                    0.0
                } else {
                    t_tf / (1.0 - CTX_B_TOOL + CTX_B_TOOL * tool_docs[i].len() as f64 / avg_tool)
                };
                let ftf = CTX_W_USER * ntf_u + CTX_W_ASST * ntf_a + CTX_W_TOOL * ntf_t;
                if ftf == 0.0 {
                    continue;
                }
                let eff_df = (*df).min(effective_n) as f64;
                let idf = (1.0 + (effective_n as f64 - eff_df + 0.5) / (eff_df + 0.5)).ln();
                let tf_sat = ftf * (K1 + 1.0) / (ftf + K1);
                detail.raw_score += idf * tf_sat;
                detail.norm_score += (idf / idf_max) * tf_sat;
                detail.matched_terms += 1;
                if !is_cjk_bigram(term) {
                    detail.matched_non_cjk_bigram = true;
                }
            }
            detail
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn rank_context_turns_fallback_with_trace(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    rank_context_turns_fallback_with_trace_and_headroom(
        raw_query,
        stripped_query,
        context_query,
        antecedent_turn_ids,
        cur_turns,
        ctx_turns,
        thread_turn_count,
        max_turns,
        0,
        lang,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn rank_context_turns_fallback_with_trace_and_headroom(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    dedup_headroom: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    let (selected, trace) = rank_context_turns_fallback_with_trace_with_overlay_and_headroom(
        raw_query,
        stripped_query,
        context_query,
        antecedent_turn_ids,
        cur_turns,
        ctx_turns,
        thread_turn_count,
        max_turns,
        dedup_headroom,
        lang,
    );
    (selected, trace)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_context_turns_fallback_with_trace_with_overlay_and_headroom(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    dedup_headroom: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    let cur_clean = crate::text_norm::strip_recall_followup_fillers(stripped_query, lang);
    let has_pronoun = crate::text_norm::has_implicit_pronoun(raw_query, lang);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_clean = trimmed_ctx
        .map(|ctx| {
            crate::text_norm::strip_recall_followup_fillers(ctx, lang)
        })
        .unwrap_or_default();

    let cur_channel_count = cur_turns.len();
    let ctx_channel_count = ctx_turns.len();
    let mut seen_ids = BTreeSet::new();
    let mut candidates = Vec::with_capacity(cur_channel_count + ctx_channel_count);
    for t in cur_turns {
        if seen_ids.insert(t.turn_id.clone()) {
            candidates.push(t);
        }
    }
    for t in ctx_turns {
        if seen_ids.insert(t.turn_id.clone()) {
            candidates.push(t);
        }
    }

    let effective_n = thread_turn_count.max(candidates.len()).max(1);
    let cur_clean_token_count = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang(&cur_clean.cleaned_query, lang)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };

    let mut trace = ContextFallbackRankTrace {
        branch: if cur_clean.emptied { "empty" } else { "current_miss" },
        thread_turn_count,
        candidate_pool_size: candidates.len(),
        cur_channel_count,
        ctx_channel_count,
        idf_max: idf_max_for_bank(effective_n),
        norm_cur_floor: NORM_CUR_FLOOR,
        norm_ctx_floor: NORM_CTX_FLOOR,
        has_pronoun,
        cur_clean_token_count,
        cur_filler_clean: cur_clean.clone(),
        ctx_filler_clean: ctx_clean.clone(),
        ..ContextFallbackRankTrace::default()
    };

    if candidates.is_empty() || max_turns == 0 {
        return (Vec::new(), trace);
    }

    let cur_details = if cur_clean.emptied {
        vec![Bm25fDocDetail::default(); candidates.len()]
    } else {
        bm25f_turn_details_for_lang_with_overlay(&cur_clean.cleaned_query, &candidates, effective_n, lang)
    };
    let ctx_details = trimmed_ctx.map(|raw_ctx| {
        let effective_ctx = if ctx_clean.emptied {
            raw_ctx
        } else {
            ctx_clean.cleaned_query.as_str()
        };
        bm25f_turn_details_for_lang_with_overlay(effective_ctx, &candidates, effective_n, lang)
    });

    let exclude_antecedent_for_ctx = ctx_details.as_ref().is_some_and(|ctx_vec| {
        candidates.iter().enumerate().any(|(i, t)| {
            !antecedent_turn_ids.contains(&t.turn_id) && ctx_vec[i].norm_score >= NORM_CTX_FLOOR
        })
    });
    let is_ctx_eligible = |idx: usize| -> bool {
        !exclude_antecedent_for_ctx || !antecedent_turn_ids.contains(&candidates[idx].turn_id)
    };

    if let Some(best_cur) = cur_details.iter().max_by(|a, b| {
        a.norm_score
            .total_cmp(&b.norm_score)
            .then_with(|| a.raw_score.total_cmp(&b.raw_score))
    }) {
        trace.max_cur_raw = best_cur.raw_score;
        trace.max_cur_norm = best_cur.norm_score;
        trace.best_cur_matched_terms = best_cur.matched_terms;
        trace.best_cur_only_single_cjk_bigram =
            best_cur.matched_terms == 1 && !best_cur.matched_non_cjk_bigram;
    }
    if let Some(ref ctx_vec) = ctx_details {
        if let Some(best_ctx) = ctx_vec
            .iter()
            .enumerate()
            .filter(|(i, _)| is_ctx_eligible(*i))
            .map(|(_, d)| d)
            .max_by(|a, b| {
                a.norm_score
                    .total_cmp(&b.norm_score)
                    .then_with(|| a.raw_score.total_cmp(&b.raw_score))
            })
        {
            trace.max_ctx_raw = best_ctx.raw_score;
            trace.max_ctx_norm = best_ctx.norm_score;
            trace.best_ctx_matched_terms = best_ctx.matched_terms;
        }
    }

    let intersection_count = if let Some(ref ctx_vec) = ctx_details {
        (0..candidates.len())
            .filter(|&i| {
                is_ctx_eligible(i)
                    && cur_details[i].raw_score > 0.0
                    && ctx_vec[i].norm_score >= NORM_CTX_FLOOR
            })
            .count()
    } else {
        0
    };
    trace.intersection_count = intersection_count;

    let weak_single_bigram = trace.best_cur_only_single_cjk_bigram
        && (trace.max_cur_norm < SINGLE_BIGRAM_WEAK_NORM_CEILING
            || (has_pronoun && cur_clean_token_count >= 3));
    let single_bigram_override = trace.max_cur_norm >= NORM_CUR_FLOOR
        && weak_single_bigram
        && (has_pronoun
            || (cur_clean_token_count <= 6
                && (cur_clean_token_count >= 2 || !cur_clean.matched_fillers.is_empty())))
        && intersection_count == 0
        && trace.max_ctx_norm >= NORM_CTX_FLOOR
        && trace.best_ctx_matched_terms >= 2
        && trace.max_ctx_norm >= SINGLE_BIGRAM_CTX_RATIO * trace.max_cur_norm;
    trace.single_bigram_override = single_bigram_override;

    let pronoun_zero_intersection_override = has_pronoun
        && intersection_count == 0
        && trace.max_cur_norm >= NORM_CUR_FLOOR
        && cur_clean_token_count <= CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS
        && trace.max_ctx_norm >= CTX_PRONOUN_ZERO_INTERSECT_MIN_CTX_NORM
        && trace.best_ctx_matched_terms >= 2;
    trace.pronoun_zero_intersection_override = pronoun_zero_intersection_override;

    let is_short_elliptical_fallback = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 1
    };
    let is_short_elliptical_intersect = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 2
    };
    let non_antecedent_cur_hit = cur_details.iter().enumerate().any(|(i, d)| {
        !antecedent_turn_ids.contains(&candidates[i].turn_id) && d.norm_score >= NORM_CUR_FLOOR
    });
    let antecedent_only_cur_echo = !non_antecedent_cur_hit
        && trace.max_cur_norm >= NORM_CUR_FLOOR
        && (has_pronoun || is_short_elliptical_intersect)
        && trace.max_ctx_norm >= NORM_CTX_FLOOR;
    let is_pure_noise = crate::private_policy::rules().is_ok_and(|p| p.noise_only(raw_query));
    let allow_context_fallback = !is_pure_noise
        && (cur_clean.emptied
            || has_pronoun
            || is_short_elliptical_fallback
            || single_bigram_override
            || pronoun_zero_intersection_override
            || antecedent_only_cur_echo);
    let ctx_norm_denom = trace.max_ctx_norm.max(1.0);
    let query_codes = if !has_pronoun && !is_short_elliptical_fallback && !cur_clean.emptied {
        crate::text_norm::extract_alnum_identifiers(&cur_clean.cleaned_query)
    } else {
        BTreeSet::new()
    };

    let (mut ranked, rel_cutoff, effective_limit, branch) = if trace.max_cur_norm >= NORM_CUR_FLOOR
        && !single_bigram_override
        && !pronoun_zero_intersection_override
        && !antecedent_only_cur_echo
    {
        if (has_pronoun || is_short_elliptical_intersect) && intersection_count > 0 {
            if let Some(ctx_vec) = ctx_details.as_ref() {
                let items = candidates
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        if !is_ctx_eligible(i) {
                            return None;
                        }
                        let cur = &cur_details[i];
                        let ctx = &ctx_vec[i];
                        if cur.raw_score <= 0.0 || ctx.norm_score < NORM_CTX_FLOOR {
                            return None;
                        }
                        let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                        let score = cur.raw_score * (1.0 + CTX_INTERSECT_BOOST * ctx_ratio);
                        Some((i, t, score, cur.clone(), ctx.clone()))
                    })
                    .collect::<Vec<_>>();
                (
                    items,
                    FALLBACK_RELATIVE_CUTOFF,
                    max_turns,
                    "current_context_intersect",
                )
            } else {
                (Vec::new(), FALLBACK_RELATIVE_CUTOFF, max_turns, "current_miss")
            }
        } else {
            let items = candidates
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    let cur = &cur_details[i];
                    let disjoint_code = !query_codes.is_empty()
                        && turn_has_disjoint_alnum_code(&query_codes, t);
                    let code_damping = if disjoint_code {
                        if cur.matched_terms < 2 {
                            return None;
                        }
                        0.45
                    } else {
                        1.0
                    };
                    if cur.raw_score <= 0.0 || cur.norm_score * code_damping < NORM_CUR_FLOOR {
                        return None;
                    }
                    let ctx = if is_ctx_eligible(i) {
                        ctx_details
                            .as_ref()
                            .map_or_else(Bm25fDocDetail::default, |v| v[i].clone())
                    } else {
                        Bm25fDocDetail::default()
                    };
                    let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                    let score = (cur.raw_score * code_damping) * (1.0 + CTX_PRIMARY_BOOST * ctx_ratio);
                    Some((i, t, score, cur.clone(), ctx))
                })
                .collect::<Vec<_>>();
            (items, FALLBACK_RELATIVE_CUTOFF, max_turns, "current_primary")
        }
    } else if allow_context_fallback {
        if let Some(ref ctx_vec) = ctx_details {
            let items = candidates
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    if !is_ctx_eligible(i) {
                        return None;
                    }
                    let ctx = &ctx_vec[i];
                    if ctx.raw_score <= 0.0 || ctx.norm_score < NORM_CTX_FLOOR {
                        return None;
                    }
                    let cur = cur_details[i].clone();
                    let score = 0.5 * ctx.raw_score;
                    Some((i, t, score, cur, ctx.clone()))
                })
                .collect::<Vec<_>>();
            (
                items,
                FALLBACK_CONTEXT_RELATIVE_CUTOFF,
                max_turns.min(3usize.saturating_add(dedup_headroom)),
                "context_fallback",
            )
        } else {
            trace.branch = "empty";
            return (Vec::new(), trace);
        }
    } else {
        trace.branch = "current_miss";
        return (Vec::new(), trace);
    };

    trace.branch = branch;
    trace.relative_cutoff_ratio = rel_cutoff;
    trace.effective_limit = effective_limit;

    let turn_last_seq = |t: &Turn| t.messages.last().map_or(0, |m| m.seq);
    ranked.sort_by(|(_, a, x, _, _), (_, b, y, _, _)| {
        y.total_cmp(x)
            .then_with(|| b.completed_at_ms.cmp(&a.completed_at_ms))
            .then_with(|| turn_last_seq(b).cmp(&turn_last_seq(a)))
            .then_with(|| a.turn_id.cmp(&b.turn_id))
    });
    trace.pre_cutoff_count = ranked.len();
    let Some(&(_, _, top_score, _, _)) = ranked.first() else {
        trace.branch = if cur_clean.emptied {
            "empty"
        } else {
            "current_miss"
        };
        return (Vec::new(), trace);
    };
    let cutoff = top_score * rel_cutoff;
    trace.top_hybrid_score = top_score;
    trace.effective_cutoff_score = cutoff;

    let mut selected = Vec::new();
    let mut dropped_by_cutoff = 0usize;
    let mut top_candidates = Vec::new();
    for (_, t, s, cur, ctx) in ranked {
        let passes_cutoff = s >= cutoff;
        if !passes_cutoff {
            dropped_by_cutoff += 1;
        }
        let kept = passes_cutoff && selected.len() < effective_limit;
        if top_candidates.len() < 5 {
            top_candidates.push(ContextFallbackCandidateTrace {
                turn_id: t.turn_id.clone(),
                cur_raw: cur.raw_score,
                cur_norm: cur.norm_score,
                ctx_raw: ctx.raw_score,
                ctx_norm: ctx.norm_score,
                hybrid_score: s,
                matched_cur_terms: cur.matched_terms,
                matched_ctx_terms: ctx.matched_terms,
                kept,
            });
        }
        if kept {
            selected.push(t.clone());
        }
    }
    trace.post_cutoff_count = selected.len();
    trace.dropped_by_relative_cutoff = dropped_by_cutoff;
    trace.top_candidates = top_candidates;
    (selected, trace)
}

#[allow(clippy::too_many_arguments)]
pub fn rerank_model_context_turns(
    raw_query: &str,
    stripped_query: &str,
    plan_keywords: &[String],
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    turns: Vec<Turn>,
    max_turns: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, bool) {
    if turns.is_empty() || max_turns == 0 {
        return (turns, false);
    }
    let cur_clean = crate::text_norm::strip_recall_followup_fillers(stripped_query, lang);
    let has_pronoun = crate::text_norm::has_implicit_pronoun(raw_query, lang);
    let cur_clean_token_count = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang(&cur_clean.cleaned_query, lang)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    let is_short_elliptical = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 2
    };
    let raw_folded = crate::text_norm::fold_for_search(raw_query);
    let resolved_from_context = plan_keywords.iter().any(|kw| {
        let f = crate::text_norm::fold_for_search(kw.trim());
        !f.is_empty() && !raw_folded.contains(&f)
    });
    let is_implicit_for_ctx = has_pronoun || cur_clean.emptied || is_short_elliptical;
    let is_implicit_for_antecedent =
        has_pronoun || cur_clean.emptied || (is_short_elliptical && resolved_from_context);

    let exclude_antecedent = is_implicit_for_antecedent
        && turns
            .iter()
            .any(|t| !antecedent_turn_ids.contains(&t.turn_id));
    let pool: Vec<Turn> = if exclude_antecedent {
        turns
            .into_iter()
            .filter(|t| !antecedent_turn_ids.contains(&t.turn_id))
            .collect()
    } else {
        turns
    };

    let effective_n = pool.len().max(16);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_details = if is_implicit_for_ctx {
        trimmed_ctx.map(|raw_ctx| {
            let clean = crate::text_norm::strip_recall_followup_fillers(raw_ctx, lang);
            let eff = if clean.emptied {
                raw_ctx
            } else {
                clean.cleaned_query.as_str()
            };
            bm25f_turn_details_for_lang_with_overlay(eff, &pool, effective_n, lang)
        })
    } else {
        None
    };

    let max_ctx_norm = ctx_details
        .as_ref()
        .map(|v| v.iter().map(|d| d.norm_score).fold(0.0_f64, f64::max))
        .unwrap_or(0.0);

    let turn_last_seq = |t: &Turn| t.messages.last().map_or(0, |m| m.seq);
    let plan_query = if !plan_keywords.is_empty() {
        plan_keywords.join(" ")
    } else if !cur_clean.emptied && cur_clean_token_count >= 2 {
        cur_clean.cleaned_query.clone()
    } else {
        if is_implicit_for_ctx && max_ctx_norm >= NORM_CTX_FLOOR {
            if let Some(ref cv) = ctx_details {
                let mut ctx_ranked: Vec<(usize, Turn, f64)> = pool
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        let c = &cv[i];
                        if c.raw_score <= 0.0 || c.norm_score < NORM_CTX_FLOOR {
                            None
                        } else {
                            Some((i, t, c.raw_score))
                        }
                    })
                    .collect();
                if !ctx_ranked.is_empty() {
                    ctx_ranked.sort_by(|(_, a, x), (_, b, y)| {
                        y.total_cmp(x)
                            .then_with(|| b.completed_at_ms.cmp(&a.completed_at_ms))
                            .then_with(|| turn_last_seq(b).cmp(&turn_last_seq(a)))
                            .then_with(|| a.turn_id.cmp(&b.turn_id))
                    });
                    let cutoff = ctx_ranked[0].2 * 0.55;
                    let selected = ctx_ranked
                        .into_iter()
                        .filter(|(_, _, s)| *s >= cutoff)
                        .take(max_turns)
                        .map(|(_, t, _)| t)
                        .collect();
                    return (selected, false);
                }
                return (Vec::new(), false);
            }
        }
        return (pool, false);
    };

    let plan_details =
        bm25f_turn_details_for_lang_with_overlay(&plan_query, &pool, effective_n, lang);
    let max_plan_norm = plan_details
        .iter()
        .map(|d| d.norm_score)
        .fold(0.0_f64, f64::max);
    let best_plan_terms = plan_details
        .iter()
        .map(|d| d.matched_terms)
        .max()
        .unwrap_or(0);
    if max_plan_norm < NORM_CUR_FLOOR {
        return (pool, false);
    }

    if has_pronoun
        && ctx_details.is_some()
        && max_ctx_norm < NORM_CTX_FLOOR
        && cur_clean_token_count <= CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS
        && !(max_plan_norm >= 0.45 && best_plan_terms >= 2)
    {
        return (Vec::new(), true);
    }

    let has_plan_ctx_intersect = ctx_details.as_ref().is_some_and(|cv| {
        (0..pool.len()).any(|i| {
            plan_details[i].raw_score > 0.0
                && plan_details[i].norm_score >= NORM_CUR_FLOOR
                && cv[i].norm_score >= NORM_CTX_FLOOR
        })
    });

    let ctx_denom = max_ctx_norm.max(1.0);
    let mut ranked: Vec<(usize, Turn, f64)> = pool
        .into_iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let pd = &plan_details[i];
            if pd.raw_score <= 0.0 || pd.norm_score < NORM_CUR_FLOOR {
                return None;
            }
            if has_plan_ctx_intersect {
                let cv = ctx_details.as_ref()?;
                if cv[i].norm_score < NORM_CTX_FLOOR {
                    return None;
                }
            }
            let boost = if let Some(ref cv) = ctx_details {
                let c = &cv[i];
                if c.norm_score >= NORM_CTX_FLOOR {
                    1.0 + CTX_INTERSECT_BOOST * (c.norm_score / ctx_denom).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            } else {
                1.0
            };
            Some((i, t, pd.raw_score * boost))
        })
        .collect();

    if ranked.is_empty() {
        return (Vec::new(), false);
    }

    ranked.sort_by(|(_, a, x), (_, b, y)| {
        y.total_cmp(x)
            .then_with(|| b.completed_at_ms.cmp(&a.completed_at_ms))
            .then_with(|| turn_last_seq(b).cmp(&turn_last_seq(a)))
            .then_with(|| a.turn_id.cmp(&b.turn_id))
    });

    let top_score = ranked[0].2;
    let cutoff_ratio = if is_implicit_for_ctx && max_ctx_norm >= NORM_CTX_FLOOR {
        0.55
    } else {
        0.50
    };
    let cutoff = top_score * cutoff_ratio;
    let selected = ranked
        .into_iter()
        .filter(|(_, _, s)| *s >= cutoff)
        .take(max_turns)
        .map(|(_, t, _)| t)
        .collect();
    (selected, false)
}

pub fn disambiguate(query: &str, selected: &mut Vec<MemoryEntry>, candidates: &[MemoryEntry]) {
    let empty = BTreeSet::new();
    disambiguate_with_protected(query, selected, candidates, &empty);
}

pub fn disambiguate_with_protected(
    query: &str,
    selected: &mut Vec<MemoryEntry>,
    candidates: &[MemoryEntry],
    protected_ids: &BTreeSet<String>,
) {
    let mentions = |part: &str| crate::text_norm::matches_word_boundary(query, part);
    selected.retain(|item| {
        if protected_ids.contains(&item.id) {
            return true;
        }
        let a = item.text.to_lowercase().chars().collect::<Vec<_>>();
        !candidates.iter().filter(|m| m.id != item.id).any(|other| {
            let Some((left, right)) =
                near_identical_substitution(&a.iter().collect::<String>(), &other.text)
            else {
                return false;
            };
            let left = left.as_str();
            let right = right.as_str();
            left.chars().count() >= 2
                && right.chars().count() >= 2
                && mentions(right)
                && !mentions(left)
        })
    });
}

pub(crate) fn near_identical_substitution(a: &str, b: &str) -> Option<(String, String)> {
    let a = a.to_lowercase().chars().collect::<Vec<_>>();
    let b = b.to_lowercase().chars().collect::<Vec<_>>();
    let mut prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let is_latin_word =
        |c: &char| c.is_alphanumeric() && !crate::text_norm::is_cjk_char(*c);
    let raw_left_has_latin = a[prefix..a.len() - suffix].iter().any(is_latin_word);
    let raw_right_has_latin = b[prefix..b.len() - suffix].iter().any(is_latin_word);
    if raw_left_has_latin || raw_right_has_latin {
        while prefix > 0 && is_latin_word(&a[prefix - 1]) {
            prefix -= 1;
        }
        while suffix > 0
            && a.len() - suffix >= prefix
            && b.len() - suffix >= prefix
            && is_latin_word(&a[a.len() - suffix])
        {
            suffix -= 1;
        }
    }
    let left = a[prefix..a.len() - suffix]
        .iter()
        .collect::<String>()
        .trim()
        .to_owned();
    let right = b[prefix..b.len() - suffix]
        .iter()
        .collect::<String>()
        .trim()
        .to_owned();
    let len = left.chars().count().max(right.chars().count());
    (!left.is_empty()
        && !right.is_empty()
        && len <= 32
        && prefix + suffix >= 4 * len
        && left.chars().all(char::is_alphanumeric)
        && right.chars().all(char::is_alphanumeric))
    .then_some((left, right))
}

pub const DEFAULT_BM25_CANDIDATES: usize = 12;
pub const DEFAULT_CONTEXT_CANDIDATES: usize = 4;
pub const DEFAULT_SCORE_CANDIDATES: usize = 3;

pub fn candidates_with_limits(
    query: &str,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    score_limit: usize,
) -> Vec<MemoryEntry> {
    candidates_with_limits_for_lang(query, entries, now, bm25_limit, score_limit, None)
}

pub fn candidates_with_limits_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
) -> Vec<MemoryEntry> {
    candidates_with_context_for_lang(query, None, entries, now, bm25_limit, 0, score_limit, lang)
}

#[allow(clippy::too_many_arguments)]
pub fn candidates_with_context_for_lang(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    context_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
) -> Vec<MemoryEntry> {
    candidates_with_context_trace_for_lang(
        query,
        context_query,
        entries,
        now,
        bm25_limit,
        context_limit,
        score_limit,
        lang,
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub fn candidates_with_context_trace_for_lang(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    context_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
) -> (Vec<MemoryEntry>, CandidatePoolTrace) {
    candidates_with_context_trace_for_lang_with_corpus(
        query,
        context_query,
        entries,
        now,
        bm25_limit,
        context_limit,
        score_limit,
        lang,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn candidates_with_context_trace_for_lang_with_corpus(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    context_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> (Vec<MemoryEntry>, CandidatePoolTrace) {
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let date_ctx = resolve_default_query_date_context(query, now, effective);
    let lexical_source = match date_ctx.as_ref() {
        Some(dctx) => dctx.stripped_query.as_str(),
        None => query,
    };
    let cur_clean = crate::text_norm::strip_recall_followup_fillers(lexical_source, lang);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_clean = trimmed_ctx
        .map(|ctx| crate::text_norm::strip_recall_followup_fillers(ctx, lang))
        .unwrap_or_default();
    let mut trace = CandidatePoolTrace {
        cur_filler_clean: cur_clean.clone(),
        ctx_filler_clean: ctx_clean.clone(),
        ..CandidatePoolTrace::default()
    };
    let cur_details = if entries.is_empty() {
        Vec::new()
    } else {
        let bank = build_tokenized_bank(entries, effective, corpus_size);
        if cur_clean.emptied {
            let mut details = vec![Bm25fDocDetail::default(); entries.len()];
            if let Some(ref dctx) = date_ctx {
                apply_query_date_window_overlap(&mut details, &bank, dctx);
            }
            details
        } else {
            score_query_on_bank_with_dates(
                query,
                &cur_clean.cleaned_query,
                entries,
                &bank,
                true,
                date_ctx.as_ref(),
            )
            .0
        }
    };
    let mut chosen = if bm25_limit == 0 || (cur_clean.emptied && date_ctx.is_none()) {
        Vec::new()
    } else {
        let mut ranked = entries
            .iter()
            .zip(&cur_details)
            .filter_map(|(m, d)| (d.raw_score > 0.0).then_some((m, d.raw_score)))
            .collect::<Vec<_>>();
        ranked.sort_by(|(a, x), (b, y)| {
            y.total_cmp(x)
                .then_with(|| memory::compare(b, a, now))
                .then_with(|| a.id.cmp(&b.id))
        });
        ranked
            .into_iter()
            .take(bm25_limit)
            .map(|(m, _)| m.clone())
            .collect()
    };
    trace.bm25_channel_count = chosen.len();
    let has_pronoun = crate::text_norm::has_implicit_pronoun(query, lang);
    let cur_tok_cnt = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang(&cur_clean.cleaned_query, lang)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    let is_short_elliptical = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_tok_cnt <= 3
    } else {
        cur_tok_cnt <= 2
    };
    let max_cur_norm = if cur_clean.emptied || chosen.is_empty() {
        0.0
    } else {
        cur_details
            .iter()
            .map(|d| d.norm_score)
            .fold(0.0_f64, f64::max)
    };
    let is_pure_noise = crate::private_policy::rules().is_ok_and(|p| p.noise_only(query));
    let need_context_channel = !is_pure_noise
        && (has_pronoun || cur_clean.emptied || is_short_elliptical || max_cur_norm < NORM_CUR_FLOOR);
    if context_limit > 0 && need_context_channel {
        if let Some(raw_ctx) = trimmed_ctx {
            let effective_ctx = if ctx_clean.emptied {
                raw_ctx
            } else {
                ctx_clean.cleaned_query.as_str()
            };
            let ctx_ranked = rank_for_lang_with_corpus(
                effective_ctx,
                entries,
                false,
                now,
                context_limit + chosen.len(),
                lang,
                corpus_size,
            );
            let mut added = 0usize;
            for item in ctx_ranked {
                if added >= context_limit {
                    break;
                }
                if !chosen.iter().any(|c| c.id == item.id) {
                    chosen.push(item);
                    added += 1;
                }
            }
            trace.context_channel_count = added;
        }
    }
    if score_limit > 0 {
        let total_budget = bm25_limit
            .saturating_add(context_limit)
            .saturating_add(score_limit);
        let mut remaining = entries
            .iter()
            .filter(|m| !chosen.iter().any(|c| c.id == m.id))
            .collect::<Vec<_>>();
        remaining.sort_by(|a, b| memory::compare(b, a, now));
        let effective_total = corpus_size.unwrap_or(entries.len()).max(entries.len());
        let small_bank = effective_total <= total_budget;
        trace.small_bank_short_circuit = small_bank;
        let fill = if small_bank {
            remaining.len()
        } else {
            score_limit.min(remaining.len())
        };
        trace.score_channel_count = fill;
        chosen.extend(remaining.into_iter().take(fill).cloned());
    }
    (chosen, trace)
}

pub fn candidates(query: &str, entries: &[MemoryEntry], now: i64) -> Vec<MemoryEntry> {
    candidates_with_limits(
        query,
        entries,
        now,
        DEFAULT_BM25_CANDIDATES,
        DEFAULT_SCORE_CANDIDATES,
    )
}

fn is_meta_label_trigger(folded: &str) -> bool {
    matches!(
        folded,
        "preference"
            | "preferences"
            | "habit"
            | "habits"
            | "memory"
            | "memories"
            | "fact"
            | "facts"
            | "choice"
            | "item"
            | "items"
            | "object"
            | "artifact"
            | "detail"
            | "details"
            | "info"
            | "information"
            | "lifestyle"
            | "personal"
            | "office"
            | "today"
            | "办公室"
            | "偏好"
            | "习惯"
            | "记忆"
            | "事实"
            | "选择"
            | "物品"
            | "细节"
            | "vorliebe"
            | "gewohnheit"
            | "erinnerung"
            | "preferenza"
            | "abitudine"
            | "ricordo"
            | "habitude"
            | "souvenir"
            | "preferencia"
            | "habito"
            | "recuerdo"
    )
}

pub fn sanitize_triggers(text: &str, proposed: &[String]) -> Vec<String> {
    let text_folded = crate::text_norm::fold_for_search(text);
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for raw in proposed {
        for part in raw.split([',', '，', '、', ';', '；', '|', '\n']) {
            let trigger = part.trim();
            let folded = crate::text_norm::fold_for_search(trigger);
            let overlaps_text = if folded.is_empty() {
                true
            } else if crate::text_norm::contains_cjk(&folded) || folded.len() >= 4 {
                text_folded.contains(&folded)
            } else {
                crate::text_norm::matches_word_boundary(&text_folded, &folded)
            };
            if trigger.is_empty()
                || trigger.len() > RECALL_TRIGGER_TEXT_BYTES
                || trigger.chars().any(char::is_control)
                || is_meta_label_trigger(&folded)
                || overlaps_text
                || seen.contains(&folded)
            {
                continue;
            }
            let next_total = total + trigger.len() + 1;
            if result.len() >= RECALL_TRIGGER_ITEMS || next_total > RECALL_TRIGGER_BYTES {
                continue;
            }
            seen.insert(folded);
            total = next_total;
            result.push(trigger.to_owned());
        }
    }
    result
}

pub fn has_partition_anchor(query: &str, entries: &[MemoryEntry], index: usize) -> bool {
    let Some(entry) = entries.get(index) else {
        return false;
    };
    let terms = tokens(query).into_iter().collect::<BTreeSet<_>>();
    let target = tokens(&entry.text);
    let others = entries.iter().map(|m| tokens(&m.text)).collect::<Vec<_>>();
    let shared = terms
        .iter()
        .filter(|term| target.contains(term))
        .collect::<Vec<_>>();
    shared.len() >= 2
        || shared.iter().any(|term| {
            entries.len() == 1
                || others.iter().filter(|doc| doc.contains(term)).count() < entries.len()
        })
}

#[cfg(test)]
mod scale_free_fallback_tests {
    use super::*;
    use crate::contract::MemoryUsage;

    fn make_entry(id: &str, text: &str, triggers: &[&str], access_count: u64, days_ago: i64, now: i64) -> MemoryEntry {
        let ts = now - days_ago * 86_400_000;
        MemoryEntry {
            id: id.to_owned(),
            text: text.to_owned(),
            kind: crate::contract::MemoryKind::Memory,
            created_at_ms: ts,
            create_time: "2026/12/01".to_owned(),
            validity_date: String::new(),
            updated_at_ms: ts,
            last_accessed_at_ms: ts,
            source_thread_id: "thr-test".to_owned(),
            source_turn_id: "turn-test".to_owned(),
            user_asserted: true,
            evidence: text.to_owned(),
            recall_triggers: triggers.iter().map(|s| (*s).to_owned()).collect(),
            usage: MemoryUsage {
                access_count,
                recall_count: access_count,
                last_recalled_at_ms: Some(ts),
                last_confirmed_at_ms: Some(ts),
                last_reviewed_at_ms: None,
                retention_protected: false,
            },
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: 1,
            ..Default::default()
        }
    }

    #[test]
    fn single_entry_trigger_only_hit_not_false_rejected() {
        let now = 1_797_400_000_000;
        let entries = vec![make_entry(
            "m1",
            "妈妈对虾蟹严重过敏",
            &["海鲜忌口", "晚饭", "聚餐"],
            1,
            90,
            now,
        )];
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "有什么聚餐建议？",
            None,
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "m1");
        assert_eq!(trace.branch, "current_primary");
        assert!(trace.max_cur_norm >= NORM_CUR_FLOOR);
    }

    #[test]
    fn eight_trigger_entry_in_large_bank_not_penalized_out() {
        let now = 1_797_400_000_000;
        let mut entries = vec![make_entry(
            "m_target",
            "妈妈对虾蟹严重过敏，不能吃带壳海产",
            &["聚餐", "晚饭", "买菜", "请客", "饮食", "菜谱", "点菜", "做饭"],
            1,
            60,
            now,
        )];
        for i in 0..49 {
            entries.push(make_entry(
                &format!("m_noise_{i}"),
                &format!("用户日常记录编号{i}，喜欢散步听书喝茶"),
                &["习惯", "日常"],
                30,
                0,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "买菜清单",
            None,
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_target");
        assert_eq!(trace.branch, "current_primary");
    }

    #[test]
    fn small_bank_all_doc_generic_word_is_blocked() {
        let now = 1_797_400_000_000;
        let entries = (0..5)
            .map(|i| {
                make_entry(
                    &format!("m{i}"),
                    &format!("用户偏好记录项目{i}是晴天出行"),
                    &[],
                    2,
                    5,
                    now,
                )
            })
            .collect::<Vec<_>>();
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "晴天",
            None,
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(res.is_empty());
        assert_eq!(trace.branch, "empty");
        assert!(trace.max_cur_norm < NORM_CUR_FLOOR);
    }

    #[test]
    fn large_bank_implicit_followup_avoids_filler_collision_and_uses_context() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，做饭绝对不能放海鲜。",
                &["晚饭", "忌口", "买菜"],
                1,
                90,
                now,
            ),
            make_entry(
                "m_jacket",
                "洗羽绒服要注意不能烘干，只能阴干。",
                &["洗衣", "羽绒服"],
                40,
                0,
                now,
            ),
        ];
        for i in 0..58 {
            entries.push(make_entry(
                &format!("m_hot_{i}"),
                &format!("每天早上喝手冲耶加雪菲咖啡记录{i}，水温92度"),
                &["咖啡", "早餐"],
                40,
                0,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "有什么要注意的吗？",
            Some("今晚妈妈要来家里吃晚饭，我打算去买点菜"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert_eq!(trace.branch, "context_fallback");
        assert!(trace.cur_filler_clean.emptied);
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_allergy");
        assert!(!res.iter().any(|m| m.id == "m_jacket"));
    }

    #[test]
    fn crisp_short_topic_switch_stays_in_current_branch_without_leak() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，做饭绝对不能放海鲜。",
                &["晚饭", "忌口", "买菜"],
                5,
                1,
                now,
            ),
            make_entry(
                "m_coffee",
                "平时喜欢喝浅烘耶加雪菲手冲咖啡，冲泡水温92度。",
                &["咖啡豆", "手冲"],
                3,
                5,
                now,
            ),
        ];
        for i in 0..30 {
            entries.push(make_entry(
                &format!("m_pad_{i}"),
                &format!("书房照明亮度记录第{i}条"),
                &["灯光"],
                10,
                2,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "咖啡呢？",
            Some("今晚妈妈要来家里吃晚饭，我打算去买点菜"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert_eq!(trace.branch, "current_primary");
        assert!(!trace.single_bigram_override);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "m_coffee");
    }

    #[test]
    fn weak_single_bigram_accidental_collision_overrides_to_strong_context() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，晚饭做饭绝对不能放海鲜。",
                &["晚饭", "买菜", "忌口"],
                2,
                10,
                now,
            ),
            make_entry(
                "m_distractor",
                "周末去郊外徒步爬山需要带登山杖和冲锋衣。",
                &["行程", "装备", "露营", "徒步", "户外"],
                15,
                0,
                now,
            ),
        ];
        for i in 0..48 {
            entries.push(make_entry(
                &format!("m_pad_{i}"),
                &format!("客厅扫地机定时清洁参数记录{i}"),
                &["扫地", "保洁"],
                20,
                1,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "顺便帮我看看行程安排情况",
            Some("今晚妈妈要来家里吃晚饭，我打算去买点菜"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(trace.single_bigram_override);
        assert_eq!(trace.branch, "context_fallback");
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_allergy");
    }

    #[test]
    fn crisp_short_trigger_only_topic_switch_holds_branch_a_under_strong_context() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，外食必须避开。",
                &["聚餐", "晚饭", "买菜", "忌口"],
                1,
                30,
                now,
            ),
            make_entry(
                "m_printer",
                "书房的兄弟激光打印机HL-L2375DW必须用TN-2412原装碳粉盒。",
                &["打印耗材", "办公设备", "硒鼓更换"],
                15,
                0,
                now,
            ),
        ];
        for i in 0..58 {
            entries.push(make_entry(
                &format!("m_pad_{i}"),
                &format!("走廊智能门锁电池记录第{i}条"),
                &["门禁", "安防"],
                5,
                2,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "聚餐呢？",
            Some("书房那台兄弟激光打印机碳粉快见底了，周末买个碳粉盒换上"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(!trace.single_bigram_override);
        assert_eq!(trace.branch, "current_primary");
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_allergy");
        assert!(!res.iter().any(|m| m.id == "m_printer"));
    }
}
