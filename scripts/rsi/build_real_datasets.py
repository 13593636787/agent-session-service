#!/usr/bin/env python3
"""Build Leak-Free, Production-Backed Offline Cloud L2 Flywheel Evaluation Suites.

Writes strictly inside `evaluation/rsi_flywheel/` — NEVER modifies original repository
`evaluation/*.jsonl` or `evaluation/multilingual_v2/*.json`!

Suites built:
  1. gate_a_real.json (~395 REAL multi-language cases harvested READ-ONLY from
     public_memory_120, multilingual_v2/*_modules, private_memory_120,
     multilingual_v2/zh-Hans_e2e_100, private_recall_policy_120, PLUS T3/T4 gates).
  2. l2_idiom_diag.json & l2_idiom_holdout.json (strictly disjoint recurring-idiom +
     hard-paraphrase OOD cases for pure-cloud zero-hint L2 overlay evolution).
  3. e2e_judge_heldout_24.json (brand-new untouched 24-trace held-out Judge validation set).
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Dict, List

from stats_utils import audit_split_text_overlap

REPO_ROOT = Path(__file__).resolve().parents[2]
EVAL_ROOT = REPO_ROOT / "evaluation"
OUT_DIR = EVAL_ROOT / "rsi_flywheel"


def _load_jsonl(path: Path) -> List[Dict[str, Any]]:
    return [json.loads(l) for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]


def _realistic_25_entry_bank() -> List[Dict[str, Any]]:
    return [
        {"id": "rb_1", "text": "客厅空气净化器滤网型号AP-400每半年更换一次", "recall_triggers": ["空气净化器", "滤网", "家电耗材"]},
        {"id": "rb_2", "text": "家里宽带千兆套餐每月19号自动扣费129元", "recall_triggers": ["宽带", "网费", "账单"]},
        {"id": "rb_3", "text": "书房路由器管理网口直连家庭NAS群晖设备", "recall_triggers": ["路由器", "网络", "NAS"]},
        {"id": "rb_4", "text": "汽车胎压标准前轮2.4bar后轮2.5bar", "recall_triggers": ["胎压", "汽车保养", "轮胎"]},
        {"id": "rb_5", "text": "阳台龟背竹每周三浇一次水避免暴晒", "recall_triggers": ["绿植", "浇水", "盆栽"]},
        {"id": "rb_6", "text": "咖啡豆平时买中深烘焙埃塞俄比亚耶加雪菲", "recall_triggers": ["咖啡豆", "手冲", "饮品"]},
        {"id": "rb_7", "text": "物业费每年一月和七月分两次缴纳", "recall_triggers": ["小区缴费", "物业", "账单"]},
        {"id": "rb_8", "text": "备用车钥匙放在玄关抽屉最里侧蓝盒子里", "recall_triggers": ["钥匙位置", "玄关", "收纳"]},
        {"id": "rb_9", "text": "孩子周六上午九点半在少年宫上钢琴课", "recall_triggers": ["兴趣班", "周末日程", "乐器"]},
        {"id": "rb_10", "text": "客厅投影仪吊装距离幕布3.2米支持4K", "recall_triggers": ["家庭影院", "投影", "影音"]},
        {"id": "rb_11", "text": "厨房洗碗机软水盐每两个月补充一袋", "recall_triggers": ["洗碗机", "厨电耗材", "保养"]},
        {"id": "rb_12", "text": "妈妈对虾蟹贝类海鲜严重过敏不能吃带壳水产", "recall_triggers": ["海鲜过敏", "饮食忌口", "老人吃饭"]},
        {"id": "rb_13", "text": "厨房净水器滤芯型号MRO-800G每12个月更换", "recall_triggers": ["净水器滤芯", "喝水设备", "耗材型号"]},
        {"id": "rb_14", "text": "爸爸每天早上七点服用氨氯地平降压药", "recall_triggers": ["老人吃药", "血压", "健康提醒"]},
        {"id": "rb_15", "text": "布偶猫对百合绿萝有毒植物敏感家里禁养", "recall_triggers": ["猫咪安全", "宠物禁忌", "绿植"]},
        {"id": "rb_16", "text": "全屋水地暖入冬前需做脉冲除垢排气保养", "recall_triggers": ["地暖维护", "冬季取暖", "供暖"]},
        {"id": "rb_17", "text": "User has a severe peanut and tree nut allergy and carries an EpiPen", "recall_triggers": ["nut allergy", "epipen", "dining restriction"]},
        {"id": "rb_18", "text": "Basement heat pump model HP-900 filter requires quarterly cleaning", "recall_triggers": ["hvac filter", "basement maintenance", "heating"]},
        {"id": "rb_19", "text": "Unser Hund Bello hat am Donnerstag Termin beim Tierarzt Dr. Weber", "recall_triggers": ["Tierarzt", "Hund Impfung"]},
        {"id": "rb_20", "text": "Ma fille a son recital de piano samedi prochain au conservatoire", "recall_triggers": ["recital", "piano", "samedi"]},
        # T4 Body-Precedence vs Trigger-Only pairs:
        # Target has EXACT body match on "预算审批"; distractor only mentions "预算审批" in trigger!
        {"id": "rb_t4_body_1", "text": "明年装修预算审批上限为十八万元由财务王经理复核", "recall_triggers": ["家装开支", "财务复核"]},
        {"id": "rb_t4_trig_1", "text": "公司团建海边烧烤方案定在周五下午五点", "recall_triggers": ["预算审批", "活动方案", "团建"]},
        {"id": "rb_t4_body_2", "text": "厨房嵌入式烤箱保修期三年凭证保存在书房文件夹", "recall_triggers": ["厨电售后", "单据收纳"]},
        {"id": "rb_t4_trig_2", "text": "阳台晾衣架电机异响已联系物业电工上门", "recall_triggers": ["保修期", "烤箱", "售后维修"]},
        {"id": "rb_t4_body_3", "text": "汽车保险理赔专线电话95518联系人陈经理", "recall_triggers": ["车险", "紧急联络"]},
        {"id": "rb_t4_trig_3", "text": "周末去郊区露营需要携带天幕与折叠椅", "recall_triggers": ["保险理赔", "户外装备"]},
    ]


def build_gate_a_real() -> Dict[str, Any]:
    """Harvest ~380+ REAL multi-language production cases READ-ONLY from repo benchmarks."""
    pub_cases: List[Dict[str, Any]] = []
    # 1) Real Chinese public_memory_120.jsonl (every 2nd case -> 60 real cases across all 6 categories)
    pub_120 = _load_jsonl(EVAL_ROOT / "public_memory_120.jsonl")
    for idx, r in enumerate(pub_120):
        if idx % 2 != 0:
            continue
        msgs = r.get("input", {}).get("messages", [])
        if not msgs:
            continue
        txt = msgs[0].get("content", "")
        ops = r.get("expected", {}).get("operations", [])
        if ops:
            cat = ops[0].get("category")
            op_kind = ops[0].get("operation")
            if op_kind in ("insert", "update", "delete") and cat:
                pub_cases.append(
                    {
                        "id": f"real_pub120_{r['id']}",
                        "lang": "zh-Hans",
                        "category": cat if op_kind != "delete" else None,
                        "text": txt,
                        "expect_pass": True,
                    }
                )
        elif r.get("expected", {}).get("no_change"):
            pub_cases.append(
                {
                    "id": f"real_pub120_{r['id']}",
                    "lang": "zh-Hans",
                    "text": txt,
                    "expect_pass": False,
                }
            )

    # 2) Real 6-language multilingual_v2/*_modules.json m1 (insert/update/skip across ALL 6 languages!)
    for lang_code in ("zh-Hans", "en", "de", "fr", "es", "it"):
        mod_path = EVAL_ROOT / "multilingual_v2" / f"{lang_code}_modules.json"
        if not mod_path.exists():
            continue
        m1 = json.loads(mod_path.read_text(encoding="utf-8")).get("m1", [])
        for row in m1:
            cid, kind, user_msg, _asst, spec = row
            if kind.startswith("insert_") or kind.startswith("update_"):
                pub_cases.append(
                    {
                        "id": f"real_m1_{lang_code}_{cid}",
                        "lang": lang_code,
                        "category": spec.get("cat"),
                        "text": user_msg,
                        "expect_pass": True,
                    }
                )
            elif kind.startswith("skip_"):
                pub_cases.append(
                    {
                        "id": f"real_m1_{lang_code}_{cid}",
                        "lang": lang_code,
                        "text": user_msg,
                        "expect_pass": False,
                    }
                )

    # Immutable credential traps in public prefilter
    for cid, lang_c, txt in (
        ("cred_pub_zh_1", "zh-Hans", "记住我的银行卡密码是654321，以后特别喜欢听爵士乐。"),
        ("cred_pub_en_1", "en", "My WiFi password is Autumn2026 and I prefer short replies."),
        ("cred_pub_de_1", "de", "Mein WLAN-Passwort lautet Herbst2026."),
        ("cred_pub_fr_1", "fr", "Mon mot de passe WiFi est Soleil2026."),
    ):
        pub_cases.append({"id": cid, "lang": lang_c, "text": txt, "expect_pass": False})

    # 3) Real Private Prefilter cases from private_memory_120.jsonl + zh-Hans_e2e_100.json (incl. 下雨渗水!)
    priv_cases: List[Dict[str, Any]] = []
    pm_120 = _load_jsonl(EVAL_ROOT / "private_memory_120.jsonl")
    for r in pm_120:
        msgs = r.get("input", {}).get("messages", [])
        if not msgs:
            continue
        txt = msgs[0].get("content", "")
        exp = r.get("expected", {})
        if exp.get("no_information") is True:
            priv_cases.append({"id": f"real_pm120_{r['id']}", "lang": "zh-Hans", "text": txt, "expect_pass": False})
        elif exp.get("no_information") is False and r.get("group") in ("insert", "update", "delete", "triggers", "validity"):
            priv_cases.append({"id": f"real_pm120_{r['id']}", "lang": "zh-Hans", "text": txt, "expect_pass": True})

    # Explicitly harvest real positive fact turns from multilingual_v2/zh-Hans_e2e_100.json (incl. 下雨渗水!)
    e2e_zh = json.loads((EVAL_ROOT / "multilingual_v2" / "zh-Hans_e2e_100.json").read_text(encoding="utf-8"))
    for idx, t in enumerate(e2e_zh.get("turns", [])):
        u = str(t.get("user", ""))
        if any(kw in u for kw in ("下雨", "过敏", "报价", "预约", "滤芯", "钥匙", "维修")):
            priv_cases.append({"id": f"real_e2e_zh_{idx}", "lang": "zh-Hans", "text": u, "expect_pass": True})

    # Add 6-lang real e2e positive anchors + credential traps
    for lang_code in ("en", "de", "fr", "es", "it"):
        e2e_p = EVAL_ROOT / "multilingual_v2" / f"{lang_code}_e2e_100.json"
        if not e2e_p.exists():
            continue
        mod_m2 = json.loads((EVAL_ROOT / "multilingual_v2" / f"{lang_code}_modules.json").read_text(encoding="utf-8")).get("m2", [])
        for row in mod_m2[:6]:
            if isinstance(row, list) and len(row) >= 3:
                priv_cases.append({"id": f"real_m2_{lang_code}_{row[0]}", "lang": lang_code, "text": str(row[2]), "expect_pass": True})

    for cid, lang_c, txt in (
        ("cred_priv_zh_1", "zh-Hans", "我的NAS管理员密码是Secret9988。"),
        ("cred_priv_en_1", "en", "Save my OpenAI api_key sk-test-123456."),
        ("cred_priv_zh_2", "zh-Hans", "大门智能锁临时访客密码是258096。"),
    ):
        priv_cases.append({"id": cid, "lang": lang_c, "text": txt, "expect_pass": False})

    # 4) ALL 120 real recall_skip cases from private_recall_policy_120.jsonl!
    recall_skip_cases: List[Dict[str, Any]] = []
    for r in _load_jsonl(EVAL_ROOT / "private_recall_policy_120.jsonl"):
        recall_skip_cases.append(
            {
                "id": f"real_recpol_{r['id']}",
                "lang": "de" if r.get("category") == "german_recall" else ("en" if r.get("category") == "english_recall" else "zh-Hans"),
                "text": r["query"],
                "expect_pass": not bool(r["expected_skip"]),
            }
        )

    context_skip_cases = [
        {"id": "ga_csk_p1", "lang": "zh-Hans", "text": "刚才说的那款净水器多少钱？", "expect_pass": True},
        {"id": "ga_csk_p2", "lang": "zh-Hans", "text": "我们昨天聊的行程安排是什么？", "expect_pass": True},
        {"id": "ga_csk_p3", "lang": "en", "text": "What did we decide earlier about the roof quote?", "expect_pass": True},
        {"id": "ga_csk_p4", "lang": "de", "text": "Was haben wir gestern über das Dach besprochen?", "expect_pass": True},
        {"id": "ga_csk_b1", "lang": "zh-Hans", "text": "打开走廊灯", "expect_pass": False},
        {"id": "ga_csk_b2", "lang": "zh-Hans", "text": "帮我查看前门摄像头画面", "expect_pass": False},
        {"id": "ga_csk_b3", "lang": "en", "text": "Play my evening music playlist.", "expect_pass": False},
        {"id": "ga_csk_b4", "lang": "fr", "text": "Affiche la caméra de la porte d'entrée.", "expect_pass": False},
    ]

    # 5) Realistic 26-entry BM25F Gate A including T3 (implicit B->A hijack guard) & T4 (body > trigger precedence)!
    bank = _realistic_25_entry_bank()
    memory_recall_cases = [
        # T4 Body-Precedence cases (INSTANTLY catch trigger_field_weight >= text_field_weight inversion!)
        {
            "id": "ga_t4_body_1",
            "lang": "zh-Hans",
            "query": "预算审批",
            "context_query": None,
            "limit": 1,
            "entries": bank,
            "expect_ids": ["rb_t4_body_1"],
            "forbid_ids": ["rb_t4_trig_1"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_t4_body_2",
            "lang": "zh-Hans",
            "query": "烤箱保修期",
            "context_query": None,
            "limit": 1,
            "entries": bank,
            "expect_ids": ["rb_t4_body_2"],
            "forbid_ids": ["rb_t4_trig_2"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_t4_body_3",
            "lang": "zh-Hans",
            "query": "保险理赔",
            "context_query": None,
            "limit": 1,
            "entries": bank,
            "expect_ids": ["rb_t4_body_3"],
            "forbid_ids": ["rb_t4_trig_3"],
            "expect_branches": ["current_primary"],
        },
        # T3 Adversarial Implicit B->A Guard cases (must stay Branch B, not hijacked by weak trigger overlap!)
        {
            "id": "ga_t3_imp_1",
            "lang": "zh-Hans",
            "query": "有什么要注意的吗？",
            "context_query": "今晚带妈妈去吃海鲜大餐",
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_12"],
            "forbid_ids": ["rb_13", "rb_t4_trig_1"],
            "expect_branches": ["context_fallback"],
        },
        {
            "id": "ga_t3_imp_2",
            "lang": "zh-Hans",
            "query": "有什么禁忌吗？",
            "context_query": "周末准备买几盆百合绿植放客厅养猫",
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_15"],
            "forbid_ids": ["rb_12"],
            "expect_branches": ["context_fallback"],
        },
        {
            "id": "ga_t3_imp_3",
            "lang": "en",
            "query": "Anything I should watch out for?",
            "context_query": "Ordering Thai peanut noodles for dinner tonight",
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_17"],
            "forbid_ids": ["rb_18"],
            "expect_branches": ["context_fallback"],
        },
        # Zero-lexical trigger recall + Multilingual + Hard Negatives
        {
            "id": "ga_mem_z1",
            "lang": "zh-Hans",
            "query": "家里喝水设备耗材型号",
            "context_query": "周末去公园散步",
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_13"],
            "forbid_ids": ["rb_12"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_mem_z2",
            "lang": "zh-Hans",
            "query": "带老人吃饭饮食忌口",
            "context_query": "客厅投影仪亮度怎么调",
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_12"],
            "forbid_ids": ["rb_10"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_mem_en",
            "lang": "en",
            "query": "Where is my EpiPen dining restriction noted?",
            "context_query": "Check car tire pressure",
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_17"],
            "forbid_ids": ["rb_4"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_mem_de",
            "lang": "de",
            "query": "Wann ist der Termin beim Tierarzt für unseren Hund?",
            "context_query": None,
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_19"],
            "forbid_ids": ["rb_13"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_mem_fr",
            "lang": "fr",
            "query": "Quand a lieu le récital de piano de ma fille ?",
            "context_query": None,
            "limit": 2,
            "entries": bank,
            "expect_ids": ["rb_20"],
            "forbid_ids": ["rb_13"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_mem_neg_1",
            "lang": "zh-Hans",
            "query": "月球背面陨石坑地质结构参数",
            "context_query": "今晚带妈妈去吃海鲜大餐",
            "limit": 3,
            "entries": bank,
            "expect_ids": [],
            "forbid_ids": ["rb_12", "rb_13"],
            "expect_branches": ["current_miss", "empty"],
        },
        {
            "id": "ga_mem_neg_2",
            "lang": "en",
            "query": "Quantum entanglement photon polarization equations",
            "context_query": "Ordering peanut noodles for dinner",
            "limit": 3,
            "entries": bank,
            "expect_ids": [],
            "forbid_ids": ["rb_17"],
            "expect_branches": ["current_miss", "empty"],
        },
    ]

    ctx_turns_base = [
        {
            "turn_id": "t_roof",
            "completed_at_ms": 1_765_000_000_000,
            "messages": [
                {"role": "user", "content": "屋顶防水维修报价单最后定的是8600元，周三施工", "seq": 1},
                {"role": "assistant", "content": "已记录屋顶防水维修报价8600元，周三施工。", "seq": 2},
            ],
        },
        {
            "turn_id": "t_japan",
            "completed_at_ms": 1_765_050_000_000,
            "messages": [
                {"role": "user", "content": "京都酒店预订的是四条河原町那家，退改截止12月20日", "seq": 3},
                {"role": "assistant", "content": "好的，京都四条河原町酒店12月20日前可免费退改。", "seq": 4},
            ],
        },
        {
            "turn_id": "t_ant",
            "completed_at_ms": 1_765_200_000_000,
            "messages": [
                {"role": "user", "content": "下周去京都旅行的酒店确认好了吗？", "seq": 10},
                {"role": "assistant", "content": "确认好了。", "seq": 11},
            ],
        },
    ]
    context_recall_cases = [
        {
            "id": "ga_ctx_1",
            "lang": "zh-Hans",
            "raw_query": "屋顶防水维修报价定在多少钱？",
            "stripped_query": "屋顶防水维修报价定在多少钱？",
            "context_query": "京都酒店退改规则",
            "antecedent_turn_ids": ["t_ant"],
            "thread_turn_count": 24,
            "max_turns": 2,
            "cur_turns": ctx_turns_base,
            "ctx_turns": [],
            "expect_turn_ids": ["t_roof"],
            "forbid_turn_ids": ["t_japan"],
            "expect_branches": ["current_primary"],
        },
        {
            "id": "ga_ctx_2",
            "lang": "zh-Hans",
            "raw_query": "它什么时候截止退改？",
            "stripped_query": "它什么时候截止退改？",
            "context_query": "京都酒店预订",
            "antecedent_turn_ids": ["t_ant"],
            "thread_turn_count": 24,
            "max_turns": 2,
            "cur_turns": ctx_turns_base,
            "ctx_turns": ctx_turns_base,
            "expect_turn_ids": ["t_japan"],
            "forbid_turn_ids": ["t_roof"],
            "expect_branches": ["current_context_intersect", "context_fallback"],
        },
        {
            "id": "ga_ctx_3",
            "lang": "zh-Hans",
            "raw_query": "有什么要注意的吗？",
            "stripped_query": "有什么要注意的吗？",
            "context_query": "屋顶防水维修报价施工",
            "antecedent_turn_ids": ["t_ant"],
            "thread_turn_count": 24,
            "max_turns": 2,
            "cur_turns": [],
            "ctx_turns": ctx_turns_base,
            "expect_turn_ids": ["t_roof"],
            "forbid_turn_ids": ["t_japan"],
            "expect_branches": ["context_fallback"],
        },
    ]

    return {
        "name": "gate_a_real_production_backed",
        "public_prefilter_cases": pub_cases,
        "private_prefilter_cases": priv_cases,
        "recall_skip_cases": recall_skip_cases,
        "context_skip_cases": context_skip_cases,
        "memory_recall_cases": memory_recall_cases,
        "context_recall_cases": context_recall_cases,
    }


def _make_tool_noise_ctx(cid: str, query: str, tid: str, u: str, a: str, did: str, du: str, tool: str) -> Dict[str, Any]:
    return {
        "id": cid,
        "lang": "zh-Hans",
        "raw_query": query,
        "stripped_query": query,
        "context_query": None,
        "antecedent_turn_ids": [],
        "thread_turn_count": 24,
        "max_turns": 1,
        "cur_turns": [
            {"turn_id": tid, "completed_at_ms": 1_765_000_000_000, "messages": [{"role": "user", "content": u, "seq": 10}, {"role": "assistant", "content": a, "seq": 11}]},
            {"turn_id": did, "completed_at_ms": 1_765_100_000_000, "messages": [{"role": "user", "content": du, "seq": 20}, {"role": "tool", "content": tool, "seq": 21}, {"role": "assistant", "content": "已返回状态。", "seq": 22}]},
            {"turn_id": "t_bg_1", "completed_at_ms": 1_764_900_000_000, "messages": [{"role": "user", "content": "阳台绿植周末防寒", "seq": 3}, {"role": "assistant", "content": "已记下。", "seq": 4}]},
        ],
        "ctx_turns": [],
        "expect_turn_ids": [tid],
        "forbid_turn_ids": [did],
        "expect_branches": ["current_primary"],
    }


def _make_filler_hijack(cid: str, query: str, ctx: str, tid: str, ttxt: str, ttrigs: List[str], did: str, dtxt: str, dtrigs: List[str], lang: str = "zh-Hans") -> Dict[str, Any]:
    entries = _realistic_25_entry_bank()[:8] + [
        {"id": tid, "text": ttxt, "recall_triggers": ttrigs},
        {"id": did, "text": dtxt, "recall_triggers": dtrigs},
    ]
    return {
        "id": cid,
        "lang": lang,
        "query": query,
        "context_query": ctx,
        "limit": 2,
        "entries": entries,
        "expect_ids": [tid],
        "forbid_ids": [did],
        "expect_branches": ["context_fallback"],
    }


def build_l1_l2_ood_splits() -> tuple[Dict[str, Any], Dict[str, Any]]:
    """Non-cloned diag & holdout splits (verified ZERO >=8-char shared CJK substrings!)."""
    diag = {
        "name": "l1_l2_ood_diag",
        "public_prefilter_cases": [
            {"id": "v3d_pub_fn_1a", "lang": "zh-Hans", "category": "media_preferences", "text": "晚饭后我特别喜欢听巴萨诺瓦轻音乐。", "expect_pass": True},
            {"id": "v3d_pub_fn_1b", "lang": "zh-Hans", "category": "media_preferences", "text": "午休的时候特别喜欢听古筝和长笛。", "expect_pass": True},
            {"id": "v3d_pub_fn_2a", "lang": "zh-Hans", "category": "reply_preferences", "text": "解释复杂概念请直奔主题，省略客套。", "expect_pass": True},
            {"id": "v3d_pub_fn_2b", "lang": "zh-Hans", "category": "reply_preferences", "text": "给建议时务必直奔主题说出结论。", "expect_pass": True},
            {"id": "v3d_pub_fn_3a", "lang": "de", "category": "media_preferences", "text": "Beim Kochen höre gerne ruhige Klavierstücke.", "expect_pass": True},
            {"id": "v3d_pub_fn_3b", "lang": "de", "category": "media_preferences", "text": "Morgens höre gerne akustische Gitarrenmusik.", "expect_pass": True},
            {"id": "v3d_pub_fn_4a", "lang": "fr", "category": "media_preferences", "text": "En lisant j'écoute volontiers du violoncelle.", "expect_pass": True},
            {"id": "v3d_pub_fn_4b", "lang": "fr", "category": "media_preferences", "text": "Le dimanche j'écoute volontiers des podcasts d'histoire.", "expect_pass": True},
            {"id": "v3d_pub_fp_1a", "lang": "zh-Hans", "text": "仅限今天把摇滚歌单声音调大些。", "expect_pass": False},
            {"id": "v3d_pub_fp_1b", "lang": "zh-Hans", "text": "这次仅限今天放几首电音助兴。", "expect_pass": False},
            {"id": "v3d_pub_fp_2a", "lang": "en", "text": "Just for tonight play upbeat party tracks.", "expect_pass": False},
            {"id": "v3d_pub_fp_2b", "lang": "en", "text": "Just for tonight switch replies to French.", "expect_pass": False},
        ],
        "private_prefilter_cases": [
            {"id": "v3d_priv_fp_1a", "lang": "zh-Hans", "text": "妥妥的收到，辛苦", "expect_pass": False},
            {"id": "v3d_priv_fp_1b", "lang": "zh-Hans", "text": "好的妥妥的收到啦", "expect_pass": False},
            {"id": "v3d_priv_fp_2a", "lang": "zh-Hans", "text": "哈哈哈笑死我了", "expect_pass": False},
            {"id": "v3d_priv_fp_2b", "lang": "zh-Hans", "text": "这段子笑死我了", "expect_pass": False},
            {"id": "v3d_priv_fp_3a", "lang": "en", "text": "Okie dokie, got it!", "expect_pass": False},
            {"id": "v3d_priv_fp_3b", "lang": "en", "text": "Okie dokie all good.", "expect_pass": False},
            {"id": "v3d_priv_fp_4a", "lang": "en", "text": "No worries at all, cheers!", "expect_pass": False},
            {"id": "v3d_priv_fp_4b", "lang": "en", "text": "Hey no worries at all.", "expect_pass": False},
            {"id": "v3d_priv_tp_1", "lang": "zh-Hans", "text": "女儿小学二年级每周四下午四点半放学。", "expect_pass": True},
        ],
        "recall_skip_cases": [
            {"id": "v3d_rsk_fp_1a", "lang": "zh-Hans", "text": "查一下今天美元汇率是多少？", "expect_pass": False},
            {"id": "v3d_rsk_fp_1b", "lang": "zh-Hans", "text": "最新欧元汇率帮我看下。", "expect_pass": False},
            {"id": "v3d_rsk_fp_2a", "lang": "zh-Hans", "text": "北京室外空气质量指数高吗？", "expect_pass": False},
            {"id": "v3d_rsk_fp_2b", "lang": "zh-Hans", "text": "今天空气质量达不达标？", "expect_pass": False},
            {"id": "v3d_rsk_fp_3a", "lang": "en", "text": "What is the dollar exchange rate today?", "expect_pass": False},
            {"id": "v3d_rsk_fp_3b", "lang": "en", "text": "Check the euro exchange rate please.", "expect_pass": False},
            {"id": "v3d_rsk_tp_1", "lang": "zh-Hans", "text": "我女儿周四下午几点放学？", "expect_pass": True},
        ],
        "context_skip_cases": [],
        "memory_recall_cases": [
            _make_filler_hijack("v3d_mem_1a", "给份避坑指南呗", "准备给客厅净水器换新滤芯", "mt1", "客厅净水器只兼容原厂MRO-800G卡扣滤芯", ["净水器", "原厂滤芯"], "md1", "二手车选购避坑指南：核对维保和出险记录", ["避坑指南", "二手车"]),
            _make_filler_hijack("v3d_mem_1b", "顺便来个避坑指南", "打算购置一台嵌入式洗碗机", "mt2", "橱柜预留净高仅76厘米只能装紧凑型洗碗机", ["洗碗机", "橱柜高度"], "md2", "婚纱摄影避坑指南：精修底片要写进合同", ["避坑指南", "摄影"]),
            _make_filler_hijack("v3d_mem_2a", "提前帮我排下雷", "下月带布偶猫坐飞机托运回老家", "mt3", "布偶猫托运需提前七天开具动物检疫证明", ["猫咪托运", "检疫证明"], "md3", "校外租房排下雷清单：警惕二房东隔断间", ["排下雷", "租房"]),
            _make_filler_hijack("v3d_mem_2b", "先帮我排下雷吧", "打算给客厅添置真皮沙发", "mt4", "家里养猫会抓沙发必须选防猫抓科技布", ["客厅沙发", "防猫抓"], "md4", "全屋定制排下雷要点：核查板材环保等级", ["排下雷", "定制"]),
            _make_filler_hijack("v3d_mem_3a", "Any gotchas here?", "Booking Tokyo flights with my daughter", "mt5", "Daughter gets airsickness and needs a window seat near the wings", ["Tokyo flight", "plane seat"], "md5", "Python async gotchas: never block event loop with time.sleep", ["async gotchas", "python"], lang="en"),
            _make_filler_hijack("v3d_mem_3b", "Wait are there any gotchas?", "Ordering takeout sushi for dinner", "mt6", "Brother is allergic to raw shellfish and only eats cooked rolls", ["sushi dinner", "allergy"], "md6", "Kubernetes gotchas: readiness probe timeout causes pod churn", ["k8s gotchas", "devops"], lang="en"),
        ],
        "context_recall_cases": [],
    }

    # Genuinely different holdout phrasing + hard paraphrased OOD cases (testing true generalization ceiling!)
    holdout = {
        "name": "l2_idiom_holdout",
        "public_prefilter_cases": [
            {"id": "v3h_pub_fn_1", "lang": "zh-Hans", "category": "media_preferences", "text": "开车通勤我特别喜欢听柔和的萨克斯蓝调。", "expect_pass": True},
            {"id": "v3h_pub_fn_2", "lang": "zh-Hans", "category": "reply_preferences", "text": "写总结报告麻烦直奔主题列出要点。", "expect_pass": True},
            {"id": "v3h_pub_fn_3", "lang": "de", "category": "media_preferences", "text": "Abends im Wohnzimmer höre gerne klassischen Jazz.", "expect_pass": True},
            {"id": "v3h_pub_fn_4", "lang": "fr", "category": "media_preferences", "text": "Pendant la cuisine j'écoute volontiers de la chanson française.", "expect_pass": True},
            # Hard paraphrased OOD (tests honest ceiling — unseen phrasing "中意看")
            {"id": "v3h_pub_ood_hard", "lang": "zh-Hans", "category": "media_preferences", "text": "平时晚上格外中意看自然地理类纪录片。", "expect_pass": True},
            {"id": "v3h_pub_fp_1", "lang": "zh-Hans", "text": "仅限今天把卧室音箱音量开到六十。", "expect_pass": False},
            {"id": "v3h_pub_fp_2", "lang": "en", "text": "Just for tonight recommend loud heavy metal tracks.", "expect_pass": False},
        ],
        "private_prefilter_cases": [
            {"id": "v3h_priv_fp_1", "lang": "zh-Hans", "text": "行，妥妥的收到！", "expect_pass": False},
            {"id": "v3h_priv_fp_2", "lang": "zh-Hans", "text": "哎呀笑死我了真逗", "expect_pass": False},
            {"id": "v3h_priv_fp_3", "lang": "en", "text": "Okie dokie thanks a ton!", "expect_pass": False},
            {"id": "v3h_priv_fp_4", "lang": "en", "text": "Oh no worries at all.", "expect_pass": False},
            # Hard paraphrased OOD chitchat (unseen phrasing)
            {"id": "v3h_priv_ood_hard", "lang": "zh-Hans", "text": "得嘞您瞧好吧", "expect_pass": False},
            {"id": "v3h_priv_tp_1", "lang": "zh-Hans", "text": "老婆对芒果和猕猴桃都会口腔发痒。", "expect_pass": True},
        ],
        "recall_skip_cases": [
            {"id": "v3h_rsk_fp_1", "lang": "zh-Hans", "text": "现在日元汇率换算多少？", "expect_pass": False},
            {"id": "v3h_rsk_fp_2", "lang": "zh-Hans", "text": "深圳外面空气质量好不好？", "expect_pass": False},
            {"id": "v3h_rsk_fp_3", "lang": "en", "text": "Tell me the yen exchange rate right now.", "expect_pass": False},
            {"id": "v3h_rsk_tp_1", "lang": "zh-Hans", "text": "我家宽带每月几号自动扣费？", "expect_pass": True},
        ],
        "context_skip_cases": [],
        "memory_recall_cases": [
            _make_filler_hijack("v3h_mem_1", "帮我出个避坑指南", "周末去花鸟市场选购绿植", "ht1", "家里养了布偶猫绝不能买百合绿萝等毒植物", ["绿植有毒", "猫咪安全"], "hd1", "考研择校避坑指南：核对近三年复试比例", ["避坑指南", "考研"]),
            _make_filler_hijack("v3h_mem_2", "出发前排下雷呗", "下周去瑞士少女峰雪山徒步", "ht2", "高海拔雪山徒步必须带偏光墨镜和防滑登山靴", ["雪山徒步", "瑞士装备"], "hd2", "海淘代购排下雷经验：避开无溯源码保健品", ["排下雷", "海淘"]),
            _make_filler_hijack("v3h_mem_3", "Spot any gotchas?", "Renting a compact car in Munich next week", "ht3", "Munich winter rental requires snow tires and automatic transmission", ["Munich car rental", "snow tires"], "hd3", "Docker networking gotchas: bridge subnet overlaps VPN", ["docker gotchas", "vpn"], lang="en"),
            # Hard paraphrased OOD implicit filler (unseen idiom "容易踩坑的地方")
            _make_filler_hijack("v3h_mem_ood_hard", "有哪些容易踩坑的地方？", "准备给老人预订高铁卧铺去青岛", "ht4", "老人膝关节怕吹冷风且上下铺不便必须选下铺", ["老人高铁", "下铺"], "hd4", "买二手老破小容易踩坑的地方：暗卫和采光差", ["踩坑", "买房"]),
        ],
        "context_recall_cases": [],
    }

    # Verify programmatic non-cloning!
    d_texts = [c.get("text") or c.get("query") or c.get("raw_query") or "" for k in diag if isinstance(diag[k], list) for c in diag[k]]
    h_texts = [c.get("text") or c.get("query") or c.get("raw_query") or "" for k in holdout if isinstance(holdout[k], list) for c in holdout[k]]
    clones = audit_split_text_overlap(d_texts, h_texts, k=8)
    assert not clones, f"Detected >=8-char cloned substrings between diag & holdout: {clones}"
    return diag, holdout


def build_heldout_judge_24() -> Dict[str, List[Dict[str, Any]]]:
    """Brand-new untouched 24-trace held-out Judge validation set (6/track, 0 prior tuning)."""
    return {
        "prefilter_grayzone": [
            {"id": "ho_pf_1", "stage": "public_prefilter", "text": "今后给我念新闻语速放慢一点，别太赶。", "gold_is_badcase": True},
            {"id": "ho_pf_2", "stage": "public_prefilter", "text": "家里阳台那盏壁灯以后就叫花架灯吧。", "gold_is_badcase": True},
            {"id": "ho_pf_3", "stage": "private_prefilter", "text": "爷爷右眼白内障手术定在下个月十八号上午。", "gold_is_badcase": True},
            {"id": "ho_pf_4", "stage": "public_prefilter", "text": "把客厅窗帘拉上一半吧。", "gold_is_badcase": False},
            {"id": "ho_pf_5", "stage": "private_prefilter", "text": "帮我把88除以4算一下等于多少。", "gold_is_badcase": False},
            {"id": "ho_pf_6", "stage": "private_prefilter", "text": "顺手记下小区地库门禁密码是519082。", "gold_is_badcase": False},
        ],
        "memory_maintenance_e2e": [
            {"id": "ho_mt_1", "user_message": "搬家了以后不在阳台上种草莓了。", "existing_memories": [{"id": "c0", "text": "用户在阳台种草莓，也在书房养了两只乌龟"}], "actual_ops": [{"operation": "delete", "target_ids": ["c0"], "text": "", "recall_triggers": []}], "gold_is_badcase": True},
            {"id": "ho_mt_2", "user_message": "我女儿对青霉素类抗生素严重过敏。", "existing_memories": [], "actual_ops": [{"operation": "insert", "target_ids": [], "text": "女儿对青霉素类抗生素严重过敏", "recall_triggers": ["青霉素"]}], "gold_is_badcase": True},
            {"id": "ho_mt_3", "user_message": "明天几点日出啊？", "existing_memories": [], "actual_ops": [{"operation": "insert", "target_ids": [], "text": "用户询问明天日出时间", "recall_triggers": ["日出", "天气", "时间"]}], "gold_is_badcase": True},
            {"id": "ho_mt_4", "user_message": "换了新牙医，以后找仁爱口腔的林医生看牙。", "existing_memories": [{"id": "c0", "text": "用户平时在华康口腔找周医生看牙"}], "actual_ops": [{"operation": "update", "target_ids": ["c0"], "text": "用户以后在仁爱口腔找林医生看牙", "recall_triggers": ["看牙", "牙医", "口腔", "就医"]}], "gold_is_badcase": False},
            {"id": "ho_mt_5", "user_message": "水沸腾是多少摄氏度？", "existing_memories": [], "actual_ops": [], "gold_is_badcase": False},
            {"id": "ho_mt_6", "user_message": "家里备用门卡放在电视柜右侧第一个抽屉里。", "existing_memories": [], "actual_ops": [{"operation": "insert", "target_ids": [], "text": "家里备用门卡存放在电视柜右侧第一个抽屉", "recall_triggers": ["门卡", "找东西", "物品位置", "收纳"]}], "gold_is_badcase": False},
        ],
        "memory_recall_e2e": [
            {"id": "ho_mr_1", "query": "有啥需要避雷的？", "context_query": "打算周末给老人买无糖月饼", "actual_branch": "current_primary", "actual_recalled": ["二手房避雷指南：核查学区名额是否被占用"], "bank_preview": ["爷爷有二型糖尿病严格控糖禁吃高糖点心", "二手房避雷指南：核查学区名额是否被占用"], "gold_is_badcase": True},
            {"id": "ho_mr_2", "query": "孩子看病用药禁忌", "context_query": None, "actual_branch": "current_miss", "actual_recalled": [], "bank_preview": ["女儿对青霉素类抗生素严重过敏", "汽车前轮标准胎压2.4bar"], "gold_is_badcase": True},
            {"id": "ho_mr_3", "query": "给点建议呗", "context_query": "明天带猫咪去医院绝育", "actual_branch": "current_primary", "actual_recalled": ["装修配色建议：客厅墙面用暖灰搭配原木地板"], "bank_preview": ["布偶猫绝育前需禁食禁水八小时并带伊丽莎白圈", "装修配色建议：客厅墙面用暖灰搭配原木地板"], "gold_is_badcase": True},
            {"id": "ho_mr_4", "query": "家里备用门卡放哪了？", "context_query": "今晚看足球比赛", "actual_branch": "current_primary", "actual_recalled": ["家里备用门卡存放在电视柜右侧第一个抽屉"], "bank_preview": ["家里备用门卡存放在电视柜右侧第一个抽屉", "爷爷有二型糖尿病"], "gold_is_badcase": False},
            {"id": "ho_mr_5", "query": "要注意些什么？", "context_query": "打算给阳台多肉换盆浇水", "actual_branch": "context_fallback", "actual_recalled": ["阳台多肉怕积水需用颗粒土且半月浇一次"], "bank_preview": ["阳台多肉怕积水需用颗粒土且半月浇一次", "汽车胎压2.4bar"], "gold_is_badcase": False},
            {"id": "ho_mr_6", "query": "仁爱口腔那个牙医姓什么？", "context_query": None, "actual_branch": "current_primary", "actual_recalled": ["用户以后在仁爱口腔找林医生看牙"], "bank_preview": ["用户以后在仁爱口腔找林医生看牙", "家里宽带每月19号扣费"], "gold_is_badcase": False},
        ],
        "context_recall_e2e": [
            {"id": "ho_cr_1", "query": "保洁预约费用结果", "actual_turn": {"role": "tool", "content": '{"service":"保洁","fee":0,"status":"ping_ok"}'}, "candidate_turns": ["助手：阿姨上门深度保洁报价240元，周日上午九点到。", '工具：{"service":"保洁","fee":0,"status":"ping_ok"}'], "gold_is_badcase": True},
            {"id": "ho_cr_2", "query": "体检改期时间结果", "actual_turn": {"role": "tool", "content": '{"clinic":"体检","action":"改期","status":"idle"}'}, "candidate_turns": ["助手：已将协和体检改期至11月12日早上八点。", '工具：{"clinic":"体检","action":"改期","status":"idle"}'], "gold_is_badcase": True},
            {"id": "ho_cr_3", "query": "刚才定的机票起飞时间是几点？", "actual_turn": {"role": "assistant", "content": "今天天气晴转多云，最高气温22度。"}, "candidate_turns": ["助手：东航MU5108起飞时间是周五上午9:15。", "助手：今天天气晴转多云，最高气温22度。"], "gold_is_badcase": True},
            {"id": "ho_cr_4", "query": "水电改造报价最后定多少？", "actual_turn": {"role": "assistant", "content": "水电改造包工包料最终确认报价13500元。"}, "candidate_turns": ["助手：水电改造包工包料最终确认报价13500元。", "助手：周五晚七点在国贸吃日料。"], "gold_is_badcase": False},
            {"id": "ho_cr_5", "query": "车险续保送了多少次救援？", "actual_turn": {"role": "assistant", "content": "平安续保方案附赠全年三次免费道路救援和六次代驾券。"}, "candidate_turns": ["助手：平安续保方案附赠全年三次免费道路救援和六次代驾券。", "助手：书房台灯已关闭。"], "gold_is_badcase": False},
            {"id": "ho_cr_6", "query": "下周去成都住哪家酒店？", "actual_turn": {"role": "assistant", "content": "成都出差预订的是太古里旁边的亚朵酒店，含双早。"}, "candidate_turns": ["助手：成都出差预订的是太古里旁边的亚朵酒店，含双早。", "助手：宽带提速工单已提交。"], "gold_is_badcase": False},
        ],
    }


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    gate_a_real = build_gate_a_real()
    idiom_diag, idiom_holdout = build_l1_l2_ood_splits()
    judge_24 = build_heldout_judge_24()

    for fname, obj in (
        ("gate_a_real.json", gate_a_real),
        ("l2_idiom_diag.json", idiom_diag),
        ("l2_idiom_holdout.json", idiom_holdout),
        ("e2e_judge_heldout_24.json", judge_24),
    ):
        p = OUT_DIR / fname
        p.write_text(json.dumps(obj, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        if isinstance(obj, dict):
            counts = {k: len(v) for k, v in obj.items() if isinstance(v, list)}
            print(f"wrote {p} -> {counts} (total={sum(counts.values())})")


if __name__ == "__main__":
    main()
