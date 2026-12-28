use agent_session_service::{
    contract::{MemoryEntry, MemoryKind, MessageInput, Role, Scope},
    dates::{resolve_validity_date_at_for_lang, Calendar, DateWindow},
    lang::{detect_text_lang, resolve_lang, Lang, SUPPORTED_LANGS},
    private_policy,
    retrieval,
    shared::{validate_category, Operation, Policy, PublicProposal},
    store::Store,
};
use chrono::NaiveDate;
use serde_json::json;

fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

#[test]
fn six_by_six_locale_preference_switches_are_grounded_and_eligible() {
    let policy = Policy::defaults().unwrap();
    let matrix: &[(&str, &str)] = &[
        ("以后用中文回复我", "zh-Hans"),
        ("以后用英文回复我", "en"),
        ("以后用德语回复我", "de"),
        ("以后用意大利语回复我", "it"),
        ("以后用法语回复我", "fr"),
        ("以后用西班牙语回复我", "es"),
        ("From now on reply to me in Chinese", "zh-Hans"),
        ("Switch to English please", "en"),
        ("Reply to me in German from now on", "de"),
        ("Switch to Italian from now on", "it"),
        ("Speak to me in French from now on", "fr"),
        ("Switch to Spanish please", "es"),
        ("Antworte mir ab sofort auf Chinesisch", "zh-Hans"),
        ("Sprich ab sofort Englisch mit mir", "en"),
        ("Wechsle ab sofort auf Deutsch", "de"),
        ("Antworte mir bitte auf Italienisch", "it"),
        ("Sprich ab sofort auf Französisch mit mir", "fr"),
        ("Wechsle auf Spanisch bitte", "es"),
        ("D'ora in poi rispondimi in cinese", "zh-Hans"),
        ("Passa all'inglese d'ora in poi", "en"),
        ("Parlami in tedesco da adesso", "de"),
        ("Rispondimi sempre in italiano", "it"),
        ("Passa al francese per favore", "fr"),
        ("Passa allo spagnolo d'ora in poi", "es"),
        ("Désormais réponds-moi en chinois", "zh-Hans"),
        ("Passe en anglais désormais", "en"),
        ("Parle-moi en allemand désormais", "de"),
        ("Réponds-moi en italien s'il te plaît", "it"),
        ("Passe en français par défaut", "fr"),
        ("Parle-moi en espagnol désormais", "es"),
        ("A partir de ahora respóndeme en chino", "zh-Hans"),
        ("Cambia al inglés por defecto", "en"),
        ("Háblame en alemán a partir de ahora", "de"),
        ("Respóndeme en italiano siempre", "it"),
        ("Cambia al francés a partir de ahora", "fr"),
        ("Háblame en español siempre", "es"),
    ];
    for &(utterance, target_locale) in matrix {
        let eligible = policy.eligible_upserts(&[utterance]);
        assert!(
            eligible.contains(&"locale_preference"),
            "eligible_upserts missed locale_preference for `{utterance}`: {eligible:?}"
        );
        let proposal = PublicProposal {
            category: "locale_preference".into(),
            operation: Operation::Insert,
            id: String::new(),
            value: json!({"locale": target_locale}),
            evidence: utterance.into(),
        };
        assert!(
            policy.admits(&proposal, &[utterance]),
            "Policy::admits rejected `{utterance}` -> `{target_locale}`"
        );
        assert!(
            validate_category("locale_preference", &json!([{"locale": target_locale}])).is_ok()
        );
    }
}

#[test]
fn multilingual_private_prefilter_skips_noise_and_commands_while_passing_personal_facts() {
    let rules = private_policy::rules().unwrap();

    for skip in [
        "你好",
        "打开客厅的灯",
        "hello",
        "turn on kitchen light",
        "What is photosynthesis?",
        "Hallo",
        "schalte das Licht ein",
        "Was ist die Hauptstadt von Frankreich?",
        "Ciao",
        "Buongiorno!",
        "Accendi la luce del soggiorno",
        "Cos'è la fotosintesi?",
        "Bonjour",
        "Merci beaucoup",
        "Allume la lumière du salon",
        "Qu'est-ce que la photosynthèse ?",
        "Hola",
        "Muchas gracias",
        "Enciende la luz del salón",
        "¿Qué es la gravedad?",
    ] {
        assert!(rules.skip_recall(skip), "expected skip_recall=true for `{skip}`");
    }

    for keep in [
        "我对什么过敏？",
        "昨天聊的净水器滤芯型号是什么？",
        "What are my peanut allergies?",
        "What did we discuss yesterday about the water filter?",
        "Welche Allergien habe ich?",
        "Was haben wir gestern über den Wasserfilter besprochen?",
        "Che allergie ho?",
        "Qual è il modello del mio filtro dell'acqua?",
        "Cosa abbiamo detto ieri sul progetto?",
        "Quelles allergies ai-je ?",
        "Quel est le modèle de mon filtre à eau ?",
        "Qu'a-t-on dit hier sur le budget ?",
        "¿Qué alergias tengo?",
        "¿Cuál es el modelo de mi filtro de agua?",
        "¿Qué hablamos ayer sobre el presupuesto?",
    ] {
        assert!(!rules.skip_recall(keep), "expected skip_recall=false for `{keep}`");
    }

    for fact in [
        "我对花生过敏，点餐要避开花生",
        "I am severely allergic to peanuts.",
        "Ich bin stark gegen Erdnüsse allergisch.",
        "Sono fortemente allergico alle arachidi.",
        "Je suis gravement allergique aux arachides.",
        "Soy muy alérgico a los cacahuetes.",
    ] {
        assert!(!rules.no_information(fact), "expected no_information=false for `{fact}`");
        assert!(rules.admits(fact), "expected admits=true for `{fact}`");
        assert!(rules.note_fact(fact), "expected note_fact=true for `{fact}`");
    }
    for skip_ctx in [
        "回放昨天的客厅摄像头录像",
        "Replay yesterday's living room camera recording",
        "Zeige die Kameraaufnahme von gestern aus dem Wohnzimmer",
        "Mostra la registrazione telecamera di ieri del soggiorno",
        "Affiche l'enregistrement caméra d'hier du salon",
        "Muestra la grabación de cámara de ayer del salón",
    ] {
        assert!(
            rules.skip_context_recall(skip_ctx),
            "expected skip_context_recall=true for `{skip_ctx}`"
        );
    }
}

#[test]
fn multilingual_public_policy_covers_retraction_and_negated_forget_in_six_languages() {
    let policy = Policy::defaults().unwrap();
    for (msg, expected_cat) in [
        ("以后音箱放歌多放爵士乐", "media_preferences"),
        ("I prefer brief bullet replies from now on", "reply_preferences"),
        ("Lautstärke ab sofort maximal 40 Prozent", "volume_preference"),
        ("Wenn ich sage Licht einschalten, schalte standardmäßig das Wohnzimmerlicht ein.", "clarification_defaults"),
        ("Jazz habe ich satt, spiel keinen Jazz mehr ab und empfiehl mehr Klassik.", "media_preferences"),
        ("D'ora in poi non mettere più il rock", "media_preferences"),
        ("Sono stufo del jazz, basta con il jazz e consigliami più musica classica.", "media_preferences"),
        ("Désormais, la chambre d'amis signifie la chambre nord", "device_aliases"),
        ("J'en ai marre du jazz, arrête de jouer du jazz et recommande plus de musique classique.", "media_preferences"),
        ("A partir de ahora cuando digo enciende la luz, enciende el salón", "clarification_defaults"),
        ("Estoy harto del jazz, deja de poner jazz y recomienda más música clásica.", "media_preferences"),
    ] {
        let cats = policy.eligible_upserts(&[msg]);
        assert!(
            cats.contains(&expected_cat),
            "expected `{expected_cat}` in {cats:?} for `{msg}`"
        );
        assert!(
            policy.admits(
                &agent_session_service::shared::PublicProposal {
                    operation: agent_session_service::shared::Operation::Update,
                    category: expected_cat.into(),
                    value: serde_json::json!({}),
                    id: "c0".into(),
                    evidence: msg.into(),
                },
                &[msg],
            ),
            "expected policy.admits=true for `{expected_cat}` on `{msg}`"
        );
    }

    for negated in [
        "千万别忘掉我对花生过敏",
        "Never forget my peanut allergy",
        "Vergiss meine Erdnussallergie bitte nicht",
        "Vergiss meine schwere Erdnussallergie bitte niemals.",
        "Lösche meine Antwortstil Präferenz bitte nicht.",
        "Non dimenticare la mia allergia alle arachidi",
        "Non eliminare mai la mia preferenza sullo stile di risposta.",
        "N'oublie pas mon allergie aux arachides",
        "N'oublie jamais mon allergie grave aux arachides.",
        "Ne supprime jamais ma préférence de style de réponse.",
        "No olvides mi alergia a los cacahuetes",
        "Nunca borres mi preferencia de estilo de respuesta.",
    ] {
        assert!(
            !policy.user_allows_delete(&[negated]),
            "negated forget must block delete for `{negated}`"
        );
    }

    assert!(
        policy.user_allows_delete(&["Lösche den Alias für Kinderzimmer, ich benutze ihn nicht mehr."]),
        "explicit German delete with second-clause negation must stay allowed"
    );

    for hypo in [
        "如果我搬到上海会怎样？",
        "Suppose I switch to French, what happens?",
        "Falls ich nach München ziehe?",
        "Se io cambiassi lingua in francese?",
        "Si je changeais de langue pour l'espagnol ?",
        "¿Si yo cambiara el volumen al 20%?",
    ] {
        assert!(
            policy.eligible_upserts(&[hypo]).is_empty(),
            "hypothetical/question should not be eligible: `{hypo}`"
        );
    }
}

#[test]
fn multilingual_dates_cover_dmy_mdy_diacritic_free_and_all_six_languages() {
    let today = d("2026-12-03");
    let cal = Calendar::new().unwrap();

    assert_eq!(
        resolve_validity_date_at_for_lang("05/12/2026", today, Some(Lang::It)).unwrap(),
        "2026/12/05"
    );
    assert_eq!(
        resolve_validity_date_at_for_lang("05/12/2026", today, Some(Lang::Es)).unwrap(),
        "2026/12/05"
    );
    assert_eq!(
        resolve_validity_date_at_for_lang("12/05/2026", today, Some(Lang::En)).unwrap(),
        "2026/12/05"
    );
    assert_eq!(
        resolve_validity_date_at_for_lang("25/12/2026", today, Some(Lang::En)).unwrap(),
        "2026/12/25"
    );

    for (lang, phrase, expected) in [
        (Lang::It, "lunedì prossimo", "2026/12/07"),
        (Lang::It, "lunedi prossimo", "2026/12/07"),
        (Lang::It, "tra cinque giorni", "2026/12/08"),
        (Lang::Fr, "d'ici trois semaines", "2026/12/24"),
        (Lang::Fr, "15 fevrier 2027", "2027/02/15"),
        (Lang::Fr, "apres-demain", "2026/12/05"),
        (Lang::Es, "miercoles proximo", "2026/12/09"),
        (Lang::Es, "dentro de dos meses", "2027/02/03"),
        (Lang::Es, "manana por la tarde", "2026/12/04"),
        (Lang::En, "next month on the 5th", "2027/01/05"),
        (Lang::En, "next month 5th", "2027/01/05"),
        (Lang::De, "nächsten Monat am 5.", "2027/01/05"),
        (Lang::It, "prossimo mese 5", "2027/01/05"),
        (Lang::Fr, "le 5 du mois prochain", "2027/01/05"),
        (Lang::Fr, "mois prochain 5", "2027/01/05"),
        (Lang::Es, "el día 5 del próximo mes", "2027/01/05"),
        (Lang::Es, "próximo mes día 5", "2027/01/05"),
    ] {
        assert_eq!(
            resolve_validity_date_at_for_lang(phrase, today, Some(lang)).unwrap(),
            expected,
            "{lang:?} `{phrase}`"
        );
    }

    for (lang, query, term, start, end) in [
        (Lang::It, "Cosa abbiamo deciso 3 giorni fa?", "3 giorni fa", "2026-11-30", "2026-11-30"),
        (Lang::It, "Riunione di lunedì scorso", "lunedi scorso", "2026-11-30", "2026-11-30"),
        (Lang::Fr, "Qu'a-t-on dit mercredi dernier ?", "mercredi dernier", "2026-12-02", "2026-12-02"),
        (Lang::Fr, "Budget de la semaine dernière", "la semaine derniere", "2026-11-23", "2026-11-29"),
        (Lang::Es, "¿Qué acordamos el miércoles pasado?", "el miercoles pasado", "2026-12-02", "2026-12-02"),
        (Lang::Es, "Presupuesto de hace dos semanas", "hace dos semanas", "2026-11-16", "2026-11-22"),
    ] {
        let win = cal
            .resolve_for_lang(query, &[term.into()], today, Some(lang))
            .unwrap();
        assert_eq!(
            win,
            vec![DateWindow {
                start: d(start),
                end: d(end)
            }],
            "{lang:?} `{query}`"
        );
    }
}

#[tokio::test]
async fn multilingual_fts5_and_bm25f_stemming_retrieve_inflected_and_accented_memories() {
    let store = Store::open(":memory:").await.unwrap();
    let scope = Scope {
        owner_id: "usr:ml-fts".into(),
        home_id: "home-eu".into(),
        thread_id: "t-eu".into(),
        agent_id: "uclaw".into(),
    };

    let fixtures = [
        ("t1", "en", "We ordered the replacement water filter model MRO-800G for the kitchen."),
        ("t2", "de", "Termin in der Hauptstraße in München für die Erdnussallergie."),
        ("t3", "it", "Ho cambiato il filtro dell'acqua in cucina, modello MRO-800G."),
        ("t4", "fr", "J'ai réservé l'hôtel près du café à côté de l'appartement."),
        ("t5", "es", "El presupuesto del proyecto en España es de 12000 euros."),
    ];
    for (idx, (tid, lang, content)) in fixtures.iter().enumerate() {
        store
            .append(
                scope.clone(),
                MessageInput {
                    message_id: format!("u-{idx}"),
                    turn_id: (*tid).into(),
                    ordinal: 0,
                    role: Role::User,
                    content: (*content).into(),
                    lang: (*lang).into(),
                },
            )
            .await
            .unwrap();
        store
            .append(
                scope.clone(),
                MessageInput {
                    message_id: format!("a-{idx}"),
                    turn_id: (*tid).into(),
                    ordinal: 1,
                    role: Role::Assistant,
                    content: "OK".into(),
                    lang: (*lang).into(),
                },
            )
            .await
            .unwrap();
    }

    for (lang, kw, expected_turn) in [
        (Lang::En, "filters", "t1"),
        (Lang::De, "hauptstrasse", "t2"),
        (Lang::It, "filtri", "t3"),
        (Lang::Fr, "hotel", "t4"),
        (Lang::Es, "presupuestos", "t5"),
    ] {
        let hits = store
            .search_turns_with_lang(
                scope.clone(),
                vec![(None, None)],
                vec![vec![kw.into()]],
                5,
                Some(lang),
            )
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected 1 FTS hit for {lang:?} `{kw}`");
        assert_eq!(hits[0].turn_id, expected_turn);
    }

    let entries: Vec<MemoryEntry> = fixtures
        .iter()
        .enumerate()
        .map(|(i, (_, _, text))| MemoryEntry {
            id: format!("m{i}"),
            text: (*text).into(),
            kind: MemoryKind::Memory,
            created_at_ms: 1_700_000_000_000,
            create_time: "2026/12/01".into(),
            validity_date: String::new(),
            updated_at_ms: 1_700_000_000_000,
            last_accessed_at_ms: 1_700_000_000_000,
            source_thread_id: "t-eu".into(),
            source_turn_id: format!("t{}", i + 1),
            user_asserted: true,
            evidence: (*text).into(),
            recall_triggers: vec![],
            usage: Default::default(),
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: 1,
        })
        .collect();

    for (lang, query, expected_id) in [
        (Lang::En, "Which replacement filters did we order?", "m0"),
        (Lang::De, "Welche Adresse in Munchen?", "m1"),
        (Lang::It, "Quali filtri dell'acqua?", "m2"),
        (Lang::Fr, "Quel cafe pres de l'hotel?", "m3"),
        (Lang::Es, "¿Cuáles son los presupuestos en Espana?", "m4"),
    ] {
        let ranked = retrieval::rank_for_lang(query, &entries, true, 1_700_000_010_000, 3, Some(lang));
        assert_eq!(
            ranked.first().map(|m| m.id.as_str()),
            Some(expected_id),
            "BM25F top-1 mismatch for {lang:?} `{query}`"
        );
    }

    assert_eq!(SUPPORTED_LANGS.len(), 6);
    assert_eq!(detect_text_lang("¿Dónde está mi filtro?"), Some(Lang::Es));
    assert_eq!(
        resolve_lang(None, "12345", None, Some("fr"), Lang::ZhHans),
        Lang::Fr
    );
}
