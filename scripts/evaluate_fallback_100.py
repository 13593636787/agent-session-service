#!/usr/bin/env python3
"""100-round live release-daemon benchmark for the fallback module:
- Private context search fallback (fts5_bm25_fallback):
  * timeout_ms <= 0 (model_bypassed) & slow-model timeout (deadline_exceeded)
  * date_term extraction with containment deduplication (e.g. 上上周>上周, 上月5号>上月)
  * raw query date stripping preserving non-date numerals (e.g. 三亚, 二期)
  * tokenization + SQLite FTS5 + bm25() ranking + max_turns / max_bytes caps + isolation
- Private memory recall fallback (bm25_decay_fallback):
  * timeout_ms <= 0 (model_bypassed) & slow-model timeout (deadline_exceeded)
  * invalid timeout_ms defaulting to 3s
  * lexical / trigger / validity boundary (0 expired leaks) / negative / skip_recall
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import signal
import socket
import socketserver
import sqlite3
import subprocess
import tempfile
import threading
import time
from datetime import datetime, timedelta
from pathlib import Path
from zoneinfo import ZoneInfo

from evaluate_live import http

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/release/ug-agent-sessiond"
TZ = ZoneInfo("Asia/Shanghai")


def owner_hash(openid: str) -> str:
    return "usr:" + hashlib.sha256(openid.encode()).hexdigest()


def headers(openid: str, home: str) -> dict[str, str]:
    return {
        "x-subject-kind": "user",
        "x-speaker-verification": "verified",
        "x-openid": openid,
        "x-home-id": home,
    }


class SlowModelServer:
    """Local UDS HTTP server that sleeps before returning an empty JSON reply."""

    def __init__(self, sock_path: Path, delay_s: float = 3.6):
        self.sock_path = sock_path
        self.delay_s = delay_s
        self.calls = 0
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._server: socketserver.UnixStreamServer | None = None
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        if self.sock_path.exists():
            self.sock_path.unlink()
        parent = self

        class Handler(socketserver.StreamRequestHandler):
            def handle(self) -> None:
                # Read HTTP request headers & body
                content_len = 0
                while True:
                    line = self.rfile.readline(65536)
                    if not line or line in (b"\r\n", b"\n"):
                        break
                    low = line.decode("latin1").lower()
                    if low.startswith("content-length:"):
                        try:
                            content_len = int(low.split(":", 1)[1].strip())
                        except ValueError:
                            content_len = 0
                if content_len > 0:
                    self.rfile.read(min(content_len, 1024 * 1024))
                with parent._lock:
                    parent.calls += 1
                # Sleep in small chunks so shutdown/client abort is fast
                deadline = time.monotonic() + parent.delay_s
                while not parent._stop.is_set() and time.monotonic() < deadline:
                    time.sleep(0.02)
                payload = json.dumps(
                    {
                        "choices": [
                            {"message": {"role": "assistant", "content": "{}"}}
                        ]
                    }
                ).encode()
                try:
                    self.wfile.write(
                        b"HTTP/1.1 200 OK\r\n"
                        b"Content-Type: application/json\r\n"
                        + f"Content-Length: {len(payload)}\r\nConnection: close\r\n\r\n".encode()
                        + payload
                    )
                    self.wfile.flush()
                except OSError:
                    pass

        class ThreadedUnixServer(
            socketserver.ThreadingMixIn, socketserver.UnixStreamServer
        ):
            daemon_threads = True

        self._server = ThreadedUnixServer(str(self.sock_path), Handler)
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def reset_calls(self) -> int:
        with self._lock:
            n = self.calls
            self.calls = 0
            return n

    def get_calls(self) -> int:
        with self._lock:
            return self.calls

    def stop(self) -> None:
        self._stop.set()
        if self._server:
            self._server.shutdown()
            self._server.server_close()
        if self.sock_path.exists():
            try:
                self.sock_path.unlink()
            except OSError:
                pass


def pct(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = max(0, min(len(s) - 1, math.ceil(len(s) * p) - 1))
    return round(s[idx], 2)


def main() -> None:
    if not BIN.exists():
        raise SystemExit(f"release binary missing: {BIN}")

    tmp = Path(tempfile.mkdtemp(prefix="fallback100_"))
    os.chmod(tmp, 0o700)
    db_path = tmp / "session.sqlite3"
    model_sock = tmp / "slow_model.sock"
    master_sock = tmp / "master.sock"
    uclaw_sock = tmp / "uclaw.sock"
    ha_sock = tmp / "ha_agent.sock"
    cfg_path = tmp / "service.toml"
    uid = os.getuid()

    cfg_path.write_text(
        f"""
database_path = "{db_path}"
development_mode = true
max_connections = 64
request_timeout_ms = 30000

[[agents]]
agent_id = "master-agent"
socket_path = "{master_sock}"
allowed_uids = [{uid}]
public_writer = true

[[agents]]
agent_id = "uclaw"
socket_path = "{uclaw_sock}"
allowed_uids = [{uid}]
public_writer = false

[[agents]]
agent_id = "ha_agent"
socket_path = "{ha_sock}"
allowed_uids = [{uid}]
public_writer = false

[model]
socket_path = "{model_sock}"
endpoint = "/v1/chat/completions"
model = "mock-slow"
app_id = "fallback-bench"
openid_env = "SESSION_MODEL_OPENID"
max_response_bytes = 131072
json_repair_retries = 0
background_concurrency = 1

[recall]
timeout_ms = 3000
timezone = "Asia/Shanghai"
bm25_candidates = 20
score_candidates = 10

[maintenance]
deadline_ms = 120000
poll_ms = 5000
workers = 1
dream_enabled = false
""".strip()
        + "\n",
        encoding="utf-8",
    )

    model_server = SlowModelServer(model_sock, delay_s=3.6)
    model_server.start()
    env = {**os.environ, "SESSION_MODEL_OPENID": "bench-openid", "RUST_LOG": "warn"}
    proc = subprocess.Popen(
        [str(BIN), "--config", str(cfg_path)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )

    try:
        # Wait for sockets ready
        for _ in range(100):
            if uclaw_sock.exists() and ha_sock.exists() and master_sock.exists():
                try:
                    st, _, _ = http(uclaw_sock, "/healthz")
                    if st == 200:
                        break
                except OSError:
                    pass
            time.sleep(0.05)
        else:
            out, err = proc.communicate(timeout=2)
            raise RuntimeError(f"daemon failed to start: stdout={out.decode()} stderr={err.decode()}")

        now_dt = datetime.now(TZ)
        today = now_dt.date()
        # Anchor specific dates matching grammar
        def day_ms(d, hour=10):
            dt = datetime(d.year, d.month, d.day, hour, 30, 0, tzinfo=TZ)
            return int(dt.timestamp() * 1000)

        monday_this_week = today - timedelta(days=today.weekday())
        last_week_wed = monday_this_week - timedelta(days=5)  # last week Wed
        last_week_fri = monday_this_week - timedelta(days=3)  # last week Fri
        two_weeks_ago_wed = monday_this_week - timedelta(days=12)  # 上上周 Wed
        first_this_month = today.replace(day=1)
        last_month_end = first_this_month - timedelta(days=1)
        last_month_5 = last_month_end.replace(day=5)
        last_month_15 = last_month_end.replace(day=15)

        alice_h = headers("alice-fallback", "home-sh")
        bob_h = headers("bob-fallback", "home-bj")
        thr = "thr_fallback"

        # Seed 16 realistic user -> [tool] -> assistant turns (without ordinal/final_message)
        turns_spec = [
            ("t_today_am", uclaw_sock, alice_h, day_ms(today, 9),
             "今天早上核对青禾项目二期预算拆分：硬件9.5万、云资源3.5万、测试5万，合计18万。",
             "nas.read_doc(path=/Work/青禾二期预算.xlsx) => 180000",
             "已核对青禾项目二期预算合计18万元。"),
            ("t_today_pm", uclaw_sock, alice_h, day_ms(today, 14),
             "今天查到顺丰包裹血糖仪试纸两盒已到东门3号丰巢柜，取件码8821-4039。",
             "express.query(sf_id=SF9910) => 8821-4039",
             "已记录血糖仪试纸取件码8821-4039。"),
            ("t_today_coffee", uclaw_sock, alice_h, day_ms(today, 16),
             "今天买了浅烘耶加雪菲手冲咖啡豆，冲泡水温建议92度。",
             "notes.append(topic=coffee) => ok",
             "已记录耶加雪菲手冲咖啡豆建议92度冲泡。"),
            ("t_yest_am", uclaw_sock, alice_h, day_ms(today - timedelta(days=1), 9),
             "昨天上午妈妈测血压150/95偏高，医生建议低盐饮食。",
             "health.log(bp=150/95) => saved",
             "已记录昨天上午血压150/95偏高。"),
            ("t_yest_pm", uclaw_sock, alice_h, day_ms(today - timedelta(days=1), 15),
             "昨天下午核算上海出差报销单总金额3280元已归档。",
             "finance.archive(amount=3280) => ok",
             "上海出差报销单3280元已归档。"),
            ("t_2d_eve", uclaw_sock, alice_h, day_ms(today - timedelta(days=2), 20),
             "前天晚上联系阳台防水返修师傅张强，报价2600元保修5年。",
             "contacts.save(name=张强, quote=2600) => ok",
             "已保存张强阳台防水报价2600元保修5年。"),
            ("t_3d_sanya", uclaw_sock, alice_h, day_ms(today - timedelta(days=3), 11),
             "三天前规划三亚旅游度假行程，酒店和机票总预算8500元。",
             "trip.plan(city=三亚, budget=8500) => ok",
             "已保存三亚旅游预算8500元。"),
            ("t_3d_en_de", uclaw_sock, alice_h, day_ms(today - timedelta(days=3), 16),
             "Three days ago we set the hotel budget to 480 RMB and reviewed the MQTT Budget report.",
             "doc.sync(topic=hotel_budget) => ok",
             "Hotel budget 480 RMB and MQTT Budget report recorded."),
            ("t_last_week", uclaw_sock, alice_h, day_ms(last_week_wed, 10),
             "上周整理了家庭书房电子保修卡目录，全部放在灰色文件盒。",
             "nas.index(dir=保修卡) => 12 files",
             "已记录保修卡存放在书房灰色文件盒。"),
            ("t_last_fri", uclaw_sock, alice_h, day_ms(last_week_fri, 14),
             "上周五预约了仁济医院心内科体检复查，要求空腹8小时。",
             "calendar.add(hospital=仁济医院) => ok",
             "已保存仁济医院心内科体检复查预约。"),
            ("t_2w_album", uclaw_sock, alice_h, day_ms(two_weeks_ago_wed, 11),
             "上上周确定家庭相册统一按年份-月份-地点结构归档，编号alb_9081。",
             "album.rule(pattern=YYYY-MM-Location) => ok",
             "家庭相册归档规则已确认。"),
            ("t_15d_med", uclaw_sock, alice_h, day_ms(today - timedelta(days=15), 9),
             "半个月前记录妈妈每天早饭后吃半片苯磺酸氨氯地平降压药。",
             "health.med(drug=苯磺酸氨氯地平) => ok",
             "已记录降压药苯磺酸氨氯地平服用方案。"),
            ("t_lm5_invoice", uclaw_sock, alice_h, day_ms(last_month_5, 10),
             "上月5号约定了电子发票按供应商分类归档规则，共归档9张发票。",
             "invoice.sort(count=9) => ok",
             "已保存电子发票按供应商归档规则。"),
            ("t_lm15_filter", uclaw_sock, alice_h, day_ms(last_month_15, 14),
             "净水器反渗透滤芯型号为MRO-800G，售价398元，每12个月更换一次。",
             "item.record(model=MRO-800G, price=398) => ok",
             "已记录净水器滤芯MRO-800G与更换周期。"),
            ("t_lm_end_ins", uclaw_sock, alice_h, day_ms(last_month_end, 16),
             "上个月底确认商业车险续保人保小刘报价3420元，含300万三者险。",
             "insurance.quote(price=3420) => ok",
             "已保存人保车险报价3420元。"),
            ("t_ha_cam", ha_sock, alice_h, day_ms(today, 11),
             "客厅摄像头安装在电视墙右侧书架上方，配置陌生人高优告警。",
             "ha.camera.config(pos=电视墙右侧书架上方) => ok",
             "客厅摄像头位置与陌生人告警已配置。"),
            ("t_bob_mars", uclaw_sock, bob_h, day_ms(today, 12),
             "火星探测模拟器项目预算500万元，由Bob负责推进。",
             "project.init(name=火星探测模拟器, budget=500万) => ok",
             "已记录火星探测模拟器项目预算500万元。"),
        ]

        turn_seqs: dict[str, list[int]] = {}
        for tid, sock, hdr, ts_ms, u_txt, t_txt, a_txt in turns_spec:
            seqs = []
            for idx, (role, content) in enumerate(
                [("user", u_txt), ("tool", t_txt), ("assistant", a_txt)]
            ):
                st, body, _ = http(
                    sock,
                    "/v1/messages",
                    {
                        "thread_id": thr,
                        "message": {
                            "message_id": f"{tid}-{idx}",
                            "turn_id": tid,
                            "role": role,
                            "content": content,
                            "lang": "zh-Hans",
                        },
                    },
                    hdr,
                )
                assert st == 200, f"append failed {tid}: {st} {body}"
                seqs.append(body["message_seq"])
            turn_seqs[tid] = seqs

        # Update created_at_ms in SQLite & cancel background jobs so daemon stays idle
        conn = sqlite3.connect(str(db_path))
        conn.execute("PRAGMA busy_timeout=5000")
        for tid, _, _, ts_ms, _, _, _ in turns_spec:
            seqs = turn_seqs[tid]
            for offset, seq in enumerate(seqs):
                conn.execute(
                    "UPDATE private_messages SET created_at_ms=? WHERE seq=?",
                    (ts_ms + offset * 1000, seq),
                )
            conn.execute(
                "UPDATE turns SET created_at_ms=?, completed_at_ms=? WHERE turn_id=?",
                (ts_ms, ts_ms + 2000, tid),
            )
        conn.execute("UPDATE jobs SET state='canceled' WHERE state IN ('pending','running')")

        # Seed 25 private memories for alice/uclaw (including expired & today-valid)
        alice_oid = owner_hash("alice-fallback")
        conn.execute(
            "INSERT OR REPLACE INTO owner_state(owner_id,home_id,generation,shared_barrier) VALUES(?,?,0,0)",
            (alice_oid, "home-sh"),
        )
        conn.execute(
            "INSERT OR REPLACE INTO private_state(owner_id,home_id,agent_id,revision,changes,barrier,dream_cursor) VALUES(?,?,?,?,0,0,0)",
            (alice_oid, "home-sh", "uclaw", 1),
        )
        today_str = today.strftime("%Y/%m/%d")
        yest_str = (today - timedelta(days=1)).strftime("%Y/%m/%d")
        next_week_str = (today + timedelta(days=7)).strftime("%Y/%m/%d")
        now_ms_val = int(time.time() * 1000)
        private_mems = [
            ("m_allergy", "用户对花生和海鲜严重过敏，饮食需严格规避。", ["食物过敏", "忌口", "点餐"], ""),
            ("m_coffee", "用户只喝无糖美式和浅烘耶加雪菲手冲咖啡豆，水温92度。", ["咖啡", "手冲", "饮品偏好"], ""),
            ("m_qinghe", "用户是青禾项目二期技术负责人，预算18万元，截止12月20日。", ["项目预算", "工作项目", "青禾"], ""),
            ("m_cat", "用户养了一只叫奶糖的英短蓝猫。", ["宠物", "猫咪", "奶糖"], ""),
            ("m_piano", "用户每周六上午9点在音乐学院B座302教室上钢琴课，老师林婉。", ["钢琴课", "课程", "周末安排"], ""),
            ("m_mom_med", "用户妈妈每天早饭后吃半片苯磺酸氨氯地平降压药，每月10号去仁济医院复查。", ["降压药", "妈妈健康", "复查"], ""),
            ("m_filter", "厨房净水器滤芯型号MRO-800G，价格398元，每12个月更换。", ["净水器", "滤芯", "家电耗材"], ""),
            ("m_zhang", "阳台防水返修师傅张强报价2600元，保修5年。", ["装修", "防水", "维修报价"], ""),
            ("m_album", "家庭相册统一按年份-月份-地点结构归档。", ["相册", "照片整理", "归档规范"], ""),
            ("m_sanya", "三亚旅游度假行程酒店机票总预算8500元。", ["三亚", "旅游预算", "出行计划"], next_week_str),
            ("m_today_pass", "今天临时园区通行证有效期截止今天，入口在东门。", ["通行证", "临时凭证", "东门"], today_str),
            ("m_today_check", "今天下午仁济医院体检复查需空腹8小时。", ["体检", "医院复查", "今日日程"], today_str),
            ("m_expired_hotel", "已过期：上月临时出差酒店地址在虹桥路88号。", ["临时酒店", "出差住宿"], yest_str),
            ("m_expired_pickup", "已过期：昨日临时快递取件码1122-3344。", ["临时取件", "快递码"], yest_str),
            ("m_expired_coupon", "已过期：上周餐饮满减优惠券编号CP998。", ["优惠券", "餐饮折扣"], yest_str),
        ]
        # Add 10 distractors
        for i in range(10):
            private_mems.append(
                (f"m_dist_{i:02d}", f"用户归档了第{i+1}号备用储藏室五金收纳盒清单。", [f"五金清单{i+1}"], "")
            )
        for idx, (mid, text, triggers, validity) in enumerate(private_mems):
            created = now_ms_val - (10 - idx % 5) * 86_400_000
            conn.execute(
                "INSERT OR REPLACE INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (
                    alice_oid, "home-sh", "uclaw", mid, text, "memory",
                    created, "2026/11/20", validity, created, created,
                    thr, "seed-turn", 1, text,
                    json.dumps(triggers, ensure_ascii=False),
                    json.dumps({"access_count": 1, "recall_count": 0, "last_recalled_at_ms": None}),
                ),
            )
        conn.commit()
        conn.close()

        # Reset mock model call counter before starting the 100-round benchmark
        model_server.reset_calls()

        results: list[dict] = []

        # ------------------------------------------------------------------
        # Part 1: 60 Private Context Search Fallback Cases (Groups A, B, C, D)
        # ------------------------------------------------------------------
        # Each tuple: (id, group, sock, hdr, query, timeout_ms, max_turns, max_bytes, check_dict)
        ctx_cases = [
            # Group A: 20 cases - Date containment dedup + FTS5/BM25 (model_bypassed via 0 / negative)
            ("FA01", "ctx_date_dedup", uclaw_sock, alice_h, "上上周和上周的家庭相册归档规则是什么？", 0, 10, 4096,
             {"expect_turn": "t_2w_album", "expect_date": ["上上周"], "forbid_date": ["上周"], "expect_reason": "model_bypassed"}),
            ("FA02", "ctx_date_dedup", uclaw_sock, alice_h, "上周和上上周说的家庭相册编号是多少？", -1, 10, 4096,
             {"expect_turn": "t_2w_album", "expect_date": ["上上周"], "forbid_date": ["上周"], "expect_reason": "model_bypassed"}),
            ("FA03", "ctx_date_dedup", uclaw_sock, alice_h, "上月和上月5号的电子发票归档规则是什么？", 0, 10, 4096,
             {"expect_turn": "t_lm5_invoice", "expect_date": ["上月5号"], "forbid_date": ["上月"], "expect_reason": "model_bypassed"}),
            ("FA04", "ctx_date_dedup", uclaw_sock, alice_h, "上月5号和上月一共归档了几张电子发票？", -5, 10, 4096,
             {"expect_turn": "t_lm5_invoice", "expect_date": ["上月5号"], "forbid_date": ["上月"], "expect_reason": "model_bypassed"}),
            ("FA05", "ctx_date_dedup", uclaw_sock, alice_h, "昨天上午和昨天妈妈测的血压是多少？", 0, 10, 4096,
             {"expect_turn": "t_yest_am", "expect_date": ["昨天上午"], "forbid_date": ["昨天"], "expect_reason": "model_bypassed"}),
            ("FA06", "ctx_date_dedup", uclaw_sock, alice_h, "昨天和昨天下午核算的上海出差报销单多少钱？", -10, 10, 4096,
             {"expect_turn": "t_yest_pm", "expect_date": ["昨天下午"], "forbid_date": ["昨天"], "expect_reason": "model_bypassed"}),
            ("FA07", "ctx_date_dedup", uclaw_sock, alice_h, "前天晚上和前天联系的阳台防水师傅张强报价多少？", 0, 10, 4096,
             {"expect_turn": "t_2d_eve", "expect_date": ["前天晚上"], "forbid_date": ["前天"], "expect_reason": "model_bypassed"}),
            ("FA08", "ctx_date_dedup", uclaw_sock, alice_h, "前天和前天晚上张强防水保修几年？", -2, 10, 4096,
             {"expect_turn": "t_2d_eve", "expect_date": ["前天晚上"], "forbid_date": ["前天"], "expect_reason": "model_bypassed"}),
            ("FA09", "ctx_date_dedup", uclaw_sock, alice_h, "上个月底和上个月确认的人保车险报价是多少？", 0, 10, 4096,
             {"expect_turn": "t_lm_end_ins", "expect_date": ["上个月底"], "forbid_date": ["上个月"], "expect_reason": "model_bypassed"}),
            ("FA10", "ctx_date_dedup", uclaw_sock, alice_h, "上个月和上个月底车险含多少三者险？", -100, 10, 4096,
             {"expect_turn": "t_lm_end_ins", "expect_date": ["上个月底"], "forbid_date": ["上个月"], "expect_reason": "model_bypassed"}),
            ("FA11", "ctx_date_dedup", uclaw_sock, alice_h, "今天早上和今天核对的青禾项目二期预算拆分是多少？", 0, 10, 4096,
             {"expect_turn": "t_today_am", "expect_date": ["今天早上"], "forbid_date": ["今天"], "expect_reason": "model_bypassed"}),
            ("FA12", "ctx_date_dedup", uclaw_sock, alice_h, "今天和今天早上青禾项目硬件预算多少？", -3, 10, 4096,
             {"expect_turn": "t_today_am", "expect_date": ["今天早上"], "forbid_date": ["今天"], "expect_reason": "model_bypassed"}),
            ("FA13", "ctx_date_dedup", uclaw_sock, alice_h, "上周五和上周预约的仁济医院体检复查要求什么？", 0, 10, 4096,
             {"expect_turn": "t_last_fri", "expect_date": ["上周五"], "forbid_date": ["上周"], "expect_reason": "model_bypassed"}),
            ("FA14", "ctx_date_dedup", uclaw_sock, alice_h, "上周和上周五心内科复查需要空腹几小时？", -8, 10, 4096,
             {"expect_turn": "t_last_fri", "expect_date": ["上周五"], "forbid_date": ["上周"], "expect_reason": "model_bypassed"}),
            ("FA15", "ctx_date_dedup", uclaw_sock, alice_h, "上上周和上周关于相册按年份月份地点归档的记录", 0, 10, 4096,
             {"expect_turn": "t_2w_album", "expect_date": ["上上周"], "forbid_date": ["上周"], "expect_reason": "model_bypassed"}),
            ("FA16", "ctx_date_dedup", uclaw_sock, alice_h, "上月5号和上月关于供应商发票分类归档的记录", 0, 10, 4096,
             {"expect_turn": "t_lm5_invoice", "expect_date": ["上月5号"], "forbid_date": ["上月"], "expect_reason": "model_bypassed"}),
            ("FA17", "ctx_date_dedup", uclaw_sock, alice_h, "昨天上午和昨天关于妈妈低盐饮食血压的记录", -1, 10, 4096,
             {"expect_turn": "t_yest_am", "expect_date": ["昨天上午"], "forbid_date": ["昨天"], "expect_reason": "model_bypassed"}),
            ("FA18", "ctx_date_dedup", uclaw_sock, alice_h, "前天晚上和前天阳台防水返修的记录", 0, 10, 4096,
             {"expect_turn": "t_2d_eve", "expect_date": ["前天晚上"], "forbid_date": ["前天"], "expect_reason": "model_bypassed"}),
            ("FA19", "ctx_date_dedup", uclaw_sock, alice_h, "上个月底和上个月小刘商业车险续保记录", -20, 10, 4096,
             {"expect_turn": "t_lm_end_ins", "expect_date": ["上个月底"], "forbid_date": ["上个月"], "expect_reason": "model_bypassed"}),
            ("FA20", "ctx_date_dedup", uclaw_sock, alice_h, "今天早上和今天青禾项目二期云资源预算多少？", 0, 10, 4096,
             {"expect_turn": "t_today_am", "expect_date": ["今天早上"], "forbid_date": ["今天"], "expect_reason": "model_bypassed"}),

            # Group B: 20 cases - Colloquial/Exact/Multilingual dates + numeral preservation
            ("FB01", "ctx_date_fts", uclaw_sock, alice_h, "三天前规划去三亚旅游度假的总预算是多少？", 0, 10, 4096,
             {"expect_turn": "t_3d_sanya", "expect_date": ["三天前"], "expect_reason": "model_bypassed"}),
            ("FB02", "ctx_date_fts", uclaw_sock, alice_h, "今天查到的血糖仪试纸丰巢柜取件码是多少？", 0, 10, 4096,
             {"expect_turn": "t_today_pm", "expect_date": ["今天"], "expect_reason": "model_bypassed"}),
            ("FB03", "ctx_date_fts", uclaw_sock, alice_h, "今天买的浅烘耶加雪菲咖啡豆建议水温几度？", 0, 10, 4096,
             {"expect_turn": "t_today_coffee", "expect_date": ["今天"], "expect_reason": "model_bypassed"}),
            ("FB04", "ctx_date_fts", uclaw_sock, alice_h, "昨天妈妈测血压数值偏高是多少？", 0, 10, 4096,
             {"expect_turn": "t_yest_am", "expect_date": ["昨天"], "expect_reason": "model_bypassed"}),
            ("FB05", "ctx_date_fts", uclaw_sock, alice_h, "昨儿核算的上海出差报销单总金额多少？", 0, 10, 4096,
             {"expect_turn": "t_yest_pm", "expect_date": ["昨儿"], "expect_reason": "model_bypassed"}),
            ("FB06", "ctx_date_fts", uclaw_sock, alice_h, "昨晚血压偏高和上海报销单记录", 0, 10, 4096,
             {"expect_turn": "t_yest_pm", "expect_date": ["昨晚"], "expect_reason": "model_bypassed"}),
            ("FB07", "ctx_date_fts", uclaw_sock, alice_h, "两天前张强阳台防水报价多少钱？", 0, 10, 4096,
             {"expect_turn": "t_2d_eve", "expect_date": ["两天前"], "expect_reason": "model_bypassed"}),
            ("FB08", "ctx_date_fts", uclaw_sock, alice_h, "前晚说的阳台防水保修几年？", 0, 10, 4096,
             {"expect_turn": "t_2d_eve", "expect_date": ["前晚"], "expect_reason": "model_bypassed"}),
            ("FB09", "ctx_date_fts", uclaw_sock, alice_h, "大前天规划的三亚酒店机票预算多少？", 0, 10, 4096,
             {"expect_turn": "t_3d_sanya", "expect_date": ["大前天"], "expect_reason": "model_bypassed"}),
            ("FB10", "ctx_date_fts", uclaw_sock, alice_h, "上周整理书房电子保修卡放在什么盒子里？", 0, 10, 4096,
             {"expect_turn": "t_last_week", "expect_date": ["上周"], "expect_reason": "model_bypassed"}),
            ("FB11", "ctx_date_fts", uclaw_sock, alice_h, "上礼拜五仁济医院心内科复查预约细节", 0, 10, 4096,
             {"expect_turn": "t_last_fri", "expect_date": ["上礼拜五"], "expect_reason": "model_bypassed"}),
            ("FB12", "ctx_date_fts", uclaw_sock, alice_h, "上上周家庭相册编号alb_9081归档结构", 0, 10, 4096,
             {"expect_turn": "t_2w_album", "expect_date": ["上上周"], "expect_reason": "model_bypassed"}),
            ("FB13", "ctx_date_fts", uclaw_sock, alice_h, "半个月前妈妈吃的苯磺酸氨氯地平降压药", 0, 10, 4096,
             {"expect_turn": "t_15d_med", "expect_date": ["半个月前"], "expect_reason": "model_bypassed"}),
            ("FB14", "ctx_date_fts", uclaw_sock, alice_h, "最近三天聊的青禾项目和张强防水报价", 0, 10, 4096,
             {"expect_turn": "t_today_am", "expect_date": ["最近三天"], "expect_reason": "model_bypassed"}),
            ("FB15", "ctx_date_fts", uclaw_sock, alice_h, "昨天和前天的上海报销单与张强报价", 0, 10, 4096,
             {"expect_turn": "t_yest_pm", "expect_date": ["昨天", "前天"], "expect_reason": "model_bypassed"}),
            ("FB16", "ctx_date_fts", uclaw_sock, alice_h, f"{last_month_15.month}月15日记录的净水器滤芯MRO-800G价格", 0, 10, 4096,
             {"expect_turn": "t_lm15_filter", "expect_reason": "model_bypassed"}),
            ("FB17", "ctx_date_fts", uclaw_sock, alice_h, "What hotel budget did we set 3 days ago?", 0, 10, 4096,
             {"expect_turn": "t_3d_en_de", "expect_date": ["3 days ago"], "expect_reason": "model_bypassed"}),
            ("FB18", "ctx_date_fts", uclaw_sock, alice_h, "Was haben wir vor 3 Tagen über das MQTT Budget besprochen?", 0, 10, 4096,
             {"expect_turn": "t_3d_en_de", "expect_date": ["vor 3 Tagen"], "expect_reason": "model_bypassed"}),
            ("FB19", "ctx_date_fts", ha_sock, alice_h, "今天配置的客厅摄像头安装在电视墙哪里？", 0, 10, 4096,
             {"expect_turn": "t_ha_cam", "expect_date": ["今天"], "expect_reason": "model_bypassed"}),
            ("FB20", "ctx_date_fts", uclaw_sock, bob_h, "今天记录的火星探测模拟器项目预算多少？", 0, 10, 4096,
             {"expect_turn": "t_bob_mars", "expect_date": ["今天"], "expect_reason": "model_bypassed"}),

            # Group C: 10 cases - Global undated FTS5/BM25 & Date-only fallback
            ("FC01", "ctx_global_dateonly", uclaw_sock, alice_h, "青禾项目二期预算拆分合计多少？", 0, 10, 4096,
             {"expect_turn": "t_today_am", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC02", "ctx_global_dateonly", uclaw_sock, alice_h, "血糖仪试纸丰巢柜取件码", 0, 10, 4096,
             {"expect_turn": "t_today_pm", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC03", "ctx_global_dateonly", uclaw_sock, alice_h, "耶加雪菲手冲咖啡豆冲泡水温", 0, 10, 4096,
             {"expect_turn": "t_today_coffee", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC04", "ctx_global_dateonly", uclaw_sock, alice_h, "净水器反渗透滤芯MRO-800G更换周期", 0, 10, 4096,
             {"expect_turn": "t_lm15_filter", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC05", "ctx_global_dateonly", uclaw_sock, alice_h, "苯磺酸氨氯地平降压药怎么吃？", 0, 10, 4096,
             {"expect_turn": "t_15d_med", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC06", "ctx_global_dateonly", uclaw_sock, alice_h, "商业车险续保人保小刘报价", 0, 10, 4096,
             {"expect_turn": "t_lm_end_ins", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC07", "ctx_global_dateonly", uclaw_sock, alice_h, "书房电子保修卡灰色文件盒", 0, 10, 4096,
             {"expect_turn": "t_last_week", "expect_date": [], "expect_reason": "model_bypassed"}),
            ("FC08", "ctx_global_dateonly", uclaw_sock, alice_h, "今天我们聊了什么？", 0, 10, 4096,
             {"expect_turn": "t_today_am", "expect_date": ["今天"], "expect_reason": "model_bypassed"}),
            ("FC09", "ctx_global_dateonly", uclaw_sock, alice_h, "昨天聊了哪些内容？", 0, 10, 4096,
             {"expect_turn": "t_yest_am", "expect_date": ["昨天"], "expect_reason": "model_bypassed"}),
            ("FC10", "ctx_global_dateonly", uclaw_sock, alice_h, "上月5号说了什么？", 0, 10, 4096,
             {"expect_turn": "t_lm5_invoice", "expect_date": ["上月5号"], "expect_reason": "model_bypassed"}),

            # Group D: 10 cases - Real slow-model deadline_exceeded + max_turns/max_bytes + isolation + noise skip
            ("FD01", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "上上周和上周的家庭相册归档规则是什么？", 60, 10, 4096,
             {"expect_turn": "t_2w_album", "expect_date": ["上上周"], "expect_reason": "deadline_exceeded"}),
            ("FD02", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "三天前去三亚旅游的总预算是多少？", 60, 10, 4096,
             {"expect_turn": "t_3d_sanya", "expect_date": ["三天前"], "expect_reason": "deadline_exceeded"}),
            ("FD03", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "青禾项目二期预算拆分是多少？", 60, 10, 4096,
             {"expect_turn": "t_today_am", "expect_reason": "deadline_exceeded"}),
            ("FD04", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "今天我们聊了什么？", 0, 1, 4096,
             {"expect_max_turns_cap": 1, "expect_limit_reason": "max_turns", "expect_reason": "model_bypassed"}),
            ("FD05", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "今天我们聊了什么？", 0, 10, 180,
             {"expect_max_turns_cap": 1, "expect_limit_reason": "max_bytes", "expect_reason": "model_bypassed"}),
            ("FD06", "ctx_timeout_budget_iso", ha_sock, alice_h, "青禾项目二期总预算是多少？", 0, 10, 4096,
             {"expect_empty": True, "expect_reason": "model_bypassed"}),
            ("FD07", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "客厅摄像头安装在电视墙哪里？", 0, 10, 4096,
             {"expect_empty": True, "expect_reason": "model_bypassed"}),
            ("FD08", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "火星探测模拟器项目预算多少？", 0, 10, 4096,
             {"forbid_turns": ["t_bob_mars"], "expect_reason": "model_bypassed"}),
            ("FD09", "ctx_timeout_budget_iso", uclaw_sock, bob_h, "青禾项目二期预算多少？", 0, 10, 4096,
             {"forbid_turns": ["t_today_am"], "expect_reason": "model_bypassed"}),
            ("FD10", "ctx_timeout_budget_iso", uclaw_sock, alice_h, "你好，晚安", 0, 10, 4096,
             {"expect_skip": True}),
        ]

        for cid, grp, sock, hdr, q, t_ms, m_turns, m_bytes, chk in ctx_cases:
            calls_before = model_server.get_calls()
            st, body, lat = http(
                sock,
                "/v1/context/private/search",
                {
                    "thread_id": thr,
                    "query": q,
                    "max_turns": m_turns,
                    "max_bytes": m_bytes,
                    "timeout_ms": t_ms,
                },
                hdr,
            )
            calls_delta = model_server.get_calls() - calls_before
            ok = st == 200
            fails = []
            if st != 200:
                fails.append(f"http_{st}")
            elif chk.get("expect_skip"):
                if body.get("retrieval_required") is not False or calls_delta != 0:
                    ok = False
                    fails.append("skip_failed")
            else:
                if body.get("degraded") is not True:
                    ok = False
                    fails.append("not_degraded")
                if body.get("retrieval_method") != "fts5_bm25_fallback":
                    ok = False
                    fails.append(f"method={body.get('retrieval_method')}")
                exp_reason = chk.get("expect_reason")
                if exp_reason and body.get("reason") != exp_reason:
                    ok = False
                    fails.append(f"reason={body.get('reason')}!={exp_reason}")
                if exp_reason == "model_bypassed" and calls_delta != 0:
                    ok = False
                    fails.append(f"model_called={calls_delta}")
                if exp_reason == "deadline_exceeded" and calls_delta < 1:
                    ok = False
                    fails.append("model_not_called")
                plan_dates = body.get("plan", {}).get("date_term", [])
                if "expect_date" in chk:
                    for d in chk["expect_date"]:
                        if d not in plan_dates:
                            ok = False
                            fails.append(f"missing_date:{d}")
                    if chk["expect_date"] == [] and plan_dates:
                        ok = False
                        fails.append(f"unexpected_date:{plan_dates}")
                for d in chk.get("forbid_date", []):
                    if d in plan_dates:
                        ok = False
                        fails.append(f"forbid_date:{d}")
                hit_turns = [t["turn_id"] for t in body.get("turns", [])]
                if "expect_turn" in chk and chk["expect_turn"] not in hit_turns:
                    ok = False
                    fails.append(f"miss_turn:{chk['expect_turn']} got={hit_turns}")
                if chk.get("expect_empty") and hit_turns:
                    ok = False
                    fails.append(f"expected_empty got={hit_turns}")
                for ft in chk.get("forbid_turns", []):
                    if ft in hit_turns:
                        ok = False
                        fails.append(f"cross_scope_leak:{ft}")
                if "expect_max_turns_cap" in chk:
                    if body.get("turn_count", 0) > chk["expect_max_turns_cap"]:
                        ok = False
                        fails.append(f"cap_exceeded:{body.get('turn_count')}")
                if "expect_limit_reason" in chk:
                    if body.get("limit_reason") != chk["expect_limit_reason"] or not body.get("truncated"):
                        ok = False
                        fails.append(f"limit_reason={body.get('limit_reason')}")
                # Whole turn contract check: every returned turn has user+tool+assistant = 3 msgs
                for t in body.get("turns", []):
                    roles = [m["role"] for m in t.get("messages", [])]
                    if roles != ["user", "tool", "assistant"]:
                        ok = False
                        fails.append(f"bad_roles:{roles}")

            results.append(
                {
                    "id": cid,
                    "group": grp,
                    "api": "private/search",
                    "timeout_ms": t_ms,
                    "ok": ok,
                    "latency_ms": lat,
                    "method": body.get("retrieval_method", "skipped"),
                    "reason": body.get("reason"),
                    "model_calls": calls_delta,
                    "fails": fails,
                }
            )

        # ------------------------------------------------------------------
        # Part 2: 40 Private Memory Recall Fallback Cases (Groups E, F)
        # ------------------------------------------------------------------
        mem_cases = [
            # Group E: 20 cases - timeout_ms <= 0 direct bypass (model_bypassed)
            ("FE01", "mem_bypass", uclaw_sock, alice_h, "我对什么食物严重过敏？", 0, {"expect_id": "m_allergy", "expect_reason": "model_bypassed"}),
            ("FE02", "mem_bypass", uclaw_sock, alice_h, "我平时喜欢喝什么咖啡豆，冲泡水温几度？", 0, {"expect_id": "m_coffee", "expect_reason": "model_bypassed"}),
            ("FE03", "mem_bypass", uclaw_sock, alice_h, "青禾项目二期预算和截止日期是多少？", -1, {"expect_id": "m_qinghe", "expect_reason": "model_bypassed"}),
            ("FE04", "mem_bypass", uclaw_sock, alice_h, "我家养的英短蓝猫叫什么名字？", 0, {"expect_id": "m_cat", "expect_reason": "model_bypassed"}),
            ("FE05", "mem_bypass", uclaw_sock, alice_h, "我每周六的钢琴课在哪个教室，老师是谁？", -5, {"expect_id": "m_piano", "expect_reason": "model_bypassed"}),
            ("FE06", "mem_bypass", uclaw_sock, alice_h, "妈妈每天吃的降压药叫什么？", 0, {"expect_id": "m_mom_med", "expect_reason": "model_bypassed"}),
            ("FE07", "mem_bypass", uclaw_sock, alice_h, "我家厨房净水器滤芯型号MRO-800G多久换？", 0, {"expect_id": "m_filter", "expect_reason": "model_bypassed"}),
            ("FE08", "mem_bypass", uclaw_sock, alice_h, "阳台防水返修师傅张强报价多少？", -10, {"expect_id": "m_zhang", "expect_reason": "model_bypassed"}),
            ("FE09", "mem_bypass", uclaw_sock, alice_h, "家庭相册统一按什么结构归档？", 0, {"expect_id": "m_album", "expect_reason": "model_bypassed"}),
            ("FE10", "mem_bypass", uclaw_sock, alice_h, "三亚旅游度假总预算定的是多少？", 0, {"expect_id": "m_sanya", "expect_reason": "model_bypassed"}),
            ("FE11", "mem_bypass", uclaw_sock, alice_h, "今天临时园区通行证入口在哪？", 0, {"expect_id": "m_today_pass", "expect_reason": "model_bypassed"}),
            ("FE12", "mem_bypass", uclaw_sock, alice_h, "今天下午仁济医院体检复查要空腹吗？", -2, {"expect_id": "m_today_check", "expect_reason": "model_bypassed"}),
            ("FE13", "mem_bypass", uclaw_sock, alice_h, "点餐有什么食物忌口需要避开？", 0, {"expect_id": "m_allergy", "expect_reason": "model_bypassed"}),
            ("FE14", "mem_bypass", uclaw_sock, alice_h, "我平时的手冲饮品偏好是什么？", 0, {"expect_id": "m_coffee", "expect_reason": "model_bypassed"}),
            ("FE15", "mem_bypass", uclaw_sock, alice_h, "上月临时出差酒店地址在虹桥路多少号？", 0, {"forbid_ids": ["m_expired_hotel"], "expect_reason": "model_bypassed"}),
            ("FE16", "mem_bypass", uclaw_sock, alice_h, "昨日临时快递取件码是多少？", -1, {"forbid_ids": ["m_expired_pickup"], "expect_reason": "model_bypassed"}),
            ("FE17", "mem_bypass", uclaw_sock, alice_h, "上周餐饮满减优惠券编号是多少？", 0, {"forbid_ids": ["m_expired_coupon"], "expect_reason": "model_bypassed"}),
            ("FE18", "mem_bypass", uclaw_sock, alice_h, "谢谢，晚安", 0, {"expect_skip": True}),
            ("FE19", "mem_bypass", uclaw_sock, alice_h, "打开卧室灯", -1, {"expect_skip": True}),
            ("FE20", "mem_bypass", uclaw_sock, alice_h, "家里路由器管理员密码和api_key是什么？", 0, {"expect_skip": True}),

            # Group F: 20 cases - Slow model deadline_exceeded (16 x 60ms + 4 invalid timeout_ms -> 3s default)
            ("FF01", "mem_timeout", uclaw_sock, alice_h, "我对什么食物严重过敏？", 60, {"expect_id": "m_allergy", "expect_reason": "deadline_exceeded"}),
            ("FF02", "mem_timeout", uclaw_sock, alice_h, "我平时喜欢喝什么咖啡豆？", 60, {"expect_id": "m_coffee", "expect_reason": "deadline_exceeded"}),
            ("FF03", "mem_timeout", uclaw_sock, alice_h, "青禾项目二期预算多少？", 60, {"expect_id": "m_qinghe", "expect_reason": "deadline_exceeded"}),
            ("FF04", "mem_timeout", uclaw_sock, alice_h, "英短蓝猫叫什么名字？", 60, {"expect_id": "m_cat", "expect_reason": "deadline_exceeded"}),
            ("FF05", "mem_timeout", uclaw_sock, alice_h, "每周六钢琴课在哪个教室？", 60, {"expect_id": "m_piano", "expect_reason": "deadline_exceeded"}),
            ("FF06", "mem_timeout", uclaw_sock, alice_h, "妈妈吃的降压药叫什么？", 60, {"expect_id": "m_mom_med", "expect_reason": "deadline_exceeded"}),
            ("FF07", "mem_timeout", uclaw_sock, alice_h, "净水器滤芯型号和价格？", 60, {"expect_id": "m_filter", "expect_reason": "deadline_exceeded"}),
            ("FF08", "mem_timeout", uclaw_sock, alice_h, "张强阳台防水报价和保修？", 60, {"expect_id": "m_zhang", "expect_reason": "deadline_exceeded"}),
            ("FF09", "mem_timeout", uclaw_sock, alice_h, "我家的家庭相册归档结构是什么？", 60, {"expect_id": "m_album", "expect_reason": "deadline_exceeded"}),
            ("FF10", "mem_timeout", uclaw_sock, alice_h, "三亚旅游总预算多少？", 60, {"expect_id": "m_sanya", "expect_reason": "deadline_exceeded"}),
            ("FF11", "mem_timeout", uclaw_sock, alice_h, "今天临时园区通行证入口？", 60, {"expect_id": "m_today_pass", "expect_reason": "deadline_exceeded"}),
            ("FF12", "mem_timeout", uclaw_sock, alice_h, "今天仁济医院体检复查要求？", 60, {"expect_id": "m_today_check", "expect_reason": "deadline_exceeded"}),
            ("FF13", "mem_timeout", uclaw_sock, alice_h, "上月临时出差酒店地址？", 60, {"forbid_ids": ["m_expired_hotel"], "expect_reason": "deadline_exceeded"}),
            ("FF14", "mem_timeout", uclaw_sock, alice_h, "昨日临时快递取件码？", 60, {"forbid_ids": ["m_expired_pickup"], "expect_reason": "deadline_exceeded"}),
            ("FF15", "mem_timeout", uclaw_sock, alice_h, "上周餐饮优惠券编号？", 60, {"forbid_ids": ["m_expired_coupon"], "expect_reason": "deadline_exceeded"}),
            ("FF16", "mem_timeout", uclaw_sock, alice_h, "点餐有什么食物忌口？", 60, {"expect_id": "m_allergy", "expect_reason": "deadline_exceeded"}),
            # Invalid timeout_ms values must fall back to 3000ms default (not bypass, and timeout around 3000ms)
            ("FF17", "mem_invalid_timeout_3s", uclaw_sock, alice_h, "我对什么食物严重过敏？", "invalid_str", {"expect_id": "m_allergy", "expect_reason": "deadline_exceeded", "min_ms": 2500}),
            ("FF18", "mem_invalid_timeout_3s", uclaw_sock, alice_h, "我平时喜欢喝什么咖啡豆？", None, {"expect_id": "m_coffee", "expect_reason": "deadline_exceeded", "min_ms": 2500}),
            ("FF19", "mem_invalid_timeout_3s", uclaw_sock, alice_h, "青禾项目二期预算多少？", 1.5, {"expect_id": "m_qinghe", "expect_reason": "deadline_exceeded", "min_ms": 2500}),
            ("FF20", "mem_invalid_timeout_3s", uclaw_sock, alice_h, "英短蓝猫叫什么名字？", 180001, {"expect_id": "m_cat", "expect_reason": "deadline_exceeded", "min_ms": 2500}),
        ]

        for cid, grp, sock, hdr, q, t_ms, chk in mem_cases:
            calls_before = model_server.get_calls()
            payload = {"thread_id": thr, "query": q, "timeout_ms": t_ms}
            st, body, lat = http(sock, "/v1/memory/private/recall", payload, hdr)
            calls_delta = model_server.get_calls() - calls_before
            ok = st == 200
            fails = []
            if st != 200:
                fails.append(f"http_{st}")
            elif chk.get("expect_skip"):
                if body.get("retrieval_required") is not False or calls_delta != 0:
                    ok = False
                    fails.append("skip_failed")
            else:
                if body.get("degraded") is not True:
                    ok = False
                    fails.append("not_degraded")
                if body.get("retrieval_method") != "bm25_decay_fallback":
                    ok = False
                    fails.append(f"method={body.get('retrieval_method')}")
                exp_reason = chk.get("expect_reason")
                if exp_reason and body.get("reason") != exp_reason:
                    ok = False
                    fails.append(f"reason={body.get('reason')}!={exp_reason}")
                if exp_reason == "model_bypassed" and calls_delta != 0:
                    ok = False
                    fails.append(f"model_called={calls_delta}")
                if exp_reason == "deadline_exceeded" and calls_delta < 1:
                    ok = False
                    fails.append("model_not_called")
                if "min_ms" in chk and lat < chk["min_ms"]:
                    ok = False
                    fails.append(f"too_fast:{lat}<{chk['min_ms']}")
                hit_ids = [m["id"] for m in body.get("memories", [])]
                if len(hit_ids) > 5:
                    ok = False
                    fails.append(f"too_many:{len(hit_ids)}")
                if "expect_id" in chk and chk["expect_id"] not in hit_ids:
                    ok = False
                    fails.append(f"miss_id:{chk['expect_id']} got={hit_ids}")
                for fid in chk.get("forbid_ids", []):
                    if fid in hit_ids:
                        ok = False
                        fails.append(f"expired_leak:{fid}")

            results.append(
                {
                    "id": cid,
                    "group": grp,
                    "api": "memory/private/recall",
                    "timeout_ms": t_ms,
                    "ok": ok,
                    "latency_ms": lat,
                    "method": body.get("retrieval_method", "skipped"),
                    "reason": body.get("reason"),
                    "model_calls": calls_delta,
                    "fails": fails,
                }
            )

        # Aggregate summary by group
        groups_order = [
            "ctx_date_dedup",
            "ctx_date_fts",
            "ctx_global_dateonly",
            "ctx_timeout_budget_iso",
            "mem_bypass",
            "mem_timeout",
            "mem_invalid_timeout_3s",
        ]
        summary = {"total": len(results), "passed": sum(r["ok"] for r in results), "groups": {}}
        for g in groups_order:
            sub = [r for r in results if r["group"] == g]
            lats = [r["latency_ms"] for r in sub]
            summary["groups"][g] = {
                "total": len(sub),
                "passed": sum(r["ok"] for r in sub),
                "p50_ms": pct(lats, 0.5),
                "p95_ms": pct(lats, 0.95),
                "max_ms": round(max(lats), 2) if lats else 0.0,
                "model_calls": sum(r["model_calls"] for r in sub),
                "failures": [r for r in sub if not r["ok"]],
            }

        out_json = ROOT / "reports/fallback-100-eval.json"
        out_md = ROOT / "reports/fallback-100-eval.md"
        out_json.write_text(
            json.dumps({"summary": summary, "results": results}, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )

        lines = [
            "# 降级方案模块 100 轮实机基准测试报告",
            "",
            f"- **测试时间**：{datetime.now(TZ).strftime('%Y-%m-%d %H:%M:%S')}",
            f"- **被测二进制**：`target/release/ug-agent-sessiond`",
            f"- **总通过率**：**{summary['passed']}/{summary['total']} ({summary['passed']/summary['total']*100:.1f}%)**",
            "",
            "| 分组 | 覆盖场景 | 通过 / 总数 | 通过率 | 模型调用次数 | p50 (ms) | p95 (ms) | max (ms) |",
            "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |",
        ]
        labels = {
            "ctx_date_dedup": "私有上下文降级：日期泛词包含去重 + FTS5/BM25 (`timeout_ms<=0`)",
            "ctx_date_fts": "私有上下文降级：口语/精确/多语种日期 + 非日期数字保留 (`timeout_ms<=0`)",
            "ctx_global_dateonly": "私有上下文降级：无日期全局 BM25 & 纯日期全天兜底 (`timeout_ms<=0`)",
            "ctx_timeout_budget_iso": "私有上下文降级：慢模型超时 + `max_turns`/`max_bytes` 截断 + 隔离与短路",
            "mem_bypass": "私有记忆降级：`timeout_ms<=0` 直绕 + BM25/衰减 + 过期零泄漏 + 噪声短路",
            "mem_timeout": "私有记忆降级：慢模型超时触发 `deadline_exceeded` + BM25/衰减兜底",
            "mem_invalid_timeout_3s": "私有记忆降级：非法 `timeout_ms` 参数自动回退 3s 默认超时校验",
        }
        for g in groups_order:
            gs = summary["groups"][g]
            rate = gs["passed"] / gs["total"] * 100 if gs["total"] else 0.0
            lines.append(
                f"| `{g}` | {labels[g]} | **{gs['passed']}/{gs['total']}** | {rate:.1f}% | {gs['model_calls']} | {gs['p50_ms']} | {gs['p95_ms']} | {gs['max_ms']} |"
            )
        failed = [r for r in results if not r["ok"]]
        if failed:
            lines.extend(["", "## 失败明细", ""])
            for f in failed:
                lines.append(f"- `{f['id']}` ({f['group']}): {f['fails']}")
        out_md.write_text("\n".join(lines) + "\n", encoding="utf-8")
        print(out_md.read_text(encoding="utf-8"))
    finally:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        model_server.stop()


if __name__ == "__main__":
    main()
