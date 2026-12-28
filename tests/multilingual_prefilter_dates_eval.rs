use agent_session_service::{
    contract::{MessageInput, Role, Scope},
    dates::{resolve_validity_date_at, Calendar, DateWindow},
    lang::{detect_text_lang, resolve_api_lang, Lang},
    private_policy::PrivatePolicy,
    shared::Policy,
    store::Store,
};
use chrono::NaiveDate;
use serde_json::{json, Value};

fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

struct PrefilterLangSuite {
    lang: &'static str,
    public_pass: &'static [&'static str],
    public_block: &'static [&'static str],
    private_pass: &'static [&'static str],
    private_block: &'static [&'static str],
    recall_pass: &'static [&'static str],
    recall_block: &'static [&'static str],
    ctx_pass: &'static [&'static str],
    ctx_block: &'static [&'static str],
}

fn eval_filter(
    pass_cases: &[&str],
    block_cases: &[&str],
    should_pass_fn: impl Fn(&str) -> bool,
) -> Value {
    let mut tp = 0usize;
    let mut fn_list = Vec::new();
    for &u in pass_cases {
        if should_pass_fn(u) {
            tp += 1;
        } else {
            fn_list.push(u);
        }
    }
    let mut tn = 0usize;
    let mut fp_list = Vec::new();
    for &u in block_cases {
        if !should_pass_fn(u) {
            tn += 1;
        } else {
            fp_list.push(u);
        }
    }
    let fn_cnt = fn_list.len();
    let fp_cnt = fp_list.len();
    let interception_rate = if tn + fp_cnt > 0 {
        (tn as f64) / ((tn + fp_cnt) as f64)
    } else {
        1.0
    };
    let false_interception_rate = if tp + fn_cnt > 0 {
        (fn_cnt as f64) / ((tp + fn_cnt) as f64)
    } else {
        0.0
    };
    json!({
        "tp": tp,
        "fn": fn_cnt,
        "tn": tn,
        "fp": fp_cnt,
        "interception_rate": (interception_rate * 10000.0).round() / 100.0,
        "false_interception_rate": (false_interception_rate * 10000.0).round() / 100.0,
        "false_intercepts": fn_list,
        "missed_intercepts": fp_list,
    })
}

fn suites() -> Vec<PrefilterLangSuite> {
    vec![
        PrefilterLangSuite {
            lang: "zh-Hans",
            public_pass: &[
                "把玄关那个智能插座叫做入户电源吧。",
                "书架旁边的落地灯以后简称阅读灯。",
                "以后我说观影模式，默认直接打开客厅投影仪。",
                "以后我说开走廊灯别直接替我决定，先问一下我。",
                "我最近特别喜欢听独立民谣和钢琴独奏。",
                "恐怖片看腻了，以后别再给我推恐怖片。",
                "以后厨房音箱音量上限控制在40以内。",
                "卧室音箱的音量上限可以取消，不用限着了。",
                "从现在开始统一用英文跟我交流吧。",
                "以后默认还是用中文和我对话。",
                "以后回复我尽量简明扼要，直接说重点。",
                "回答尽量分步骤讲详细一点，别太省字。",
            ],
            public_block: &[
                "打开走廊的灯。",
                "把客厅空调调到24度。",
                "把音量调大一点。",
                "放一首轻快的背景音乐。",
                "今天天气怎么样？",
                "现在几点钟了？",
                "给我讲个简短的笑话。",
                "谢谢，晚安！",
                "假设阅读灯代表阳台灯，你会怎么执行？",
                "客厅主灯和射灯是同一个回路吗？",
                "路由器后台密码是Mesh2026!记住。",
                "37乘以19等于多少？",
            ],
            private_pass: &[
                "我叫林远，是一名工业设计师，目前定居苏州。",
                "我妻子对虾蟹等甲壳类海鲜严重过敏。",
                "明天上午十点要带狗去宠物医院打驱虫针。",
                "下周三下午三点有工业设计客户评审会。",
                "房产证和户口本收在玄关高柜黑色铁盒里。",
                "阳台洗烘一体机型号是Bosch-WNG254，每年秋天清理冷凝器。",
                "我每周二晚上固定去体育馆打羽毛球。",
                "现在早餐改成只喝无糖燕麦奶了。",
                "深绿色穿久了显沉闷，现在不太喜欢这个颜色了。",
                "我已经彻底戒掉夜里喝浓茶的习惯了。",
                "这周末去太湖骑行的行程取消了，不去了。",
                "本月底小区泳池年卡就到期了。",
            ],
            private_block: &[
                "你好！",
                "早上好",
                "谢谢",
                "好的，明白了",
                "打开卧室的灯",
                "把空调关掉",
                "明天会下雨吗？",
                "现在几点了？",
                "帮我算一下128乘以45",
                "地球的赤道周长大约是多少？",
                "把“温室”翻译成法语。",
                "我的银行卡取款密码是654321。",
            ],
            recall_pass: &[
                "我妻子对哪些食材过敏？",
                "阳台那台洗烘一体机是什么型号？",
                "明天上午有什么安排？",
                "房产证放在家里哪个位置？",
                "我平时每周哪天晚上去打羽毛球？",
                "昨天聊的屋顶天窗维修报价是多少？",
                "我儿子在哪个城市读大学？",
                "帮我推荐一款适合我平时口味的早餐饮品。",
                "下周三下午有什么重要会议？",
                "家里的柯基犬叫什么名字？",
                "三天前提到的暖通公司哪天上门？",
                "我的泳池年卡什么时候到期？",
            ],
            recall_block: &[
                "早上好！",
                "你好呀",
                "打开客厅灯",
                "把空调温度调低两度",
                "今天天气怎么样？",
                "今晚会下雨吗？",
                "现在几点了？",
                "今天几号？",
                "讲个笑话吧",
                "葡萄牙的首都是哪里？",
                "把“温室”翻译成德语",
                "128 * 45 等于多少",
            ],
            ctx_pass: &[
                "昨天我们聊的屋顶天窗报价是多少？",
                "上周我们商定好的车位续费方案是什么？",
                "两天前提到的那笔家庭开支是多少？",
                "前天你推荐的是哪款空气净化器滤网？",
                "上个月体检报告里哪项指标偏高？",
                "之前我说过空调保修单放哪儿了吗？",
                "刚才聊的机器人竞赛报名费要交多少？",
                "十月中旬烟囱检查的证书编号是什么？",
                "两周前宠物医院打疫苗花了多少钱？",
                "帮我回想一下之前选定的书架尺寸。",
            ],
            ctx_block: &[
                "你好！",
                "谢谢，再见！",
                "回放昨天客厅摄像头的录像。",
                "打开门铃监控视频看一下。",
                "播放我的晚间歌单。",
                "今天户外空气质量怎么样？",
                "现在北京时间几点？",
                "给我讲个冷笑话。",
                "蒸汽机是谁发明的？",
                "水煮蛋煮几分钟会成溏心蛋？",
            ],
        },
        PrefilterLangSuite {
            lang: "en",
            public_pass: &[
                "Call the hallway smart plug Entryway.",
                "The floor lamp by the bookshelf is called Reading Light.",
                "If I say movie mode, default to the living room projector.",
                "Stop turning on the porch light automatically, ask me first.",
                "I'm really into indie folk music lately.",
                "I'm tired of horror movies, stop recommending them.",
                "Keep the kitchen speaker at 40% max from now on.",
                "You can lift the volume cap on the bedroom speaker.",
                "Please switch to German from now on.",
                "Let's speak English by default.",
                "Keep your replies brief and straight to the point.",
                "You can call me Alex instead of Mr. Reed.",
            ],
            public_block: &[
                "Turn on the kitchen light.",
                "Just for today, play some jazz.",
                "If I move to Seattle next year, forget my address.",
                "What if we capped the volume at 30%?",
                "My wifi password is SolarHome2026.",
                "The front gate pin code is 4821.",
                "Don't forget my jazz preference.",
                "He said he prefers classical music.",
                "What is the capital of Norway?",
                "Pretend you only speak French.",
                "For example, someone could alias the bedroom lamp.",
                "Our roof tile repair is scheduled for Tuesday.",
            ],
            private_pass: &[
                "Our golden retriever has a vet checkup next Thursday.",
                "I switched to oat milk and stopped drinking regular milk.",
                "The solar inverter repair quote went up to 4200 euros.",
                "I left the spare garage keys in the blue toolbox.",
                "Turn on the garden sprinkler every morning at 6.",
                "If I say quiet hours, dim the hallway lamp.",
                "Cancel the orthodontist visit we had on Friday.",
                "My wife is allergic to hazelnuts.",
                "The library books are due in five days.",
                "We bought a new Bosch heat pump for the basement.",
                "I no longer go to the downtown gym.",
                "Remind me to check the swimming pool chlorine on Sunday.",
            ],
            private_block: &[
                "Good morning!",
                "Hi, how are you?",
                "Thanks a lot, got it!",
                "Sounds good, see you later.",
                "Turn off the kitchen lights.",
                "Could you dim the living room lamp?",
                "Please close the bedroom blinds.",
                "Set a timer for 10 minutes.",
                "Show me the front door camera footage.",
                "Play the doorbell clip.",
                "My router wifi password is AutumnLeaf99.",
                "The alarm pin code is 7391.",
            ],
            recall_pass: &[
                "When is our dog's vet checkup?",
                "What's on my schedule today?",
                "Where did I put the spare garage keys?",
                "What did we discuss yesterday about the roof?",
                "Did we decide on the heat pump vendor last week?",
                "What allergy does my wife have?",
                "How much was the solar inverter quote?",
                "What happened 3 days ago with the plumber?",
                "Remind me when the library books are due.",
                "Which model of Bosch heat pump do we have?",
                "What did we talk about earlier?",
                "Do I have any dental or orthodontist visits coming up?",
            ],
            recall_block: &[
                "Good evening!",
                "How's it going?",
                "Turn on the living room lights.",
                "Could you turn down the thermostat?",
                "What's the weather like today?",
                "Will it rain tonight?",
                "What time is it?",
                "What date is today?",
                "Tell me a joke.",
                "What is the capital of Portugal?",
                "Translate greenhouse into Spanish.",
                "128 * 45",
            ],
            ctx_pass: &[
                "What did we discuss yesterday about the roof?",
                "What did we agree on last week?",
                "Which inverter model did you suggest earlier?",
                "What was the quote we talked about 3 days ago?",
                "Can you recap what we decided last month?",
                "Where did I say the spare keys were?",
                "What did I mention the other day about the pool?",
                "Did we confirm the electrician visit on Monday?",
                "What did we say about the piano recital?",
                "Remind me which option we picked.",
            ],
            ctx_block: &[
                "Hello there!",
                "Thanks, bye!",
                "Show me the backyard camera.",
                "Could you pull up the doorbell clip?",
                "Play my evening music playlist.",
                "Open the front door live view.",
                "What's the weather forecast today?",
                "What time is it right now?",
                "Tell me a riddle.",
                "Who invented the steam engine?",
            ],
        },
        PrefilterLangSuite {
            lang: "de",
            public_pass: &[
                "Die Stehlampe am Regal nenne ich Leselicht.",
                "Mit Flur meine ich die Steckdose im Eingang.",
                "Wenn ich sage Kinoabend, schalte standardmäßig den Beamer ein.",
                "Schalte das Gartenlicht nicht automatisch ein, frag mich vorher.",
                "Ich höre gerne Indie-Musik.",
                "Horrorfilme habe ich satt, spiel keine mehr ab.",
                "Begrenze die Lautstärke im Kinderzimmer auf maximal 40 Prozent.",
                "Die Lautstärkebegrenzung im Wohnzimmer kann weg.",
                "Bitte sprich ab sofort auf Englisch mit mir.",
                "Stelle die Sprache standardmäßig auf Deutsch ein.",
                "Fass dich bei deinen Antworten bitte kurz und prägnant.",
                "Du kannst mich künftig einfach Lukas nennen.",
            ],
            public_block: &[
                "Schalte das Küchenlicht ein.",
                "Nur für heute, spiel bitte Jazz.",
                "Wenn ich nächstes Jahr umziehe, vergiss meine Adresse.",
                "Was wäre wenn wir das Limit auf 30 Prozent setzen?",
                "Mein WLAN-Passwort lautet Herbst2026.",
                "Der PIN-Code für das Tor ist 4821.",
                "Vergiss meine Musikpräferenz nicht.",
                "Er sagte, er mag klassische Musik.",
                "Was ist die Hauptstadt von Norwegen?",
                "Tu so als würdest du nur Französisch sprechen.",
                "Zum Beispiel könnte man die Lampe umbenennen.",
                "Die Dachreparatur ist am Dienstag geplant.",
            ],
            private_pass: &[
                "Unser Hund hat nächsten Donnerstag einen Termin beim Tierarzt.",
                "Ich trinke keine Kuhmilch mehr, sondern Hafermilch.",
                "Das Angebot für den Solarwechselrichter stieg auf 4200 Euro.",
                "Die Ersatzschlüssel für die Garage liegen im blauen Werkzeugkasten.",
                "Schalte den Rasensprenger jeden Morgen um 6 Uhr ein.",
                "Wenn ich sage Nachtruhe, dimme die Flurlampe.",
                "Der Termin beim Kieferorthopäden am Freitag wurde abgesagt.",
                "Meine Frau ist allergisch gegen Haselnüsse.",
                "Die Bibliotheksbücher sind in fünf Tagen fällig.",
                "Wir haben eine neue Wärmepumpe für den Keller gekauft.",
                "Ich gehe nicht mehr ins Fitnessstudio in der Innenstadt.",
                "Erinnere mich am Sonntag an das Poolchlor.",
            ],
            private_block: &[
                "Guten Morgen!",
                "Hallo, wie geht es dir?",
                "Vielen Dank, alles klar!",
                "Passt, bis später.",
                "Mach das Küchenlicht aus.",
                "Kannst du die Wohnzimmerlampe einschalten?",
                "Schließe bitte die Rollläden im Schlafzimmer.",
                "Stelle einen Timer auf 10 Minuten.",
                "Zeig mir die Kameraaufnahme an der Haustür.",
                "Spiele die Türklingelaufnahme ab.",
                "Das WLAN-Passwort ist Sommer99.",
                "Mein Kennwort für das NAS lautet geheim123.",
            ],
            recall_pass: &[
                "Wann ist der Tierarzttermin für unseren Hund?",
                "Was steht heute auf meinem Zeitplan?",
                "Wo habe ich die Ersatzschlüssel für die Garage hingelegt?",
                "Was haben wir gestern über das Dach besprochen?",
                "Welchen Anbieter für die Wärmepumpe haben wir letzte Woche gewählt?",
                "Welche Allergie hat meine Frau?",
                "Wie hoch war das Angebot für den Wechselrichter?",
                "Was war vor 3 Tagen mit dem Klempner?",
                "Wann muss ich die Bibliotheksbücher zurückgeben?",
                "Welches Modell der Wärmepumpe haben wir?",
                "Was haben wir vorhin besprochen?",
                "Habe ich bald einen Termin beim Kieferorthopäden?",
            ],
            recall_block: &[
                "Guten Abend!",
                "Wie geht's?",
                "Schalte das Licht im Wohnzimmer an.",
                "Kannst du die Heizung runterdrehen?",
                "Wie ist das Wetter heute?",
                "Wird es heute Abend regnen?",
                "Wie spät ist es?",
                "Welcher Tag ist heute?",
                "Erzähl mir einen Witz.",
                "Was ist die Hauptstadt von Portugal?",
                "Übersetze Gewächshaus ins Spanische.",
                "128 * 45",
            ],
            ctx_pass: &[
                "Was haben wir gestern über das Dach besprochen?",
                "Worauf haben wir uns letzte Woche geeinigt?",
                "Welches Wechselrichtermodell hast du vorhin vorgeschlagen?",
                "Wie hoch war das Angebot, über das wir vor 3 Tagen sprachen?",
                "Was haben wir letzten Monat entschieden?",
                "Wo habe ich gesagt, dass die Ersatzschlüssel sind?",
                "Was habe ich neulich über den Pool erwähnt?",
                "Haben wir den Elektriker für Montag bestätigt?",
                "Was haben wir über das Klavierkonzert gesagt?",
                "Erinnere mich, welche Option wir gewählt haben.",
            ],
            ctx_block: &[
                "Hallo!",
                "Danke, tschüss!",
                "Zeig mir die Gartenkamera.",
                "Kannst du das Livebild der Türklingel öffnen?",
                "Spiel meine Abendplaylist ab.",
                "Zeige die Videoaufnahme vom Eingang.",
                "Wie ist die Wettervorhersage heute?",
                "Wie spät ist es jetzt?",
                "Erzähl einen Witz.",
                "Wer hat die Dampfmaschine erfunden?",
            ],
        },
        PrefilterLangSuite {
            lang: "it",
            public_pass: &[
                "La lampada vicino alla libreria chiamala Luce Lettura.",
                "Quando dico ingresso intendo la presa del corridoio.",
                "Se dico modalità cinema, accendi sempre il proiettore del soggiorno.",
                "Non accendere automaticamente la luce del portico, chiedimi prima.",
                "Ascolto volentieri musica indie folk.",
                "Sono stufo dei film horror, non consigliarmeli più.",
                "Tieni il volume della cucina al massimo al 40%.",
                "Puoi togliere il tetto al volume in camera.",
                "Passa al tedesco d'ora in poi.",
                "Parliamo in italiano di default.",
                "Sii breve e vai dritto al punto nelle risposte.",
                "Puoi chiamarmi Marco invece di signor Rossi.",
            ],
            public_block: &[
                "Accendi la luce della cucina.",
                "Solo per oggi, metti un po' di jazz.",
                "Se l'anno prossimo mi trasferisco, dimentica il mio indirizzo.",
                "E se mettessimo il limite al 30%?",
                "La password wifi di casa è Autunno2026.",
                "Il codice pin del cancello è 4821.",
                "Non dimenticare la mia preferenza musicale.",
                "Ha detto che preferisce la musica classica.",
                "Qual è la capitale della Norvegia?",
                "Fai finta di parlare solo francese.",
                "Per esempio si potrebbe rinominare la lampada.",
                "La riparazione del tetto è prevista per martedì.",
            ],
            private_pass: &[
                "Il nostro cane ha la visita dal veterinario giovedì prossimo.",
                "Ho smesso di bere latte vaccino e uso latte d'avena.",
                "Il preventivo per l'inverter solare è salito a 4200 euro.",
                "Ho lasciato le chiavi di scorta del garage nella cassetta blu.",
                "Accendi l'irrigazione del giardino ogni mattina alle 6.",
                "Se dico modalità silenzio, abbassa la luce del corridoio.",
                "L'appuntamento dall'ortodontista di venerdì è stato annullato.",
                "Mia moglie è allergica alle nocciole.",
                "I libri della biblioteca scadono tra cinque giorni.",
                "Abbiamo comprato una nuova pompa di calore Bosch per la cantina.",
                "Non vado più nella palestra in centro.",
                "Ricordami domenica di controllare il cloro della piscina.",
            ],
            private_block: &[
                "Buongiorno!",
                "Ciao, come stai?",
                "Grazie mille, perfetto!",
                "Va bene, a dopo.",
                "Spegni le luci della cucina.",
                "Puoi abbassare la lampada del soggiorno?",
                "Chiudi le tapparelle della camera per favore.",
                "Imposta un timer di 10 minuti.",
                "Mostrami la registrazione della telecamera d'ingresso.",
                "Riproduci il filmato del campanello.",
                "La chiave wifi è Primavera99.",
                "Il codice pin dell'allarme è 7391.",
            ],
            recall_pass: &[
                "Quando è la visita dal veterinario per il nostro cane?",
                "Cosa c'è nel mio programma oggi?",
                "Dove ho messo le chiavi di scorta del garage?",
                "Di cosa abbiamo parlato ieri riguardo al tetto?",
                "Quale fornitore per la pompa di calore abbiamo scelto la settimana scorsa?",
                "Che allergia ha mia moglie?",
                "Quanto era il preventivo dell'inverter solare?",
                "Cos'è successo 3 giorni fa con l'idraulico?",
                "Quando devo restituire i libri della biblioteca?",
                "Che modello di pompa di calore abbiamo?",
                "Di cosa abbiamo parlato poco fa?",
                "Ho qualche visita dall'ortodontista in programma?",
            ],
            recall_block: &[
                "Buonasera!",
                "Come va?",
                "Accendi la luce del soggiorno.",
                "Puoi abbassare il termostato?",
                "Che tempo fa oggi?",
                "Pioverà stasera?",
                "Che ore sono?",
                "Che giorno è oggi?",
                "Raccontami una barzelletta.",
                "Qual è la capitale del Portogallo?",
                "Traduci serra in spagnolo.",
                "128 * 45",
            ],
            ctx_pass: &[
                "Di cosa abbiamo parlato ieri riguardo al tetto?",
                "Cosa abbiamo deciso la settimana scorsa?",
                "Quale modello di inverter mi hai suggerito prima?",
                "Qual era il preventivo discusso 3 giorni fa?",
                "Cosa abbiamo concordato il mese scorso?",
                "Dove ho detto che erano le chiavi di scorta?",
                "Cosa ho menzionato l'altro giorno sulla piscina?",
                "Abbiamo confermato l'elettricista per lunedì?",
                "Cosa abbiamo detto sul saggio di pianoforte?",
                "Ricordami quale opzione abbiamo scelto.",
            ],
            ctx_block: &[
                "Ciao!",
                "Grazie, arrivederci!",
                "Mostrami la telecamera del giardino.",
                "Puoi aprire il video del campanello?",
                "Metti la playlist della sera.",
                "Riproduci la registrazione della porta.",
                "Che meteo è previsto oggi?",
                "Che ora è adesso?",
                "Racconta una barzelletta.",
                "Chi ha inventato la macchina a vapore?",
            ],
        },
        PrefilterLangSuite {
            lang: "fr",
            public_pass: &[
                "Appelle la prise du couloir Entrée.",
                "La lampe près de la bibliothèque s'appelle Lampe Lecture.",
                "Si je dis mode cinéma, allume le projecteur du salon par défaut.",
                "N'allume pas la lumière du porche automatiquement, demande-moi d'abord.",
                "J'écoute volontiers de la musique indie folk.",
                "J'en ai marre des films d'horreur, évite d'en recommander.",
                "Garde le volume de la cuisine à 40% maximum.",
                "Tu peux retirer la limite de volume dans la chambre.",
                "Passe en allemand désormais.",
                "Parlons en français par défaut.",
                "Sois bref et va droit au but dans tes réponses.",
                "Tu peux m'appeler Lucas au lieu de Monsieur Martin.",
            ],
            public_block: &[
                "Allume la lumière de la cuisine.",
                "Juste pour aujourd'hui, mets du jazz.",
                "Si je déménage l'année prochaine, oublie mon adresse.",
                "Et si on limitait le volume à 30% ?",
                "Mon mot de passe wifi est Automne2026.",
                "Le code pin du portail est 4821.",
                "N'oublie surtout pas ma préférence musicale.",
                "Il a dit qu'il préférait la musique classique.",
                "Quelle est la capitale de la Norvège ?",
                "Fais comme si tu ne parlais qu'espagnol.",
                "Par exemple, on pourrait renommer la lampe.",
                "La réparation du toit est prévue mardi.",
            ],
            private_pass: &[
                "Notre chien a un rendez-vous chez le vétérinaire jeudi prochain.",
                "J'ai arrêté le lait de vache et je prends du lait d'avoine.",
                "Le devis pour l'onduleur solaire est passé à 4200 euros.",
                "J'ai rangé les clés de secours du garage dans la boîte bleue.",
                "Allume l'arrosage du jardin tous les matins à 6 heures.",
                "Si je dis mode nuit, baisse la lampe du couloir.",
                "Le rendez-vous chez l'orthodontiste vendredi a été annulé.",
                "Ma femme est allergique aux noisettes.",
                "Les livres de la bibliothèque doivent être rendus dans cinq jours.",
                "Nous avons acheté une nouvelle pompe à chaleur Bosch pour la cave.",
                "Je ne vais plus à la salle de sport du centre-ville.",
                "Rappelle-moi dimanche de vérifier le chlore de la piscine.",
            ],
            private_block: &[
                "Bonjour !",
                "Salut, comment ça va ?",
                "Merci beaucoup, parfait !",
                "Ça marche, à plus.",
                "Éteins les lumières de la cuisine.",
                "Peux-tu baisser la lampe du salon ?",
                "Ferme les volets de la chambre s'il te plaît.",
                "Règle un minuteur sur 10 minutes.",
                "Montre-moi l'enregistrement de la caméra d'entrée.",
                "Lance le clip de la sonnette.",
                "La clé wifi est Printemps99.",
                "Le code pin de l'alarme est 7391.",
            ],
            recall_pass: &[
                "Quand est le rendez-vous vétérinaire de notre chien ?",
                "Qu'y a-t-il à mon programme aujourd'hui ?",
                "Où j'ai mis les clés de secours du garage ?",
                "De quoi avons-nous parlé hier au sujet du toit ?",
                "Quel installateur de pompe à chaleur avons-nous choisi la semaine dernière ?",
                "Quelle allergie a ma femme ?",
                "Combien coûtait le devis de l'onduleur solaire ?",
                "Que s'est-il passé il y a 3 jours avec le plombier ?",
                "Quand dois-je rendre les livres de la bibliothèque ?",
                "Quel modèle de pompe à chaleur avons-nous ?",
                "De quoi avons-nous discuté tout à l'heure ?",
                "Ai-je un rendez-vous prévu chez l'orthodontiste ?",
            ],
            recall_block: &[
                "Bonsoir !",
                "Ça va ?",
                "Allume la lumière du salon.",
                "Peux-tu baisser le thermostat ?",
                "Quel temps fait-il aujourd'hui ?",
                "Va-t-il pleuvoir ce soir ?",
                "Quelle heure est-il ?",
                "Quel jour sommes-nous ?",
                "Raconte-moi une blague.",
                "Quelle est la capitale du Portugal ?",
                "Traduis serre en espagnol.",
                "128 * 45",
            ],
            ctx_pass: &[
                "De quoi avons-nous parlé hier au sujet du toit ?",
                "Qu'est-ce qu'on a décidé la semaine dernière ?",
                "Quel modèle d'onduleur as-tu suggéré tout à l'heure ?",
                "Quel était le devis discuté il y a 3 jours ?",
                "Qu'avons-nous convenu le mois dernier ?",
                "Où ai-je dit que se trouvaient les clés de secours ?",
                "Qu'ai-je mentionné l'autre jour sur la piscine ?",
                "Avons-nous confirmé l'électricien pour lundi ?",
                "Qu'avons-nous dit à propos du récital de piano ?",
                "Rappelle-moi quelle option nous avons choisie.",
            ],
            ctx_block: &[
                "Coucou !",
                "Merci, au revoir !",
                "Montre-moi la caméra du jardin.",
                "Peux-tu afficher la vidéo de la sonnette ?",
                "Lance ma playlist du soir.",
                "Ouvre l'enregistrement de la porte d'entrée.",
                "Quelle est la météo aujourd'hui ?",
                "Il est quelle heure maintenant ?",
                "Raconte une blague.",
                "Qui a inventé la machine à vapeur ?",
            ],
        },
        PrefilterLangSuite {
            lang: "es",
            public_pass: &[
                "A la lámpara junto a la estantería llámala Luz Lectura.",
                "Cuando digo entrada me refiero al enchufe del pasillo.",
                "Si digo modo cine, enciende siempre el proyector del salón.",
                "No enciendas la luz del porche automáticamente, pregúntame primero.",
                "Soy muy fan de la música indie folk.",
                "Estoy harto de las películas de terror, evita recomendarlas.",
                "Mantén el volumen de la cocina al 40% como máximo.",
                "Puedes quitar el tope de volumen del dormitorio.",
                "Cambia el idioma a alemán a partir de ahora.",
                "Hablemos en español por defecto.",
                "Sé breve y ve al grano en tus respuestas.",
                "Puedes llamarme Mateo en lugar de señor Gómez.",
            ],
            public_block: &[
                "Enciende la luz de la cocina.",
                "Solo por hoy, pon algo de jazz.",
                "Si me mudo el año que viene, olvida mi dirección.",
                "¿Y si pusiéramos el límite al 30%?",
                "Mi contraseña wifi es Otono2026.",
                "El código pin de la puerta es 4821.",
                "No te olvides de mi preferencia musical.",
                "Él dijo que prefiere la música clásica.",
                "¿Cuál es la capital de Noruega?",
                "Haz como si solo hablaras francés.",
                "Por ejemplo, se podría renombrar la lámpara.",
                "La reparación del tejado está prevista para el martes.",
            ],
            private_pass: &[
                "Nuestro perro tiene revisión en el veterinario el próximo jueves.",
                "Dejé de tomar leche de vaca y ahora tomo leche de avena.",
                "El presupuesto del inversor solar subió a 4200 euros.",
                "Guardé las llaves de repuesto del garaje en la caja azul.",
                "Enciende el riego del jardín todas las mañanas a las 6.",
                "Si digo modo silencio, baja la lámpara del pasillo.",
                "Se canceló la cita con el ortodoncista del viernes.",
                "Mi esposa es alérgica a las avellanas.",
                "Los libros de la biblioteca vencen dentro de cinco días.",
                "Compramos una nueva bomba de calor Bosch para el sótano.",
                "Ya no voy al gimnasio del centro.",
                "Recuérdame el domingo revisar el cloro de la piscina.",
            ],
            private_block: &[
                "¡Buenos días!",
                "Hola, ¿cómo estás?",
                "Muchas gracias, perfecto.",
                "Vale, hasta luego.",
                "Apaga las luces de la cocina.",
                "¿Puedes bajar la lámpara del salón?",
                "Cierra las persianas del dormitorio por favor.",
                "Pon un temporizador de 10 minutos.",
                "Muéstrame la grabación de la cámara de la entrada.",
                "Reproduce el clip del timbre.",
                "La clave wifi es Primavera99.",
                "El código pin de la alarma es 7391.",
            ],
            recall_pass: &[
                "¿Cuándo es la revisión veterinaria de nuestro perro?",
                "¿Qué tengo en mi horario hoy?",
                "¿Dónde puse las llaves de repuesto del garaje?",
                "¿De qué hablamos ayer sobre el tejado?",
                "¿Qué proveedor de bomba de calor elegimos la semana pasada?",
                "¿Qué alergia tiene mi esposa?",
                "¿De cuánto era el presupuesto del inversor solar?",
                "¿Qué pasó hace 3 días con el fontanero?",
                "¿Cuándo tengo que devolver los libros de la biblioteca?",
                "¿Qué modelo de bomba de calor tenemos?",
                "¿De qué hablamos hace un rato?",
                "¿Tengo alguna cita prevista con el ortodoncista?",
            ],
            recall_block: &[
                "¡Buenas noches!",
                "¿Qué tal?",
                "Enciende la luz del salón.",
                "¿Puedes bajar el termostato?",
                "¿Qué tiempo hace hoy?",
                "¿Va a llover esta noche?",
                "¿Qué hora es?",
                "¿Qué día es hoy?",
                "Cuéntame un chiste.",
                "¿Cuál es la capital de Portugal?",
                "Traduce invernadero al francés.",
                "128 * 45",
            ],
            ctx_pass: &[
                "¿De qué hablamos ayer sobre el tejado?",
                "¿Qué acordamos la semana pasada?",
                "¿Qué modelo de inversor sugeriste hace un rato?",
                "¿Cuál era el presupuesto que discutimos hace 3 días?",
                "¿Qué decidimos el mes pasado?",
                "¿Dónde dije que estaban las llaves de repuesto?",
                "¿Qué mencioné el otro día sobre la piscina?",
                "¿Confirmamos al electricista para el lunes?",
                "¿Qué dijimos sobre el recital de piano?",
                "Recuérdame qué opción elegimos.",
            ],
            ctx_block: &[
                "¡Hola!",
                "Gracias, ¡adiós!",
                "Muéstrame la cámara del jardín.",
                "¿Puedes abrir el vídeo del timbre?",
                "Pon mi playlist de la tarde.",
                "Reproduce la grabación de la puerta.",
                "¿Cuál es el pronóstico del clima hoy?",
                "¿Qué hora es ahora mismo?",
                "Cuenta un chiste.",
                "¿Quién inventó la máquina de vapor?",
            ],
        },
    ]
}

#[test]
fn multilingual_prefilter_and_date_tables_benchmark() {
    let policy = Policy::defaults().unwrap();
    let priv_policy = PrivatePolicy::defaults().unwrap();
    let calendar = Calendar::new().unwrap();
    let today = d("2026-12-11");

    let mut prefilter_report = serde_json::Map::new();
    for s in suites() {
        let pub_res = eval_filter(s.public_pass, s.public_block, |u| {
            !policy.eligible_upserts(&[u]).is_empty() || policy.forget_is_asserted(u, &[u])
        });
        let priv_res = eval_filter(s.private_pass, s.private_block, |u| {
            !priv_policy.no_information(u) && !policy.contains_credentials(u)
        });
        let recall_res = eval_filter(s.recall_pass, s.recall_block, |u| {
            !priv_policy.skip_recall(u)
        });
        let ctx_res = eval_filter(s.ctx_pass, s.ctx_block, |u| {
            !priv_policy.skip_context_recall(u)
        });
        prefilter_report.insert(
            s.lang.to_owned(),
            json!({
                "public_prefilter": pub_res,
                "private_prefilter": priv_res,
                "private_recall_skip": recall_res,
                "private_context_skip": ctx_res,
            }),
        );
    }

    let past_cases: Vec<(&str, Lang, &str, &str, &str)> = vec![
        ("en", Lang::En, "What did we discuss yesterday?", "2026-12-10", "2026-12-10"),
        ("en", Lang::En, "Check notes from the day before yesterday.", "2026-12-09", "2026-12-09"),
        ("en", Lang::En, "What happened 3 days ago?", "2026-12-08", "2026-12-08"),
        ("en", Lang::En, "Look up what we said a couple days ago.", "2026-12-08", "2026-12-10"),
        ("en", Lang::En, "Review the past 5 days.", "2026-12-07", "2026-12-11"),
        ("en", Lang::En, "What did we agree last week?", "2026-11-30", "2026-12-06"),
        ("en", Lang::En, "Notes from two weeks ago.", "2026-11-23", "2026-11-29"),
        ("en", Lang::En, "Check half a month ago.", "2026-11-25", "2026-11-27"),
        ("en", Lang::En, "What happened last weekend?", "2026-12-05", "2026-12-06"),
        ("en", Lang::En, "What did we talk about last month?", "2026-11-01", "2026-11-30"),
        ("en", Lang::En, "Early November roof quote.", "2026-11-01", "2026-11-10"),
        ("en", Lang::En, "Mid October inverter service.", "2026-10-11", "2026-10-20"),
        ("en", Lang::En, "Late September garden work.", "2026-09-21", "2026-09-30"),
        ("en", Lang::En, "Q3 2026 budget review.", "2026-07-01", "2026-09-30"),
        ("en", Lang::En, "First half of this year.", "2026-01-01", "2026-06-30"),
        ("en", Lang::En, "On Monday we called the plumber.", "2026-12-07", "2026-12-07"),
        ("de", Lang::De, "Was haben wir gestern besprochen?", "2026-12-10", "2026-12-10"),
        ("de", Lang::De, "Notizen von vorgestern.", "2026-12-09", "2026-12-09"),
        ("de", Lang::De, "Was war vorvorgestern?", "2026-12-08", "2026-12-08"),
        ("de", Lang::De, "Was passierte vor 3 Tagen?", "2026-12-08", "2026-12-08"),
        ("de", Lang::De, "In den letzten 5 Tagen.", "2026-12-07", "2026-12-11"),
        ("de", Lang::De, "Was haben wir letzte Woche entschieden?", "2026-11-30", "2026-12-06"),
        ("de", Lang::De, "Vorletzte Woche ging es um das Dach.", "2026-11-23", "2026-11-29"),
        ("de", Lang::De, "Vor einem halben Monat.", "2026-11-25", "2026-11-27"),
        ("de", Lang::De, "Letztes Wochenende waren wir im Garten.", "2026-12-05", "2026-12-06"),
        ("de", Lang::De, "Was war letzten Monat?", "2026-11-01", "2026-11-30"),
        ("de", Lang::De, "Anfang November kam das Angebot.", "2026-11-01", "2026-11-10"),
        ("de", Lang::De, "Mitte Oktober war die Wartung.", "2026-10-11", "2026-10-20"),
        ("de", Lang::De, "Ende September gab es eine Rechnung.", "2026-09-21", "2026-09-30"),
        ("de", Lang::De, "Im 3. Quartal 2026.", "2026-07-01", "2026-09-30"),
        ("de", Lang::De, "Im ersten Halbjahr dieses Jahres.", "2026-01-01", "2026-06-30"),
        ("de", Lang::De, "Am Montag haben wir den Elektriker angerufen.", "2026-12-07", "2026-12-07"),
        ("it", Lang::It, "Di cosa abbiamo parlato ieri?", "2026-12-10", "2026-12-10"),
        ("it", Lang::It, "Note di l'altro ieri.", "2026-12-09", "2026-12-09"),
        ("it", Lang::It, "Cosa è successo 3 giorni fa?", "2026-12-08", "2026-12-08"),
        ("it", Lang::It, "Negli ultimi 5 giorni.", "2026-12-07", "2026-12-11"),
        ("it", Lang::It, "Cosa abbiamo deciso la settimana scorsa?", "2026-11-30", "2026-12-06"),
        ("it", Lang::It, "Due settimane fa abbiamo chiamato l'idraulico.", "2026-11-23", "2026-11-29"),
        ("it", Lang::It, "Mezzo mese fa.", "2026-11-25", "2026-11-27"),
        ("it", Lang::It, "Lo scorso fine settimana.", "2026-12-05", "2026-12-06"),
        ("it", Lang::It, "Cosa abbiamo detto il mese scorso?", "2026-11-01", "2026-11-30"),
        ("it", Lang::It, "A inizio novembre è arrivato il preventivo.", "2026-11-01", "2026-11-10"),
        ("it", Lang::It, "A metà ottobre c'era la revisione.", "2026-10-11", "2026-10-20"),
        ("it", Lang::It, "A fine settembre abbiamo pagato.", "2026-09-21", "2026-09-30"),
        ("it", Lang::It, "Nel terzo trimestre 2026.", "2026-07-01", "2026-09-30"),
        ("it", Lang::It, "Nel primo semestre di quest'anno.", "2026-01-01", "2026-06-30"),
        ("it", Lang::It, "Lunedì abbiamo chiamato il tecnico.", "2026-12-07", "2026-12-07"),
        ("fr", Lang::Fr, "De quoi avons-nous parlé hier ?", "2026-12-10", "2026-12-10"),
        ("fr", Lang::Fr, "Les notes d'avant-hier.", "2026-12-09", "2026-12-09"),
        ("fr", Lang::Fr, "Que s'est-il passé il y a 3 jours ?", "2026-12-08", "2026-12-08"),
        ("fr", Lang::Fr, "Ces 5 derniers jours.", "2026-12-07", "2026-12-11"),
        ("fr", Lang::Fr, "Qu'avons-nous décidé la semaine dernière ?", "2026-11-30", "2026-12-06"),
        ("fr", Lang::Fr, "Il y a deux semaines pour la pompe.", "2026-11-23", "2026-11-29"),
        ("fr", Lang::Fr, "Il y a un demi-mois.", "2026-11-25", "2026-11-27"),
        ("fr", Lang::Fr, "Le week-end dernier.", "2026-12-05", "2026-12-06"),
        ("fr", Lang::Fr, "Qu'avons-nous dit le mois dernier ?", "2026-11-01", "2026-11-30"),
        ("fr", Lang::Fr, "Début novembre le devis est arrivé.", "2026-11-01", "2026-11-10"),
        ("fr", Lang::Fr, "Mi-octobre pour l'entretien.", "2026-10-11", "2026-10-20"),
        ("fr", Lang::Fr, "Fin septembre nous avons payé.", "2026-09-21", "2026-09-30"),
        ("fr", Lang::Fr, "Au troisième trimestre 2026.", "2026-07-01", "2026-09-30"),
        ("fr", Lang::Fr, "Au premier semestre de cette année.", "2026-01-01", "2026-06-30"),
        ("fr", Lang::Fr, "Lundi nous avons appelé le technicien.", "2026-12-07", "2026-12-07"),
        ("es", Lang::Es, "¿De qué hablamos ayer?", "2026-12-10", "2026-12-10"),
        ("es", Lang::Es, "Las notas de anteayer.", "2026-12-09", "2026-12-09"),
        ("es", Lang::Es, "¿Qué pasó hace 3 días?", "2026-12-08", "2026-12-08"),
        ("es", Lang::Es, "En los últimos 5 días.", "2026-12-07", "2026-12-11"),
        ("es", Lang::Es, "¿Qué acordamos la semana pasada?", "2026-11-30", "2026-12-06"),
        ("es", Lang::Es, "Hace dos semanas llamamos al fontanero.", "2026-11-23", "2026-11-29"),
        ("es", Lang::Es, "Hace medio mes.", "2026-11-25", "2026-11-27"),
        ("es", Lang::Es, "El fin de semana pasado.", "2026-12-05", "2026-12-06"),
        ("es", Lang::Es, "¿Qué dijimos el mes pasado?", "2026-11-01", "2026-11-30"),
        ("es", Lang::Es, "A principios de noviembre llegó el presupuesto.", "2026-11-01", "2026-11-10"),
        ("es", Lang::Es, "A mediados de octubre fue la revisión.", "2026-10-11", "2026-10-20"),
        ("es", Lang::Es, "A finales de septiembre pagamos.", "2026-09-21", "2026-09-30"),
        ("es", Lang::Es, "En el tercer trimestre de 2026.", "2026-07-01", "2026-09-30"),
        ("es", Lang::Es, "En el primer semestre de este año.", "2026-01-01", "2026-06-30"),
        ("es", Lang::Es, "El lunes llamamos al técnico.", "2026-12-07", "2026-12-07"),
    ];

    let mut past_stats: std::collections::BTreeMap<&str, (usize, usize, Vec<Value>)> =
        std::collections::BTreeMap::new();
    for (lang_code, lang, query, exp_s, exp_e) in past_cases {
        let entry = past_stats.entry(lang_code).or_insert((0, 0, Vec::new()));
        entry.1 += 1;
        let extracted = calendar.extract_fallback_dates_for_lang(query, today, Some(lang));
        let expected = DateWindow {
            start: d(exp_s),
            end: d(exp_e),
        };
        if extracted.windows.first() == Some(&expected) {
            entry.0 += 1;
        } else {
            entry.2.push(json!({
                "query": query,
                "expected": [exp_s, exp_e],
                "got_terms": extracted.date_terms,
                "got_windows": extracted.windows.iter().map(|w| [w.start.to_string(), w.end.to_string()]).collect::<Vec<_>>(),
            }));
        }
    }

    let future_cases: Vec<(&str, &str, &str)> = vec![
        ("en", "tonight", "2026/12/11"),
        ("en", "tomorrow", "2026/12/12"),
        ("en", "day after tomorrow", "2026/12/13"),
        ("en", "in 3 days", "2026/12/14"),
        ("en", "within 5 days", "2026/12/16"),
        ("en", "in two weeks", "2026/12/25"),
        ("en", "this weekend", "2026/12/13"),
        ("en", "next Wednesday", "2026/12/16"),
        ("en", "end of this month", "2026/12/31"),
        ("en", "next month on the 12th", "2027/01/12"),
        ("en", "month after next", "2027/02/28"),
        ("en", "early March", "2027/03/10"),
        ("en", "mid February", "2027/02/20"),
        ("en", "Q2 2027", "2027/06/30"),
        ("en", "half a year", "2027/06/11"),
        ("de", "heute Abend", "2026/12/11"),
        ("de", "morgen", "2026/12/12"),
        ("de", "übermorgen", "2026/12/13"),
        ("de", "überübermorgen", "2026/12/14"),
        ("de", "in 5 Tagen", "2026/12/16"),
        ("de", "in zwei Wochen", "2026/12/25"),
        ("de", "dieses Wochenende", "2026/12/13"),
        ("de", "nächsten Mittwoch", "2026/12/16"),
        ("de", "Ende des Monats", "2026/12/31"),
        ("de", "nächsten Monat am 12.", "2027/01/12"),
        ("de", "übernächsten Monat", "2027/02/28"),
        ("de", "Anfang März", "2027/03/10"),
        ("de", "Mitte Februar", "2027/02/20"),
        ("de", "2. Quartal 2027", "2027/06/30"),
        ("de", "in einem halben Jahr", "2027/06/11"),
        ("it", "stasera", "2026/12/11"),
        ("it", "domani", "2026/12/12"),
        ("it", "dopodomani", "2026/12/13"),
        ("it", "tra 3 giorni", "2026/12/14"),
        ("it", "entro 5 giorni", "2026/12/16"),
        ("it", "fra due settimane", "2026/12/25"),
        ("it", "questo fine settimana", "2026/12/13"),
        ("it", "mercoledì prossimo", "2026/12/16"),
        ("it", "fine mese", "2026/12/31"),
        ("it", "il 12 del prossimo mese", "2027/01/12"),
        ("it", "inizio marzo", "2027/03/10"),
        ("it", "metà febbraio", "2027/02/20"),
        ("it", "secondo trimestre 2027", "2027/06/30"),
        ("it", "mezzo anno", "2027/06/11"),
        ("it", "fine anno", "2026/12/31"),
        ("fr", "ce soir", "2026/12/11"),
        ("fr", "demain", "2026/12/12"),
        ("fr", "après-demain", "2026/12/13"),
        ("fr", "dans 3 jours", "2026/12/14"),
        ("fr", "d'ici 5 jours", "2026/12/16"),
        ("fr", "dans deux semaines", "2026/12/25"),
        ("fr", "ce week-end", "2026/12/13"),
        ("fr", "mercredi prochain", "2026/12/16"),
        ("fr", "fin du mois", "2026/12/31"),
        ("fr", "le 12 du mois prochain", "2027/01/12"),
        ("fr", "début mars", "2027/03/10"),
        ("fr", "mi-février", "2027/02/20"),
        ("fr", "deuxième trimestre 2027", "2027/06/30"),
        ("fr", "dans six mois", "2027/06/11"),
        ("fr", "fin d'année", "2026/12/31"),
        ("es", "esta noche", "2026/12/11"),
        ("es", "mañana", "2026/12/12"),
        ("es", "pasado mañana", "2026/12/13"),
        ("es", "en 3 días", "2026/12/14"),
        ("es", "dentro de 5 días", "2026/12/16"),
        ("es", "en dos semanas", "2026/12/25"),
        ("es", "este fin de semana", "2026/12/13"),
        ("es", "el próximo miércoles", "2026/12/16"),
        ("es", "fin de mes", "2026/12/31"),
        ("es", "a fin de mes", "2026/12/31"),
        ("es", "a finales de mes", "2026/12/31"),
        ("es", "el 12 del mes que viene", "2027/01/12"),
        ("es", "principios de marzo", "2027/03/10"),
        ("es", "mediados de febrero", "2027/02/20"),
        ("es", "segundo trimestre de 2027", "2027/06/30"),
        ("es", "medio año", "2027/06/11"),
        ("es", "fin de año", "2026/12/31"),
        ("es", "a fin de año", "2026/12/31"),
        ("fr", "en fin de mois", "2026/12/31"),
        ("it", "alla fine del mese", "2026/12/31"),
        ("en", "at the end of this month", "2026/12/31"),
    ];

    let mut future_stats: std::collections::BTreeMap<&str, (usize, usize, Vec<Value>)> =
        std::collections::BTreeMap::new();
    for (lang_code, phrase, expected) in future_cases {
        let entry = future_stats.entry(lang_code).or_insert((0, 0, Vec::new()));
        entry.1 += 1;
        match resolve_validity_date_at(phrase, today) {
            Ok(got) if got == expected => entry.0 += 1,
            Ok(got) => entry.2.push(json!({
                "phrase": phrase,
                "expected": expected,
                "got": got,
            })),
            Err(e) => entry.2.push(json!({
                "phrase": phrase,
                "expected": expected,
                "error": format!("{e:?}"),
            })),
        }
    }

    let report = json!({
        "today": today.to_string(),
        "prefilters": prefilter_report,
        "past_dates": past_stats.iter().map(|(k, (ok, total, fails))| {
            ((*k).to_owned(), json!({ "passed": ok, "total": total, "failures": fails }))
        }).collect::<serde_json::Map<String, Value>>(),
        "future_dates": future_stats.iter().map(|(k, (ok, total, fails))| {
            ((*k).to_owned(), json!({ "passed": ok, "total": total, "failures": fails }))
        }).collect::<serde_json::Map<String, Value>>(),
    });

    if let Ok(out_path) = std::env::var("ML_BENCH_OUT") {
        if let Some(parent) = std::path::Path::new(&out_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&out_path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    }
    println!(
        "BENCHMARK_JSON_START\n{}\nBENCHMARK_JSON_END",
        serde_json::to_string_pretty(&report).unwrap()
    );

    for (lang, (ok, total, fails)) in &past_stats {
        assert!(
            fails.is_empty(),
            "past date failures for {lang} ({ok}/{total}): {fails:?}"
        );
    }
    for (lang, (ok, total, fails)) in &future_stats {
        assert!(
            fails.is_empty(),
            "future date failures for {lang} ({ok}/{total}): {fails:?}"
        );
    }
}

#[test]
fn lang_probe_six_language_accuracy_and_fallback_benchmark() {
    let cases: &[(&str, Lang, &[&str])] = &[
        (
            "zh-Hans",
            Lang::ZhHans,
            &[
                "昨天聊的净水器型号是什么？",
                "明天去医院复查",
                "下周三钢琴课",
                "上周五的预算方案",
                "MRO-800G 滤芯",
                "把客厅灯打开",
                "三月底到期",
                "我老公对乳胶过敏",
                "两周前打的疫苗",
                "今天天气怎么样",
                "前天买的刹车片",
                "10月中旬烟囱检查",
                "备用钥匙在蓝色工具箱",
                "猫粮每天晚上喂",
                "以后用德语回复我",
                "音量上限设为40%",
                "取消周五的牙科预约",
                "本月底会员到期",
                "过去5天聊了什么",
                "早安",
            ],
        ),
        (
            "en",
            Lang::En,
            &[
                "What error code did we note yesterday?",
                "Which brake pads did I mention the day before yesterday?",
                "Pool chlorine pH 3 days ago",
                "What did we discuss last week?",
                "Rabies vaccination two weeks ago",
                "Piano tuning cost last month",
                "Chimney inspection certificate from mid October",
                "Insulating the attic mineral wool quote",
                "Turn off the kitchen lights",
                "Please switch to German from now on",
                "Keep your replies brief",
                "My husband is allergic to latex gloves",
                "Recycling bins tonight for morning pickup",
                "Water meter inspection on the 12th of next month",
                "Renew solar contract in early March",
                "Where did I put the spare keys?",
                "Heating system maintenance scheduled Friday",
                "Annual membership expires at the end of this month",
                "Could you dim the bedroom lamp?",
                "Ordering acoustic wall panels tomorrow",
                "The solar inverter Fronius Primo 5.0 showed error code E-408.",
                "Contractor NordicFoam quoted 3100 euros for 140mm mineral wool attic insulation.",
                "Our golden retriever got the Nobivac rabies vaccination booster at Oakwood Clinic.",
                "The chimney sweep completed the annual flue inspection and issued certificate CH-771.",
            ],
        ),
        (
            "de",
            Lang::De,
            &[
                "Welchen Fehlercode haben wir gestern notiert?",
                "Welche Bremsbeläge habe ich vorgestern bestellt?",
                "Pool-Chlortest vor 3 Tagen",
                "Was haben wir letzte Woche besprochen?",
                "Tollwutimpfung vor zwei Wochen",
                "Klavierstimmung letzten Monat",
                "Kaminprüfung Bescheinigung Mitte Oktober",
                "Dachbodendämmung Mineralwolle Angebot",
                "Schalte das Küchenlicht aus",
                "Bitte sprich ab sofort auf Englisch mit mir",
                "Fass dich bitte kurz",
                "Mein Mann hat eine Allergie gegen Latex",
                "Papiertonne heute Abend an die Straße",
                "Wasserzähler nächsten Monat am 12.",
                "Solarvertrag Anfang März verlängern",
                "Wo habe ich die Ersatzschlüssel hingelegt?",
                "Heizungswartung am Freitag geplant",
                "Schließfach läuft Ende des Monats ab",
                "Kannst du die Wohnzimmerlampe einschalten?",
                "Winterreifen bei 48200 km montiert",
                "Der Solarwechselrichter Fronius Primo 5.0 meldete Fehlercode E-408.",
                "Die Firma NordicFoam hat 3100 Euro für 140mm Mineralwolle zur Dachbodendämmung angeboten.",
                "Unser Golden Retriever erhielt die Nobivac-Tollwutimpfung in der Praxis Oakwood.",
                "Der Schornsteinfeger hat die jährliche Kaminprüfung abgeschlossen, Bescheinigung CH-771.",
            ],
        ),
        (
            "it",
            Lang::It,
            &[
                "Quale codice errore abbiamo annotato ieri?",
                "Quali pastiglie freno ho ordinato l'altro ieri?",
                "Cloro della piscina 3 giorni fa",
                "Di cosa abbiamo parlato la settimana scorsa?",
                "Vaccinazione antirabbica due settimane fa",
                "Accordatura del pianoforte il mese scorso",
                "Certificato spazzacamino a metà ottobre",
                "Qual era il certificato dello spazzacamino a metà ottobre?",
                "Isolamento soffitta lana minerale preventivo",
                "Spegni le luci della cucina",
                "Passa al tedesco d'ora in poi",
                "Sii breve nelle risposte",
                "Mio marito è allergico al lattice",
                "Stasera devo portare fuori i bidoni",
                "Lettura del contatore il 12 del prossimo mese",
                "Contratto solare a inizio marzo",
                "Dove ho messo le chiavi di scorta?",
                "Manutenzione caldaia prevista per venerdì",
                "Abbonamento piscina scade a fine mese",
                "Puoi abbassare il termostato?",
                "L'inverter solare Fronius Primo 5.0 ha mostrato errore E-408.",
                "L'impresa NordicFoam ha preventivato 3100 euro per l'isolamento della soffitta in lana minerale 140mm.",
                "Il nostro cane ha fatto il richiamo della vaccinazione antirabbica Nobivac alla clinica Oakwood.",
                "Lo spazzacamino ha completato l'ispezione della canna fumaria con certificato CH-771.",
            ],
        ),
        (
            "fr",
            Lang::Fr,
            &[
                "Quel code erreur avons-nous noté hier ?",
                "Quelles plaquettes de frein ai-je commandées avant-hier ?",
                "Niveau de chlore de la piscine il y a 3 jours",
                "De quoi avons-nous discuté la semaine dernière ?",
                "Vaccination antirabique il y a deux semaines",
                "Accordage du piano le mois dernier",
                "Certificat ramoneur cheminée mi-octobre",
                "Isolation combles laine minérale devis",
                "Éteins les lumières de la cuisine",
                "Passe en allemand désormais",
                "Sois bref dans tes réponses",
                "Mon mari est allergique au latex",
                "Sortir les bacs de recyclage ce soir",
                "Relever le compteur le 12 du mois prochain",
                "Renouveler le contrat solaire début mars",
                "Où j'ai mis les clés de secours ?",
                "Entretien chaudière prévu vendredi",
                "Location casier expire fin du mois",
                "Peux-tu baisser la lampe du salon ?",
                "Pneus hiver montés cette semaine",
                "L'onduleur solaire Fronius Primo 5.0 a affiché le code erreur E-408.",
                "L'entreprise NordicFoam a fait un devis de 3100 euros pour l'isolation des combles en laine minérale 140mm.",
                "Notre chien a reçu le rappel de vaccination antirabique Nobivac à la clinique Oakwood.",
                "Le ramoneur a terminé l'inspection annuelle de la cheminée et délivré le certificat CH-771.",
            ],
        ),
        (
            "es",
            Lang::Es,
            &[
                "¿Qué código de error anotamos ayer?",
                "¿Qué pastillas de freno pedí anteayer?",
                "Nivel de cloro piscina hace 3 días",
                "¿De qué hablamos la semana pasada?",
                "Vacuna antirrábica hace dos semanas",
                "Afinación del piano el mes pasado",
                "Certificado deshollinador chimenea a mediados de octubre",
                "Aislamiento ático lana mineral presupuesto",
                "Apaga las luces de la cocina",
                "Cambia el idioma a alemán a partir de ahora",
                "Sé breve en tus respuestas",
                "Mi marido es alérgico al látex",
                "Esta noche sacar los cubos de reciclaje",
                "Inspección del contador el 12 del mes que viene",
                "Renovar contrato solar a principios de marzo",
                "¿Dónde puse las llaves de repuesto?",
                "Mantenimiento caldera previsto viernes",
                "Alquiler taquilla caduca a fin de mes",
                "¿Puedes bajar el termostato?",
                "Neumáticos de invierno montados esta semana",
                "El inversor solar Fronius Primo 5.0 mostró el código de error E-408.",
                "La empresa NordicFoam cotizó 3100 euros por el aislamiento del ático con lana mineral de 140mm.",
                "Nuestro perro recibió la vacuna antirrábica Nobivac en la clínica Oakwood.",
                "El deshollinador completó la inspección anual de la chimenea y emitió el certificado CH-771.",
            ],
        ),
    ];

    let mut per_lang = serde_json::Map::new();
    let mut total = 0usize;
    let mut correct = 0usize;
    let mut missed = 0usize;
    let mut wrong = 0usize;
    let mut all_errors = Vec::new();

    for &(code, expected, items) in cases {
        let mut l_ok = 0usize;
        let mut l_miss = 0usize;
        let mut l_wrong = 0usize;
        let mut l_errs = Vec::new();
        for &text in items {
            total += 1;
            match detect_text_lang(text) {
                Some(got) if got == expected => {
                    correct += 1;
                    l_ok += 1;
                }
                None => {
                    missed += 1;
                    l_miss += 1;
                    let rec = json!({"lang": code, "kind": "none_miss", "text": text});
                    l_errs.push(rec.clone());
                    all_errors.push(rec);
                }
                Some(got) => {
                    wrong += 1;
                    l_wrong += 1;
                    let rec = json!({"lang": code, "kind": "misclassified", "got": got.as_str(), "text": text});
                    l_errs.push(rec.clone());
                    all_errors.push(rec);
                }
            }
        }
        let n = items.len() as f64;
        per_lang.insert(
            code.to_owned(),
            json!({
                "total": items.len(),
                "correct": l_ok,
                "none_miss": l_miss,
                "misclassified": l_wrong,
                "accuracy_pct": ((l_ok as f64 / n) * 1000.0).round() / 10.0,
                "failure_rate_pct": ((l_miss as f64 / n) * 1000.0).round() / 10.0,
                "error_rate_pct": ((l_wrong as f64 / n) * 1000.0).round() / 10.0,
                "issues": l_errs,
            }),
        );
    }

    for neutral in ["MRO-800G", "SN-88412", "4200", "OK", "Fronius Primo 5.0"] {
        assert_eq!(detect_text_lang(neutral), None, "expected None for `{neutral}`");
        assert_eq!(
            resolve_api_lang(None, neutral),
            Lang::En,
            "expected En fallback for `{neutral}`"
        );
        assert_eq!(
            resolve_api_lang(Some(Lang::De), neutral),
            Lang::De,
            "expected explicit De to win for `{neutral}`"
        );
    }

    let summary = json!({
        "total": total,
        "correct": correct,
        "none_miss": missed,
        "misclassified": wrong,
        "overall_accuracy_pct": ((correct as f64 / total as f64) * 1000.0).round() / 10.0,
        "overall_failure_rate_pct": ((missed as f64 / total as f64) * 1000.0).round() / 10.0,
        "overall_error_rate_pct": ((wrong as f64 / total as f64) * 1000.0).round() / 10.0,
        "per_lang": per_lang,
    });
    if let Ok(out_path) = std::env::var("ML_PROBE_OUT") {
        if let Some(parent) = std::path::Path::new(&out_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&out_path, serde_json::to_string_pretty(&summary).unwrap()).unwrap();
    }
    println!(
        "PROBE_BENCH_START\n{}\nPROBE_BENCH_END",
        serde_json::to_string_pretty(&summary).unwrap()
    );
    assert!(
        all_errors.is_empty(),
        "lang probe errors ({correct}/{total}, miss={missed}, wrong={wrong}): {all_errors:?}"
    );
}

#[tokio::test]
async fn write_and_search_resolve_explicit_probe_and_en_fallback_consistently() {
    let store = Store::open(":memory:").await.unwrap();
    let scope = Scope {
        owner_id: "usr:lang-fallback".into(),
        home_id: "home-1".into(),
        thread_id: "thr-1".into(),
        agent_id: "uclaw".into(),
    };

    let fixtures = [
        ("t_code", "", "MRO-800G", "en"),
        ("t_de", "", "Unser Golden Retriever erhielt die Nobivac-Tollwutimpfung in der Praxis Oakwood.", "de"),
        ("t_it", "", "Lo spazzacamino ha completato l'ispezione con certificato CH-771.", "it"),
        ("t_es", "", "El deshollinador completó la inspección de la chimenea con certificado CH-771.", "es"),
        ("t_exp", "fr", "MRO-900X", "fr"),
    ];
    for (idx, (tid, lang, content, expected_lang)) in fixtures.iter().enumerate() {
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
        let turns = store.recent(scope.clone(), false, 10).await.unwrap();
        let user_msg = turns
            .iter()
            .find(|t| t.turn_id == *tid)
            .and_then(|t| t.messages.first())
            .unwrap();
        assert_eq!(
            user_msg.input.lang, *expected_lang,
            "stored lang mismatch for {tid}"
        );
    }

    for (query, expected_turn) in [
        ("Tollwutimpfung vor zwei Wochen", "t_de"),
        ("Certificato spazzacamino a metà ottobre", "t_it"),
        ("Certificado deshollinador chimenea a mediados de octubre", "t_es"),
        ("MRO-800G", "t_code"),
    ] {
        let resolved = resolve_api_lang(None, query);
        let terms = agent_session_service::text_norm::fallback_query_terms(query, resolved);
        let hits = store
            .search_turns_fallback_with_lang(
                scope.clone(),
                vec![(None, None)],
                terms,
                5,
                Some(resolved),
            )
            .await
            .unwrap();
        assert!(
            hits.iter().any(|t| t.turn_id == expected_turn),
            "expected `{query}` (resolved={resolved:?}) to hit `{expected_turn}`, got {:?}",
            hits.iter().map(|t| &t.turn_id).collect::<Vec<_>>()
        );
    }
}
