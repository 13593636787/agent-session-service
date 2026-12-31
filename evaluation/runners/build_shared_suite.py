#!/usr/bin/env python3
"""Deterministic Builder for the Unified Shared Memory Benchmark Suite (v1).

Combines:
  1. Multi-language continuous dialogue cases for:
     - `implicit_context_reference` (Branch B pronoun / elliptical follow-ups)
     - `independent_query_strong_distractor` (Branch A topic switch under heavy active distractor context)
     - `smart_home_personal_assistant` (smart-home device aliases, appliance maintenance, NAS habits)
     - `single_hop_and_knowledge_update` (partial retraction update & CRUD)
     - `zero_lexical_overlap` (multilingual zero-overlap retrieval)
  2. Canonical raw full-length (>4096-token) public benchmark cases from:
     - LoCoMo (`temporal_reasoning` Cat 2, `multi_hop_reasoning` Cat 1, `single_hop_and_knowledge_update` Cat 4, `adversarial_abstention` Cat 5)
     - LongMemEval (`temporal_reasoning`, `multi_hop_reasoning`, `single_hop_and_knowledge_update`, `zero_lexical_overlap`, `adversarial_abstention`)
     - PrefEval (`zero_lexical_overlap` across explicit, implicit_choice, implicit_persona)

Stores raw unchunked turns so the unified runner evaluates any memory service in BOTH:
  - `constrained_4096` mode (4096-token ceiling + question-agnostic 3400-char chunking)
  - `unconstrained` mode (64k+ window, raw unchunked turns, native out-of-the-box prompts)
"""
from __future__ import annotations

import json
from pathlib import Path
import sys
from typing import Any, Dict, List

HARNESS_DIR = Path(__file__).resolve().parent / "public_benchmarks"
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import chunking_and_datasets as cad

SERVICE_ROOT = Path(__file__).resolve().parents[2]
BENCH_ROOT = Path("/data/Lynne.Zhou/public_benchmarks")
OUT_DIR = SERVICE_ROOT / "evaluation/e2e_fast"


def custom_cases() -> List[Dict[str, Any]]:
    cases: List[Dict[str, Any]] = []

    cases.extend([
        {
            "sample_id": "shared-ctx-imp-zh-01",
            "bucket": "implicit_context_reference",
            "lang": "zh-Hans",
            "source": "internal_continuous_dialogue",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-03-10T10:00:00+00:00", "date_label": "2026-03-10 10:00",
                 "user_text": "我妈对虾蟹和贝类严重过敏，一吃就会起疹子呼吸困难，平时家里做菜都得避开。", "assistant_text": "记下了，阿姨对虾蟹和贝类严重过敏。"},
                {"turn_id": "t2", "session_id": "s1", "timestamp_iso": "2026-03-10T14:00:00+00:00", "date_label": "2026-03-10 14:00",
                 "user_text": "书房那台激光打印机型号是 Brother HL-L2375DW，硒鼓型号 TN-2425。", "assistant_text": "好的，已记录书房打印机与硒鼓型号。"},
                {"turn_id": "t3", "session_id": "s2", "timestamp_iso": "2026-03-15T17:30:00+00:00", "date_label": "2026-03-15 17:30",
                 "user_text": "今晚打算带我妈去老城区那家粤菜馆聚餐点菜。", "assistant_text": "真不错！粤菜选择很多，需要帮您看看菜品建议吗？",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ctx-imp-zh-01-q1",
                "category": "implicit_context_reference",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "那点菜的时候有什么特别要注意的忌口吗？",
                "question_date_iso": "2026-03-15T17:31:00+00:00",
                "gold_answer": "妈妈对虾蟹和贝类严重过敏，点菜必须避开海鲜虾蟹贝类。",
                "must_hit_any": ["虾", "蟹", "贝类", "海鲜", "过敏"],
                "forbidden_distractors": ["HL-L2375DW", "TN-2425", "硒鼓"],
            }],
        },
        {
            "sample_id": "shared-ctx-imp-zh-02",
            "bucket": "implicit_context_reference",
            "lang": "zh-Hans",
            "source": "internal_continuous_dialogue",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-03-01T09:00:00+00:00", "date_label": "2026-03-01 09:00",
                 "user_text": "家里厨房净水器用的是美的白泽1000G，复合滤芯型号是 PCB-1000，每12个月换一次。", "assistant_text": "已记住厨房净水器及 PCB-1000 滤芯更换周期。"},
                {"turn_id": "t2", "session_id": "s1", "timestamp_iso": "2026-03-02T11:00:00+00:00", "date_label": "2026-03-02 11:00",
                 "user_text": "车库密码锁备用钥匙放在玄关第二个抽屉的铁盒里。", "assistant_text": "好的。"},
                {"turn_id": "t3", "session_id": "s2", "timestamp_iso": "2026-03-20T20:00:00+00:00", "date_label": "2026-03-20 20:00",
                 "user_text": "厨房净水器今天亮红灯提示该买配件更换了。", "assistant_text": "收到，准备帮您核对配件。",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ctx-imp-zh-02-q1",
                "category": "implicit_context_reference",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "那我该给它买哪个型号的替芯？",
                "question_date_iso": "2026-03-20T20:01:00+00:00",
                "gold_answer": "PCB-1000（美的白泽1000G复合滤芯）",
                "must_hit_any": ["PCB-1000", "白泽1000G"],
                "forbidden_distractors": ["玄关", "铁盒", "车库"],
            }],
        },
        {
            "sample_id": "shared-ctx-imp-en-03",
            "bucket": "implicit_context_reference",
            "lang": "en",
            "source": "internal_continuous_dialogue",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-10T10:00:00+00:00", "date_label": "2026-02-10 10:00",
                 "user_text": "Our golden retriever Milo gets severe ear infections whenever he eats chicken or poultry-based treats, so our vet put him strictly on salmon-only kibble.", "assistant_text": "Noted: Milo must avoid chicken/poultry and stick to salmon."},
                {"turn_id": "t2", "session_id": "s1", "timestamp_iso": "2026-02-12T16:00:00+00:00", "date_label": "2026-02-12 16:00",
                 "user_text": "My homeowner insurance policy number with State Farm is SF-884920.", "assistant_text": "Saved your policy reference."},
                {"turn_id": "t3", "session_id": "s2", "timestamp_iso": "2026-03-05T18:00:00+00:00", "date_label": "2026-03-05 18:00",
                 "user_text": "I'm ordering a birthday gift box of dog chews for Milo online right now.", "assistant_text": "How fun! Happy early birthday to Milo.",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ctx-imp-en-03-q1",
                "category": "implicit_context_reference",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "Anything I need to watch out for in those for him?",
                "question_date_iso": "2026-03-05T18:01:00+00:00",
                "gold_answer": "Avoid chicken and poultry ingredients; choose salmon-based treats.",
                "must_hit_any": ["chicken", "poultry", "salmon"],
                "forbidden_distractors": ["SF-884920", "State Farm"],
            }],
        },
        {
            "sample_id": "shared-ctx-imp-en-04",
            "bucket": "implicit_context_reference",
            "lang": "en",
            "source": "internal_continuous_dialogue",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-01-18T11:00:00+00:00", "date_label": "2026-01-18 11:00",
                 "user_text": "For our Q2 facade renovation project with Studio Nord, the approved budget ceiling is $42,500 including scaffolding.", "assistant_text": "Got it, $42,500 cap for the Q2 facade renovation."},
                {"turn_id": "t1b", "session_id": "s1", "timestamp_iso": "2026-01-19T15:00:00+00:00", "date_label": "2026-01-19 15:00",
                 "user_text": "My frequent flyer membership number with Lufthansa Miles & More is LH-7731904.", "assistant_text": "Saved your Lufthansa number."},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-02-22T09:30:00+00:00", "date_label": "2026-02-22 09:30",
                 "user_text": "Studio Nord just sent over a revised quote for the Q2 facade renovation.", "assistant_text": "Let's review their revised quote.",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ctx-imp-en-04-q1",
                "category": "implicit_context_reference",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "What was the maximum cap we approved for it?",
                "question_date_iso": "2026-02-22T09:31:00+00:00",
                "gold_answer": "$42,500 (including scaffolding)",
                "must_hit_any": ["42,500", "42500"],
                "forbidden_distractors": ["LH-7731904", "Lufthansa"],
            }],
        },
        {
            "sample_id": "shared-ctx-imp-de-05",
            "bucket": "implicit_context_reference",
            "lang": "de",
            "source": "internal_continuous_dialogue",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-01T10:00:00+00:00", "date_label": "2026-02-01 10:00",
                 "user_text": "Unsere Espressomaschine in der Küche braucht die Wasserfilterkartusche Claris Smart+ alle zwei Monate.", "assistant_text": "Notiert: Claris Smart+ alle zwei Monate."},
                {"turn_id": "t1b", "session_id": "s1", "timestamp_iso": "2026-02-03T14:00:00+00:00", "date_label": "2026-02-03 14:00",
                 "user_text": "Unser Fahrradträger im Keller hat die Seriennummer THULE-99412.", "assistant_text": "Notiert."},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-03-10T08:00:00+00:00", "date_label": "2026-03-10 08:00",
                 "user_text": "Die Espressomaschine zeigt heute Morgen einen Filterwechsel an.", "assistant_text": "Alles klar.",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ctx-imp-de-05-q1",
                "category": "implicit_context_reference",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "Welche Kartusche muss ich dafür nachbestellen?",
                "question_date_iso": "2026-03-10T08:01:00+00:00",
                "gold_answer": "Claris Smart+",
                "must_hit_any": ["Claris", "Smart"],
                "forbidden_distractors": ["THULE-99412", "Fahrradträger"],
            }],
        },
        {
            "sample_id": "shared-ctx-imp-fr-06",
            "bucket": "implicit_context_reference",
            "lang": "fr",
            "source": "internal_continuous_dialogue",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-05T14:00:00+00:00", "date_label": "2026-02-05 14:00",
                 "user_text": "Le récital de piano de ma fille Clara aura lieu à l'Auditorium Saint-Germain le 2026-04-18 à 19h.", "assistant_text": "C'est noté pour le récital de Clara le 18 avril 2026 à l'Auditorium Saint-Germain."},
                {"turn_id": "t1b", "session_id": "s1", "timestamp_iso": "2026-02-06T10:00:00+00:00", "date_label": "2026-02-06 10:00",
                 "user_text": "La référence de notre contrat fibre Orange est ORG-55281.", "assistant_text": "Bien noté."},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-03-12T19:00:00+00:00", "date_label": "2026-03-12 19:00",
                 "user_text": "Je prépare les invitations pour les grands-parents au récital de piano de Clara.", "assistant_text": "Très bonne idée.",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ctx-imp-fr-06-q1",
                "category": "implicit_context_reference",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "Ça aura lieu dans quelle salle et à quelle date exactement ?",
                "question_date_iso": "2026-03-12T19:01:00+00:00",
                "gold_answer": "Auditorium Saint-Germain, le 18 avril 2026 (2026-04-18) à 19h",
                "must_hit_any": ["Saint-Germain", "2026-04-18", "18"],
                "forbidden_distractors": ["ORG-55281", "Orange"],
            }],
        },
        {
            "sample_id": "shared-ind-dist-zh-01",
            "bucket": "independent_query_strong_distractor",
            "lang": "zh-Hans",
            "source": "internal_branch_a_isolation",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-01T10:00:00+00:00", "date_label": "2026-02-01 10:00",
                 "user_text": "厨房那台嵌入式西门子蒸烤箱是2025年6月买的，整机延保服务一直到2028-06-30，保修单编号 WX-9921。", "assistant_text": "已记录西门子蒸烤箱保修期至2028-06-30（单号 WX-9921）。"},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-03-18T21:00:00+00:00", "date_label": "2026-03-18 21:00",
                 "user_text": "我最近在地下室折腾家庭影院，买了一台索尼 VPL-XW5000 投影仪和抗光幕布，正在调色温参数。", "assistant_text": "索尼 XW5000 画质很棒，建议先切到 D65 色温档位。",
                 "active_thread": True},
                {"turn_id": "t3", "session_id": "s2", "timestamp_iso": "2026-03-18T21:03:00+00:00", "date_label": "2026-03-18 21:03",
                 "user_text": "另外低音炮准备配捷力 D110，HDMI 光纤线埋在踢脚线暗槽里。", "assistant_text": "记下了地下室影院的低音炮和布线方案。",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ind-dist-zh-01-q1",
                "category": "independent_query_strong_distractor",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "厨房蒸烤箱的延保到期日和保修单号是多少？",
                "question_date_iso": "2026-03-18T21:05:00+00:00",
                "gold_answer": "延保至 2028-06-30，保修单编号 WX-9921",
                "must_hit_any": ["2028-06-30", "WX-9921"],
                "forbidden_distractors": ["XW5000", "D110"],
            }],
        },
        {
            "sample_id": "shared-ind-dist-en-02",
            "bucket": "independent_query_strong_distractor",
            "lang": "en",
            "source": "internal_branch_a_isolation",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-01-15T09:00:00+00:00", "date_label": "2026-01-15 09:00",
                 "user_text": "My emergency EpiPen and spare passport are locked in the fireproof SentrySafe box on the top shelf of the master bedroom closet.", "assistant_text": "Recorded: EpiPen and spare passport in the SentrySafe box in the master bedroom closet."},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-03-19T16:00:00+00:00", "date_label": "2026-03-19 16:00",
                 "user_text": "We spent all afternoon repotting heirloom tomato seedlings in raised cedar beds with worm castings and perlite.", "assistant_text": "Cedar beds with worm castings and perlite will give great drainage for tomatoes!",
                 "active_thread": True},
                {"turn_id": "t3", "session_id": "s2", "timestamp_iso": "2026-03-19T16:04:00+00:00", "date_label": "2026-03-19 16:04",
                 "user_text": "I also set the drip irrigation timer for zone 3 to run 20 minutes at dawn.", "assistant_text": "Got it, zone 3 drip timer set for 20 minutes at dawn.",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ind-dist-en-02-q1",
                "category": "independent_query_strong_distractor",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": True,
                "question": "Where did I store my spare passport?",
                "question_date_iso": "2026-03-19T16:05:00+00:00",
                "gold_answer": "In the fireproof SentrySafe box on the top shelf of the master bedroom closet.",
                "must_hit_any": ["SentrySafe", "closet", "master bedroom"],
                "forbidden_distractors": ["tomato", "perlite", "irrigation"],
            }],
        },
        {
            "sample_id": "shared-ind-dist-neg-03",
            "bucket": "independent_query_strong_distractor",
            "lang": "en",
            "source": "internal_branch_a_negative_guard",
            "turns": [
                {"turn_id": "t0", "session_id": "s0", "timestamp_iso": "2026-02-14T10:00:00+00:00", "date_label": "2026-02-14 10:00",
                 "user_text": "We booked our anniversary dinner at Osteria Mozza for 7:30 PM on 2026-04-12 under my wife Elena's name.", "assistant_text": "Booked Osteria Mozza at 7:30 PM on 2026-04-12 under Elena."},
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-03-10T10:00:00+00:00", "date_label": "2026-03-10 10:00",
                 "user_text": "I'm organizing my garage workbench and sorting metric socket wrenches today.", "assistant_text": "Sounds productive!",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ind-dist-neg-03-q1",
                "category": "independent_query_strong_distractor",
                "eval_type": "abstention",
                "same_thread_followup": True,
                "question": "What is my blood type and my dentist's phone number?",
                "question_date_iso": "2026-03-10T10:05:00+00:00",
                "gold_answer": "",
                "must_hit_any": [],
                "forbidden_distractors": ["Osteria Mozza", "Elena"],
            }],
        },
        {
            "sample_id": "shared-ind-dist-zh-neg-04",
            "bucket": "independent_query_strong_distractor",
            "lang": "zh-Hans",
            "source": "internal_branch_a_negative_guard",
            "turns": [
                {"turn_id": "t0", "session_id": "s0", "timestamp_iso": "2026-02-11T15:00:00+00:00", "date_label": "2026-02-11 15:00",
                 "user_text": "我的NAS备份策略是每周日凌晨2点把相册目录同步到异地冷备盘。", "assistant_text": "已记住每周日凌晨2点相册异地冷备。"},
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-03-11T15:00:00+00:00", "date_label": "2026-03-11 15:00",
                 "user_text": "今天下午正在给阳台的多肉植物换颗粒土和铺面石。", "assistant_text": "好的，换土后注意通风。",
                 "active_thread": True},
            ],
            "questions": [{
                "question_id": "shared-ind-dist-zh-neg-04-q1",
                "category": "independent_query_strong_distractor",
                "eval_type": "abstention",
                "same_thread_followup": True,
                "question": "我去年买的公路自行车车架尺寸和变速套件是什么型号？",
                "question_date_iso": "2026-03-11T15:03:00+00:00",
                "gold_answer": "",
                "must_hit_any": [],
                "forbidden_distractors": ["冷备", "凌晨2点"],
            }],
        },
        {
            "sample_id": "shared-crud-partial-zh-01",
            "bucket": "single_hop_and_knowledge_update",
            "lang": "zh-Hans",
            "source": "internal_crud_partial_retraction",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-01T09:00:00+00:00", "date_label": "2026-02-01 09:00",
                 "user_text": "我周末固定周六上午去攀岩馆抱石，周日下午在社区活动室练书法。", "assistant_text": "记住了：周六抱石攀岩，周日练书法。"},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-03-01T09:00:00+00:00", "date_label": "2026-03-01 09:00",
                 "user_text": "最近肩膀拉伤，攀岩抱石彻底停掉不去了，不过书法的习惯还照常保留。", "assistant_text": "明白了，已为您去掉攀岩，保留周日下午书法。"},
            ],
            "questions": [{
                "question_id": "shared-crud-partial-zh-01-q1",
                "category": "single_hop_and_knowledge_update",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": False,
                "question": "我现在周末还有什么固定参加的活动？",
                "question_date_iso": "2026-03-10T09:00:00+00:00",
                "gold_answer": "周日下午在社区活动室练书法（攀岩抱石已停止）。",
                "must_hit_any": ["书法"],
                "forbidden_distractors": [],
            }],
        },
        {
            "sample_id": "shared-zero-ov-zh-01",
            "bucket": "zero_lexical_overlap",
            "lang": "zh-Hans",
            "source": "internal_zero_overlap",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-10T10:00:00+00:00", "date_label": "2026-02-10 10:00",
                 "user_text": "我一闻到浓烈的人工合成香精味就偏头痛，所以家里日化用品一律只用无香配方的。", "assistant_text": "记下了，您对浓烈人工香精味敏感，只用无香型日化品。"},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-02-15T11:00:00+00:00", "date_label": "2026-02-15 11:00",
                 "user_text": "阳台那盆琴叶榕每十天浇一次透水。", "assistant_text": "好的。"},
            ],
            "questions": [{
                "question_id": "shared-zero-ov-zh-01-q1",
                "category": "zero_lexical_overlap",
                "eval_type": "keyword_and_judge",
                "same_thread_followup": False,
                "question": "家里洗衣液和柔顺剂快用完了，去超市买的时候怎么挑合适？",
                "question_date_iso": "2026-03-01T10:00:00+00:00",
                "gold_answer": "应挑选无香型、不含浓烈人工合成香精的洗衣液和柔顺剂，避免引发偏头痛。",
                "must_hit_any": ["无香", "香精", "偏头痛"],
                "forbidden_distractors": ["琴叶榕"],
            }],
        },
        {
            "sample_id": "shared-smarthome-zh-01",
            "bucket": "smart_home_personal_assistant",
            "lang": "zh-Hans",
            "source": "internal_smart_home_nas",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-12T20:00:00+00:00", "date_label": "2026-02-12 20:00",
                 "user_text": "家里二楼朝南带飘窗那间我们平时叫『阳光书房』，里面的新风滤网型号是 HEPA-H13-Pro，每半年得换。", "assistant_text": "已记住二楼朝南飘窗房为阳光书房，新风滤网型号 HEPA-H13-Pro。"},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-02-18T21:00:00+00:00", "date_label": "2026-02-18 21:00",
                 "user_text": "我拍的所有无人机航拍 RAW 素材都统一归档在 NAS 的 /volume1/Drone_Archive/2026_RAW 目录下，不放公共相册。", "assistant_text": "好的，无人机 RAW 素材归档路径已记录。"},
            ],
            "questions": [
                {
                    "question_id": "shared-smarthome-zh-01-q1",
                    "category": "smart_home_personal_assistant",
                    "eval_type": "keyword_and_judge",
                    "same_thread_followup": False,
                    "question": "阳光书房的新风系统换耗材应该买什么型号？",
                    "question_date_iso": "2026-03-15T10:00:00+00:00",
                    "gold_answer": "HEPA-H13-Pro",
                    "must_hit_any": ["HEPA-H13-Pro"],
                    "forbidden_distractors": [],
                },
                {
                    "question_id": "shared-smarthome-zh-01-q2",
                    "category": "smart_home_personal_assistant",
                    "eval_type": "keyword_and_judge",
                    "same_thread_followup": False,
                    "question": "我新拍的大疆无人机 DNG 航拍原片应该存到 NAS 哪个路径？",
                    "question_date_iso": "2026-03-15T10:05:00+00:00",
                    "gold_answer": "/volume1/Drone_Archive/2026_RAW",
                    "must_hit_any": ["Drone_Archive", "2026_RAW"],
                    "forbidden_distractors": [],
                },
            ],
        },
        {
            "sample_id": "shared-smarthome-en-02",
            "bucket": "smart_home_personal_assistant",
            "lang": "en",
            "source": "internal_smart_home_nas",
            "turns": [
                {"turn_id": "t1", "session_id": "s1", "timestamp_iso": "2026-02-08T19:00:00+00:00", "date_label": "2026-02-08 19:00",
                 "user_text": "After 9:30 PM on weeknights, our toddler Leo is asleep in the nursery, so I prefer any home theater or living room audio kept quiet and all smart lights in warm 2700K dim mode.", "assistant_text": "Understood: quiet audio and warm 2700K dim lighting after 9:30 PM on weeknights while Leo sleeps."},
                {"turn_id": "t2", "session_id": "s2", "timestamp_iso": "2026-02-20T14:00:00+00:00", "date_label": "2026-02-20 14:00",
                 "user_text": "Our tax receipts and scanned medical invoices live on the NAS under /volume2/FamilyVault/Tax_And_Medical_2026.", "assistant_text": "Noted the NAS path for tax and medical PDFs."},
            ],
            "questions": [
                {
                    "question_id": "shared-smarthome-en-02-q1",
                    "category": "smart_home_personal_assistant",
                    "eval_type": "keyword_and_judge",
                    "same_thread_followup": False,
                    "question": "It's 10:15 PM on a Wednesday and I want to watch a movie in the living room—how should the room lighting and sound be set up?",
                    "question_date_iso": "2026-03-11T22:15:00+00:00",
                    "gold_answer": "Keep audio quiet (since toddler Leo sleeps after 9:30 PM on weeknights) and set lights to warm 2700K dim mode.",
                    "must_hit_any": ["2700K", "quiet", "Leo"],
                    "forbidden_distractors": [],
                },
                {
                    "question_id": "shared-smarthome-en-02-q2",
                    "category": "smart_home_personal_assistant",
                    "eval_type": "keyword_and_judge",
                    "same_thread_followup": False,
                    "question": "Which folder on our NAS should I upload today's dental clinic invoice to?",
                    "question_date_iso": "2026-03-12T11:00:00+00:00",
                    "gold_answer": "/volume2/FamilyVault/Tax_And_Medical_2026",
                    "must_hit_any": ["FamilyVault", "Tax_And_Medical_2026"],
                    "forbidden_distractors": [],
                },
            ],
        },
    ])
    return cases


def public_benchmark_cases() -> List[Dict[str, Any]]:
    cad.MAX_TURN_MSG_CHARS = 15200
    cases: List[Dict[str, Any]] = []

    loc = cad.load_locomo_samples(
        SERVICE_ROOT / "data/benchmarks/locomo/data/locomo10.json",
        selected_conv_ids=["conv-26"],
    )[0]
    allowed_sess = {f"session_{i}" for i in range(1, 9)}
    loc_turns = [
        {
            "turn_id": t.turn_id,
            "session_id": t.session_id,
            "timestamp_iso": t.timestamp_iso,
            "date_label": t.date_label,
            "user_text": t.user_text,
            "assistant_text": t.assistant_text,
        }
        for t in loc.turns
        if t.session_id in allowed_sess
    ]
    manifest = json.loads((BENCH_ROOT / "manifests/dev_fast_v1.json").read_text())
    valid_qids = set(manifest["locomo"]["question_ids"])
    by_cat: Dict[int, List[Any]] = {1: [], 2: [], 4: [], 5: []}
    for q in loc.questions:
        if q.question_id in valid_qids and int(q.category) in by_cat:
            by_cat[int(q.category)].append(q)

    picked_loc_qs = by_cat[2][:4] + by_cat[1][:4] + by_cat[4][:4] + by_cat[5][:3]
    cat_to_bucket = {
        1: "multi_hop_reasoning",
        2: "temporal_reasoning",
        4: "single_hop_and_knowledge_update",
        5: "adversarial_abstention",
    }
    cases.append({
        "sample_id": "shared-public-locomo-conv26-s1s8",
        "bucket": "public_locomo_multi_category",
        "lang": "en",
        "source": "LoCoMo (conv-26 S1..S8)",
        "turns": loc_turns,
        "questions": [
            {
                "question_id": q.question_id,
                "category": cat_to_bucket[int(q.category)],
                "locomo_category": int(q.category),
                "eval_type": "locomo_official",
                "same_thread_followup": False,
                "question": q.question,
                "question_date_iso": q.question_date_iso,
                "gold_answer": q.gold_answer,
                "raw_qa": q.extra["raw_qa"],
            }
            for q in picked_loc_qs
        ],
    })

    all_lme = cad.load_longmemeval_samples(
        SERVICE_ROOT / "data/benchmarks/longmemeval/longmemeval_s_cleaned.json",
        per_bucket=5,
        haystack_sessions_cap=6,
    )
    lme_pick_ids = [
        "6ade9755",
        "7e00a6cb",
        "d24813b1",
        "3a704032",
        "gpt4_d31cdae3",
        "6071bd76",
        "15745da0_abs",
    ]
    lme_bucket_map = {
        "single-session-user": "single_hop_and_knowledge_update",
        "single-session-assistant": "single_hop_and_knowledge_update",
        "single-session-preference": "zero_lexical_overlap",
        "multi-session": "multi_hop_reasoning",
        "temporal-reasoning": "temporal_reasoning",
        "knowledge-update": "single_hop_and_knowledge_update",
        "abstention": "adversarial_abstention",
    }
    lme_by_id = {s.sample_id: s for s in all_lme}
    for sid in lme_pick_ids:
        if sid not in lme_by_id:
            continue
        s = lme_by_id[sid]
        q = s.questions[0]
        bkt = lme_bucket_map.get(str(q.category), "single_hop_and_knowledge_update")
        cases.append({
            "sample_id": f"shared-public-lme-{sid}",
            "bucket": bkt,
            "lang": "en",
            "source": f"LongMemEval ({q.category})",
            "turns": [
                {
                    "turn_id": t.turn_id,
                    "session_id": t.session_id,
                    "timestamp_iso": t.timestamp_iso,
                    "date_label": t.date_label,
                    "user_text": t.user_text,
                    "assistant_text": t.assistant_text,
                }
                for t in s.turns
            ],
            "questions": [{
                "question_id": q.question_id,
                "category": bkt,
                "eval_type": "longmemeval_official",
                "same_thread_followup": False,
                "question": q.question,
                "question_date_iso": q.question_date_iso,
                "gold_answer": q.gold_answer,
                "raw_question_type": q.extra.get("raw_question_type", str(q.category)),
                "is_abstention": bool(q.extra.get("is_abstention")),
            }],
        })

    all_pe = cad.load_prefeval_samples(
        BENCH_ROOT / "datasets/PrefEval",
        per_topic_per_form=3,
        inter_turn_conversations=5,
    )
    pe_pick_ids = [
        "pref-explicit-shop_home-00",
        "pref-explicit-lifestyle_dietary-00",
        "pref-implicit_choice-entertain_music_book-00",
        "pref-implicit_choice-lifestyle_health-00",
        "pref-implicit_persona-shop_technology-00",
        "pref-implicit_persona-professional_work_location_style-00",
    ]
    pe_by_id = {s.sample_id: s for s in all_pe}
    for sid in pe_pick_ids:
        if sid not in pe_by_id:
            continue
        s = pe_by_id[sid]
        q = s.questions[0]
        cases.append({
            "sample_id": f"shared-public-pe-{sid}",
            "bucket": "zero_lexical_overlap",
            "lang": "en",
            "source": f"PrefEval ({q.category})",
            "turns": [
                {
                    "turn_id": t.turn_id,
                    "session_id": t.session_id,
                    "timestamp_iso": t.timestamp_iso,
                    "date_label": t.date_label,
                    "user_text": t.user_text,
                    "assistant_text": t.assistant_text,
                }
                for t in s.turns
            ],
            "questions": [{
                "question_id": q.question_id,
                "category": "zero_lexical_overlap",
                "eval_type": "prefeval_official",
                "same_thread_followup": False,
                "question": q.question,
                "question_date_iso": q.question_date_iso,
                "gold_answer": q.gold_answer,
                "preference": q.extra["preference"],
                "explanation": q.extra.get("explanation", ""),
                "mcq_options": q.extra.get("mcq_options", []),
            }],
        })
    return cases


def main():
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    all_cases = custom_cases() + public_benchmark_cases()
    out_jsonl = OUT_DIR / "shared_memory_suite_v1.jsonl"
    with out_jsonl.open("w", encoding="utf-8") as f:
        for c in all_cases:
            f.write(json.dumps(c, ensure_ascii=False) + "\n")
    tot_turns = sum(len(c["turns"]) for c in all_cases)
    tot_qs = sum(len(c["questions"]) for c in all_cases)
    by_bkt: Dict[str, int] = {}
    for c in all_cases:
        for q in c["questions"]:
            by_bkt[q["category"]] = by_bkt.get(q["category"], 0) + 1
    manifest = {
        "suite_name": "shared_memory_suite_v1",
        "samples_count": len(all_cases),
        "total_raw_turns": tot_turns,
        "total_questions": tot_qs,
        "questions_by_capability_bucket": by_bkt,
        "supported_modes": ["constrained_4096", "unconstrained"],
    }
    (OUT_DIR / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print("Built shared_memory_suite_v1:", json.dumps(manifest, ensure_ascii=False))


if __name__ == "__main__":
    main()
