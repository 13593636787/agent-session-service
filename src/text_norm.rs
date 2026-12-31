use crate::lang::{detect_text_lang, Lang};
use rust_stemmers::{Algorithm, Stemmer};
use std::collections::BTreeSet;
use unicode_normalization::UnicodeNormalization;

pub fn is_cjk_char(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
}

pub fn contains_cjk(text: &str) -> bool {
    text.chars().any(is_cjk_char)
}

pub fn fold_for_search(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.nfc() {
        for lc in ch.to_lowercase() {
            match lc {
                'ß' => out.push_str("ss"),
                'œ' => out.push_str("oe"),
                'æ' => out.push_str("ae"),
                'ø' => out.push('o'),
                'đ' => out.push('d'),
                'ł' => out.push('l'),
                other => {
                    if other.is_ascii() || is_cjk_char(other) {
                        out.push(other);
                    } else {
                        for decomposed in other.nfd() {
                            if !matches!(decomposed, '\u{0300}'..='\u{036f}') {
                                out.push(decomposed);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn matches_word_boundary(haystack: &str, needle: &str) -> bool {
    let needle_trimmed = needle.trim();
    if needle_trimmed.is_empty() {
        return false;
    }
    let hay = fold_for_search(haystack);
    let ndl = fold_for_search(needle_trimmed);
    if ndl.is_empty() {
        return false;
    }
    if contains_cjk(&ndl) {
        return hay.contains(&ndl);
    }
    hay.match_indices(&ndl).any(|(index, _)| {
        let before = hay[..index].chars().next_back();
        let after = hay[index + ndl.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

const ZH_PHRASE_STOPS: &[&str] = &[
    "什么时候", "什么地方", "什么内容", "哪些内容", "什么事", "哪些事", "多少钱", "定多少",
    "是多少", "有哪些", "是什么", "叫什么", "在哪个", "在哪里", "在哪儿", "在哪", "什么",
    "多少", "怎么定的", "怎么处理", "怎么办", "怎么", "怎样", "为何", "为什么", "几个",
    "几点", "几号", "哪几天", "哪个", "哪些", "哪里", "哪儿", "请问", "帮我", "查一下",
    "查下", "查查", "看看", "告诉我", "我们", "你们", "都聊了", "都说了", "聊了", "说了",
    "谈了", "讨论了", "之前", "以前", "刚才", "刚刚", "上次", "那次", "这次", "上回",
    "那回", "那件事", "这件事", "那个", "这个", "那家", "这家", "那款", "这款", "后来",
    "最后", "最终", "定了吗", "定在", "定了", "来着", "说过", "聊过", "提过", "写过",
    "记过", "查过", "聊的", "说的", "记的", "记录的", "写的", "问的", "查的", "查到的",
    "核对的", "归档的", "整理的", "导出的", "生成的", "配置的", "约定的", "设定的", "写入",
    "以及", "还有", "分别", "一共", "总共", "一下", "关于",
];

const LATIN_STOPS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "being", "but", "by", "can", "could",
    "did", "do", "does", "for", "from", "had", "has", "have", "he", "her", "hers", "him", "his",
    "how", "i", "if", "in", "into", "is", "it", "its", "just", "me", "my", "no", "not", "of",
    "on", "or", "our", "ours", "out", "she", "should", "so", "some", "that", "the", "their",
    "them", "there", "these", "they", "this", "those", "to", "us", "was", "we", "were", "what",
    "when", "where", "which", "who", "whom", "why", "will", "with", "would", "you", "your",
    "about", "tell", "say", "said", "talk", "talked", "mention", "mentioned", "before", "last",
    "again", "earlier", "previous", "decided", "settled", "thing", "stuff", "one",
    "aber", "alle", "als", "am", "an", "auch", "auf", "aus", "bei", "bin", "bis", "bist", "da",
    "damit", "dann", "darum", "das", "dass", "dazu", "dein", "deine", "dem", "den", "der", "des",
    "dessen", "dich", "die", "dies", "diese", "diesem", "diesen", "dieser", "dieses", "dir",
    "doch", "du", "durch", "ein", "eine", "einem", "einen", "einer", "eines", "er", "es", "euch",
    "euer", "fur", "fuer", "habe", "haben", "hat", "hatte", "hatten", "hier", "ich", "ihm", "ihn",
    "ihr", "ihre", "im", "in", "ist", "ja", "kann", "kein", "keine", "man", "mein", "meine",
    "meinem", "meinen", "meiner", "mich", "mir", "mit", "muss", "nach", "nicht", "noch", "nun",
    "nur", "oder", "ohne", "sehr", "sein", "seine", "sich", "sie", "sind", "so", "soll", "uber",
    "ueber", "um", "und", "uns", "unser", "unter", "vom", "von", "vor", "wann", "war", "waren",
    "warum", "was", "weg", "weil", "welche", "welchem", "welchen", "welcher", "welches", "wenn",
    "wer", "werden", "wie", "wir", "wird", "wo", "wollte", "zu", "zum", "zur", "gesagt",
    "besprochen", "erwahnt", "wegen", "gegen", "wahrend",
    "ad", "ai", "al", "all", "alla", "alle", "allo", "anche", "aveva", "avevano", "che", "chi",
    "ci", "col", "come", "con", "cosa", "cui", "da", "dagli", "dai", "dal", "dall", "dalla",
    "dalle", "dallo", "degli", "dei", "del", "dell", "della", "delle", "dello", "di", "dove",
    "e", "ed", "era", "erano", "essere", "fosse", "fra", "gl", "gli", "ha", "hai", "hanno", "ho",
    "i", "il", "in", "io", "la", "le", "lei", "li", "lo", "loro", "lui", "ma", "me", "mi", "mia",
    "mie", "miei", "mio", "ne", "negli", "nei", "nel", "nell", "nella", "nelle", "nello", "noi",
    "non", "nostra", "nostre", "nostri", "nostro", "o", "per", "perche", "piu", "poi", "quale",
    "quali", "quando", "quanto", "quanta", "quanti", "quante", "quell", "quella", "quelle",
    "quelli", "quello", "quest", "questa",
    "queste", "questi", "questo", "se", "sei", "senza", "si", "siamo", "sono", "su", "sua",
    "sue", "sugli", "sui", "sul", "sull", "sulla", "sulle", "sullo", "suo", "suoi", "te", "ti",
    "tra", "tu", "tua", "tue", "tuo", "tuoi", "un", "una", "uno", "vi", "voi", "vostra", "vostro",
    "detto", "parlato", "menzionato", "dopo", "durante", "verso", "presso", "contro",
    "ai", "ainsi", "alors", "au", "aucun", "aussi", "autre", "aux", "avait", "avant", "avec",
    "avoir", "car", "ce", "cela", "ces", "cet", "cette", "ceux", "chaque", "chez", "ci", "comme",
    "combien", "comment", "dans", "de", "depuis", "des", "dont", "du", "elle", "elles", "en", "encore",
    "entre", "est", "estce", "et", "etait", "etre", "eu", "fait", "faut", "ici", "il", "ils", "je",
    "jusqu", "la", "le", "les", "leur", "leurs", "lui", "ma", "mais", "me", "meme", "mes", "moi",
    "mon", "ne", "ni", "nos", "notre", "nous", "on", "ont", "ou", "par", "parce", "pas",
    "pendant", "peut", "plus", "pour", "pourquoi", "qu", "quand", "que", "quel", "quelle",
    "quelles", "quels", "qui", "quoi", "sa", "sans", "se", "selon", "ses", "si", "sien", "son",
    "sont", "sous", "soyez", "suis", "sur", "ta", "te", "tes", "toi", "ton", "tous", "tout",
    "tres", "tu", "un", "une", "vers", "vos", "votre", "vous", "apres", "dit", "parle",
    "mentionne",
    "al", "algo", "algun", "alguna", "algunos", "ante", "asi", "aun", "bajo", "bien", "cada",
    "como", "con", "contra", "cual", "cuales", "cuando", "cuanto", "cuanta", "cuantos", "cuantas",
    "de", "del", "desde", "despues", "donde",
    "durante", "el", "ella", "ellas", "ellos", "en", "entre", "era", "eran", "eres", "es", "esa",
    "esas", "ese", "eso", "esos", "esta", "estaba", "estado", "estamos", "estan", "estar", "estas",
    "este", "esto", "estos", "estoy", "fue", "fueron", "ha", "haber", "habia", "hace", "hacen",
    "hacer", "hacia", "han", "has", "hasta", "hay", "he", "hemos", "la", "las", "le", "les", "lo",
    "los", "mas", "me", "mi", "mis", "mucho", "muy", "nada", "ni", "no", "nos", "nosotros",
    "nuestra", "nuestro", "o", "os", "otra", "otro", "para", "pero", "poco", "por", "porque",
    "que", "quien", "quienes", "se", "sea", "segun", "ser", "si", "sido", "siempre", "sin",
    "sobre", "sois", "somos", "son", "soy", "su", "sus", "tambien", "te", "tenemos", "tengo",
    "ti", "tiene", "tienen", "todo", "todos", "tu", "tus", "un", "una", "unas", "uno", "unos",
    "usted", "ustedes", "vamos", "vosotros", "y", "ya", "yo", "dijo", "dijimos", "hablamos",
    "mencionado",
    "c", "d", "j", "l", "m", "n", "s", "t",
];

fn is_numeric_unit_or_clock(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return false;
    }
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let rest = &tok[i..];
    if rest.is_empty() {
        return true;
    }
    if rest.starts_with('h') && rest.len() > 1 && rest[1..].bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    matches!(
        rest,
        "am" | "pm" | "h" | "hr" | "hrs" | "m" | "min" | "mins" | "s" | "sec" | "ms"
            | "g" | "kg" | "mg" | "l" | "ml" | "cm" | "mm" | "km" | "gb" | "mb" | "kb" | "tb"
            | "hz" | "khz" | "mhz" | "ghz" | "c" | "f" | "w" | "kw" | "v" | "mv" | "a" | "ma"
            | "kva" | "kpa" | "bar" | "bps" | "gbps" | "mbps" | "th" | "st" | "nd" | "rd"
            | "d" | "wk" | "wks" | "mo" | "mos" | "yr" | "yrs" | "x" | "k" | "p"
            | "usd" | "eur" | "rmb" | "cny" | "gbp" | "jpy" | "chf" | "aud" | "cad"
            | "db" | "fps" | "kcal" | "cal" | "oz" | "lb" | "lbs" | "ft" | "in"
            | "uhr" | "px" | "rpm" | "kwh" | "wh" | "ah" | "mah" | "lm"
    )
}

fn is_common_non_exclusive_alnum(tok: &str) -> bool {
    if matches!(
        tok,
        "q1" | "q2" | "q3" | "q4" | "h1" | "h2"
            | "b1" | "b2" | "b3" | "b4" | "b5" | "b6" | "b7" | "b8" | "b9" | "b12"
            | "d2" | "d3" | "k1" | "k2" | "q10" | "omega3" | "omega6"
            | "co2" | "h2o" | "o2" | "pm2" | "pm25" | "pm10"
            | "2d" | "3d" | "2g" | "3g" | "4g" | "5g" | "6g"
            | "a3" | "a4" | "a5" | "mp3" | "mp4"
            | "ipv4" | "ipv6" | "usb2" | "usb3" | "usb4"
            | "wifi4" | "wifi5" | "wifi6" | "wifi6e" | "wifi7"
            | "model3" | "modely" | "models" | "modelx"
    ) {
        return true;
    }
    if let Some(rest) = tok.strip_prefix("ver").or_else(|| tok.strip_prefix('v')) {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    if let Some(rest) = tok.strip_prefix("iphone").or_else(|| tok.strip_prefix("ipad")) {
        let stripped = rest
            .trim_end_matches("promax")
            .trim_end_matches("pro")
            .trim_end_matches("max")
            .trim_end_matches("plus")
            .trim_end_matches("mini");
        if stripped.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    let bytes = tok.as_bytes();
    if (2..=3).contains(&bytes.len())
        && matches!(bytes[0], b'f' | b'l' | b't' | b'p')
        && bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    if (2..=4).contains(&bytes.len())
        && bytes[bytes.len() - 1] == b'f'
        && bytes[..bytes.len() - 1].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    if (3..=4).contains(&bytes.len())
        && matches!(bytes[0], b'a'..=b'h')
        && bytes[1] == b'0'
        && bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    false
}

pub fn extract_alnum_identifiers(text: &str) -> BTreeSet<String> {
    let folded = fold_for_search(text);
    let mut out = BTreeSet::new();
    for raw in folded.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_') {
        let tok = raw.trim_matches(|c| c == '-' || c == '_');
        if tok.len() < 2 {
            continue;
        }
        let has_alpha = tok.bytes().any(|b| b.is_ascii_alphabetic());
        let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
        if !has_alpha || !has_digit {
            continue;
        }
        if is_numeric_unit_or_clock(tok) || is_common_non_exclusive_alnum(tok) {
            continue;
        }
        let canonical: String = tok.chars().filter(|&c| c != '-' && c != '_').collect();
        if canonical.len() >= 2
            && !is_numeric_unit_or_clock(&canonical)
            && !is_common_non_exclusive_alnum(&canonical)
        {
            out.insert(canonical);
        }
    }
    out
}

pub fn has_alnum_identifier(text: &str) -> bool {
    !extract_alnum_identifiers(text).is_empty()
}

pub fn is_latin_stopword(folded_token: &str) -> bool {
    LATIN_STOPS.contains(&folded_token)
}

struct CachedStemmers {
    en: Stemmer,
    de: Stemmer,
    it: Stemmer,
    fr: Stemmer,
    es: Stemmer,
}

impl CachedStemmers {
    fn new() -> Self {
        Self {
            en: Stemmer::create(Algorithm::English),
            de: Stemmer::create(Algorithm::German),
            it: Stemmer::create(Algorithm::Italian),
            fr: Stemmer::create(Algorithm::French),
            es: Stemmer::create(Algorithm::Spanish),
        }
    }

    fn get(&self, lang: Lang) -> &Stemmer {
        match lang {
            Lang::En | Lang::ZhHans => &self.en,
            Lang::De => &self.de,
            Lang::It => &self.it,
            Lang::Fr => &self.fr,
            Lang::Es => &self.es,
        }
    }
}

thread_local! {
    static STEMMERS: CachedStemmers = CachedStemmers::new();
}

fn stem_latin_word(word: &str, stemmer: &Stemmer) -> String {
    if word.len() <= 2 || word.bytes().any(|b| b.is_ascii_digit()) {
        return word.to_owned();
    }
    let stemmed = stemmer.stem(word);
    if stemmed.is_empty() {
        word.to_owned()
    } else {
        stemmed.into_owned()
    }
}

fn split_latin_segments(folded: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let chars: Vec<char> = folded.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if is_cjk_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_cjk_char(chars[i]) {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            out.push((run, true));
            continue;
        }
        if chars[i].is_ascii_alphanumeric() {
            let start = i;
            let mut has_hyphen = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_alphanumeric() {
                    i += 1;
                } else if ch == '-'
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_alphanumeric()
                {
                    has_hyphen = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let span: String = chars[start..i].iter().collect();
            if has_hyphen {
                for part in span.split('-') {
                    if !part.is_empty() {
                        out.push((part.to_owned(), false));
                    }
                }
                let joined: String = span.chars().filter(|&c| c != '-').collect();
                if !joined.is_empty() {
                    out.push((joined, false));
                }
            } else {
                out.push((span, false));
            }
            continue;
        }
        i += 1;
    }
    out
}

pub fn tokenize_pipeline(
    text: &str,
    lang: Lang,
    filter_stopwords: bool,
    emit_single_cjk: bool,
) -> Vec<String> {
    let folded = fold_for_search(text);
    let segments = split_latin_segments(&folded);
    STEMMERS.with(|cache| {
        let stemmer = cache.get(lang);
        let mut tokens = Vec::new();
        for (segment, is_cjk) in segments {
            if is_cjk {
                let cjk_chars: Vec<char> = segment.chars().collect();
                if cjk_chars.len() == 1 {
                    if emit_single_cjk {
                        tokens.push(segment);
                    }
                } else {
                    for pair in cjk_chars.windows(2) {
                        let mut bg = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
                        bg.push(pair[0]);
                        bg.push(pair[1]);
                        tokens.push(bg);
                    }
                }
            } else {
                if filter_stopwords && is_latin_stopword(&segment) {
                    continue;
                }
                if segment.len() == 1 && !segment.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let stemmed = stem_latin_word(&segment, stemmer);
                if !stemmed.is_empty() {
                    tokens.push(stemmed);
                }
            }
        }
        tokens
    })
}

fn resolve_stem_lang(text: &str, lang: Option<Lang>) -> Lang {
    match lang {
        Some(l) if l.is_latin() => l,
        _ => match detect_text_lang(text) {
            Some(l) if l.is_latin() => l,
            _ => Lang::En,
        },
    }
}


pub(crate) fn expand_query_terms_for_corpus(
    query: &str,
    lang: Option<Lang>,
    doc_df: &std::collections::BTreeMap<String, usize>,
    effective_doc_count: usize,
) -> Vec<String> {
    let mut base = bm25_tokens(query, lang);
    if base.is_empty() || doc_df.is_empty() {
        return base;
    }
    let effective = resolve_stem_lang(query, lang);
    let folded = fold_for_search(query);
    let segments = split_latin_segments(&folded);
    let mut existing: std::collections::BTreeSet<String> = base.iter().cloned().collect();
    let max_split_df = ((effective_doc_count as f64) * 0.40).ceil() as usize;

    STEMMERS.with(|cache| {
        let stemmer = cache.get(effective);
        let mut latin_words: Vec<(String, String)> = Vec::new();
        for (seg, is_cjk) in &segments {
            if *is_cjk {
                continue;
            }
            if seg.len() < 2 || is_latin_stopword(seg) {
                continue;
            }
            let st = stem_latin_word(seg, stemmer);
            latin_words.push((seg.clone(), st));
        }

        for pair in latin_words.windows(2) {
            let (w1, _) = &pair[0];
            let (w2, _) = &pair[1];
            if w1.len() >= 3 && w2.len() >= 3 && w1.len() + w2.len() <= 32 {
                let joined = format!("{w1}{w2}");
                let j_stem = stem_latin_word(&joined, stemmer);
                if doc_df.contains_key(&j_stem) && existing.insert(j_stem.clone()) {
                    base.push(j_stem);
                }
            }
        }

        for (raw_w, st_w) in &latin_words {
            if doc_df.get(st_w).copied().unwrap_or(0) > 0 {
                continue;
            }
            if raw_w.len() >= 8 && raw_w.is_ascii() {
                let bytes = raw_w.as_bytes();
                let mut split_found = false;
                'outer: for k in 3..=raw_w.len().saturating_sub(3) {
                    let left_raw = &raw_w[..k];
                    if is_latin_stopword(left_raw) {
                        continue;
                    }
                    let left_st = stem_latin_word(left_raw, stemmer);
                    let l_df = doc_df.get(&left_st).copied().unwrap_or(0);
                    if l_df == 0 || (effective_doc_count >= 10 && l_df > max_split_df) {
                        continue;
                    }
                    let right_starts: &[usize] = if k + 3 <= raw_w.len()
                        && matches!(bytes[k], b's' | b'n')
                        && k + 4 <= raw_w.len()
                    {
                        &[k, k + 1]
                    } else {
                        &[k]
                    };
                    for &rk in right_starts {
                        if raw_w.len().saturating_sub(rk) < 3 {
                            continue;
                        }
                        let right_raw = &raw_w[rk..];
                        if is_latin_stopword(right_raw) {
                            continue;
                        }
                        let right_st = stem_latin_word(right_raw, stemmer);
                        let r_df = doc_df.get(&right_st).copied().unwrap_or(0);
                        if r_df > 0 && (effective_doc_count < 10 || r_df <= max_split_df) {
                            if existing.insert(left_st.clone()) {
                                base.push(left_st);
                            }
                            if existing.insert(right_st.clone()) {
                                base.push(right_st);
                            }
                            split_found = true;
                            break 'outer;
                        }
                    }
                }
                if split_found {
                    continue;
                }
            }

            let mut alts: Vec<String> = Vec::new();
            if let Some(root) = raw_w.strip_prefix("de") {
                if root.len() >= 4 {
                    alts.push(stem_latin_word(root, stemmer));
                }
            }
            if st_w.ends_with('i') && st_w.len() >= 5 {
                alts.push(st_w[..st_w.len() - 1].to_owned());
            } else if st_w.len() >= 5 {
                alts.push(format!("{st_w}i"));
            }
            if let Some(root) = st_w.strip_suffix("or").or_else(|| st_w.strip_suffix("er")) {
                if root.len() >= 4 {
                    alts.push(stem_latin_word(root, stemmer));
                }
            }
            let pairs: &[(&str, &str)] = &[
                ("grandma", "grandmoth"),
                ("granni", "grandmoth"),
                ("grandmoth", "grandma"),
                ("grandpa", "grandfath"),
                ("grandfath", "grandpa"),
                ("mom", "mother"),
                ("mum", "mother"),
                ("mommi", "mother"),
                ("mother", "mom"),
                ("dad", "father"),
                ("daddi", "father"),
                ("father", "dad"),
                ("kid", "children"),
                ("children", "kid"),
                ("child", "kid"),
                ("dine", "dinner"),
                ("dinner", "dine"),
                ("oma", "grossmutt"),
                ("grossmutt", "oma"),
                ("opa", "grossvat"),
                ("grossvat", "opa"),
                ("mami", "madr"),
                ("mamma", "madr"),
                ("abuelita", "abuel"),
            ];
            for &(a, b) in pairs {
                if st_w == a || raw_w == a {
                    alts.push(b.to_owned());
                }
            }
            for alt in alts {
                if doc_df.get(&alt).copied().unwrap_or(0) > 0 && existing.insert(alt.clone()) {
                    base.push(alt);
                }
            }
        }
    });

    let cjk_pairs: &[(&str, &str)] = &[
        ("我妈", "妈妈"),
        ("我妈", "母亲"),
        ("妈妈", "母亲"),
        ("老妈", "母亲"),
        ("老妈", "妈妈"),
        ("母亲", "妈妈"),
        ("我爸", "爸爸"),
        ("我爸", "父亲"),
        ("爸爸", "父亲"),
        ("老爸", "父亲"),
        ("老爸", "爸爸"),
        ("父亲", "爸爸"),
        ("老婆", "妻子"),
        ("妻子", "老婆"),
        ("太太", "妻子"),
        ("妻子", "太太"),
        ("老公", "丈夫"),
        ("丈夫", "老公"),
        ("奶奶", "祖母"),
        ("祖母", "奶奶"),
        ("爷爷", "祖父"),
        ("祖父", "爷爷"),
        ("外婆", "姥姥"),
        ("姥姥", "外婆"),
        ("外公", "姥爷"),
        ("姥爷", "外公"),
    ];
    let snapshot_terms: Vec<String> = base.clone();
    for t in &snapshot_terms {
        if doc_df.get(t).copied().unwrap_or(0) > 0 {
            continue;
        }
        for &(a, b) in cjk_pairs {
            if t == a && doc_df.get(b).copied().unwrap_or(0) > 0 && existing.insert(b.to_owned()) {
                base.push(b.to_owned());
            }
        }
    }
    base
}

pub fn bm25_tokens(text: &str, lang: Option<Lang>) -> Vec<String> {
    let effective = resolve_stem_lang(text, lang);
    let filtered = tokenize_pipeline(text, effective, true, false);
    if !filtered.is_empty() {
        return filtered;
    }
    tokenize_pipeline(text, effective, false, false)
}

pub fn fts_tokens(text: &str, lang: Option<Lang>, cap: usize) -> Vec<String> {
    let effective = resolve_stem_lang(text, lang);
    let filtered = tokenize_pipeline(text, effective, true, false);
    let source = if filtered.is_empty() {
        tokenize_pipeline(text, effective, false, false)
    } else {
        filtered
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tok in source {
        if seen.insert(tok.clone()) {
            out.push(tok);
            if cap > 0 && out.len() >= cap {
                break;
            }
        }
    }
    out
}

const ZH_RECALL_FILLER_PHRASES: &[&str] = &[
    "我们都讨论了", "我们都聊了", "我们都说了", "都讨论了", "都聊了", "都说了",
    "讨论了", "聊了啥", "说了啥", "讲了啥", "谈了", "讲了",
    "还有什么需要注意的", "还有什么要注意的", "有什么需要注意的", "有什么要注意的",
    "有哪些需要注意的", "有哪些要注意的", "还有什么需要注意", "还有什么要注意",
    "有什么需要注意", "有什么要注意", "需要注意什么", "要注意什么", "注意事项",
    "需要注意", "要注意", "需要留意", "要留意", "有什么讲究", "有啥讲究", "有什么要求",
    "有啥要求", "有什么建议", "有啥建议", "有什么特别", "有啥特别", "有什么", "有啥",
    "有哪些", "怎么处理", "怎么解决", "怎么安排", "怎么定的", "怎么办", "怎么样",
    "怎么弄", "怎么搞", "怎么", "怎样", "什么时候", "什么地方", "什么内容", "什么事",
    "什么", "帮我看看", "帮我查一下", "帮我查下", "帮我查", "帮我", "麻烦看看", "麻烦",
    "请问", "查一下", "查下", "查查", "看看", "告诉我", "提醒一下", "提醒我",
    "记不记得", "还记得", "记得", "刚才那个", "刚刚那个", "刚才", "刚刚", "上次那个",
    "上次", "那次", "这次", "上回", "那回", "之前", "以前", "后来", "最后", "最终",
    "那个", "这个", "那些", "这些", "那件事", "这件事", "定多少", "是多少", "多少",
    "定在", "定了", "定了吗", "聊过", "说过", "提过", "查过", "聊了", "说了", "那家",
    "这家", "那款", "这款", "写的", "记的", "记录的", "核对的", "约定的", "设定的",
    "需要准备", "要准备",
    "我忘记", "忘记", "记不太清", "记不清", "具体安排", "具体情况", "具体信息",
    "好像也", "好像", "调整过", "之前定过", "定过一个", "一个规矩", "有个规矩",
    "有啥不方便", "不方便的", "平时得怎么", "怎么打理", "行不行", "能不能", "随便",
    "来着", "需要", "注意", "留意", "讲究", "特别", "大概", "具体", "一下", "关于",
    "我们", "你们", "用户",
];

const LATIN_RECALL_FILLER_PHRASES: &[&str] = &[
    "anything i should watch out for",
    "anything to watch out for",
    "anything to keep in mind",
    "keep in mind",
    "watch out for",
    "watch out",
    "pay attention to",
    "pay attention",
    "look out for",
    "look out",
    "take care of",
    "be careful",
    "need to know",
    "anything else",
    "something else",
    "what about",
    "how about",
    "tell me",
    "remind me",
    "last time",
    "that one",
    "this one",
    "earlier one",
    "im kopf behalten",
    "worauf achten",
    "etwas besonderes",
    "irgendwas beachten",
    "achten muss",
    "beachten muss",
    "aufpassen muss",
    "letztes mal",
    "qualcosa di particolare",
    "qualcosa di speciale",
    "tenere a mente",
    "fare attenzione",
    "stare attento",
    "stare attenta",
    "ultima volta",
    "di recente",
    "garder a l'esprit",
    "garder en tete",
    "faire attention",
    "quelque chose",
    "derniere fois",
    "tout a l'heure",
    "y a-t-il",
    "y a t il",
    "a-t-il",
    "a-t-on",
    "est-ce",
    "tener en cuenta",
    "prestar atencion",
    "tener cuidado",
    "algo especial",
    "algo importante",
    "ultima vez",
    "hace poco",
];

const LATIN_RECALL_FILLER_WORDS: &[&str] = &[
    "anything", "something", "nothing", "everything", "remember", "forget", "forgot", "forgotten",
    "attention", "notice",
    "careful", "special", "important", "detail", "details", "remind", "earlier", "previous",
    "recently", "again", "decided", "settled", "user", "info", "infos", "always", "note", "notes",
    "beachten", "achten", "aufpassen", "irgendwas", "irgendetwas", "etwas", "nichts", "alles",
    "besonderes", "besondere", "wichtiges", "wichtig", "erinnern", "erinnere", "vorhin", "gerade",
    "letztens", "fruher", "damals", "dabei", "darauf", "worauf", "daran", "davon", "dazu",
    "benutzer", "nutzer", "immer", "vergessen", "notiert", "gespeichert", "attenzione", "attento",
    "attenta", "badare", "qualcosa", "niente", "nulla", "particolare", "speciale", "importante",
    "ricorda", "ricordami", "ricordi", "prima", "appena", "scorso", "scorsa", "devo", "dovrei",
    "bisogna", "utente", "sempre", "dettagli", "dimenticato", "vigilant", "veiller", "particulier",
    "rappeler", "rappelle", "souviens", "rien", "celui", "celle", "ceci", "dernier", "derniere",
    "precedent", "dois", "devrais", "auquel", "auxquels", "dont", "utilisateur", "dessus", "sujet",
    "propos", "noter", "oublie", "oublier", "avions", "avons", "avez", "toujours", "atencion",
    "cuidado", "cuenta", "especial", "recordar", "recuerdas", "recuerdame", "recien", "anterior",
    "ultimo", "ultima", "aquel", "aquella", "aquello", "debo", "deberia", "deba", "usuario",
    "guardamos", "anotamos", "olvidado", "detalles", "siempre",
];

#[derive(Debug, Clone, Default)]
pub struct QueryFillerCleanResult {
    pub cleaned_query: String,
    pub matched_fillers: Vec<String>,
    pub emptied: bool,
}

fn replace_latin_phrase_boundary(text: &str, phrase: &str) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut matched = false;
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find(phrase) {
        let start = cursor + rel;
        let end = start + phrase.len();
        let before_ok = !text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let after_ok = !text[end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
        if before_ok && after_ok {
            out.push_str(&text[cursor..start]);
            out.push(' ');
            matched = true;
            cursor = end;
        } else {
            let step = text[start..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[cursor..start + step]);
            cursor = start + step;
        }
    }
    if !matched {
        return (text.to_owned(), false);
    }
    out.push_str(&text[cursor..]);
    (out, true)
}

const EN_STRONG_PRONOUNS: &[&str] = &[
    "it", "its", "they", "them", "their", "theirs", "he", "him", "his", "she", "her", "hers",
];
const DE_STRONG_PRONOUNS: &[&str] = &[
    "er", "sie", "es", "ihm", "ihn", "ihr", "ihre", "ihren", "ihnen", "sein", "seine", "seinen",
    "dessen", "deren", "davon", "dazu", "daran", "darauf", "dabei", "dafur", "darin", "damit",
    "daruber", "hierfur", "dort",
];
const IT_STRONG_PRONOUNS: &[&str] = &[
    "esso", "essa", "lui", "lei", "loro", "suo", "sua", "suoi", "sue", "gli",
];
const FR_STRONG_PRONOUNS: &[&str] = &[
    "il", "elle", "ils", "elles", "son", "sa", "ses", "leur", "leurs", "celui", "celle", "ceux",
    "celles", "cela", "ceci", "ca", "dessus", "dedans",
];
const ES_STRONG_PRONOUNS: &[&str] = &[
    "ella", "ellos", "ellas", "su", "sus", "eso", "esto", "aquel", "aquella", "aquellos",
    "aquellas", "aquello", "ahi", "alli",
];

const LATIN_DEMO_STANDALONE_NEXT: &[&str] = &[
    "is", "was", "were", "has", "have", "had", "can", "could", "will", "would", "should", "one",
    "about", "again", "yet", "still", "also", "too", "e", "era", "ha", "sono", "es", "era", "fue",
    "tiene", "son", "para", "sobre", "con", "per", "su", "di", "la",
];

pub fn has_implicit_pronoun(text: &str, lang: Option<Lang>) -> bool {
    let folded = fold_for_search(text);
    if folded.trim().is_empty() {
        return false;
    }
    if contains_cjk(&folded) {
        let cleaned = folded
            .replace("其它", "  ")
            .replace("其他", "  ")
            .replace("吉他", "  ")
            .replace("利他", "  ")
            .replace("排他", "  ")
            .replace("无他", "  ");
        if cleaned.contains('它')
            || cleaned.contains("他们")
            || cleaned.contains("她们")
            || cleaned.contains("那件事")
            || cleaned.contains("这件事")
            || cleaned.contains("上次那个")
            || cleaned.contains("刚才那个")
            || cleaned.contains("刚刚那个")
            || cleaned.contains("上面那个")
            || cleaned.contains("前面那个")
        {
            return true;
        }
        let chars: Vec<char> = cleaned.chars().collect();
        for i in 0..chars.len() {
            if matches!(chars[i], '他' | '她') {
                return true;
            }
            if i + 1 < chars.len()
                && matches!(
                    (chars[i], chars[i + 1]),
                    ('那' | '这', '个' | '些' | '家' | '款' | '份' | '单' | '次')
                )
            {
                let next = chars.get(i + 2).copied();
                let standalone = match next {
                    None => true,
                    Some(c) if !is_cjk_char(c) && !c.is_ascii_alphanumeric() => true,
                    Some(c) => matches!(
                        c,
                        '的' | '呢' | '吗' | '啊' | '吧' | '呀' | '是' | '有' | '在' | '要' | '能'
                            | '会' | '还' | '也' | '都' | '就' | '后' | '怎' | '什' | '多' | '几'
                            | '定' | '聊' | '说' | '记' | '写' | '查' | '用' | '买' | '换' | '修'
                            | '大' | '好' | '坏' | '贵' | '值' | '需' | '该' | '可' | '没'
                            | '不' | '已' | '刚' | '上' | '前' | '最'
                    ),
                };
                if standalone {
                    return true;
                }
            }
        }
    }
    if folded.chars().any(|ch| ch.is_ascii_alphabetic()) {
        let eff_lang = lang.or_else(|| crate::lang::detect_text_lang(text));
        if matches!(eff_lang, Some(Lang::It)) {
            let lower_raw = text.to_lowercase();
            let raw_words = lower_raw
                .split(|c: char| !c.is_alphabetic())
                .filter(|w| !w.is_empty());
            if raw_words.into_iter().any(|w| matches!(w, "lì" | "là")) {
                return true;
            }
        }
        if matches!(eff_lang, Some(Lang::Fr))
            && (folded.contains("a ce sujet") || folded.contains("a ce propos"))
        {
            return true;
        }
        let pronouns: &[&str] = match eff_lang {
            Some(Lang::De) => DE_STRONG_PRONOUNS,
            Some(Lang::It) => IT_STRONG_PRONOUNS,
            Some(Lang::Fr) => FR_STRONG_PRONOUNS,
            Some(Lang::Es) => ES_STRONG_PRONOUNS,
            _ => EN_STRONG_PRONOUNS,
        };
        let words: Vec<String> = folded
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect();
        for (idx, w) in words.iter().enumerate() {
            if matches!(eff_lang, Some(Lang::Fr)) && w == "il" {
                let prev = idx.checked_sub(1).and_then(|p| words.get(p)).map(String::as_str);
                let prev2 = idx.checked_sub(2).and_then(|p| words.get(p)).map(String::as_str);
                let next = words.get(idx + 1).map(String::as_str);
                let next2 = words.get(idx + 2).map(String::as_str);
                if matches!(prev, Some("faut"))
                    || (prev == Some("t") && matches!(prev2, Some("a")))
                    || matches!(next, Some("faut" | "fallait" | "faudra"))
                    || (next == Some("y") && matches!(next2, Some("a" | "avait" | "aura")))
                {
                    continue;
                }
            }
            if pronouns.contains(&w.as_str()) {
                return true;
            }
            let is_demo = match eff_lang {
                None | Some(Lang::En) => matches!(w.as_str(), "this" | "that" | "these" | "those"),
                Some(Lang::It) => matches!(w.as_str(), "quello" | "quella" | "questo" | "questa"),
                Some(Lang::Es) => matches!(w.as_str(), "ese" | "esa" | "este" | "esta"),
                _ => false,
            };
            if is_demo {
                match words.get(idx + 1).map(String::as_str) {
                    None => return true,
                    Some(next) if LATIN_DEMO_STANDALONE_NEXT.contains(&next) => return true,
                    _ => {}
                }
            }
        }
    }
    false
}

pub fn strip_recall_followup_fillers(query: &str, lang: Option<Lang>) -> QueryFillerCleanResult {
    let mut text = fold_for_search(query);
    if text.trim().is_empty() {
        return QueryFillerCleanResult {
            cleaned_query: String::new(),
            matched_fillers: Vec::new(),
            emptied: true,
        };
    }
    let mut matched_fillers = Vec::new();
    let mut push_filler = |item: &str| {
        if !matched_fillers.iter().any(|existing: &String| existing == item) {
            matched_fillers.push(item.to_owned());
        }
    };
    if contains_cjk(&text) {
        for phrase in ZH_RECALL_FILLER_PHRASES {
            if text.contains(phrase) {
                text = text.replace(phrase, " ");
                push_filler(phrase);
            }
        }
    }
    if text.chars().any(|ch| ch.is_ascii_alphabetic()) {
        for phrase in LATIN_RECALL_FILLER_PHRASES {
            if text.contains(phrase) {
                let (next, hit) = replace_latin_phrase_boundary(&text, phrase);
                if hit {
                    text = next;
                    push_filler(phrase);
                }
            }
        }
    }
    let mut cleaned_buf = String::with_capacity(text.len());
    for ch in text.chars() {
        let is_cjk = is_cjk_char(ch);
        let is_zh_particle = matches!(
            ch,
            '的' | '了' | '吗' | '呢' | '啊' | '吧' | '呀' | '哦' | '哈' | '啦'
        );
        if is_zh_particle {
            cleaned_buf.push(' ');
        } else if is_cjk || ch.is_ascii_alphanumeric() || ch == '-' {
            cleaned_buf.push(ch);
        } else {
            cleaned_buf.push(' ');
        }
    }
    let mut kept_segments = Vec::new();
    for (seg, is_cjk) in split_latin_segments(&cleaned_buf) {
        if seg.is_empty() {
            continue;
        }
        if is_cjk {
            if seg.chars().count() >= 2 {
                kept_segments.push(seg);
            }
        } else if LATIN_RECALL_FILLER_WORDS.contains(&seg.as_str())
        {
            push_filler(&seg);
        } else if is_latin_stopword(&seg)
            || (seg.len() == 1 && !seg.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        } else {
            kept_segments.push(seg);
        }
    }
    let cleaned_query = kept_segments.join(" ");
    let emptied =
        cleaned_query.is_empty() || bm25_tokens(&cleaned_query, lang).is_empty();
    QueryFillerCleanResult {
        cleaned_query,
        matched_fillers,
        emptied,
    }
}

pub fn fallback_query_terms(stripped: &str, lang: Lang) -> Vec<String> {
    fallback_query_terms_with_trace(stripped, lang).0
}

pub fn fallback_query_terms_with_trace(stripped: &str, lang: Lang) -> (Vec<String>, Vec<String>) {
    let mut text = fold_for_search(stripped);
    let mut matched_fillers = Vec::new();
    let mut push_filler = |item: &str| {
        if !matched_fillers.iter().any(|existing: &String| existing == item) {
            matched_fillers.push(item.to_owned());
        }
    };
    if contains_cjk(&text) {
        for phrase in ZH_PHRASE_STOPS {
            if text.contains(phrase) {
                text = text.replace(phrase, " ");
                push_filler(phrase);
            }
        }
    }
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        let is_cjk = is_cjk_char(ch);
        let is_zh_particle = matches!(
            ch,
            '的' | '了' | '吗' | '呢' | '啊' | '吧' | '呀' | '哦' | '哈' | '啦'
        );
        if is_zh_particle {
            cleaned.push(' ');
        } else if is_cjk || ch.is_ascii_alphanumeric() || ch == '-' {
            cleaned.push(ch);
        } else {
            cleaned.push(' ');
        }
    }

    let mut terms = Vec::new();
    let mut seen = BTreeSet::new();
    let mut fallback_raw = Vec::new();
    for (seg, is_cjk) in split_latin_segments(&cleaned) {
        if seg.is_empty() || seg.len() > 128 {
            continue;
        }
        if is_cjk {
            if seen.insert(seg.clone()) {
                terms.push(seg);
                if terms.len() >= 64 {
                    break;
                }
            }
        } else {
            fallback_raw.push(seg.clone());
            let is_stop = is_latin_stopword(&seg);
            if is_stop || (seg.len() == 1 && !seg.bytes().all(|b| b.is_ascii_digit())) {
                if is_stop {
                    push_filler(&seg);
                }
                continue;
            }
            if seen.insert(seg.clone()) {
                terms.push(seg);
                if terms.len() >= 64 {
                    break;
                }
            }
        }
    }
    if terms.is_empty() && !fallback_raw.is_empty() {
        for tok in fallback_raw {
            if tok.len() >= 2 && seen.insert(tok.clone()) {
                terms.push(tok);
                if terms.len() >= 16 {
                    break;
                }
            }
        }
    }
    let _ = lang;
    (terms, matched_fillers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_for_search_handles_diacritics_ligatures_and_german_sharp_s() {
        assert_eq!(fold_for_search("Café à côté de l'hôtel"), "cafe a cote de l'hotel");
        assert_eq!(fold_for_search("Straße in München über Öl"), "strasse in munchen uber ol");
        assert_eq!(fold_for_search("¿Mañana en España?"), "¿manana en espana?");
        assert_eq!(fold_for_search("Città lunedì perché più"), "citta lunedi perche piu");
        assert_eq!(fold_for_search("e\u{0301}te\u{0301}"), "ete");
    }

    #[test]
    fn five_step_pipeline_stems_five_european_languages_and_keeps_cjk_bigrams() {
        let en = bm25_tokens("What are my peanut allergies?", Some(Lang::En));
        let en_doc = bm25_tokens("User has a severe peanut allergy", Some(Lang::En));
        assert!(en.iter().any(|t| en_doc.contains(t) && t.starts_with("allerg")));
        assert!(en.contains(&"peanut".to_owned()));
        assert!(!en.contains(&"pe".to_owned()));

        let es_q = bm25_tokens("¿Cuáles son los presupuestos del proyecto?", Some(Lang::Es));
        let es_d = bm25_tokens("El presupuesto del proyecto es 20000 euros", Some(Lang::Es));
        assert!(es_q.iter().any(|t| es_d.contains(t) && t.starts_with("presupuest")));

        let fr_q = bm25_tokens("Quels filtres pour le modele d'eau de l'appartement ?", Some(Lang::Fr));
        let fr_d = bm25_tokens("J'ai changé le filtre à eau de l'appartement, modèle MRO-800G", Some(Lang::Fr));
        assert!(fr_q.iter().any(|t| fr_d.contains(t) && t.starts_with("filtr")));
        assert!(fr_q.iter().any(|t| fr_d.contains(t) && t.starts_with("model")));
        assert!(fr_d.contains(&"mro800g".to_owned()));
        assert!(fr_d.contains(&"800g".to_owned()));

        let it_q = bm25_tokens("Quali filtri dell'acqua servono?", Some(Lang::It));
        let it_d = bm25_tokens("Ho sostituito il filtro dell'acqua ieri", Some(Lang::It));
        assert!(it_q.iter().any(|t| it_d.contains(t) && t.starts_with("filtr")));

        let de_q = bm25_tokens("Welche Allergien habe ich für Lebensmittel?", Some(Lang::De));
        let de_d = bm25_tokens("Ich habe eine schwere Allergie gegen Erdnüsse", Some(Lang::De));
        assert!(de_q.iter().any(|t| de_d.contains(t) && t.starts_with("allergi")));
        assert!(!de_q.contains(&"fur".to_owned()));

        let zh = bm25_tokens("厨房净水器滤芯型号MRO-800G", Some(Lang::ZhHans));
        assert!(zh.contains(&"净水".to_owned()));
        assert!(zh.contains(&"水器".to_owned()));
        assert!(zh.contains(&"mro800g".to_owned()));
    }

    #[test]
    fn word_boundary_handles_accented_latin_without_false_substring_match() {
        assert!(!matches_word_boundary("Il a répété la phrase", "été"));
        assert!(matches_word_boundary("Cet été nous allons à Rome", "ete"));
        assert!(!matches_word_boundary("El baño está limpio", "año"));
        assert!(matches_word_boundary("El año pasado viajamos", "ano"));
        assert!(matches_word_boundary("厨房净水器滤芯型号", "滤芯"));
    }

    #[test]
    fn recall_followup_fillers_clean_six_languages_and_preserve_entities() {
        let zh_implicit = strip_recall_followup_fillers("有什么要注意的吗？", Some(Lang::ZhHans));
        assert!(zh_implicit.emptied);
        assert!(zh_implicit.matched_fillers.iter().any(|f| f.contains("注意")));

        let zh_entity = strip_recall_followup_fillers("帮我查下做饭给妈妈吃有什么海鲜忌口？", Some(Lang::ZhHans));
        assert!(!zh_entity.emptied);
        assert!(zh_entity.cleaned_query.contains("海鲜"));
        assert!(zh_entity.cleaned_query.contains("忌口"));
        assert!(zh_entity.cleaned_query.contains("妈妈"));
        assert!(zh_entity.matched_fillers.iter().any(|f| f == "帮我查下"));

        let en_implicit = strip_recall_followup_fillers("Anything I should watch out for?", Some(Lang::En));
        assert!(en_implicit.emptied);
        assert!(!en_implicit.matched_fillers.is_empty());

        let en_entity = strip_recall_followup_fillers("What are my peanut allergies?", Some(Lang::En));
        assert!(!en_entity.emptied);
        assert!(en_entity.cleaned_query.contains("peanut"));
        assert!(en_entity.cleaned_query.contains("allergies"));

        let de_implicit = strip_recall_followup_fillers("Muss ich dabei auf etwas achten?", Some(Lang::De));
        assert!(de_implicit.emptied);

        let it_implicit = strip_recall_followup_fillers("C'è qualcosa a cui devo fare attenzione?", Some(Lang::It));
        assert!(it_implicit.emptied);

        let fr_implicit = strip_recall_followup_fillers("Y a-t-il quelque chose auquel je dois faire attention ?", Some(Lang::Fr));
        assert!(fr_implicit.emptied);

        let es_implicit = strip_recall_followup_fillers("¿Hay algo que deba tener en cuenta?", Some(Lang::Es));
        assert!(es_implicit.emptied);
    }
}
