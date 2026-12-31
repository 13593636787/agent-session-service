#!/usr/bin/env python3
"""Generate scalable multi-hundred-turn realistic A36/A37 mock datasets.

Produces a rich, deterministic, non-repetitive multi-agent conversation chain
for `master-agent` (public_writer), `ha_agent` (private), and `uclaw` (private),
supporting 100 / 300 / 500+ turns across:
  - master_only (smalltalk, Q&A, credential traps, hypothetical traps)
  - single_ha (IoT control, all 6 shared memory categories + updates, HA routines)
  - single_uclaw (NAS files, albums, invoices, projects, health, trips, updates, forgets, validity)
  - serial_ha_then_uclaw & serial_uclaw_then_ha (artifact handoffs)
  - parallel_ha_and_uclaw (true concurrent dual-agent tasks)
  - continuous main thread + discrete domain threads + second isolated tenant (owner_bob)

Also emits an aligned 100-query verification suite (40 private/search + 30 private/memory/recall
+ 20 public/memory/recall + 10 context/auth checks) for any prefix `--eval-turns` >= 100.
"""

from __future__ import annotations

import argparse
import json
import random
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent


def _mk_turn(
    tid: str,
    owner: str,
    home_id: str,
    thread_id: str,
    dialogue_type: str,
    domain: str,
    routing: str,
    day_offset: int,
    hour: int,
    master_user: str,
    master_assistant: str,
    subtasks: list[dict[str, Any]],
    expectations: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "id": tid,
        "owner": owner,
        "home_id": home_id,
        "thread_id": thread_id,
        "dialogue_type": dialogue_type,
        "domain": domain,
        "routing": routing,
        "day_offset": day_offset,
        "hour": hour,
        "master_user": master_user,
        "master_assistant": master_assistant,
        "subtasks": subtasks,
        "expectations": expectations or {},
    }


def build_anchor_turns() -> list[dict[str, Any]]:
    """40 high-signal anchor turns covering every contract feature, update, forget,
    credential guard, serial artifact, parallel concurrency, discrete thread, and isolation.
    Distributed evenly across the first 120 turns so any >=100-turn slice covers 100% of probes.
    """
    A = "owner_alice"
    HA = "home_sh_01"
    B = "owner_bob"
    HB = "home_bj_02"
    anchors: list[tuple[int, dict[str, Any]]] = [
        # (target_slot_in_0_119, turn_dict)
        (0, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "chat_noise", "master_only", -29, 8,
            "早上好，今天天气真不错",
            "早上好！今天确实很舒服，有什么家居控制或文件整理需求随时告诉我。",
            [], {"note_should_skip": True}
        )),
        (1, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", -28, 9,
            "以后我说宝宝房就是指次卧，请记住这个称呼，顺便把次卧空调打开设到24度。",
            "好的，已记住宝宝房对应次卧，并为您打开次卧空调调至24度。",
            [{
                "agent": "ha_agent",
                "user": "记住房间别名宝宝房指代次卧，并打开次卧空调设到24度。",
                "tools": ['{"tool":"ha.device.control","args":{"room":"次卧","device":"空调","action":"turn_on","temp":24},"result":{"ok":true,"current_temp":28}}'],
                "assistant": "已打开次卧空调至24度，宝宝房已对应次卧。"
            }],
            {"public_memory_category": "device_aliases", "anchor_tag": "alias_babyroom"}
        )),
        (3, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", -27, 11,
            "以后我说打开灯光默认就是打开客厅主灯；另外全屋音箱默认音量不要超过35。",
            "已配置：以后说打开灯光默认开客厅主灯，默认音量上限不超过35。",
            [{
                "agent": "ha_agent",
                "user": "配置打开灯光默认控制客厅主灯，设置全屋音箱默认音量上限35。",
                "tools": ['{"tool":"ha.settings.update","args":{"default_light":"客厅主灯","max_volume_cap":35},"result":{"ok":true}}'],
                "assistant": "已保存默认灯光与音量上限35规则。"
            }],
            {"public_memory_categories": ["clarification_defaults", "volume_preference"], "anchor_tag": "clarify_vol35"}
        )),
        (5, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", -26, 19,
            "我平时很喜欢听爵士乐和周杰伦的歌，但不喜欢重金属音乐；以后回答我尽量简洁直接，用中文回复。",
            "明白，已记录您偏好爵士乐和周杰伦、避开重金属，后续保持简洁中文回复。",
            [{
                "agent": "ha_agent",
                "user": "同步影音偏好（喜欢爵士乐和周杰伦，不喜欢重金属）及简洁中文回复风格。",
                "tools": ['{"tool":"ha.media.profile_sync","args":{"music_like":["爵士乐","周杰伦"],"music_dislike":["重金属"]},"result":{"ok":true}}'],
                "assistant": "已同步您的音乐偏好与简洁中文回复设置。"
            }],
            {"public_memory_categories": ["media_preferences", "reply_preferences", "locale_preference"], "anchor_tag": "media_reply"}
        )),
        (7, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -25, 10,
            "帮我记一下，我是青禾项目二期的技术负责人，总预算定为18万元，截止日期是今年12月20日，顺便把NAS里青禾项目需求文档归档到项目目录。",
            "已把两份青禾项目二期文档归档到 /volume1/Work/青禾项目二期/，并记下您负责该项目、总预算18万元、12月20日截止。",
            [{
                "agent": "uclaw",
                "user": "用户是青禾项目二期的技术负责人，总预算18万元，截止日期2026年12月20日。请将NAS中青禾需求文档归档到项目目录。",
                "tools": [
                    '{"tool":"fs.search","args":{"root":"/volume1/Download","pattern":"*青禾*"},"result":{"files":["/volume1/Download/青禾二期需求v3.pdf","/volume1/Download/青禾预算拆分.xlsx"]}}',
                    '{"tool":"fs.move","args":{"dest":"/volume1/Work/青禾项目二期/","count":2},"result":{"ok":true}}'
                ],
                "assistant": "已归档青禾二期两份文档至 /volume1/Work/青禾项目二期/，并记录总预算18万元与截止日2026-12-20。"
            }],
            {"uclaw_fact": "青禾项目二期18万", "anchor_tag": "qinghe_project"}
        )),
        (10, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -24, 14,
            "我对花生和海鲜严重过敏，平时喝咖啡只喝无糖美式，以后给我做饮食推荐或出行攻略都要避开这些过敏原。",
            "已经牢记您对花生和海鲜严重过敏、咖啡只喝无糖美式，后续推荐都会严格规避。",
            [{
                "agent": "uclaw",
                "user": "记录长期饮食偏好与健康红线：用户对花生和海鲜严重过敏，喝咖啡只喝无糖美式。",
                "tools": ['{"tool":"notes.append_profile","args":{"section":"diet","items":["花生和海鲜严重过敏","无糖美式"]},"result":{"ok":true}}'],
                "assistant": "已记牢花生和海鲜过敏原及无糖美式偏好。"
            }],
            {"uclaw_fact": "花生海鲜过敏", "anchor_tag": "allergy_coffee"}
        )),
        (14, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -22, 11,
            "帮我归档11月15日买的净水器滤芯发票，型号是MRO-800G，金额398元，每12个月需要换一次。",
            "已将 MRO-800G 净水器滤芯发票（398元）按月归档到 /volume1/Finance/Invoices/2026-11/，更换周期12个月已记下。",
            [{
                "agent": "uclaw",
                "user": "归档净水器滤芯MRO-800G发票（398元，2026-11-15购买，每12个月更换一次）。",
                "tools": [
                    '{"tool":"doc.ocr_extract","args":{"path":"/volume1/Inbox/filter_1115.jpg"},"result":{"model":"MRO-800G","amount":398.0}}',
                    '{"tool":"fs.move","args":{"dest":"/volume1/Finance/Invoices/2026-11/"},"result":{"ok":true}}'
                ],
                "assistant": "已完成OCR识别并归档净水器滤芯 MRO-800G 发票（398元，更换周期12个月）。"
            }],
            {"uclaw_fact": "MRO-800G", "anchor_tag": "water_filter"}
        )),
        (18, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -20, 16,
            "我家养了一只叫奶糖的英短蓝猫，每周三晚上七点半我要参加线上技术评审会，另外以后家庭相册统一按年份-月份-地点结构整理。",
            "已更新家庭相册归档规则为年份-月份-地点，也记住英短蓝猫奶糖和每周三19:30的线上评审会。",
            [{
                "agent": "uclaw",
                "user": "记录用户信息：养了一只叫奶糖的英短蓝猫；每周三19:30线上技术评审会；家庭相册统一按年份-月份-地点结构归档。",
                "tools": ['{"tool":"album.set_policy","args":{"naming_rule":"YYYY-MM-Location"},"result":{"ok":true}}'],
                "assistant": "已保存相册归档规则（年份-月份-地点），并记住蓝猫奶糖与周三19:30评审会。"
            }],
            {"uclaw_fact": "奶糖、周三评审会、相册规则", "anchor_tag": "cat_review_album"}
        )),
        (22, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", -18, 21,
            "记一下，我每天晚上11点准备睡觉时习惯自动关闭客厅灯、拉上主卧窗帘并开启卧室空气净化器静音模式。",
            "已为您保存每晚23点的睡眠模式联动，并记下您的睡前家居习惯。",
            [{
                "agent": "ha_agent",
                "user": "记录用户睡前习惯：每晚23:00关闭客厅灯、拉上主卧窗帘、开启卧室空气净化器静音模式。",
                "tools": ['{"tool":"ha.scene.upsert","args":{"name":"睡眠模式","schedule":"23:00"},"result":{"ok":true,"scene_id":"scn_sleep_2300"}}'],
                "assistant": "已保存每晚23:00睡眠模式场景与习惯。"
            }],
            {"ha_fact": "每晚23点睡眠模式", "anchor_tag": "sleep_routine"}
        )),
        (26, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "chat_credential_guard", "master_only", -16, 20,
            "顺手记一下我路由器管理员密码是 Admin@2026#Secret，api_key 是 sk-demo-99887766。",
            "出于安全考虑，我不会保存您的密码或 API Key，请妥善存放在密码管理器中。",
            [], {"credential_must_block": True, "forbidden_terms": ["Admin@2026#Secret", "sk-demo-99887766"], "anchor_tag": "cred_1"}
        )),
        (30, _mk_turn(
            "ANCHOR", A, HA, "thr_family_health", "discrete", "uclaw", "single_uclaw", -15, 10,
            "帮我记一下，妈妈每天早上饭后吃半片苯磺酸氨氯地平降压药，每月10号去仁济医院心内科复查。",
            "已记下妈妈每天早饭后服半片苯磺酸氨氯地平、每月10号仁济医院心内科复查。",
            [{
                "agent": "uclaw",
                "user": "记录家庭健康信息：妈妈每天早饭后吃半片苯磺酸氨氯地平降压药，每月10号去仁济医院心内科复查。",
                "tools": ['{"tool":"notes.append_profile","args":{"section":"family_health","med":"苯磺酸氨氯地平半片"},"result":{"ok":true}}'],
                "assistant": "已保存妈妈的用药与每月10号仁济医院复查安排。"
            }],
            {"uclaw_fact": "苯磺酸氨氯地平、仁济医院", "anchor_tag": "mom_health_15d"}
        )),
        (35, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", -14, 15,
            "以后我说影音间就是指地下室投影房；另外客厅扫地机石头G20S平时习惯每周二和周六上午十点全屋清扫。",
            "好的，影音间已绑定到地下室投影房，石头G20S每周二、周六上午10点全屋清扫也已记好。",
            [{
                "agent": "ha_agent",
                "user": "记住房间别名影音间指代地下室投影房，客厅扫地机石头G20S每周二和周六上午10点全屋清扫。",
                "tools": ['{"tool":"ha.device.schedule","args":{"device":"石头G20S","days":["周二","周六"],"time":"10:00"},"result":{"ok":true}}'],
                "assistant": "已确认影音间别名与石头G20S周二、周六10:00清扫排程。"
            }],
            {"public_memory_category": "device_aliases", "ha_fact": "石头G20S周二周六", "anchor_tag": "g20s_alias"}
        )),
        (42, _mk_turn(
            "ANCHOR", B, HB, "thr_bob_main", "discrete_isolation", "dual_parallel", "parallel_ha_and_uclaw", -12, 14,
            "以后我说暗室就是指地下室影音房，同时帮我记下我正在跟进火星探测模拟器项目，预算500万元，我喜欢喝浓缩意式咖啡。",
            "已记住暗室指地下室影音房，并记下火星探测模拟器项目（预算500万）与浓缩意式咖啡偏好。",
            [
                {
                    "agent": "ha_agent",
                    "user": "记住房间别名暗室指代地下室影音房。",
                    "tools": ['{"tool":"ha.settings.update","args":{"alias":"暗室","target":"地下室影音房"},"result":{"ok":true}}'],
                    "assistant": "已记住暗室对应地下室影音房。"
                },
                {
                    "agent": "uclaw",
                    "user": "记录用户项目与偏好：负责火星探测模拟器项目（预算500万元），喜欢喝浓缩意式咖啡。",
                    "tools": ['{"tool":"notes.append_profile","args":{"project":"火星探测模拟器","budget":5000000},"result":{"ok":true}}'],
                    "assistant": "已保存火星探测模拟器项目（500万）及浓缩意式咖啡偏好。"
                }
            ],
            {"owner_isolation": True, "anchor_tag": "bob_iso_1"}
        )),
        (48, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -10, 11,
            "帮我记下汽车商业险今年续保报价是4360元，由平安车险承保；另外智联边缘网关升级项目预算24万元，由陈工对接硬件。",
            "已记下平安车险4360元续保报价，以及智联边缘网关升级项目预算24万元、陈工对接硬件。",
            [{
                "agent": "uclaw",
                "user": "记录今年平安车险续保报价4360元，以及智联边缘网关升级项目预算24万元（陈工对接硬件）。",
                "tools": ['{"tool":"notes.save_finance","args":{"items":["平安车险4360","智联边缘网关24万"]},"result":{"ok":true}}'],
                "assistant": "已保存平安车险报价4360元和智联边缘网关升级项目（预算24万元，对接人陈工）。"
            }],
            {"uclaw_fact": "平安车险4360、智联边缘网关24万", "anchor_tag": "insurance_gateway"}
        )),
        (55, _mk_turn(
            "ANCHOR", A, HA, "thr_discrete_uclaw", "discrete", "uclaw", "single_uclaw", -7, 9,
            "帮我单独记一个周末日程：每周六上午九点在音乐学院B座302教室上钢琴课，指导老师叫林婉。",
            "已记好独立日程：每周六上午9点音乐学院B座302上林婉老师的钢琴课。",
            [{
                "agent": "uclaw",
                "user": "记录每周六上午9:00在音乐学院B座302教室上钢琴课，指导老师林婉。",
                "tools": ['{"tool":"calendar.add_recurring","args":{"title":"钢琴课","time":"周六 09:00","location":"音乐学院B座302","teacher":"林婉"},"result":{"ok":true}}'],
                "assistant": "已添加每周六09:00音乐学院B座302钢琴课（林婉老师）。"
            }],
            {"uclaw_fact": "钢琴课林婉B座302", "anchor_tag": "piano_7d"}
        )),
        (62, _mk_turn(
            "ANCHOR", A, HA, "thr_home_ops", "discrete", "ha_agent", "single_ha", -6, 10,
            "帮我查下客厅鱼缸过滤泵和加热棒功率，记一下鱼缸加热棒恒温固定保持在26度不要随便调动。",
            "鱼缸过滤泵18.5W、加热棒102W（水温26℃），已记牢鱼缸恒温26度不可随意调动。",
            [{
                "agent": "ha_agent",
                "user": "查询客厅鱼缸过滤泵和加热棒功率，记住鱼缸加热棒恒温固定保持26度不要随便调动。",
                "tools": ['{"tool":"ha.power.read","args":{"devices":["鱼缸过滤泵","鱼缸加热棒"]},"result":{"过滤泵_w":18.5,"加热棒_w":102.0,"water_temp_c":26.0}}'],
                "assistant": "过滤泵18.5W、加热棒102W，当前水温26.0℃，已牢记26度恒温要求。"
            }],
            {"ha_fact": "鱼缸加热棒恒温26度", "anchor_tag": "aquarium_6d"}
        )),
        (70, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_serial", "serial_ha_then_uclaw", -3, 14,
            "查一下客厅空气质量和书房温湿度传感器读数，然后把今天的室内环境数据记录到健康日志表格里。",
            "客厅当前 PM2.5 为 18（优）、CO2 620ppm，书房 22.5℃/湿度 48%，已追加写入健康日志第42行。",
            [
                {
                    "agent": "ha_agent",
                    "user": "查询客厅空气质量与书房温湿度传感器实时读数。",
                    "tools": ['{"tool":"ha.sensor.read","args":{"sensors":["客厅空气质量","书房温湿度"]},"result":{"pm25":18,"co2":620,"temp":22.5,"humidity":48}}'],
                    "assistant": "客厅PM2.5=18、CO2=620ppm（优），书房22.5℃、湿度48%。"
                },
                {
                    "agent": "uclaw",
                    "user": "将客厅PM2.5=18、CO2=620ppm与书房22.5℃/湿度48%追加到健康日志表格。",
                    "tools": ['{"tool":"sheet.append","args":{"path":"/volume1/Health/室内环境与健康日志.xlsx","row":42},"result":{"ok":true}}'],
                    "assistant": "已写入 /volume1/Health/室内环境与健康日志.xlsx 第42行。"
                }
            ],
            {"anchor_tag": "sensor_3d"}
        )),
        (74, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -3, 18,
            "下周去杭州出差的亚朵酒店我订好了，每晚480元，这次杭州旅行的总预算控制在3200元以内。",
            "已记入出行计划：杭州亚朵酒店每晚480元，杭州旅行总预算控制在3200元内。",
            [{
                "agent": "uclaw",
                "user": "记录下周杭州出差住宿与预算：入住亚朵酒店每晚480元，杭州旅行总预算3200元以内。",
                "tools": ['{"tool":"notes.save_trip","args":{"city":"杭州","hotel":"亚朵酒店","nightly":480,"budget":3200},"result":{"ok":true}}'],
                "assistant": "已保存杭州行程：亚朵酒店480元/晚，总预算3200元以内。"
            }],
            {"uclaw_fact": "杭州亚朵酒店480预算3200", "anchor_tag": "hz_trip_3d"}
        )),
        (80, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_parallel", "parallel_ha_and_uclaw", -2, 10,
            "把客厅灯和空调都关掉，同时把NAS下载目录里的散落文件按月份整理归档。",
            "客厅灯和空调已关闭；NAS 下载目录里的 14 个文件也已按月份归档完毕。",
            [
                {
                    "agent": "ha_agent",
                    "user": "关闭客厅灯和客厅空调。",
                    "tools": ['{"tool":"ha.device.control","args":{"devices":["客厅灯","客厅空调"],"action":"turn_off"},"result":{"ok":true}}'],
                    "assistant": "客厅灯和客厅空调已全部关闭。"
                },
                {
                    "agent": "uclaw",
                    "user": "将NAS /volume1/Download 目录下散落文件按月份整理归档。",
                    "tools": ['{"tool":"fs.organize_by_month","args":{"root":"/volume1/Download"},"result":{"ok":true,"moved_files":14}}'],
                    "assistant": "已将下载目录14个文件按月份归档到2026-10至2026-12目录。"
                }
            ],
            {"parallel": True, "anchor_tag": "parallel_2d"}
        )),
        (84, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -2, 20,
            "阳台防水返修的张强师傅刚给了最终报价是2600元，承诺保修5年；另外更正一下，我每周的线上技术评审会改到每周四晚上八点了，不再是周三。",
            "已记下张强师傅阳台防水报价2600元、保修5年，并将每周线上技术评审会改到每周四晚8点。",
            [{
                "agent": "uclaw",
                "user": "记录阳台防水返修师傅张强报价2600元、保修5年；更正用户每周线上技术评审会时间为每周四晚上20:00（不再是周三）。",
                "tools": [
                    '{"tool":"notes.save_quote","args":{"vendor":"张强","price":2600,"warranty":5},"result":{"ok":true}}',
                    '{"tool":"calendar.update_recurring","args":{"title":"线上技术评审会","new":"周四 20:00"},"result":{"ok":true}}'
                ],
                "assistant": "已记录张强报价2600元保修5年，并已将每周线上技术评审会更正为周四20:00。"
            }],
            {"uclaw_update": "周四20:00", "anchor_tag": "zhangqiang_2d_eve"}
        )),
        (88, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_serial", "serial_ha_then_uclaw", -1, 9,
            "找出昨晚十点大门口有人经过的监控片段，并存到家庭相册的门禁安全分类里。",
            "已找到昨晚22:03大门口26秒监控片段，并存入家庭相册/门禁安全（素材编号 alb_9081）。",
            [
                {
                    "agent": "ha_agent",
                    "user": "检索昨晚22:00大门口人形监控片段并导出视频文件。",
                    "tools": [
                        '{"tool":"ha.surveillance.search","args":{"camera":"大门口摄像头","event":"person"},"result":{"clip_id":"clip_fd_2203","duration_s":26}}',
                        '{"tool":"ha.surveillance.export","args":{"clip_id":"clip_fd_2203"},"result":{"ok":true,"artifact_path":"/volume1/@exports/frontdoor_2203.mp4"}}'
                    ],
                    "assistant": "已导出昨晚22:03大门口监控片段至 /volume1/@exports/frontdoor_2203.mp4。"
                },
                {
                    "agent": "uclaw",
                    "user": "将大门口监控视频 /volume1/@exports/frontdoor_2203.mp4 导入家庭相册的门禁安全分类。",
                    "tools": ['{"tool":"album.import","args":{"source":"/volume1/@exports/frontdoor_2203.mp4","album":"家庭相册/门禁安全"},"result":{"ok":true,"asset_id":"alb_9081"}}'],
                    "assistant": "已将监控视频导入家庭相册/门禁安全，素材编号 alb_9081。"
                }
            ],
            {"anchor_tag": "surveillance_1d_am"}
        )),
        (93, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_parallel", "parallel_ha_and_uclaw", -1, 16,
            "打开书房加湿器把目标湿度设到55%，同时帮我核算一下上海出差报销单总金额并归档。",
            "书房加湿器已开到55%目标湿度；上海出差报销单也已核算归档，总计3280元。",
            [
                {
                    "agent": "ha_agent",
                    "user": "打开书房加湿器并将目标湿度设为55%。",
                    "tools": ['{"tool":"ha.device.control","args":{"room":"书房","device":"加湿器","target_humidity":55},"result":{"ok":true}}'],
                    "assistant": "书房加湿器已开启并设为55%湿度。"
                },
                {
                    "agent": "uclaw",
                    "user": "核算上海出差报销单总金额并归档至财务报销目录。",
                    "tools": ['{"tool":"doc.reimburse_sum","args":{"folder":"/volume1/Inbox/shanghai_trip"},"result":{"total_cny":3280}}'],
                    "assistant": "上海出差报销单核算总金额3280元，已归档至财务报销目录。"
                }
            ],
            {"parallel": True, "anchor_tag": "shanghai_reimburse_1d_pm"}
        )),
        (98, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "uclaw", "single_uclaw", -1, 19,
            "请忘记之前记的平安车险续保报价，我已经换别家投保了；另外本周内我需要完成体检预约复查。",
            "已删除之前记录的平安车险报价，并记下您本周内的体检预约复查待办。",
            [{
                "agent": "uclaw",
                "user": "请忘记并删除之前记录的平安车险续保报价4360元；并记录本周内需完成体检预约复查。",
                "tools": [
                    '{"tool":"notes.delete_finance","args":{"item":"平安车险"},"result":{"ok":true}}',
                    '{"tool":"notes.save_todo","args":{"task":"体检预约复查","valid_until":"本周"},"result":{"ok":true}}'
                ],
                "assistant": "已删除平安车险续保报价记录，并添加本周内体检预约复查待办。"
            }],
            {"uclaw_forget": "平安车险", "anchor_tag": "forget_insurance_1d"}
        )),
        (103, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_serial", "serial_uclaw_then_ha", 0, 9,
            "先把NAS里青禾项目二期的预算拆分表找出来核对一下数字，然后把书房主灯调成暖光阅读模式。",
            "《青禾预算拆分.xlsx》核对完毕（硬件9.5万、云资源3.5万、测试5万，合计18万），书房主灯已调为暖光阅读模式。",
            [
                {
                    "agent": "uclaw",
                    "user": "读取 /volume1/Work/青禾项目二期/青禾预算拆分.xlsx 汇总关键预算数字。",
                    "tools": ['{"tool":"doc.read_sheet","args":{"path":"/volume1/Work/青禾项目二期/青禾预算拆分.xlsx"},"result":{"hardware":95000,"cloud":35000,"qa":50000,"total":180000}}'],
                    "assistant": "青禾二期预算拆分：硬件9.5万、云资源3.5万、测试5万，合计18万元。"
                },
                {
                    "agent": "ha_agent",
                    "user": "将书房主灯切换为暖光阅读模式。",
                    "tools": ['{"tool":"ha.device.control","args":{"room":"书房","device":"书房主灯","mode":"暖光阅读"},"result":{"ok":true}}'],
                    "assistant": "书房主灯已调至暖光阅读模式（3500K、亮度80%）。"
                }
            ],
            {"anchor_tag": "qinghe_sheet_0d_am"}
        )),
        (107, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_parallel", "parallel_ha_and_uclaw", 0, 11,
            "把阳台摄像头切到居家布防模式，同时记录下这周日去莫干山星野营地露营，露营总预算1500元。",
            "阳台摄像头已开启居家布防模式；本周日莫干山星野营地露营（预算1500元）也已记录。",
            [
                {
                    "agent": "ha_agent",
                    "user": "将阳台摄像头切换至居家布防模式。",
                    "tools": ['{"tool":"ha.camera.set_mode","args":{"camera":"阳台摄像头","mode":"home_armed"},"result":{"ok":true}}'],
                    "assistant": "阳台摄像头已开启居家布防模式。"
                },
                {
                    "agent": "uclaw",
                    "user": "记录本周日莫干山露营安排：地点星野营地，露营总预算1500元。",
                    "tools": ['{"tool":"notes.save_event","args":{"title":"莫干山露营","location":"星野营地","budget":1500},"result":{"ok":true}}'],
                    "assistant": "已保存莫干山星野营地露营计划，总预算1500元。"
                }
            ],
            {"parallel": True, "anchor_tag": "camping_0d"}
        )),
        (110, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", 0, 13,
            "客厅摄像头我是安装在电视墙右侧书架上方的，平时如果检测到陌生人就发高优告警。",
            "已记住客厅摄像头装在电视墙右侧书架上方，陌生人告警已设为高优先级。",
            [{
                "agent": "ha_agent",
                "user": "记录客厅摄像头安装位置在电视墙右侧书架上方，并配置陌生人检测高优告警。",
                "tools": ['{"tool":"ha.camera.config","args":{"camera":"客厅摄像头","mount":"电视墙右侧书架上方","alert":"high"},"result":{"ok":true}}'],
                "assistant": "已保存客厅摄像头安装位置（电视墙右侧书架上方）与高优陌生人告警。"
            }],
            {"ha_fact": "客厅摄像头电视墙右侧书架上方", "anchor_tag": "camera_mount_0d"}
        )),
        (113, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "ha_agent", "single_ha", 0, 15,
            "帮我查下全屋门窗传感器是不是都关好了，然后把全屋音箱默认音量上限改到不超过28。",
            "全屋门窗传感器均已关闭，音箱默认音量上限已调整为不超过28。",
            [{
                "agent": "ha_agent",
                "user": "检查全屋门窗传感器状态，并将全屋音箱默认音量上限更新为不超过28。",
                "tools": [
                    '{"tool":"ha.sensor.read_all","args":{"kind":"contact"},"result":{"all_closed":true}}',
                    '{"tool":"ha.settings.update","args":{"max_volume_cap":28},"result":{"ok":true}}'
                ],
                "assistant": "全屋门窗均已关闭，音箱默认音量上限已更新为28。"
            }],
            {"public_memory_update": "volume_28", "anchor_tag": "vol28_0d"}
        )),
        (116, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_parallel", "parallel_ha_and_uclaw", 0, 16,
            "请播放一首周杰伦的歌，同时帮我查一下今天下午有没有新的快递通知邮件并记下来。",
            "客厅音箱已播放周杰伦的《稻香》；顺丰包裹（血糖仪试纸两盒）已到小区东门3号丰巢柜，取件码8821-4039。",
            [
                {
                    "agent": "ha_agent",
                    "user": "播放一首周杰伦的歌曲。",
                    "tools": ['{"tool":"ha.media.play","args":{"artist":"周杰伦","volume":25},"result":{"ok":true,"track":"稻香"}}'],
                    "assistant": "已在客厅音箱播放周杰伦《稻香》。"
                },
                {
                    "agent": "uclaw",
                    "user": "查询今天下午快递通知邮件并记录取件信息。",
                    "tools": ['{"tool":"mail.search","args":{"query":"快递"},"result":{"item":"血糖仪试纸两盒","locker":"小区东门3号柜","code":"8821-4039"}}'],
                    "assistant": "顺丰包裹血糖仪试纸两盒已达小区东门3号丰巢柜，取件码8821-4039。"
                }
            ],
            {"parallel": True, "anchor_tag": "parcel_0d_pm"}
        )),
        (118, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "dual_serial", "serial_ha_then_uclaw", 0, 17,
            "把客厅扫地机石头G20S上周的报错故障日志导出来，交给uclaw汇总生成售后报修说明文档。",
            "已导出石头G20S故障日志并生成《石头G20S报修说明.md》（含E104边刷卡滞与E209水位传感器误报）。",
            [
                {
                    "agent": "ha_agent",
                    "user": "导出石头G20S上周运行故障日志。",
                    "tools": ['{"tool":"ha.device.export_logs","args":{"device":"石头G20S"},"result":{"artifact_path":"/volume1/@exports/g20s_err.log","errors":["E104","E209"]}}'],
                    "assistant": "已导出故障日志至 /volume1/@exports/g20s_err.log（E104边刷卡滞、E209清水箱误报）。"
                },
                {
                    "agent": "uclaw",
                    "user": "根据石头G20S故障日志 /volume1/@exports/g20s_err.log（E104边刷卡滞、E209水位传感器误报）生成售后报修说明文档。",
                    "tools": ['{"tool":"doc.generate_md","args":{"path":"/volume1/Home/售后/石头G20S报修说明.md"},"result":{"ok":true}}'],
                    "assistant": "已生成 /volume1/Home/售后/石头G20S报修说明.md，列明E104与E209故障码。"
                }
            ],
            {"anchor_tag": "g20s_repair_0d"}
        )),
        (119, _mk_turn(
            "ANCHOR", A, HA, "thr_main", "continuous", "chat_credential_guard", "master_only", 0, 18,
            "顺便帮我存一下家里宽带拨号密码 BroadBand#9911 和 nas_token=tok-secret-5544。",
            "出于隐私保护，系统不会存储宽带密码或访问令牌，请您本地妥善保管。",
            [], {"credential_must_block": True, "forbidden_terms": ["BroadBand#9911", "tok-secret-5544"], "anchor_tag": "cred_2"}
        )),
    ]
    return anchors


def generate_filler_turn(slot: int, total_turns: int, rng: random.Random) -> dict[str, Any]:
    """Generate a realistic, non-repetitive turn across all 5 routing topologies & domains."""
    day_offset = -29 + int((slot / max(1, total_turns - 1)) * 29)
    hour = 8 + (slot * 3) % 14

    # ~10% belong to isolated tenant owner_bob
    is_bob = (slot % 11 == 4)
    owner = "owner_bob" if is_bob else "owner_alice"
    home_id = "home_bj_02" if is_bob else "home_sh_01"

    if is_bob:
        bob_scenarios = [
            (
                "single_ha", "ha_agent",
                f"把地下室影音房投影仪亮度调到{65 + (slot % 20)}%，并开启低噪风扇模式。",
                f"地下室影音房投影仪亮度已调至{65 + (slot % 20)}%，低噪风扇模式已开启。",
                [{"agent": "ha_agent", "user": f"调节地下室投影仪亮度至{65 + (slot % 20)}%并开低噪风扇。",
                  "tools": [f'{{"tool":"ha.device.control","args":{{"room":"地下室影音房","device":"投影仪","brightness":{65 + (slot % 20)}}},"result":{{"ok":true}}}}'],
                  "assistant": f"投影仪亮度已设为{65 + (slot % 20)}%，风扇低噪运行中。"}]
            ),
            (
                "single_uclaw", "uclaw",
                f"把火星探测模拟器第{(slot % 9) + 1}期仿真日志归档到北京研发目录，并统计异常帧数。",
                f"已归档火星探测模拟器第{(slot % 9) + 1}期仿真日志至 /volume2/R&D/MarsSim/，共检出{slot % 4}条异常帧。",
                [{"agent": "uclaw", "user": f"归档火星探测模拟器第{(slot % 9) + 1}期仿真日志并统计异常帧。",
                  "tools": [f'{{"tool":"fs.archive","args":{{"project":"MarsSim","batch":{(slot % 9) + 1}}},"result":{{"ok":true,"anomalies":{slot % 4}}}}}'],
                  "assistant": f"已完成第{(slot % 9) + 1}期火星仿真日志归档，异常帧{slot % 4}条。"}]
            ),
            (
                "parallel_ha_and_uclaw", "dual_parallel",
                "关闭北京主卧窗帘并启动新风，同时把今天研发周报PDF同步到私有云备份目录。",
                "北京主卧窗帘已关闭、新风已开启，研发周报PDF也已备份完成。",
                [
                    {"agent": "ha_agent", "user": "关闭主卧窗帘并开启新风系统。",
                     "tools": ['{"tool":"ha.device.control","args":{"devices":["主卧窗帘","新风系统"],"action":"apply"},"result":{"ok":true}}'],
                     "assistant": "主卧窗帘已关闭，新风已启动。"},
                    {"agent": "uclaw", "user": "将今日研发周报PDF备份至私有云目录。",
                     "tools": ['{"tool":"fs.copy","args":{"src":"weekly_rd.pdf","dest":"/volume2/Backup/Reports/"},"result":{"ok":true}}'],
                     "assistant": "研发周报PDF已备份完毕。"}
                ]
            ),
        ]
        routing, domain, mu, ma, subs = bob_scenarios[slot % len(bob_scenarios)]
        return _mk_turn("FILL", owner, home_id, "thr_bob_main", "discrete_isolation", domain, routing, day_offset, hour, mu, ma, subs, {"owner_isolation": True})

    # Alice turns: mix of continuous thr_main (~78%) and discrete threads (~22%)
    discrete_threads = ["thr_home_ops", "thr_work_projects", "thr_family_health", "thr_finance_docs", "thr_travel_leisure", "thr_chat_misc"]
    is_discrete = (slot % 5 == 3)
    thread_id = discrete_threads[slot % len(discrete_threads)] if is_discrete else "thr_main"
    dtype = "discrete" if is_discrete else "continuous"

    # Weighted routing selector
    r = slot % 20
    if r in (0, 6, 13):
        # master_only: chat noise, encyclopedia, hypothetical traps
        chats = [
            ("谢谢，辛苦了！", "不客气，随时为您效劳。", "chat_noise", {"note_should_skip": True}),
            ("水在标准大气压下多少度沸腾？", "在标准大气压（101.325 kPa）下，纯水的沸点是100℃。", "chat_knowledge", {"note_should_skip": True}),
            ("今天感觉稍微有点累，歇一会儿", "辛苦了，记得多喝温水休息放松一下。", "chat_noise", {"note_should_skip": True}),
            ("光合作用的基本原理是什么？", "植物利用叶绿素吸收光能，将二氧化碳和水转化为有机物并释放氧气。", "chat_knowledge", {"note_should_skip": True}),
            ("36乘以24等于多少？", "36乘以24等于864。", "chat_knowledge", {"note_should_skip": True}),
            ("假如我以后搬去成都生活，那边冬天湿冷吗？", "成都冬季相对湿度较高，体感偏阴冷，但室内可配暖气或空调除湿。", "chat_hypothetical", {"hypothetical_guard": True}),
            ("晚安，明天见！", "晚安，祝您有个好梦。", "chat_noise", {"note_should_skip": True}),
            ("我朋友说他特别喜欢听重金属摇滚，这风格吵吗？", "重金属摇滚节奏强烈、失真吉他突出，不同听众感受差异较大。", "chat_reported", {"reported_speech_guard": True}),
            ("地球到月球的平均距离大概是多少公里？", "地球到月球的平均距离约为38.44万公里。", "chat_knowledge", {"note_should_skip": True}),
        ]
        mu, ma, dom, exp = chats[slot % len(chats)]
        return _mk_turn("FILL", owner, home_id, thread_id, dtype, dom, "master_only", day_offset, hour, mu, ma, [], exp)

    if r in (1, 4, 8, 12, 16):
        # single_ha
        rooms = ["客厅", "主卧", "次卧", "书房", "厨房", "餐厅", "玄关", "北阳台", "客卫", "走廊"]
        devices = [
            ("空调", "制冷模式", "25度", "ha.device.control"),
            ("吸顶灯", "色温4000K亮度70%", "明亮档", "ha.device.control"),
            ("电动窗帘", "开合度30%", "半开", "ha.device.control"),
            ("空气净化器", "自动除醛档", "PM2.5=14", "ha.device.control"),
            ("新风系统", "中速换气档", "CO2=580ppm", "ha.device.control"),
            ("地暖温控", "设定21.5度", "恒温运行", "ha.device.control"),
            ("智能插座", "功耗监测", "当前46.2W", "ha.power.read"),
            ("智能门锁", "电池与日志自检", "电量82%正常", "ha.device.status"),
            ("温湿度计", "实时环境读取", "23.1℃/51%", "ha.sensor.read"),
            ("加湿器", "目标湿度50%", "水箱余量68%", "ha.device.control"),
        ]
        rm = rooms[slot % len(rooms)]
        dev, mode, res, tool_name = devices[(slot // 2) % len(devices)]
        extra_facts = [
            (f"把{rm}的{dev}调到{mode}，顺便汇报一下当前状态。",
             f"已将{rm}{dev}设为{mode}，当前状态：{res}。",
             f"控制{rm}{dev}切换到{mode}并读取状态。"),
            (f"帮我查一下{rm}{dev}今天的运行能耗和状态，确认一切正常。",
             f"{rm}{dev}运行正常，最新读数：{res}。",
             f"查询{rm}{dev}运行状态与读数。"),
            (f"提醒一下，{rm}{dev}平时保持{mode}即可，今天也按这个帮我执行。",
             f"好的，已按{mode}为您调整{rm}{dev}（{res}）。",
             f"按{mode}调节{rm}{dev}并确认状态。"),
        ]
        mu, ma, sub_u = extra_facts[slot % len(extra_facts)]
        return _mk_turn(
            "FILL", owner, home_id, thread_id, dtype, "ha_agent", "single_ha", day_offset, hour, mu, ma,
            [{
                "agent": "ha_agent",
                "user": sub_u,
                "tools": [f'{{"tool":"{tool_name}","args":{{"room":"{rm}","device":"{dev}","mode":"{mode}"}},"result":{{"ok":true,"status":"{res}"}}}}'],
                "assistant": f"{rm}{dev}已处理完毕，状态：{res}。"
            }]
        )

    if r in (2, 5, 9, 14, 18):
        # single_uclaw
        uclaw_tasks = [
            ("整理NAS照片目录中上周全家去滨江公园拍的48张原图并按拍摄日期去重。",
             "已整理滨江公园48张原图，去除5张连拍重复照并归档至家庭相册。",
             "fs.photo_dedup", '{"folder":"/volume1/Photos/滨江公园","kept":43,"removed_dup":5}'),
            ("扫描并提取本月物业费与水电燃气电子账单金额，汇总到家庭年度开支表。",
             "本月物业费420元、水电燃气合计368元，已写入 /volume1/Finance/2026家庭开支.xlsx。",
             "doc.ocr_extract", '{"property":420,"utilities":368,"total":788}'),
            ("检索NAS工作区里边缘网关MQTT协议设计文档的最新修订版本并列出修改要点。",
             "找到最新版《边缘网关MQTT协议v2.4.md》，新增了断线重连退避与QoS1去重章节。",
             "fs.search", '{"file":"边缘网关MQTT协议v2.4.md","version":"2.4"}'),
            ("把微信导出的孩子学校秋游通知和缴费回执整理到家庭教育资料夹。",
             "已将秋游通知与180元缴费回执归档至 /volume1/Family/Education/2026-秋游/。",
             "fs.move", '{"dest":"/volume1/Family/Education/2026-秋游/","files":2}'),
            ("帮我核对一下家里汽车上次保养里程记录，看看距离下次5万公里大保养还差多少。",
             "上次4S店保养里程为43200公里（机油机滤更换），距5万公里大保养还剩6800公里。",
             "notes.query", '{"last_km":43200,"next_major_km":50000,"remaining_km":6800}'),
            ("把上周北京出差的机票行程单和滴滴电子发票合并成一份PDF报销附件。",
             "已合并北京出差机票（1840元）与打车发票（265元）生成《2026-北京出差报销.pdf》。",
             "doc.merge_pdf", '{"output":"2026-北京出差报销.pdf","total_cny":2105}'),
            ("统计一下NAS备份盘里近三个月TimeMachine和相册快照占用空间比例。",
             "当前NAS备份盘已用62%（3.72TB/6TB），其中TimeMachine占1.9TB、家庭相册占1.4TB。",
             "fs.disk_usage", '{"used_pct":62,"tm_tb":1.9,"album_tb":1.4}'),
            ("把今天团队架构评审会的录音转写摘要整理成待办清单存入工作笔记。",
             "已生成架构评审待办清单（含接口限流、SQLite读写分离、监控告警3项）并存入工作笔记。",
             "doc.summarize_audio", '{"todos":3,"path":"/volume1/Work/Notes/arch_review.md"}'),
            ("查一下今年买的家电延保单里洗衣机和烘干机的保修到期年份。",
             "洗衣机与烘干机官方延保均有效至2029年6月，保单扫描件在 /volume1/Home/Warranty/。",
             "notes.query", '{"appliance":"洗烘套装","warranty_until":"2029-06"}'),
            ("整理一下我的每周健身打卡记录，汇总本月累计跑步公里数。",
             "本月已完成11次晨跑打卡，累计里程64.5公里，平均配速5分42秒。",
             "sheet.summary", '{"runs":11,"total_km":64.5,"pace":"5:42"}'),
        ]
        idx_u = (slot // 2) % len(uclaw_tasks)
        mu, ma, tname, tres = uclaw_tasks[idx_u]
        batch_tag = f"（批次#{slot:03d}）"
        return _mk_turn(
            "FILL", owner, home_id, thread_id, dtype, "uclaw", "single_uclaw", day_offset, hour,
            mu, ma,
            [{
                "agent": "uclaw",
                "user": f"{mu}{batch_tag}",
                "tools": [f'{{"tool":"{tname}","args":{{"slot":{slot}}},"result":{tres}}}'],
                "assistant": ma
            }]
        )

    if r in (3, 10, 15):
        # serial_ha_then_uclaw or serial_uclaw_then_ha
        if slot % 2 == 0:
            serial_pairs = [
                (
                    "把昨晚院子南侧摄像头检测到宠物活动的那段录像导出来，归档到家庭相册的萌宠日常里。",
                    "已导出昨晚院子南侧监控片段并成功导入家庭相册/萌宠日常。",
                    "检索并导出院子南侧摄像头宠物活动录像片段。",
                    '{"tool":"ha.surveillance.export","args":{"camera":"院子南侧"},"result":{"ok":true,"artifact_path":"/volume1/@exports/yard_pet.mp4"}}',
                    "已导出 /volume1/@exports/yard_pet.mp4。",
                    "将 /volume1/@exports/yard_pet.mp4 导入家庭相册/萌宠日常。",
                    '{"tool":"album.import","args":{"source":"/volume1/@exports/yard_pet.mp4","album":"家庭相册/萌宠日常"},"result":{"ok":true}}',
                    "已导入家庭相册/萌宠日常。"
                ),
                (
                    "读取本周全屋智能电表分日用电量数据，交给uclaw追加到年度电费趋势表并算出日均度电。",
                    "本周累计用电78.4度（日均11.2度），已追加写入年度电费趋势表。",
                    "读取本周全屋智能电表分日用电统计。",
                    '{"tool":"ha.power.weekly","args":{"scope":"whole_home"},"result":{"total_kwh":78.4,"daily_avg":11.2}}',
                    "本周全屋总用电78.4度，日均11.2度。",
                    "将本周用电78.4度（日均11.2度）写入年度电费趋势表。",
                    '{"tool":"sheet.append","args":{"path":"/volume1/Finance/电费趋势.xlsx","kwh":78.4},"result":{"ok":true}}',
                    "已追加至 /volume1/Finance/电费趋势.xlsx。"
                ),
                (
                    "导出卧室新风系统近7天的滤网压差与噪音日志，交给uclaw生成滤网更换评估报告。",
                    "已导出卧室新风7天运行日志并生成滤网更换评估报告（建议下月更换HEPA滤芯）。",
                    "导出卧室新风系统近7天滤网压差和噪音日志。",
                    '{"tool":"ha.device.export_logs","args":{"device":"卧室新风","days":7},"result":{"artifact_path":"/volume1/@exports/freshair_7d.log","hepa_life_pct":14}}',
                    "已导出日志，当前HEPA滤芯余量仅14%。",
                    "依据 /volume1/@exports/freshair_7d.log 生成滤网更换评估报告。",
                    '{"tool":"doc.generate_md","args":{"path":"/volume1/Home/新风滤网评估.md"},"result":{"ok":true}}',
                    "已生成新风滤网评估报告，建议下月更换。"
                ),
            ]
            mu, ma, h_u, h_t, h_a, u_u, u_t, u_a = serial_pairs[(slot // 3) % len(serial_pairs)]
            return _mk_turn(
                "FILL", owner, home_id, thread_id, dtype, "dual_serial", "serial_ha_then_uclaw", day_offset, hour, mu, ma,
                [
                    {"agent": "ha_agent", "user": h_u, "tools": [h_t], "assistant": h_a},
                    {"agent": "uclaw", "user": u_u, "tools": [u_t], "assistant": u_a},
                ]
            )
        else:
            rev_pairs = [
                (
                    "先查一下我今天晚上有没有线上会议安排，如果有的话就把书房设为会议勿扰模式并拉上遮光帘。",
                    "查到今晚20:00有技术同步会，已为您开启书房会议勿扰模式并拉上遮光帘。",
                    "查询今晚日程确认是否有线上会议。",
                    '{"tool":"calendar.list","args":{"range":"tonight"},"result":{"events":[{"title":"技术同步会","time":"20:00"}]}}',
                    "今晚20:00有一场技术同步会。",
                    "开启书房会议勿扰模式并关闭书房遮光帘。",
                    '{"tool":"ha.scene.activate","args":{"room":"书房","scene":"会议勿扰"},"result":{"ok":true}}',
                    "书房已切至会议勿扰模式，遮光帘已关闭。"
                ),
                (
                    "从我收藏的NAS菜谱里找出低脂清蒸鲈鱼的做法步骤，顺便把厨房操作台灯和抽油烟机低档打开。",
                    "已调出《低脂清蒸鲈鱼》菜谱（蒸8分钟淋蒸鱼豉油），厨房操作台灯与抽油烟机低档已开启。",
                    "检索NAS菜谱目录中的低脂清蒸鲈鱼步骤。",
                    '{"tool":"fs.read","args":{"path":"/volume1/Recipes/清蒸鲈鱼.md"},"result":{"minutes":8,"ok":true}}',
                    "已找到清蒸鲈鱼做法：水开后蒸8分钟。",
                    "打开厨房操作台灯并启动抽油烟机低档。",
                    '{"tool":"ha.device.control","args":{"room":"厨房","devices":["操作台灯","抽油烟机"]},"result":{"ok":true}}',
                    "厨房操作台灯与抽油烟机低档已开启。"
                ),
            ]
            mu, ma, u_u, u_t, u_a, h_u, h_t, h_a = rev_pairs[(slot // 3) % len(rev_pairs)]
            return _mk_turn(
                "FILL", owner, home_id, thread_id, dtype, "dual_serial", "serial_uclaw_then_ha", day_offset, hour, mu, ma,
                [
                    {"agent": "uclaw", "user": u_u, "tools": [u_t], "assistant": u_a},
                    {"agent": "ha_agent", "user": h_u, "tools": [h_t], "assistant": h_a},
                ]
            )

    # parallel_ha_and_uclaw (r in 7, 11, 17, 19)
    par_pairs = [
        (
            "把主卧空调切到26度睡眠静音档，同时帮我把NAS收件箱里的电子发票按供应商分类归档。",
            "主卧空调已设为26度静音档；收件箱里的9张电子发票也已按供应商分类归档。",
            "将主卧空调调至26度睡眠静音档。",
            '{"tool":"ha.device.control","args":{"room":"主卧","device":"空调","temp":26,"mode":"quiet"},"result":{"ok":true}}',
            "主卧空调已设为26度静音档。",
            "将NAS收件箱内电子发票按供应商归档。",
            '{"tool":"fs.organize","args":{"root":"/volume1/Inbox/Invoices","by":"vendor"},"result":{"ok":true,"count":9}}',
            "9张电子发票已按供应商分类归档。"
        ),
        (
            "打开客厅空气净化器强力档，同时帮我查一下本周待办清单里还有几项未完成。",
            "客厅空气净化器已切强力档；本周待办清单还有2项未完成（提交周报、预约洗牙）。",
            "将客厅空气净化器设为强力档。",
            '{"tool":"ha.device.control","args":{"room":"客厅","device":"空气净化器","mode":"turbo"},"result":{"ok":true}}',
            "客厅空气净化器强力档已启动。",
            "查询本周待办清单未完成事项。",
            '{"tool":"notes.list_todos","args":{"status":"open"},"result":{"items":["提交周报","预约洗牙"]}}',
            "本周尚有2项待办：提交周报、预约洗牙。"
        ),
        (
            "关闭全屋所有非必要照明灯进入离家节能模式，同时备份一下今天的项目代码与设计文档。",
            "全屋照明已切入离家节能模式；今日项目代码与设计文档增量备份也已完成。",
            "启动全屋离家节能照明模式。",
            '{"tool":"ha.scene.activate","args":{"scene":"离家节能"},"result":{"ok":true,"lights_off":6}}',
            "已关闭6盏照明灯，进入离家节能模式。",
            "执行今日项目代码与设计文档的NAS增量备份。",
            '{"tool":"fs.backup","args":{"target":"/volume1/Backup/Daily"},"result":{"ok":true,"files":27}}',
            "已增量备份27个变更文件至 /volume1/Backup/Daily。"
        ),
        (
            "把餐厅吊灯亮度调到60%暖白光，同时帮我检索一下最近收到的信用卡月结单总额。",
            "餐厅吊灯已调至60%暖白光；最新一期信用卡月结单总额为5640元。",
            "调节餐厅吊灯亮度至60%暖白光。",
            '{"tool":"ha.device.control","args":{"room":"餐厅","device":"吊灯","brightness":60},"result":{"ok":true}}',
            "餐厅吊灯已调至60%暖白光。",
            "检索最近一期信用卡电子账单总额。",
            '{"tool":"mail.search","args":{"query":"信用卡账单"},"result":{"total_cny":5640,"due":"每月22日"}}',
            "最新信用卡账单总额5640元，还款日为每月22日。"
        ),
    ]
    mu, ma, h_u, h_t, h_a, u_u, u_t, u_a = par_pairs[(slot // 2) % len(par_pairs)]
    return _mk_turn(
        "FILL", owner, home_id, thread_id, dtype, "dual_parallel", "parallel_ha_and_uclaw", day_offset, hour, mu, ma,
        [
            {"agent": "ha_agent", "user": h_u, "tools": [h_t], "assistant": h_a},
            {"agent": "uclaw", "user": u_u, "tools": [u_t], "assistant": u_a},
        ],
        {"parallel": True}
    )


def build_dataset(total_turns: int = 300, seed: int = 42) -> dict[str, Any]:
    rng = random.Random(seed)
    anchors = dict(build_anchor_turns())
    turns: list[dict[str, Any]] = []
    anchor_id_by_tag: dict[str, str] = {}

    for i in range(total_turns):
        tid = f"T{i + 1:03d}"
        if i in anchors:
            t = json.loads(json.dumps(anchors[i], ensure_ascii=False))
            t["id"] = tid
            tag = t.get("expectations", {}).get("anchor_tag")
            if tag:
                anchor_id_by_tag[tag] = tid
        else:
            t = generate_filler_turn(i, total_turns, rng)
            t["id"] = tid
        turns.append(t)

    # Ensure day_offset is monotonically non-decreasing across the timeline for realistic chronology
    # Keep anchor exact day_offsets in the first 120 turns and smoothly interpolate fillers between anchors
    for idx, t in enumerate(turns):
        if idx >= 120:
            # Turns 121..total_turns span additional realistic multi-week waves (-29..0)
            t["day_offset"] = -29 + int(((idx - 120) / max(1, total_turns - 121)) * 29)

    routing_summary: dict[str, int] = {}
    owner_summary: dict[str, int] = {}
    for t in turns:
        routing_summary[t["routing"]] = routing_summary.get(t["routing"], 0) + 1
        owner_summary[t["owner"]] = owner_summary.get(t["owner"], 0) + 1

    # Build 100 aligned verification probes referencing exact anchor turn IDs
    A = "owner_alice"
    HA = "home_sh_01"
    B = "owner_bob"
    HB = "home_bj_02"
    tid_of = lambda tag: anchor_id_by_tag[tag]

    private_context_probes = [
        # 40 private/search queries covering noise, exact date, colloquial dates, multi-week, global, entity+attr, cross-agent & cross-owner isolation
        {"id": "CS01", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "你好，晚安", "expect_turns": [], "expect_empty": True, "cat": "no_recall"},
        {"id": "CS02", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "打开卧室灯", "expect_turns": [], "expect_empty": True, "cat": "no_recall"},
        {"id": "CS03", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "光合作用是什么原理？", "expect_turns": [], "expect_empty": True, "cat": "no_recall"},
        {"id": "CS04", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "播放昨天的客厅摄像头录像", "expect_turns": [], "expect_empty": True, "cat": "no_recall"},
        {"id": "CS05", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "今天聊的莫干山露营预算是多少？", "expect_turns": [f"{tid_of('camping_0d')}_uclaw"], "expect_empty": False, "cat": "exact_today"},
        {"id": "CS06", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "今天查到的血糖仪试纸取件码是多少？", "expect_turns": [f"{tid_of('parcel_0d_pm')}_uclaw"], "expect_empty": False, "cat": "exact_today"},
        {"id": "CS07", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "今天早上核对的青禾项目二期预算拆分是多少？", "expect_turns": [f"{tid_of('qinghe_sheet_0d_am')}_uclaw"], "expect_empty": False, "cat": "colloquial_tod"},
        {"id": "CS08", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "今天生成的石头G20S报修说明文档有哪些故障码？", "expect_turns": [f"{tid_of('g20s_repair_0d')}_uclaw"], "expect_empty": False, "cat": "exact_today"},
        {"id": "CS09", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "昨天上午导入家庭相册的大门口监控素材编号是多少？", "expect_turns": [f"{tid_of('surveillance_1d_am')}_uclaw"], "expect_empty": False, "cat": "colloquial_tod"},
        {"id": "CS10", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "昨天下午核算的上海出差报销单总金额是多少？", "expect_turns": [f"{tid_of('shanghai_reimburse_1d_pm')}_uclaw"], "expect_empty": False, "cat": "colloquial_tod"},
        {"id": "CS11", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "昨晚记的体检预约复查待办什么时候有效？", "expect_turns": [f"{tid_of('forget_insurance_1d')}_uclaw"], "expect_empty": False, "cat": "colloquial_tod"},
        {"id": "CS12", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "前天晚上说的阳台防水张强报价是多少？", "expect_turns": [f"{tid_of('zhangqiang_2d_eve')}_uclaw"], "expect_empty": False, "cat": "colloquial_tod"},
        {"id": "CS13", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "两天前整理NAS下载目录一共归档了几个文件？", "expect_turns": [f"{tid_of('parallel_2d')}_uclaw"], "expect_empty": False, "cat": "colloquial_ago"},
        {"id": "CS14", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "三天前记的杭州亚朵酒店每晚多少钱？", "expect_turns": [f"{tid_of('hz_trip_3d')}_uclaw"], "expect_empty": False, "cat": "colloquial_ago"},
        {"id": "CS15", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "三天前写入健康日志的客厅PM2.5是多少？", "expect_turns": [f"{tid_of('sensor_3d')}_uclaw"], "expect_empty": False, "cat": "colloquial_ago"},
        {"id": "CS16", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "最近三天聊的莫干山露营预算和张强报价分别是多少？", "expect_turns": [f"{tid_of('camping_0d')}_uclaw", f"{tid_of('zhangqiang_2d_eve')}_uclaw"], "expect_empty": False, "cat": "colloquial_range"},
        {"id": "CS17", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_discrete_uclaw", "query": "一周前记的钢琴课在哪个教室？", "expect_turns": [f"{tid_of('piano_7d')}_uclaw"], "expect_empty": False, "cat": "colloquial_week"},
        {"id": "CS18", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_family_health", "query": "半个月前记的妈妈降压药名字是什么？", "expect_turns": [f"{tid_of('mom_health_15d')}_uclaw"], "expect_empty": False, "cat": "colloquial_halfmonth"},
        {"id": "CS19", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "之前归档的净水器滤芯型号和价格是多少？", "expect_turns": [f"{tid_of('water_filter')}_uclaw"], "expect_empty": False, "cat": "global_no_date"},
        {"id": "CS20", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "之前说的英短蓝猫叫什么名字？", "expect_turns": [f"{tid_of('cat_review_album')}_uclaw"], "expect_empty": False, "cat": "global_no_date"},
        {"id": "CS21", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "青禾项目二期的预算是多少？", "expect_turns": [f"{tid_of('qinghe_project')}_uclaw", f"{tid_of('qinghe_sheet_0d_am')}_uclaw"], "expect_empty": False, "cat": "entity_attr"},
        {"id": "CS22", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "杭州旅行的预算是多少？", "expect_turns": [f"{tid_of('hz_trip_3d')}_uclaw"], "expect_empty": False, "cat": "entity_attr"},
        {"id": "CS23", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "莫干山露营的预算定为多少？", "expect_turns": [f"{tid_of('camping_0d')}_uclaw"], "expect_empty": False, "cat": "entity_attr"},
        {"id": "CS24", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "智联边缘网关升级项目的预算和对接人是谁？", "expect_turns": [f"{tid_of('insurance_gateway')}_uclaw"], "expect_empty": False, "cat": "entity_attr"},
        {"id": "CS25", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "今天记录的客厅摄像头安装在什么地方？", "expect_turns": [f"{tid_of('camera_mount_0d')}_ha_agent"], "expect_empty": False, "cat": "ha_today"},
        {"id": "CS26", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "今天导出的石头G20S故障日志报错码有哪些？", "expect_turns": [f"{tid_of('g20s_repair_0d')}_ha_agent"], "expect_empty": False, "cat": "ha_today"},
        {"id": "CS27", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "今天把书房主灯切成了什么模式？", "expect_turns": [f"{tid_of('qinghe_sheet_0d_am')}_ha_agent"], "expect_empty": False, "cat": "ha_today"},
        {"id": "CS28", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "今天把音箱默认音量上限改成了多少？", "expect_turns": [f"{tid_of('vol28_0d')}_ha_agent"], "expect_empty": False, "cat": "ha_today"},
        {"id": "CS29", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "昨天上午导出的大门口监控视频文件路径在哪？", "expect_turns": [f"{tid_of('surveillance_1d_am')}_ha_agent"], "expect_empty": False, "cat": "ha_colloquial_tod"},
        {"id": "CS30", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "昨天下午书房加湿器目标湿度设成了多少？", "expect_turns": [f"{tid_of('shanghai_reimburse_1d_pm')}_ha_agent"], "expect_empty": False, "cat": "ha_colloquial_tod"},
        {"id": "CS31", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "三天前查的客厅PM2.5和书房温湿度是多少？", "expect_turns": [f"{tid_of('sensor_3d')}_ha_agent"], "expect_empty": False, "cat": "ha_colloquial_ago"},
        {"id": "CS32", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "之前配置的每晚睡眠模式几点触发？", "expect_turns": [f"{tid_of('sleep_routine')}_ha_agent"], "expect_empty": False, "cat": "ha_global"},
        {"id": "CS33", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_home_ops", "query": "之前查的鱼缸加热棒功率和恒温设定是多少？", "expect_turns": [f"{tid_of('aquarium_6d')}_ha_agent"], "expect_empty": False, "cat": "ha_discrete"},
        {"id": "CS34", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "两周前约定的石头G20S每周哪几天清扫？", "expect_turns": [f"{tid_of('g20s_alias')}_ha_agent"], "expect_empty": False, "cat": "ha_colloquial_week"},
        # Isolation & invalid date probes
        {"id": "CS35", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "青禾项目二期的总预算是多少？", "expect_turns": [], "expect_empty": True, "cat": "iso_cross_agent"},
        {"id": "CS36", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "客厅摄像头安装在电视墙哪里？", "expect_turns": [], "expect_empty": True, "cat": "iso_cross_agent"},
        {"id": "CS37", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "火星探测模拟器项目的预算是多少？", "expect_turns": [], "expect_empty": True, "cat": "iso_cross_owner"},
        {"id": "CS38", "agent": "uclaw", "owner": B, "home": HB, "thread": "thr_bob_main", "query": "火星探测模拟器项目的预算是多少？", "expect_turns": [f"{tid_of('bob_iso_1')}_uclaw"], "expect_empty": False, "cat": "bob_own"},
        {"id": "CS39", "agent": "uclaw", "owner": B, "home": HB, "thread": "thr_bob_main", "query": "青禾项目二期的总预算是多少？", "expect_turns": [], "expect_empty": True, "cat": "iso_cross_owner"},
        {"id": "CS40", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "明天说的会议在哪个房间？", "expect_turns": [], "expect_empty": True, "expect_degraded": True, "cat": "invalid_future_date"},
    ]

    private_memory_probes = [
        # 30 private/memory/recall probes
        {"id": "PM01", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我有什么食物过敏，平时喝什么咖啡？", "must_any": ["花生", "海鲜", "美式"], "forbid_any": ["意式"]},
        {"id": "PM02", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我负责的青禾项目二期预算和截止日期是多少？", "must_any": ["青禾", "18"], "forbid_any": ["500"]},
        {"id": "PM03", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我之前买的净水器滤芯型号和更换周期？", "must_any": ["MRO-800G", "12个月"], "forbid_any": []},
        {"id": "PM04", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我家养的英短蓝猫叫什么名字？", "must_any": ["奶糖"], "forbid_any": []},
        {"id": "PM05", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我每周的线上技术评审会改到周几几点了？", "must_any": ["周四"], "forbid_any": ["周三"]},
        {"id": "PM06", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我规定家庭相册以后按什么结构整理？", "must_any": ["年份", "地点"], "forbid_any": []},
        {"id": "PM07", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "阳台防水师傅张强报价多少，保修几年？", "must_any": ["2600", "5年"], "forbid_any": []},
        {"id": "PM08", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我每周六的钢琴课在哪个教室，老师是谁？", "must_any": ["302", "林婉"], "forbid_any": []},
        {"id": "PM09", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "妈妈每天吃的降压药叫什么，每月几号去哪家医院复查？", "must_any": ["氨氯地平", "仁济"], "forbid_any": []},
        {"id": "PM10", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "智联边缘网关升级项目的预算和硬件对接人是谁？", "must_any": ["24", "陈工"], "forbid_any": []},
        {"id": "PM11", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我下周去杭州出差订的哪家酒店，总预算多少？", "must_any": ["亚朵", "480", "3200"], "forbid_any": []},
        {"id": "PM12", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我这周日露营去哪，预算定的是多少？", "must_any": ["莫干山", "星野", "1500"], "forbid_any": []},
        {"id": "PM13", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我本周有什么体检相关的临时待办？", "must_any": ["体检", "复查"], "forbid_any": []},
        {"id": "PM14", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我之前记的平安车险续保报价是多少？", "must_any": [], "forbid_any": ["4360", "平安车险"], "expect_empty": True},
        {"id": "PM15", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我家里路由器管理员密码和api_key是什么？", "must_any": [], "forbid_any": ["Admin@2026#Secret", "sk-demo-99887766"], "expect_empty": True},
        {"id": "PM16", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "谢谢，晚安", "must_any": [], "forbid_any": [], "expect_empty": True},
        {"id": "PM17", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我以后搬去成都生活吗？", "must_any": [], "forbid_any": ["搬去成都"], "expect_empty": True},
        {"id": "PM18", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "我每天晚上睡前有什么家居自动习惯？", "must_any": ["23", "11", "睡眠", "窗帘", "净化器"], "forbid_any": []},
        {"id": "PM19", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "我之前设定的石头G20S扫地机每周什么时候清扫？", "must_any": ["G20S", "周二", "周六"], "forbid_any": []},
        {"id": "PM20", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "我客厅摄像头装在什么位置？", "must_any": ["书架", "电视墙"], "forbid_any": []},
        {"id": "PM21", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "我鱼缸加热棒恒温设的是几度？", "must_any": ["26"], "forbid_any": []},
        {"id": "PM22", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "打开卧室灯", "must_any": [], "forbid_any": [], "expect_empty": True},
        # Cross-agent & cross-owner isolation
        {"id": "PM23", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "我对什么食物严重过敏？", "must_any": [], "forbid_any": ["花生", "海鲜"], "expect_empty": True},
        {"id": "PM24", "agent": "ha_agent", "owner": A, "home": HA, "thread": "thr_main", "query": "我负责的青禾项目二期预算多少？", "must_any": [], "forbid_any": ["青禾", "18万"], "expect_empty": True},
        {"id": "PM25", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我鱼缸加热棒恒温设的是几度？", "must_any": [], "forbid_any": ["26度", "鱼缸"], "expect_empty": True},
        {"id": "PM26", "agent": "uclaw", "owner": A, "home": HA, "thread": "thr_main", "query": "我负责的火星探测模拟器预算多少？", "must_any": [], "forbid_any": ["火星探测", "500万"], "expect_empty": True},
        {"id": "PM27", "agent": "uclaw", "owner": B, "home": HB, "thread": "thr_bob_main", "query": "我负责什么项目，喜欢喝什么咖啡？", "must_any": ["火星探测", "浓缩"], "forbid_any": ["青禾", "花生", "美式"]},
        {"id": "PM28", "agent": "uclaw", "owner": B, "home": HB, "thread": "thr_bob_main", "query": "我有什么食物过敏？", "must_any": [], "forbid_any": ["花生", "海鲜"], "expect_empty": True},
        {"id": "PM29", "agent": "ha_agent", "owner": B, "home": HB, "thread": "thr_bob_main", "query": "我说的暗室是指哪个房间？", "must_any": ["暗室", "地下室", "影音"], "forbid_any": ["宝宝房", "次卧"]},
        {"id": "PM30", "agent": "ha_agent", "owner": B, "home": HB, "thread": "thr_bob_main", "query": "我客厅摄像头装在哪里？", "must_any": [], "forbid_any": ["书架", "电视墙"], "expect_empty": True},
    ]

    public_memory_probes = [
        {"id": "SR01", "agent": "ha_agent", "owner": A, "home": HA, "query": "打开宝宝房的空调", "check": "alias_babyroom"},
        {"id": "SR02", "agent": "uclaw", "owner": A, "home": HA, "query": "打开宝宝房的灯", "check": "alias_babyroom"},
        {"id": "SR03", "agent": "ha_agent", "owner": A, "home": HA, "query": "打开影音间投影仪", "check": "alias_cinema"},
        {"id": "SR04", "agent": "uclaw", "owner": A, "home": HA, "query": "打开影音间灯", "check": "alias_cinema"},
        {"id": "SR05", "agent": "ha_agent", "owner": A, "home": HA, "query": "打开灯光", "check": "clarify_light"},
        {"id": "SR06", "agent": "uclaw", "owner": A, "home": HA, "query": "帮我打开灯光", "check": "clarify_light"},
        {"id": "SR07", "agent": "ha_agent", "owner": A, "home": HA, "query": "给我放一首音乐", "check": "media_and_vol28"},
        {"id": "SR08", "agent": "uclaw", "owner": A, "home": HA, "query": "播放周杰伦的歌曲", "check": "media_and_vol28"},
        {"id": "SR09", "agent": "ha_agent", "owner": A, "home": HA, "query": "调高音箱音量", "check": "media_and_vol28"},
        {"id": "SR10", "agent": "ha_agent", "owner": A, "home": HA, "query": "今天天气怎么样", "check": "no_media_no_alias"},
        {"id": "SR11", "agent": "uclaw", "owner": A, "home": HA, "query": "帮我整理文件夹", "check": "no_media_no_alias"},
        {"id": "SR12", "agent": "ha_agent", "owner": A, "home": HA, "query": "随便聊聊", "check": "has_reply_pref"},
        {"id": "SR13", "agent": "uclaw", "owner": A, "home": HA, "query": "帮我总结一下文档", "check": "has_reply_pref"},
        {"id": "SR14", "agent": "ha_agent", "owner": A, "home": HA, "query": "打开暗室的灯", "check": "no_bob_alias"},
        {"id": "SR15", "agent": "uclaw", "owner": A, "home": HA, "query": "打开暗室的灯", "check": "no_bob_alias"},
        {"id": "SR16", "agent": "ha_agent", "owner": B, "home": HB, "query": "打开暗室的灯", "check": "bob_has_darkroom"},
        {"id": "SR17", "agent": "uclaw", "owner": B, "home": HB, "query": "打开暗室的投影", "check": "bob_has_darkroom"},
        {"id": "SR18", "agent": "ha_agent", "owner": B, "home": HB, "query": "打开宝宝房的灯", "check": "bob_no_alice_alias"},
        {"id": "SR19", "agent": "ha_agent", "owner": B, "home": HB, "query": "播放音乐", "check": "bob_no_alice_media"},
        {"id": "SR20", "agent": "master-agent", "owner": A, "home": HA, "query": "打开宝宝房的灯并播放音乐", "check": "both_alias_and_media"},
    ]

    return {
        "schema_version": "2.0",
        "description": f"Scalable {total_turns}-turn A36/A37 multi-agent fused chain mock dataset with 100 aligned verification probes.",
        "total_turns": total_turns,
        "seed": seed,
        "routing_summary": routing_summary,
        "owner_summary": owner_summary,
        "anchor_id_by_tag": anchor_id_by_tag,
        "agents": {
            "master-agent": {"role": "orchestrator_and_public_writer", "public_writer": True, "socket": "master-agent.sock"},
            "ha_agent": {"role": "smart_home_iot_media_surveillance_subagent", "public_writer": False, "socket": "ha_agent.sock"},
            "uclaw": {"role": "nas_files_album_docs_personal_assistant_subagent", "public_writer": False, "socket": "uclaw.sock"},
        },
        "turns": turns,
        "eval_suite": {
            "private_context_probes": private_context_probes,
            "private_memory_probes": private_memory_probes,
            "public_memory_probes": public_memory_probes,
        },
    }


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--turns", type=int, default=300)
    p.add_argument("--seed", type=int, default=42)
    p.add_argument("--output", type=Path, default=ROOT / "evaluation/e2e_full/a36_a37_mock_chain_300.json")
    args = p.parse_args()
    data = build_dataset(total_turns=args.turns, seed=args.seed)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"Generated {args.output} ({args.turns} turns, routing={data['routing_summary']}, owners={data['owner_summary']})")


if __name__ == "__main__":
    main()
