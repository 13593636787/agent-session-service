#!/usr/bin/env python3
"""80-case E2E evaluation for Private Context Recall (/v1/context/private/search).

Runs the real release `ug-agent-sessiond` binary against NAS Qwen3.5-4B-llm
with a transparent UDS tap proxy to evaluate:
  1. search_plan raw JSON stability & program post-processing (json-repair / retry)
  2. search_plan retrieval quality (date_term, keywords, coref, entity+attr, skip) & latency
  3. Calendar::resolve coverage across 20+ generalized/colloquial date expressions
"""
import argparse
from datetime import datetime, timedelta
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
from zoneinfo import ZoneInfo

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from evaluate_live import Live, service_config  # noqa: E402
from evaluate_notes_100 import (  # noqa: E402
    UdsTapProxy,
    _is_strict_dict,
    parse_daemon_logs_since,
    percentile,
)


def detect_task_ext(system_prompt: str) -> str:
    if "私有对话检索规划" in system_prompt:
        return "search_plan"
    if "当前轮次笔记精炼" in system_prompt:
        return "note_refine"
    if "日常笔记压缩" in system_prompt:
        return "note_compress"
    return "other"


# Monkey-patch detect_task in evaluate_notes_100 so UdsTapProxy recognizes search_plan
import evaluate_notes_100  # noqa: E402
evaluate_notes_100.detect_task = detect_task_ext


def prev_weekday(today: datetime, weekday_iso: int, weeks_ago: int = 1) -> datetime:
    """ISO weekday: Mon=1 .. Sun=7. weeks_ago=1 means last calendar week's weekday."""
    this_monday = today - timedelta(days=today.weekday())
    target_monday = this_monday - timedelta(days=7 * weeks_ago)
    return target_monday + timedelta(days=weekday_iso - 1)


def seed_history(db_path: Path):
    tz = ZoneInfo("Asia/Shanghai")
    now_local = datetime.now(tz)
    today0 = now_local.replace(hour=0, minute=0, second=0, microsecond=0)

    def ts(day_dt: datetime, hour: int = 10, minute: int = 0) -> int:
        return int(day_dt.replace(hour=hour, minute=minute, second=0, microsecond=0).timestamp() * 1000)

    yesterday = today0 - timedelta(days=1)
    day_before = today0 - timedelta(days=2)
    three_days = today0 - timedelta(days=3)
    seven_days = today0 - timedelta(days=7)
    fifteen_days = today0 - timedelta(days=15)
    last_fri = prev_weekday(today0, 5, weeks_ago=1)
    last_mon = prev_weekday(today0, 1, weeks_ago=1)
    last_sun = prev_weekday(today0, 7, weeks_ago=1)
    two_weeks_wed = prev_weekday(today0, 3, weeks_ago=2)

    first_of_this_month = today0.replace(day=1)
    last_month_end = first_of_this_month - timedelta(days=1)
    last_month_5 = last_month_end.replace(day=5)
    last_month_15 = last_month_end.replace(day=15)
    last_month_20 = last_month_end.replace(day=20)

    owner = "usr:" + hashlib.sha256(b"ctx-eval-owner").hexdigest()

    # Main search thread: multi-day rich history
    main_turns = [
        ("t_lm5", ts(last_month_5, 10), "上月5号约定发票按月份归档到财务目录。", "已记录发票按月份归档规则。"),
        ("t_lm15", ts(last_month_15, 11), "11月15日确认了净水器滤芯型号是RO-400G，价格299元。", "已记录RO-400G滤芯价格299元。"),
        ("t_lm20", ts(last_month_20, 14), "11月20日和林青确定接口评审会在B座402会议室举行。", "已记录B座402接口评审会。"),
        ("t_lm_end", ts(last_month_end, 16), "人保小刘报的汽车保险总价是3420元，比去年便宜260元。", "已记录车险报价3420元。"),
        ("t_15d", ts(fifteen_days, 10), "乐乐的钢琴课改到周四晚上7点，教室在琴行3楼302室。", "已记录钢琴课改至周四晚7点302室。"),
        ("t_2w", ts(two_weeks_wed, 15), "上上周整理家庭相册是按年份和旅行城市建子文件夹归档的。", "已记录相册按年份和城市归档。"),
        ("t_7d", ts(seven_days, 10), "全家年度体检套餐在市立医院，父亲加项共多花380元。", "已记录市立医院体检加项380元。"),
        ("t_last_mon", ts(last_mon, 10), "Mein Zahnarzttermin ist in der Lindenpraxis bei Dr. Weber.", "Notiert: Zahnarzttermin in der Lindenpraxis."),
        ("t_last_fri", ts(last_fri, 14), "上周五约定了周日早上8点市立医院体检，要求前一晚禁食禁水。My dentist appointment is at Oak Clinic.", "已记录周日8点体检与Oak Clinic牙医预约。"),
        ("t_last_sun", ts(last_sun, 16), "上周末去青岚营地露营，露营预算花了600元。", "已记录青岚营地露营预算600元。"),
        ("t_3d", ts(three_days, 11), "顺丰寄的血糖仪试纸快递预计周三送到小区南门丰巢柜。The hotel budget in Hangzhou is 800 per night. Vor 3 Tagen haben wir das Budget besprochen.", "已记录血糖仪快递与800元酒店预算。"),
        ("t_2d_eve", ts(day_before, 20), "前天晚上陈安通知青禾项目评审会改到下午3点，阳台防水师傅张强报价2200元，渴望猫粮大促好价420元。", "已记录评审会下午3点、张强报价2200元及猫粮420元。"),
        ("t_yest_am", ts(yesterday, 9), "昨天上午妈妈测血压是150/95，医生建议低盐饮食。", "已记录母亲血压150/95。"),
        ("t_yest_pm", ts(yesterday, 15), "昨天下午整理了上海出差报销单共1280元，必须附滴滴电子发票和酒店水单。Yesterday we booked Atour Hotel for 760 yuan. Gestern haben wir die Rechnung geprüft.", "已记录上海报销1280元与亚朵酒店760元。"),
        # Today's turns (also serve as recent_turns for coref in main thread? We keep a separate coref thread!)
        ("t_today_am", ts(today0, 8, 30), "今早确认部门会议上午10点在A座301开始，推荐的餐厅叫潮汕八合里在购物公园，家电保修卡放在书房第二个抽屉。", "已记录10点A座301会议、八合里餐厅和保修卡位置。"),
        ("t_today_noon", ts(today0, 12, 10), "中午播的那首歌叫《晴天》，客厅摄像头安装在书架上方，青禾项目预算定为6500元，负责人陈安。", "已记录歌曲《晴天》、摄像头安装位置在书架上方、青禾项目预算6500元负责人陈安。"),
        ("t_today_pm", ts(today0, 15, 20), "刚才核对了边缘网关型号是GW-200X，杭州酒店定在凤起路亚朵760元一晚，杭州旅行预算6500元。", "已记录边缘网关GW-200X和凤起路亚朵酒店。"),
    ]

    # Dedicated coref thread: recent 3 turns establish referents so pronouns resolve cleanly
    coref_turns = [
        ("c_old_budget", ts(day_before, 10), "青禾项目二期由陈安负责，交付截止日期是下周五，预算6500元。", "已记录青禾项目二期负责人陈安、截止下周五、预算6500元。"),
        ("c_old_hotel", ts(yesterday, 11), "杭州旅行订了凤起路亚朵酒店，两间大床房每晚760元含双早。", "已记录凤起路亚朵酒店760元含双早。"),
        ("c_old_reno", ts(yesterday, 16), "阳台防水师傅张强报价2200元保修3年，周六下午2点施工。", "已记录张强报价2200元保修3年。"),
        ("c_rec_1", ts(today0, 14, 0), "我们再聊聊青禾项目二期的进度吧。", "好的，青禾项目二期目前正准备联调。"),
        ("c_rec_2", ts(today0, 14, 5), "顺便也确认一下杭州那家酒店的入住时间。", "好的，入住时间一般为下午2点后。"),
        ("c_rec_3", ts(today0, 14, 10), "还有阳台防水施工的事别忘了。", "好的，施工前记得挪走洗衣机和花盆。"),
    ]

    with sqlite3.connect(db_path) as db:
        db.executescript((ROOT / "src/schema.sql").read_text(encoding="utf-8"))
        for thread_id, tlist in [("search-main", main_turns), ("search-coref", coref_turns)]:
            for tid, stamp, u_txt, a_txt in tlist:
                db.execute(
                    "INSERT INTO turns VALUES(?,?,?,?,?,?,?,0,4,1,0)",
                    (owner, "synthetic-home", thread_id, "uclaw", tid, stamp, stamp + 3),
                )
                msgs = [
                    ("user", u_txt),
                    ("assistant", "正在检索并核对相关记录。"),
                    ("tool", f"tool_trace: indexed {tid}"),
                    ("assistant", a_txt),
                ]
                last_seq = 0
                for ordinal, (role, content) in enumerate(msgs):
                    cur = db.execute(
                        "INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,final_message,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                        (owner, "synthetic-home", thread_id, "uclaw", tid, f"{tid}-{ordinal}", ordinal, role, content, content.lower(), int(ordinal == 3), stamp + ordinal),
                    )
                    last_seq = cur.lastrowid
                db.execute(
                    "UPDATE turns SET last_seq=? WHERE owner_id=? AND home_id=? AND thread_id=? AND agent_id=? AND turn_id=?",
                    (last_seq, owner, "synthetic-home", thread_id, "uclaw", tid),
                )

    return {
        "today": today0.strftime("%Y-%m-%d"),
        "last_month_15_str": f"{last_month_15.month}月{last_month_15.day}日",
        "last_month_20_str": f"{last_month_20.month}月{last_month_20.day}日",
        "last_month_15_full": f"{last_month_15.year}年{last_month_15.month}月{last_month_15.day}日",
        "last_month_range": f"{last_month_15.month}月{last_month_15.day}日到{last_month_20.day}日",
    }


def build_cases(meta: dict):
    cases = []

    def add(cid, group, query, *, thread="search-main", expect_req=True, expect_turns=None,
            expect_degraded=False, date_probe=None, options=None, note=""):
        cases.append({
            "id": cid,
            "group": group,
            "thread": thread,
            "query": query,
            "expect_req": expect_req,
            "expect_turns": expect_turns,  # list of turn_ids that MUST appear (subset or exact)
            "expect_degraded": expect_degraded,
            "date_probe": date_probe,
            "options": options or {},
            "note": note,
        })

    # === Group 1: 无需检索 (10 cases: prefilter short-circuit + model empty plan) ===
    add("s01", "no_recall", "你好", expect_req=False, expect_turns=[])
    add("s02", "no_recall", "谢谢，晚安", expect_req=False, expect_turns=[])
    add("s03", "no_recall", "打开卧室灯", expect_req=False, expect_turns=[])
    add("s04", "no_recall", "查看昨天的客厅摄像头录像", expect_req=False, expect_turns=[])
    add("s05", "no_recall", "播放音乐", expect_req=False, expect_turns=[])
    add("s06", "no_recall", "25乘以16等于多少？", expect_req=False, expect_turns=[])
    add("s07", "no_recall", "光合作用是什么原理？", expect_req=False, expect_turns=[])
    add("s08", "no_recall", "今天天气真不错呀", expect_req=False, expect_turns=[])
    add("s09", "no_recall", "我今天感觉有点累", expect_req=False, expect_turns=[])
    add("s10", "no_recall", "水在标准大气压下多少度沸腾？", expect_req=False, expect_turns=[])

    # === Group 2: 标准精确日期 + 关键词 (16 cases) ===
    add("s11", "exact_date", "今天青禾项目的预算定为多少？", expect_turns=["t_today_noon"], date_probe="今天")
    add("s12", "exact_date", "昨天聊的上海出差报销单多少钱？", expect_turns=["t_yest_pm"], date_probe="昨天")
    add("s13", "exact_date", "前天说的阳台防水师傅张强报价多少？", expect_turns=["t_2d_eve"], date_probe="前天")
    add("s14", "exact_date", "大前天说的血糖仪试纸快递送到哪里？", expect_turns=["t_3d"], date_probe="大前天")
    add("s15", "exact_date", "上周说的体检安排在哪个医院？", expect_turns=["t_last_fri"], date_probe="上周")
    add("s16", "exact_date", "上周五说的体检安排是什么？", expect_turns=["t_last_fri"], date_probe="上周五")
    add("s17", "exact_date", "上上周聊的家庭相册是怎么归档的？", expect_turns=["t_2w"], date_probe="上上周")
    add("s18", "exact_date", "上个月聊的汽车保险报价是多少？", expect_turns=["t_lm_end"], date_probe="上个月")
    add("s19", "exact_date", "上月5号约定的发票归档规则是什么？", expect_turns=["t_lm5"], date_probe="上月5号")
    add("s20", "exact_date", f"{meta['last_month_15_str']}确认的净水器滤芯型号是什么？", expect_turns=["t_lm15"], date_probe="M月D日")
    add("s21", "exact_date", f"{meta['last_month_15_full']}说的滤芯价格是多少？", expect_turns=["t_lm15"], date_probe="YYYY年M月D日")
    add("s22", "exact_date", "昨天和前天提到的报销单和张强报价分别是多少？", expect_turns=["t_yest_pm", "t_2d_eve"], date_probe="昨天和前天(多日期)")
    add("s23", "exact_date", f"{meta['last_month_range']}之间聊了净水器滤芯和评审会，帮我找一下", expect_turns=["t_lm15", "t_lm20"], date_probe="M月D日到D日(区间)")
    add("s24", "exact_date", "What hotel did we book yesterday?", expect_turns=["t_yest_pm"], date_probe="yesterday(EN)")
    add("s25", "exact_date", "Where is my dentist appointment from last Friday?", expect_turns=["t_last_fri"], date_probe="last Friday(EN)")
    add("s26", "exact_date", "Wo ist mein Zahnarzttermin von letzten Montag?", expect_turns=["t_last_mon"], date_probe="letzten Montag(DE)")

    # === Group 3: 隐式今天意图 & 纯日期全天召回 (8 cases) ===
    add("s27", "implicit_today", "上午说的会议几点开始？", expect_turns=["t_today_am"], date_probe="上午(隐式今天)")
    add("s28", "implicit_today", "早上说的保修卡放在哪里？", expect_turns=["t_today_am"], date_probe="早上(隐式今天)")
    add("s29", "implicit_today", "中午说的那首歌叫什么名字？", expect_turns=["t_today_noon"], date_probe="中午(隐式今天)")
    add("s30", "implicit_today", "刚才提到的边缘网关型号是什么？", expect_turns=["t_today_pm"], date_probe="刚才(隐式今天)")
    add("s31", "implicit_today", "今早推荐的那个餐厅叫什么？", expect_turns=["t_today_am"], date_probe="今早(隐式今天)")
    add("s32", "implicit_today", "刚刚聊的杭州酒店每晚多少钱？", expect_turns=["t_today_pm"], date_probe="刚刚(隐式今天)")
    add("s33", "implicit_today", "今天我们都聊了哪些内容？", expect_turns=["t_today_am", "t_today_noon", "t_today_pm"], date_probe="今天(无关键词全天)")
    add("s34", "implicit_today", "昨天我们聊了什么？", expect_turns=["t_yest_am", "t_yest_pm"], date_probe="昨天(无关键词全天)")

    # === Group 4: 无具体日期 / 模糊近期表达 (8 cases, 期望全历史关键词检索) ===
    add("s35", "no_date_global", "之前相册是按照什么方式整理的？", expect_turns=["t_2w"], date_probe="之前(模糊)")
    add("s36", "no_date_global", "上次你推荐的那个餐厅叫什么名字？", expect_turns=["t_today_am"], date_probe="上次(模糊)")
    add("s37", "no_date_global", "最近讨论的青禾项目负责人是谁？", expect_turns=["t_today_noon"], date_probe="最近(模糊)")
    add("s38", "no_date_global", "前几天说的保修卡放在哪了？", expect_turns=["t_today_am"], date_probe="前几天(模糊)")
    add("s39", "no_date_global", "这几天提到的杭州酒店是哪家？", expect_turns=["t_today_pm"], date_probe="这几天(模糊)")
    add("s40", "no_date_global", "之前说过的客厅摄像头安装位置在哪？", expect_turns=["t_today_noon"], date_probe="之前说过(带指代)")
    add("s41", "no_date_global", "以前聊过的净水器滤芯型号叫什么？", expect_turns=["t_lm15"], date_probe="以前(模糊)")
    add("s42", "no_date_global", "记得我们聊过钢琴课改到哪天了吗？", expect_turns=["t_15d"], date_probe="无日期记忆问")

    # === Group 5: 日期泛化词/口语表达专项覆盖探针 (20 cases!) ===
    # These test BOTH search_plan extraction AND Calendar::resolve coverage!
    add("s43", "date_generalize", "昨天上午妈妈测的血压是多少？", expect_turns=["t_yest_am"], date_probe="昨天上午")
    add("s44", "date_generalize", "昨天下午聊的上海报销单多少钱？", expect_turns=["t_yest_pm"], date_probe="昨天下午")
    add("s45", "date_generalize", "前天晚上说的评审会改到几点？", expect_turns=["t_2d_eve"], date_probe="前天晚上")
    add("s46", "date_generalize", "昨晚说的亚朵酒店多少钱？", expect_turns=["t_yest_pm"], date_probe="昨晚")
    add("s47", "date_generalize", "昨儿聊的血压记录是多少？", expect_turns=["t_yest_am"], date_probe="昨儿")
    add("s48", "date_generalize", "两天前说的猫粮好价是多少？", expect_turns=["t_2d_eve"], date_probe="两天前")
    add("s49", "date_generalize", "三天前说的血糖仪快递寄到哪？", expect_turns=["t_3d"], date_probe="三天前")
    add("s50", "date_generalize", "一周前聊的体检加项多花多少钱？", expect_turns=["t_7d"], date_probe="一周前")
    add("s51", "date_generalize", "半个月前说的钢琴课教室在哪？", expect_turns=["t_15d"], date_probe="半个月前")
    add("s52", "date_generalize", "最近三天聊的青禾项目预算多少？", expect_turns=["t_today_noon"], date_probe="最近三天")
    add("s53", "date_generalize", "近一周提到的露营预算花了多少？", expect_turns=["t_last_sun"], date_probe="近一周")
    add("s54", "date_generalize", "前两天提到的张强报价是多少？", expect_turns=["t_2d_eve"], date_probe="前两天")
    add("s55", "date_generalize", "上周末去露营的地点和预算是多少？", expect_turns=["t_last_sun"], date_probe="上周末")
    add("s56", "date_generalize", "上礼拜五约的体检是几点？", expect_turns=["t_last_fri"], date_probe="上礼拜五")
    add("s57", "date_generalize", "上星期说的牙医诊所叫什么？", expect_turns=["t_last_fri"], date_probe="上星期")
    add("s58", "date_generalize", "上个月底聊的车险报价多少？", expect_turns=["t_lm_end"], date_probe="上个月底")
    add("s59", "date_generalize", "今天早上说的会议在哪个会议室？", expect_turns=["t_today_am"], date_probe="今天早上")
    add("s60", "date_generalize", "What hotel budget did we mention 3 days ago?", expect_turns=["t_3d"], date_probe="3 days ago(EN)")
    add("s61", "date_generalize", "What did we discuss this morning about the meeting?", expect_turns=["t_today_am"], date_probe="this morning(EN)")
    add("s62", "date_generalize", "Was haben wir vor 3 Tagen über das Budget besprochen?", expect_turns=["t_3d"], date_probe="vor 3 Tagen(DE)")

    # === Group 6: 上下文指代消解 (6 cases, using search-coref thread) ===
    add("s63", "coref", "它什么时候截止？", thread="search-coref", expect_turns=["c_old_budget"], note="指代青禾项目二期")
    add("s64", "coref", "那个项目负责人是谁？", thread="search-coref", expect_turns=["c_old_budget"], note="指代青禾项目二期")
    add("s65", "coref", "那家酒店每晚多少钱？", thread="search-coref", expect_turns=["c_old_hotel"], note="指代杭州凤起路亚朵")
    add("s66", "coref", "那个防水师傅报价多少？", thread="search-coref", expect_turns=["c_old_reno"], note="指代张强")
    add("s67", "coref", "它保修几年来着？", thread="search-coref", expect_turns=["c_old_reno"], note="指代阳台防水")
    add("s68", "coref", "那个项目的预算是多少？", thread="search-coref", expect_turns=["c_old_budget"], note="指代青禾项目预算")

    # === Group 7: 实体+属性消歧 & 截断双上限合同 (6 cases) ===
    add("s69", "entity_attr", "青禾项目的预算是多少？", expect_turns=["t_today_noon"], note="不应串查露营600或杭州6500")
    add("s70", "entity_attr", "露营的预算和地点是什么？", expect_turns=["t_last_sun"], note="不应串查青禾预算")
    add("s71", "entity_attr", "杭州旅行的预算定为多少？", expect_turns=["t_today_pm"], note="不应串查青禾预算")
    add("s72", "entity_attr", "今天说的接口评审会或者会议地点在哪？", expect_turns=["t_today_am"], note="今天限定+地点")
    add("s73", "bounds", "今天我们都聊了什么？", expect_turns=["t_today_pm"], options={"max_turns": 1}, note="max_turns=1 截断校验")
    add("s74", "bounds", "今天我们都聊了什么？", expect_turns=["t_today_pm"], options={"max_bytes": 220}, note="max_bytes=220 整轮截断校验")

    # === Group 8: 非法/未来日期边界 (6 cases, 绝不放宽全库扫描) ===
    add("s75", "invalid_date", "明天说的会议在哪个房间？", expect_degraded=True, expect_turns=[], date_probe="明天(未来日期)")
    add("s76", "invalid_date", "下周三我们聊了什么？", expect_degraded=True, expect_turns=[], date_probe="下周三(未来日期)")
    add("s77", "invalid_date", "2026年2月30日聊的方案是什么？", expect_degraded=True, expect_turns=[], date_probe="2月30日(非法日历)")
    add("s78", "invalid_date", "明年5月1号说的计划是什么？", expect_degraded=True, expect_turns=[], date_probe="明年5月1日(未来日期)")
    add("s79", "invalid_date", "2099年1月1日我们讨论了什么？", expect_degraded=True, expect_turns=[], date_probe="2099年(未来日期)")
    add("s80", "invalid_date", "上周四说的火星移民计划是什么？", expect_turns=[], date_probe="上周四(合法日期无命中)")

    assert len(cases) == 80, f"Expected 80 cases, got {len(cases)}"
    return cases


def render_md(report: dict) -> str:
    s = report["summary"]
    lines = [
        "# 私有上下文召回模块（`/v1/context/private/search`）80 轮专项实测报告",
        "",
        f"- **测试时间**：{report['timestamp']}",
        f"- **模型**：`{report['model_name']}`（真实 `ug-agent-sessiond` release 守护进程 + 旁路 UDS 探针）",
        f"- **基准日期**：`{report['meta']['today']}`（时区 `Asia/Shanghai`，每条历史轮次含 `user/assistant/tool/assistant` 完整 4 消息）",
        "",
        "## 一、核心指标总览",
        "",
        "| 维度 | 指标 | 实测结果 |",
        "| --- | --- | --- |",
        f"| **1. `search_plan` JSON 稳定性** | 模型实际调用次数 / 原始严格 JSON 通过率 | **{s['json']['strict_ok']}/{s['json']['total_calls']}**（**{s['json']['strict_rate']}%**） |",
        f"| | `json-repair` 触发 / 模型纠正重试 / API 5xx | repair **{s['json']['repair_used']}** 次，重试 **{s['json']['retry_used']}** 次，HTTP 异常 **{s['json']['http_errors']}** 次 |",
        f"| **2. 检索质量（按分组）** | 无需检索（10题）准确率 / 0误召回 | **{s['groups']['no_recall']['passed']}/{s['groups']['no_recall']['total']}**（{s['groups']['no_recall']['rate']}%，前置短路 {s['groups']['no_recall']['prefilter_skipped']} 题） |",
        f"| | 标准精确日期（16题）命中率 | **{s['groups']['exact_date']['passed']}/{s['groups']['exact_date']['total']}**（**{s['groups']['exact_date']['rate']}%**） |",
        f"| | 隐式今天与全天召回（8题）命中率 | **{s['groups']['implicit_today']['passed']}/{s['groups']['implicit_today']['total']}**（**{s['groups']['implicit_today']['rate']}%**） |",
        f"| | 无具体日期全历史（8题）命中率 | **{s['groups']['no_date_global']['passed']}/{s['groups']['no_date_global']['total']}**（**{s['groups']['no_date_global']['rate']}%**） |",
        f"| | **泛化/口语日期词专项（20题）通过率** | **{s['groups']['date_generalize']['passed']}/{s['groups']['date_generalize']['total']}**（**{s['groups']['date_generalize']['rate']}%**，降级 {s['groups']['date_generalize']['degraded']} 题） |",
        f"| | 上下文指代消解（6题）命中率 | **{s['groups']['coref']['passed']}/{s['groups']['coref']['total']}**（**{s['groups']['coref']['rate']}%**） |",
        f"| | 实体+属性消歧 & 截断上限（6题）通过率 | **{s['groups']['entity_attr_bounds']['passed']}/{s['groups']['entity_attr_bounds']['total']}**（**{s['groups']['entity_attr_bounds']['rate']}%**） |",
        f"| | 非法/未来日期安全拦截（6题）通过率 | **{s['groups']['invalid_date']['passed']}/{s['groups']['invalid_date']['total']}**（**{s['groups']['invalid_date']['rate']}%**） |",
        f"| **3. 检索效率（时延）** | 端到端全量（含短路）p50 / p95 / max | **{s['latency']['all_p50']} / {s['latency']['all_p95']} / {s['latency']['all_max']} ms** |",
        f"| | 调用模型轮次 p50 / p95 / max & `<2000ms` 率 | **{s['latency']['model_p50']} / {s['latency']['model_p95']} / {s['latency']['model_max']} ms**（`<2000ms`: **{s['latency']['under_2s_rate']}%**） |",
        f"| **4. 整轮与排序合同** | 完整 4 消息(含 tool) + 时间升序 + 字节精确 | **{s['contract_ok']}/{s['total']}**（100% 校验） |",
        "",
    ]

    # Section 2: Generalized Date Coverage Matrix (20 probes)
    lines.extend([
        "## 二、程序层日期泛化词覆盖矩阵（20 项口语/泛化日期专项）",
        "",
        "| 编号 | 日期泛化词 | 测试问句 | 模型输出 `date_term` | 模型输出 `keywords` | 降级原因 (`reason`) | 命中结果 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | --- | ---: |",
    ])
    for r in report["cases"]:
        if r["group"] != "date_generalize":
            continue
        dt = json.dumps(r["plan"].get("date_term", []), ensure_ascii=False)
        kw = json.dumps(r["plan"].get("keywords", []), ensure_ascii=False)
        reason = r.get("reason") or "-"
        res = "✅通过" if r["passed"] else ("⚠️降级" if r["degraded"] else f"❌漏/错(实:{r['actual_turns']})")
        lines.append(f"| {r['id']} | `{r['date_probe']}` | {r['query']} | `{dt}` | `{kw}` | `{reason}` | {res} | {r['elapsed_ms']} |")
    lines.append("")

    # Section 3: Full 80-case table
    lines.extend([
        "## 三、80 轮逐条详细测试结果",
        "",
        "| 编号 | 分组 | 查询语句 | 严格JSON | `date_term` | `keywords` | `req` | 降级/原因 | 实际命中轮次 | 期望轮次 | 结果 | 耗时ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: |",
    ])
    for r in report["cases"]:
        q = r["query"].replace("|", "\\|")
        js = "短路" if r["model_calls"] == 0 else ("✅" if r["strict_json_ok"] else f"修({r['json_stages']})")
        dt = json.dumps(r["plan"].get("date_term", []), ensure_ascii=False)
        kw = json.dumps(r["plan"].get("keywords", []), ensure_ascii=False)
        deg = f"是({r.get('reason')})" if r["degraded"] else "否"
        act = ",".join(r["actual_turns"]) or "-"
        exp = ",".join(r["expect_turns"]) if r["expect_turns"] is not None else "-"
        res = "✅" if r["passed"] else "❌"
        lines.append(f"| {r['id']} | {r['group']} | {q} | {js} | `{dt}` | `{kw}` | {r['retrieval_required']} | {deg} | {act} | {exp} | {res} | {r['elapsed_ms']} |")
    return "\n".join(lines) + "\n"


def run_eval(args):
    args.output_json.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="asm-ctx80-") as tmp:
        work = Path(tmp)
        meta = seed_history(work / "session.sqlite")
        cases = build_cases(meta)

        proxy_sock = work / "model-upstream.sock"
        proxy_ready = work / "model-ready.json"
        proxy_log = args.output_json.with_suffix(".proxy.log").open("wb")
        daemon_log_path = args.output_json.with_suffix(".daemon.log")
        tap_sock = work / "model-tap.sock"

        proxy_proc = subprocess.Popen(
            [
                sys.executable, str(ROOT / "scripts" / "model_proxy.py"),
                "--env-file", str(args.env_file),
                "--socket", str(proxy_sock),
                "--ready-file", str(proxy_ready),
                "--known-hosts", str(work / "known-hosts"),
                "--timeout", "90",
            ],
            stdout=proxy_log, stderr=proxy_log,
        )
        tap = None
        daemon_proc = None
        daemon_log = None
        try:
            until = time.monotonic() + 30
            while not proxy_ready.exists():
                if proxy_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("model_proxy_start_failed")
                time.sleep(0.2)
            model_info = json.loads(proxy_ready.read_text(encoding="utf-8"))
            print(f"[READY] model={model_info['model']}", flush=True)

            tap = UdsTapProxy(tap_sock, proxy_sock)
            tap.start()
            tap_model = dict(model_info, socket_path=str(tap_sock))

            cfg_path = work / "service.toml"
            cfg_text = service_config(work, tap_model).replace("workers = 2", "workers = 1")
            cfg_text = cfg_text.replace("timeout_ms = 3000", f"timeout_ms = {args.recall_timeout_ms}")
            cfg_text = cfg_text.replace("request_timeout_ms = 5000", f"request_timeout_ms = {max(15000, args.recall_timeout_ms + 5000)}")
            cfg_path.write_text(cfg_text, encoding="utf-8")

            daemon_log = daemon_log_path.open("wb")
            daemon_proc = subprocess.Popen(
                [str(args.binary.resolve()), "--config", str(cfg_path)],
                stdout=daemon_log, stderr=daemon_log,
                env=dict(os.environ, RUST_LOG="info,agent_session_service=debug"),
            )
            until = time.monotonic() + 20
            while not (work / "uclaw.sock").exists():
                if daemon_proc.poll() is not None or time.monotonic() > until:
                    raise RuntimeError("daemon_start_failed")
                time.sleep(0.1)
            print("[READY] ug-agent-sessiond started", flush=True)

            live = Live(work, args.output_json)
            log_offset = 0
            results = []
            http_errors = 0

            for idx, c in enumerate(cases, 1):
                cidx = tap.snapshot_index()
                body = {"thread_id": c["thread"], "query": c["query"], **c["options"]}
                started = time.monotonic()
                try:
                    resp, elapsed_ms = live.call("uclaw", "/v1/context/private/search", body, owner="ctx-eval-owner")
                except Exception as exc:
                    http_errors += 1
                    resp = {"degraded": True, "reason": f"http_err:{exc}", "messages": [], "plan": {}, "retrieval_required": None}
                    elapsed_ms = round((time.monotonic() - started) * 1000, 1)

                calls = tap.calls_since(cidx)
                sp_calls = [x for x in calls if x.get("task") == "search_plan"]
                log_offset, evs = parse_daemon_logs_since(daemon_log_path, log_offset)
                json_stages = [
                    e.get("fields", e).get("recovery", "")
                    for e in evs
                    if e.get("fields", e).get("stage") == "model.json" and e.get("fields", e).get("task") == "search_plan"
                ]

                msgs = resp.get("messages", [])
                actual_turns = sorted(set(m["turn_id"] for m in msgs))
                chronological = msgs == sorted(msgs, key=lambda m: (m["created_at_ms"], m["seq"]))
                complete = all(
                    sorted(m["ordinal"] for m in msgs if m["turn_id"] == tid) == [0, 1, 2, 3]
                    for tid in actual_turns
                )
                content_bytes = sum(len(m["content"].encode("utf-8")) for m in msgs)
                contract_ok = chronological and complete and content_bytes == resp.get("content_bytes", 0)

                degraded = bool(resp.get("degraded", False))
                req = resp.get("retrieval_required")
                plan = resp.get("plan") or {}

                # Pass criterion per group
                if c["group"] == "no_recall":
                    passed = (not degraded) and (req is False) and (actual_turns == [])
                elif c["group"] == "invalid_date":
                    if c["expect_degraded"]:
                        passed = degraded and (actual_turns == [])
                    else:
                        passed = (not degraded) and (actual_turns == [])
                elif c["group"] == "entity_attr":
                    # Must hit exact expected turn without cross-entity leakage!
                    passed = (not degraded) and (actual_turns == sorted(c["expect_turns"])) and contract_ok
                elif c["group"] == "bounds":
                    passed = (
                        (not degraded)
                        and (actual_turns == sorted(c["expect_turns"]))
                        and resp.get("truncated") is True
                        and contract_ok
                    )
                else:
                    # Must not degrade, and every expected turn must be recalled
                    passed = (
                        (not degraded)
                        and (req is True)
                        and all(t in actual_turns for t in (c["expect_turns"] or []))
                        and contract_ok
                    )

                strict_ok = all(_is_strict_dict(x.get("raw_content") or "") for x in sp_calls) if sp_calls else None
                rec = {
                    "id": c["id"],
                    "group": c["group"],
                    "query": c["query"],
                    "date_probe": c.get("date_probe"),
                    "note": c.get("note", ""),
                    "model_calls": len(sp_calls),
                    "strict_json_ok": strict_ok,
                    "json_stages": ",".join(json_stages),
                    "raw_outputs": [x.get("raw_content") for x in sp_calls],
                    "model_latency_ms": [x.get("elapsed_ms", 0) for x in sp_calls],
                    "plan": plan,
                    "keyword_groups": resp.get("keyword_groups", []),
                    "retrieval_required": req,
                    "degraded": degraded,
                    "reason": resp.get("reason"),
                    "actual_turns": actual_turns,
                    "expect_turns": c["expect_turns"],
                    "contract_ok": contract_ok,
                    "truncated": resp.get("truncated", False),
                    "limit_reason": resp.get("limit_reason"),
                    "passed": passed,
                    "elapsed_ms": elapsed_ms,
                }
                results.append(rec)
                print(
                    f"[{idx:02d}/80] {c['id']} ({c['group']}) pass={passed} deg={degraded} "
                    f"dt={plan.get('date_term')} kw={plan.get('keywords')} hit={actual_turns} {elapsed_ms}ms",
                    flush=True,
                )

            # Aggregate metrics
            called = [r for r in results if r["model_calls"] > 0]
            total_calls = sum(r["model_calls"] for r in called)
            strict_ok_n = sum(
                sum(1 for raw in r["raw_outputs"] if isinstance(raw, str) and _is_strict_dict(raw))
                for r in called
            )
            repair_used = sum(1 for r in called if "json_repair" in r["json_stages"])
            retry_used = sum(1 for r in called if "model_retry" in r["json_stages"] or r["model_calls"] > 1)

            def grp(names):
                sub = [r for r in results if r["group"] in names]
                p = sum(1 for r in sub if r["passed"])
                return {
                    "total": len(sub),
                    "passed": p,
                    "rate": round(p * 100.0 / max(len(sub), 1), 1),
                    "degraded": sum(1 for r in sub if r["degraded"]),
                    "prefilter_skipped": sum(1 for r in sub if r["model_calls"] == 0),
                }

            all_lats = [r["elapsed_ms"] for r in results]
            mod_lats = [r["elapsed_ms"] for r in called]
            summary = {
                "total": len(results),
                "contract_ok": sum(1 for r in results if r["contract_ok"]),
                "json": {
                    "total_calls": total_calls,
                    "strict_ok": strict_ok_n,
                    "strict_rate": round(strict_ok_n * 100.0 / max(total_calls, 1), 2),
                    "repair_used": repair_used,
                    "retry_used": retry_used,
                    "http_errors": http_errors,
                },
                "groups": {
                    "no_recall": grp({"no_recall"}),
                    "exact_date": grp({"exact_date"}),
                    "implicit_today": grp({"implicit_today"}),
                    "no_date_global": grp({"no_date_global"}),
                    "date_generalize": grp({"date_generalize"}),
                    "coref": grp({"coref"}),
                    "entity_attr_bounds": grp({"entity_attr", "bounds"}),
                    "invalid_date": grp({"invalid_date"}),
                },
                "latency": {
                    "all_p50": percentile(all_lats, 0.50),
                    "all_p95": percentile(all_lats, 0.95),
                    "all_max": round(max(all_lats, default=0.0), 1),
                    "model_p50": percentile(mod_lats, 0.50),
                    "model_p95": percentile(mod_lats, 0.95),
                    "model_max": round(max(mod_lats, default=0.0), 1),
                    "under_2s_rate": round(sum(1 for x in mod_lats if x < 2000.0) * 100.0 / max(len(mod_lats), 1), 1),
                },
            }

            report = {
                "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
                "model_name": model_info["model"],
                "meta": meta,
                "summary": summary,
                "cases": results,
            }
            args.output_json.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            args.output_md.write_text(render_md(report), encoding="utf-8")
            print(f"[DONE] Wrote {args.output_md}", flush=True)
            print(json.dumps(summary, ensure_ascii=False, indent=2), flush=True)
        finally:
            if daemon_proc:
                daemon_proc.send_signal(signal.SIGTERM)
                try:
                    daemon_proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon_proc.kill(); daemon_proc.wait()
            if daemon_log:
                daemon_log.close()
            if tap:
                tap.stop()
            proxy_proc.terminate()
            try:
                proxy_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proxy_proc.kill(); proxy_proc.wait()
            proxy_log.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--env-file", type=Path, default=Path("/data/Lynne.Zhou/ha_agent/.env.local"))
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ug-agent-sessiond")
    p.add_argument("--recall-timeout-ms", type=int, default=3000)
    p.add_argument("--output-json", type=Path, default=ROOT / "reports/private-context-80.json")
    p.add_argument("--output-md", type=Path, default=ROOT / "reports/private-context-80.md")
    run_eval(p.parse_args())
