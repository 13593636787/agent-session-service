use serde::{Deserialize, Serialize};

pub const SUPPORTED_LANGS: [&str; 6] = ["zh-Hans", "en", "de", "it", "fr", "es"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Lang {
    #[default]
    #[serde(rename = "zh-Hans")]
    ZhHans,
    #[serde(rename = "en")]
    En,
    #[serde(rename = "de")]
    De,
    #[serde(rename = "it")]
    It,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "es")]
    Es,
}

impl Lang {
    pub const ALL: [Lang; 6] = [
        Lang::ZhHans,
        Lang::En,
        Lang::De,
        Lang::It,
        Lang::Fr,
        Lang::Es,
    ];

    pub fn parse_strict(code: &str) -> Option<Self> {
        match code {
            "zh-Hans" => Some(Self::ZhHans),
            "en" => Some(Self::En),
            "de" => Some(Self::De),
            "it" => Some(Self::It),
            "fr" => Some(Self::Fr),
            "es" => Some(Self::Es),
            _ => None,
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        let trimmed = code.trim();
        if let Some(strict) = Self::parse_strict(trimmed) {
            return Some(strict);
        }
        let lower = trimmed.to_ascii_lowercase().replace('_', "-");
        let base = lower.split('-').next().unwrap_or("");
        match lower.as_str() {
            "zh" | "zh-cn" | "zh-hans" | "zh-sg" => Some(Self::ZhHans),
            _ => match base {
                "en" => Some(Self::En),
                "de" => Some(Self::De),
                "it" => Some(Self::It),
                "fr" => Some(Self::Fr),
                "es" => Some(Self::Es),
                _ => None,
            },
        }
    }

    pub fn parse_relaxed(code: &str) -> Option<Self> {
        if let Some(parsed) = Self::parse(code) {
            return Some(parsed);
        }
        let folded = crate::text_norm::fold_for_search(code.trim());
        match folded.as_str() {
            "中文" | "简体中文" | "汉语" | "普通话" | "国语" | "chinese" | "simplified chinese"
            | "mandarin" | "chinesisch" | "cinese" | "chinois" | "chino" => Some(Self::ZhHans),
            "英文" | "英语" | "english" | "englisch" | "inglese" | "anglais" | "ingles" => {
                Some(Self::En)
            }
            "德文" | "德语" | "german" | "deutsch" | "tedesco" | "allemand" | "aleman" => {
                Some(Self::De)
            }
            "意文" | "意大利语" | "意大利文" | "italian" | "italienisch" | "italiano"
            | "italien" => Some(Self::It),
            "法文" | "法语" | "french" | "franzosisch" | "franzoesisch" | "francese"
            | "francais" | "frances" => Some(Self::Fr),
            "西文" | "西班牙语" | "西班牙文" | "spanish" | "spanisch" | "spagnolo"
            | "espagnol" | "espanol" => Some(Self::Es),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZhHans => "zh-Hans",
            Self::En => "en",
            Self::De => "de",
            Self::It => "it",
            Self::Fr => "fr",
            Self::Es => "es",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ZhHans => "Simplified Chinese",
            Self::En => "English",
            Self::De => "German",
            Self::It => "Italian",
            Self::Fr => "French",
            Self::Es => "Spanish",
        }
    }

    pub const fn prefers_dmy(self) -> bool {
        matches!(self, Self::De | Self::It | Self::Fr | Self::Es)
    }

    pub const fn is_latin(self) -> bool {
        !matches!(self, Self::ZhHans)
    }
}

pub fn detect_text_lang(text: &str) -> Option<Lang> {
    if text
        .chars()
        .any(|c| matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'))
    {
        return Some(Lang::ZhHans);
    }
    let lower = text.to_lowercase().replace('’', "'");
    let mut scores = [0i32; 5];

    if lower.contains('¿') || lower.contains('¡') || lower.contains('ñ') {
        scores[4] += 8;
    }
    if lower.contains('ß') {
        scores[1] += 8;
    }
    if lower.contains('ä') || lower.contains('ö') || lower.contains('ü') {
        scores[1] += 5;
    }
    if lower.contains('ç')
        || lower.contains('œ')
        || lower.contains('ê')
        || lower.contains('â')
        || lower.contains('î')
        || lower.contains('û')
        || lower.contains('ë')
        || lower.contains('ï')
    {
        scores[3] += 6;
    }
    if lower.contains('ì') || lower.contains('ò') || lower.contains('ù') {
        scores[2] += 5;
    }
    if lower.contains('á') || lower.contains('í') || lower.contains('ó') || lower.contains('ú') {
        scores[4] += 3;
    }

    const EN_PHRASES: &[&str] = &[
        "don't", "doesn't", "didn't", "won't", "can't", "isn't", "aren't", "wasn't", "weren't",
        "i'm", "i've", "i'll", "we're", "what's", "that's", "there's", "it's",
        "day before yesterday", "the other day", "two weeks ago", "last week", "last month",
        "next week", "next month", "this weekend", "from now on", "by default",
    ];
    const DE_PHRASES: &[&str] = &[
        "vor zwei", "vor drei", "vor einem", "letzte woche", "letzten monat", "nächste woche",
        "naechste woche", "nächsten monat", "naechsten monat", "in den letzten", "guten morgen",
        "guten abend", "vielen dank", "alles klar", "wie spät", "wie spat", "ab sofort",
        "ende des monats",
    ];
    const IT_PHRASES: &[&str] = &[
        "l'altro", "dov'è", "dov'e", "cos'è", "cos'e", "dell'", "all'", "nell'", "sull'", "dall'",
        "dopodomani", "fine settimana", "settimana scorsa", "mese scorso", "prossimo mese",
        "prossima settimana", "due settimane fa", "giorni fa", "settimane fa", "mesi fa",
        "a metà", "a meta", "a inizio", "a fine", "d'ora in poi", "di default", "per favore",
    ];
    const FR_PHRASES: &[&str] = &[
        "aujourd'hui", "qu'est", "c'est", "j'ai", "j'en", "n'oublie", "d'ici", "d'accord",
        "l'an ", "l'autre", "s'il", "il y a", "avant-hier", "après-demain", "apres-demain",
        "semaine dernière", "semaine derniere", "mois dernier", "mois prochain", "derniers jours",
        "week-end", "par défaut", "par defaut", "fin du mois", "tout à l'heure",
    ];
    const ES_PHRASES: &[&str] = &[
        "pasado mañana", "pasado manana", "anteayer", "dentro de ", "el mes que viene",
        "la semana que viene", "hace dos", "hace tres", "hace un", "semana pasada", "mes pasado",
        "a mediados de", "a principios de", "a finales de", "a fin de", "fin de semana",
        "los últimos", "los ultimos", "por favor", "por defecto", "a partir de ahora",
    ];
    for p in EN_PHRASES {
        if lower.contains(p) {
            scores[0] += 6;
        }
    }
    for p in DE_PHRASES {
        if lower.contains(p) {
            scores[1] += 6;
        }
    }
    for p in IT_PHRASES {
        if lower.contains(p) {
            scores[2] += 6;
        }
    }
    for p in FR_PHRASES {
        if lower.contains(p) {
            scores[3] += 6;
        }
    }
    for p in ES_PHRASES {
        if lower.contains(p) {
            scores[4] += 6;
        }
    }

    const EN_WORDS: &[&str] = &[
        "the", "and", "for", "of", "to", "is", "are", "you", "we", "they", "it", "its", "them",
        "him", "his", "she", "been", "being", "out", "into", "over", "after", "before", "under",
        "because", "every", "other", "only", "just", "very", "much", "more", "most", "some",
        "any", "both", "each", "few", "many", "such", "own", "same", "than", "then", "now",
        "here", "there", "without", "within", "during", "until", "since", "while", "already",
        "yet", "soon", "later", "nothing", "neither",
        "what", "where", "when", "which", "who", "why", "how", "this", "that", "these",
        "those", "with", "from", "have", "has", "had", "was", "were", "will", "would", "should",
        "could", "does", "did", "please", "thanks", "hello", "tomorrow", "yesterday", "today",
        "tonight", "week", "weeks", "month", "months", "year", "years", "day", "days", "ago",
        "always", "never", "forget", "remember", "my", "your", "our", "their", "about", "change",
        "update", "delete", "remove", "prefer", "allergic", "allergy", "monday", "tuesday",
        "wednesday", "thursday", "friday", "saturday", "sunday", "january", "february", "march",
        "april", "june", "july", "august", "october", "november", "december", "early", "mid",
        "late", "past", "next", "last", "quote", "scheduled", "checkup", "weather", "bedroom",
        "kitchen", "living", "morning", "evening", "afternoon", "appointment", "warranty",
        "filter", "invoice", "receipt", "budget", "remind", "discuss", "discussed", "mentioned",
    ];
    const DE_WORDS: &[&str] = &[
        "ich", "nicht", "und", "der", "die", "das", "dem", "den", "des", "ein", "eine", "einen",
        "einem", "einer", "eines", "mit", "von", "vom", "für", "fuer", "vor", "auf", "aus", "bei",
        "zum", "zur", "nach", "über", "ueber", "war", "ist", "sind", "haben", "habe", "hat",
        "hatte", "wird", "wir", "uns", "mich", "mir", "dich", "dir", "kann", "kannst", "können",
        "muss", "musst", "soll", "will", "darf", "bitte", "danke", "hallo", "heute", "morgen",
        "gestern", "vorgestern", "übermorgen", "uebermorgen", "woche", "wochen", "monat", "monate",
        "monaten", "jahr", "jahre", "jahren", "tag", "tage", "tagen", "zwei", "drei", "vier",
        "fünf", "fuenf", "immer", "vergiss", "lösche", "loesche", "mein", "meine", "meinen",
        "meinem", "dein", "deine", "unser", "unsere", "welche", "welcher", "welches", "welchen",
        "wann", "warum", "wie", "was", "wo", "letzte", "letzten", "letztes", "nächste",
        "naechste", "nächsten", "naechsten", "anfang", "mitte", "ende", "montag", "dienstag",
        "mittwoch", "donnerstag", "freitag", "samstag", "sonntag", "januar", "februar", "märz",
        "maerz", "mai", "juni", "juli", "oktober", "dezember", "besprochen", "angebot", "termin",
        "zimmer", "musik", "lautstärke", "sprache", "antwort", "antworten", "wetter", "keller",
        "dach", "kamin", "rechnung", "garantie", "arzt", "zahnarzt", "impfung", "kueche",
        "küche", "wohnzimmer", "schlafzimmer",
    ];
    const IT_WORDS: &[&str] = &[
        "che", "chi", "dove", "quando", "come", "qual", "quale", "quali", "perché", "perche",
        "cosa", "domani", "ieri", "oggi", "stamattina", "stasera", "settimana", "settimane",
        "mese", "mesi", "anno", "anni", "giorno", "giorni", "due", "tre", "quattro", "cinque",
        "sempre", "dimentica", "ricorda", "cancella", "ciao", "grazie", "buongiorno", "buonasera",
        "senza", "anche", "molto", "sono", "siamo", "abbiamo", "puoi", "posso", "voglio", "devo",
        "questo", "questa", "questi", "queste", "quello", "quella", "mio", "mia", "miei", "mie",
        "tuo", "tua", "tuoi", "tue", "nostro", "nostra", "lo", "gli", "dei", "degli",
        "dello", "della", "delle", "nel", "nello", "nella", "nelle", "negli", "sul", "sullo",
        "sulla", "dal", "dallo", "dalla", "scorsa", "prossima", "scorso", "prossimo", "ultimi",
        "ultime", "inizio", "metà", "meta", "preferisco", "allergico", "allergica", "più", "piu",
        "lunedì", "lunedi", "martedì", "martedi", "mercoledì", "mercoledi", "giovedì", "giovedi",
        "venerdì", "venerdi", "sabato", "domenica", "gennaio", "febbraio", "aprile",
        "maggio", "giugno", "luglio", "settembre", "ottobre", "dicembre",
        "preventivo", "certificato", "appuntamento", "pianoforte", "cucina", "soggiorno",
        "spazzacamino", "vaccinazione", "antirabbica", "risposta", "risposte", "acqua",
        "garanzia", "fattura", "visita", "dentista", "veterinario",
        "ho", "hai", "hanno", "fatto", "stato", "stata", "stati", "state", "mostrato",
        "completato", "errore", "solare", "impresa", "richiamo", "canna", "fumaria", "clinica",
        "viene", "annotato", "elettricista", "idraulico", "caldaia", "soffitta", "chiavi",
        "scorta", "bidoni", "contatore", "abbonamento", "termostato",
    ];
    const FR_WORDS: &[&str] = &[
        "quoi", "où", "ou", "quand", "comment", "quel", "quelle", "quels", "quelles", "pourquoi",
        "demain", "hier", "semaine", "semaines", "mois", "jour", "jours", "année", "annee", "ans",
        "deux", "trois", "quatre", "cinq", "toujours", "oublie", "oublier", "supprime",
        "supprimer", "efface", "bonjour", "bonsoir", "merci", "salut", "avec", "pour", "dans",
        "sans", "mais", "aussi", "très", "tres", "suis", "sommes", "avons", "avez", "peux",
        "veux", "dois", "cette", "cet", "ces", "mon", "ma", "mes", "ton", "tes", "notre", "nos",
        "des", "aux", "chez", "dernière", "derniere", "derniers", "dernières", "dernieres",
        "prochaine", "dernier", "prochain", "début", "debut", "préfère", "prefere", "allergique",
        "pas", "jamais", "veuillez", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi",
        "dimanche", "janvier", "février", "fevrier", "mars", "avril", "juin", "juillet", "août",
        "aout", "septembre", "octobre", "décembre", "decembre", "devis", "salon", "chambre",
        "cuisine", "été", "ete", "fait", "était", "etait", "réponse", "réponses", "reponse",
        "reponses", "onduleur", "ramoneur", "cheminée", "cheminee", "combles", "facture",
        "garantie", "filtre", "eau", "médecin", "medecin", "dentiste", "vétérinaire",
        "et", "solaire", "erreur", "affiché", "affiche", "terminé", "termine", "délivré",
        "delivre", "entreprise", "rappel", "clinique", "chien", "reçu", "recu", "annuelle",
        "annuel", "certificat", "laine", "minérale", "minerale", "électricien", "electricien",
        "plombier", "chaudière", "chaudiere", "clés", "cles", "secours", "compteur", "casier",
        "lumières", "lumieres", "vient", "noté", "discuté", "discute",
    ];
    const ES_WORDS: &[&str] = &[
        "qué", "quién", "quien", "dónde", "donde", "cuándo", "cuando", "cómo", "como", "cuál",
        "cual", "cuáles", "cuales", "mañana", "manana", "ayer", "hoy", "semana", "semanas",
        "mes", "meses", "año", "ano", "años", "anos", "día", "dia", "días", "dias", "dos",
        "tres", "cuatro", "cinco", "siempre", "olvida", "olvidar", "recuerda", "borra", "borrar",
        "hola", "gracias", "buenos", "buenas", "para", "sin", "pero", "también", "tambien", "muy",
        "estoy", "está", "están", "tengo", "tienes", "tenemos", "hemos", "hace", "hay", "puedes",
        "puedo", "quiero", "necesito", "sé", "soy", "eres", "este", "esta", "estos", "estas",
        "mis", "tus", "sus", "nuestro", "nuestra", "los", "las", "pasada", "pasado", "próxima",
        "proxima", "próximo", "proximo", "últimos", "ultimos", "principios", "mediados",
        "finales", "prefiero", "alérgico", "alergico", "alérgica", "alergica", "nunca", "jamás",
        "jamas", "lunes", "martes", "miércoles", "miercoles", "jueves", "viernes", "sábado",
        "sabado", "enero", "febrero", "abril", "mayo", "junio", "julio", "octubre",
        "noviembre", "diciembre", "presupuesto", "cita", "certificado", "chimenea",
        "deshollinador", "cocina", "salón", "salon", "respuesta", "respuestas", "hablamos",
        "dijimos", "acordamos", "anotamos", "vacuna", "inversor", "garantía", "garantia",
        "factura", "médico", "medico", "dentista", "veterinario",
    ];

    for raw in lower.split(|c: char| !c.is_alphanumeric() && c != '\'') {
        let trimmed = raw.trim_matches('\'');
        if trimmed.is_empty() {
            continue;
        }
        let tok = if let Some((prefix, rest)) = trimmed.split_once('\'') {
            if !rest.is_empty()
                && matches!(
                    prefix,
                    "l" | "d"
                        | "qu"
                        | "s"
                        | "n"
                        | "j"
                        | "c"
                        | "m"
                        | "t"
                        | "dell"
                        | "all"
                        | "nell"
                        | "sull"
                        | "dall"
                        | "un"
                        | "quest"
                        | "gl"
                )
            {
                rest
            } else {
                trimmed
            }
        } else {
            trimmed
        };
        if tok == "à" {
            scores[3] += 5;
        } else if tok == "è" {
            scores[2] += 6;
        } else if matches!(tok, "déjà" | "voilà" | "delà") {
            scores[3] += 5;
        } else if tok.ends_with('à') && tok.chars().count() >= 2 {
            scores[2] += 4;
        }
        if matches!(
            tok,
            "perché"
                | "poiché"
                | "benché"
                | "affinché"
                | "cosicché"
                | "giacché"
                | "finché"
                | "purché"
                | "sicché"
                | "nonché"
                | "anziché"
                | "macché"
        ) {
            scores[2] += 5;
        } else if tok.contains('é') {
            if tok.ends_with("ée")
                || tok.ends_with("ées")
                || tok.ends_with("és")
                || tok.ends_with("ité")
                || tok.ends_with("ités")
                || tok.starts_with("ré")
                || tok.starts_with("dé")
                || tok.starts_with("élec")
                || tok.starts_with("télé")
            {
                scores[3] += 3;
            } else if !ES_WORDS.contains(&tok) {
                scores[3] += 1;
            }
        }
        if tok.contains('è') && tok != "è" {
            if tok == "caffè" {
                scores[2] += 4;
            } else if tok.ends_with("ère")
                || tok.ends_with("ères")
                || tok.ends_with("ème")
                || tok.ends_with("èmes")
                || tok.ends_with("ès")
                || tok.contains("ème")
                || tok.contains("èc")
            {
                scores[3] += 4;
            } else {
                scores[2] += 1;
                scores[3] += 1;
            }
        }

        if EN_WORDS.contains(&tok) {
            scores[0] += 3;
        }
        if DE_WORDS.contains(&tok) {
            scores[1] += 3;
        }
        if IT_WORDS.contains(&tok) {
            scores[2] += 3;
        }
        if FR_WORDS.contains(&tok) {
            scores[3] += 3;
        }
        if ES_WORDS.contains(&tok) {
            scores[4] += 3;
        }

        match tok {
            "el" | "por" | "del" => {
                if tok == "del" {
                    scores[2] += 1;
                    scores[4] += 1;
                } else {
                    scores[4] += 2;
                }
            }
            "di" | "per" | "fa" => scores[2] += 2,
            "im" => scores[1] += 2,
            "am" => {
                scores[0] += 1;
                scores[1] += 1;
            }
            "du" => {
                scores[1] += 1;
                scores[3] += 1;
            }
            "tu" => {
                scores[2] += 1;
                scores[3] += 1;
                scores[4] += 1;
            }
            "de" => {
                scores[3] += 1;
                scores[4] += 1;
            }
            "le" | "il" | "novembre" => {
                scores[2] += 1;
                scores[3] += 1;
            }
            "ha" | "filtro" | "marzo" | "agosto" => {
                scores[2] += 1;
                scores[4] += 1;
            }
            "les" => {
                scores[3] += 2;
                scores[4] += 1;
            }
            "la" => {
                scores[2] += 1;
                scores[3] += 1;
                scores[4] += 1;
            }
            "con" | "era" => {
                scores[2] += 1;
                scores[4] += 1;
            }
            "que" | "qui" => {
                scores[3] += 1;
                scores[4] += 1;
            }
            "non" | "plus" => {
                scores[2] += 1;
                scores[3] += 1;
            }
            "une" | "est" => scores[3] += 2,
            "una" | "uno" => {
                scores[2] += 1;
                scores[4] += 1;
            }
            "en" => {
                scores[3] += 1;
                scores[4] += 1;
            }
            "in" => {
                scores[0] += 1;
                scores[1] += 1;
                scores[2] += 1;
            }
            _ => {}
        }

        let char_len = tok.chars().count();
        if char_len >= 6 {
            if tok.ends_with("ung")
                || tok.ends_with("ungen")
                || tok.ends_with("heit")
                || tok.ends_with("keit")
                || tok.ends_with("schaft")
                || tok.ends_with("lich")
                || tok.ends_with("isch")
                || tok.ends_with("chen")
                || tok.ends_with("lein")
                || tok.ends_with("ierung")
            {
                scores[1] += 2;
            }
            if tok.ends_with("zione")
                || tok.ends_with("zioni")
                || tok.ends_with("sione")
                || tok.ends_with("sioni")
                || tok.ends_with("mento")
                || tok.ends_with("menti")
                || tok.ends_with("ezza")
                || tok.ends_with("ezze")
                || tok.ends_with("aggio")
                || tok.ends_with("atura")
                || tok.ends_with("trice")
            {
                scores[2] += 2;
            }
            if tok.ends_with("ción")
                || tok.ends_with("cion")
                || tok.ends_with("ciones")
                || tok.ends_with("miento")
                || tok.ends_with("mientos")
                || tok.ends_with("ador")
                || tok.ends_with("adora")
                || tok.ends_with("adores")
                || tok.ends_with("idad")
                || tok.ends_with("idades")
                || tok.ends_with("iendo")
                || tok.ends_with("anza")
            {
                scores[4] += 2;
            }
            if tok.ends_with("ique")
                || tok.ends_with("iques")
                || tok.ends_with("euse")
                || tok.ends_with("euses")
                || tok.ends_with("oire")
                || tok.ends_with("oires")
                || tok.ends_with("eau")
                || tok.ends_with("eaux")
                || tok.ends_with("age")
            {
                scores[3] += 2;
            }
            if tok.ends_with("ing")
                || tok.ends_with("ness")
                || tok.ends_with("ship")
                || tok.ends_with("ight")
                || tok.ends_with("ould")
                || tok.ends_with("less")
                || tok.ends_with("ized")
                || tok.ends_with("izing")
            {
                scores[0] += 2;
            }
            if tok.ends_with("tion") || tok.ends_with("ment") {
                scores[0] += 1;
                scores[3] += 1;
            }
        }
    }

    let langs = [Lang::En, Lang::De, Lang::It, Lang::Fr, Lang::Es];
    let mut best_idx = 0usize;
    let mut best_score = scores[0];
    let mut tie = false;
    for (i, &s) in scores.iter().enumerate().skip(1) {
        if s > best_score {
            best_score = s;
            best_idx = i;
            tie = false;
        } else if s == best_score && s > 0 {
            tie = true;
        }
    }
    if best_score >= 2 && !tie {
        Some(langs[best_idx])
    } else {
        None
    }
}

pub fn resolve_api_lang(explicit: Option<Lang>, text: &str) -> Lang {
    resolve_api_lang_with_default(explicit, text, Lang::En)
}

pub fn resolve_api_lang_with_default(
    explicit: Option<Lang>,
    text: &str,
    default_lang: Lang,
) -> Lang {
    explicit.unwrap_or_else(|| detect_text_lang(text).unwrap_or(default_lang))
}

pub fn resolve_lang(
    explicit: Option<&str>,
    text: &str,
    recent_lang: Option<&str>,
    locale_pref: Option<&str>,
    default_lang: Lang,
) -> Lang {
    if let Some(code) = explicit.and_then(Lang::parse) {
        return code;
    }
    if let Some(detected) = detect_text_lang(text) {
        return detected;
    }
    if let Some(recent) = recent_lang.and_then(Lang::parse) {
        return recent;
    }
    if let Some(pref) = locale_pref.and_then(Lang::parse) {
        return pref;
    }
    default_lang
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_supports_canonical_and_bcp47_six_languages() {
        for (raw, expected) in [
            ("zh-Hans", Lang::ZhHans),
            ("zh-CN", Lang::ZhHans),
            ("en", Lang::En),
            ("en-US", Lang::En),
            ("de", Lang::De),
            ("de-DE", Lang::De),
            ("it", Lang::It),
            ("it-IT", Lang::It),
            ("fr", Lang::Fr),
            ("fr-FR", Lang::Fr),
            ("es", Lang::Es),
            ("es-MX", Lang::Es),
        ] {
            assert_eq!(Lang::parse(raw), Some(expected), "{raw}");
        }
        assert_eq!(Lang::parse("ja"), None);
        assert_eq!(Lang::parse_strict("zh-CN"), None);
        assert_eq!(Lang::parse_strict("es"), Some(Lang::Es));
    }

    #[test]
    fn detect_text_lang_identifies_all_six_languages() {
        assert_eq!(detect_text_lang("我家净水器滤芯型号是什么？"), Some(Lang::ZhHans));
        assert_eq!(detect_text_lang("What is my water filter model?"), Some(Lang::En));
        assert_eq!(detect_text_lang("Welche Allergie habe ich für morgen?"), Some(Lang::De));
        assert_eq!(detect_text_lang("Qual è il modello del filtro dell'acqua domani?"), Some(Lang::It));
        assert_eq!(detect_text_lang("Quel est le modèle du filtre à eau pour demain ?"), Some(Lang::Fr));
        assert_eq!(detect_text_lang("¿Cuál es el presupuesto del proyecto para mañana?"), Some(Lang::Es));
        assert_eq!(detect_text_lang("Tollwutimpfung vor zwei Wochen"), Some(Lang::De));
        assert_eq!(detect_text_lang("Vaccinazione antirabbica due settimane fa"), Some(Lang::It));
        assert_eq!(detect_text_lang("Certificato spazzacamino a metà ottobre"), Some(Lang::It));
        assert_eq!(detect_text_lang("Qual era il certificato dello spazzacamino a metà ottobre?"), Some(Lang::It));
        assert_eq!(detect_text_lang("Certificado deshollinador chimenea a mediados de octubre"), Some(Lang::Es));
        assert_eq!(detect_text_lang("MRO-800G"), None);
        assert_eq!(resolve_api_lang(None, "MRO-800G"), Lang::En);
        assert_eq!(resolve_api_lang(Some(Lang::De), "MRO-800G"), Lang::De);
    }

    #[test]
    fn resolve_lang_follows_five_tier_precedence() {
        assert_eq!(
            resolve_lang(Some("fr"), "What is my budget?", Some("de"), Some("it"), Lang::ZhHans),
            Lang::Fr
        );
        assert_eq!(
            resolve_lang(None, "¿Dónde está mi pasaporte?", Some("zh-Hans"), Some("en"), Lang::ZhHans),
            Lang::Es
        );
        assert_eq!(
            resolve_lang(None, "MRO-800G", Some("it"), Some("de"), Lang::ZhHans),
            Lang::It
        );
        assert_eq!(
            resolve_lang(None, "MRO-800G", None, Some("de"), Lang::ZhHans),
            Lang::De
        );
        assert_eq!(
            resolve_lang(None, "MRO-800G", None, None, Lang::ZhHans),
            Lang::ZhHans
        );
    }
}
