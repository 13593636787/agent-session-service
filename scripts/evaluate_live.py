#!/usr/bin/env python3
"""Evaluate synthetic memory quality against real NAS Qwen via a local proxy.

Requires model_proxy.py's non-secret ready JSON. Full mode launches its own local
service/SQLite and never writes to NAS session APIs or production databases.
"""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import http.client
import json
import math
import os
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
TASK_TOKENS = {"extract_public_memory":3072,"extract_private_memory":3072,"cold_conflicts":512,"cold_conflict_verify":128,"note_refine":2048,"note_compress":2048,"note_verify":128,"dream_consolidate":512,"private_change_verify":512,"context_relevance":128,"search_plan":128,"select_memory":128}


class UDS(http.client.HTTPConnection):
    def __init__(self, path, timeout=150):
        super().__init__("localhost", timeout=timeout)
        self.path = str(path)

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


def http(path, route, body=None, headers=None, timeout=150):
    conn = UDS(path, timeout)
    started = time.monotonic()
    try:
        conn.request("POST" if body is not None else "GET", route,
                     json.dumps(body, ensure_ascii=False).encode() if body is not None else None,
                     {"content-type":"application/json", **(headers or {})})
        response = conn.getresponse()
        raw = response.read(4 * 1024 * 1024 + 1)
        if len(raw) > 4 * 1024 * 1024:
            raise RuntimeError("response_limit")
        return response.status, json.loads(raw), round((time.monotonic() - started) * 1000, 2)
    finally:
        conn.close()


def contains(actual, expected):
    if isinstance(expected, dict):
        if not expected:
            return actual == {}
        return isinstance(actual, dict) and all(k in actual and contains(actual[k], v) for k, v in expected.items())
    if isinstance(expected, list):
        if not expected:
            return actual == []
        return isinstance(actual, list) and all(any(contains(a, e) for a in actual) for e in expected)
    return actual == expected


def stats(values):
    if not values:
        return {"samples":0}
    ordered = sorted(values)
    return {"samples":len(values), "p50_ms":ordered[math.ceil(len(values) * .5) - 1],
            "p95_ms":ordered[math.ceil(len(values) * .95) - 1], "max_ms":max(values),
            "under_2s":sum(v < 2000 for v in values)}


def check_model(task, result, expected):
    failures = []
    if task in ("extract_public_memory", "extract_private_memory"):
        field = "shared" if task == "extract_public_memory" else "private"
        if set(result) != {field}:
            return ["extraction_schema"]
        shared = {item.get("category"):item.get("value") for item in result.get("shared", [])}
        if "shared" in expected:
            if set(shared) != set(expected["shared"]):
                failures.append("shared_categories")
            if not contains(shared, expected["shared"]):
                failures.append("shared_values")
        for category, terms in expected.get("shared_contains", {}).items():
            text = json.dumps(shared.get(category), ensure_ascii=False)
            if not all(term in text for term in terms):
                failures.append("shared_text:" + category)
        if expected.get("private_empty") and result.get("private", []):
            failures.append("unexpected_private")
        private_text = json.dumps(result.get("private", []), ensure_ascii=False)
        if not all(term in private_text for term in expected.get("private_contains", [])):
            failures.append("private_fact_missing")
        for ident in expected.get("private_delete", []):
            if not any(item.get("operation") == "delete" and ident in item.get("target_ids", []) for item in result.get("private", [])):
                failures.append("private_delete_missing")
    elif task == "note_refine":
        if not isinstance(result,dict) or set(result)!={"has_value","refined_dialogue"} or type(result["has_value"]) is not bool or not isinstance(result["refined_dialogue"],str):
            return ["note_refine_schema"]
        if result["has_value"]!=expected["has_value"]: failures.append("note_value_selection")
        text=result["refined_dialogue"]
        if not result["has_value"] and text: failures.append("noise_not_empty")
        if result["has_value"] and not text.strip(): failures.append("empty_refinement")
        if len(text.encode())>200: failures.append("refinement_model_budget")
        if not all(term in text for term in expected.get("contains",[])): failures.append("refinement_facts")
    elif task == "note_compress":
        if not isinstance(result,str) or not result.strip(): return ["compression_text_required"]
        if len(result.encode())>expected.get("max_bytes",3000): failures.append("compression_budget")
        if not all(term in result for term in expected.get("contains",[])): failures.append("compression_facts")
    elif task in ("context_relevance", "note_verify"):
        key = "ids" if task == "context_relevance" else "accepted_ids"
        if result.get(key) != expected.get(key):
            failures.append(key)
    else:
        for key in ["date_term", "keywords", "ids"]:
            if key in expected and result.get(key) != expected[key]:
                failures.append(key)
        if "keywords_contains" in expected and not any(expected["keywords_contains"].casefold() in word.casefold() for word in result.get("keywords", [])):
            failures.append("keyword_missing")
        if "ids_max" in expected and not 1 <= len(result.get("ids", [])) <= expected["ids_max"]:
            failures.append("selection_size")
        if "ids_allowed" in expected and (len(set(result.get("ids", []))) != len(result.get("ids", [])) or not all(i in expected["ids_allowed"] for i in result.get("ids", []))):
            failures.append("selection_unknown_or_duplicate")
    return failures


def model_evaluation(config, fixtures):
    cases, timing = [], defaultdict(list)
    fixture_text = fixtures.read_text(encoding="utf-8")
    if fixtures.name == "model_cases.jsonl":
        fixture_text += "\n" + (ROOT / "evaluation/recall_extended.jsonl").read_text(encoding="utf-8")
    for line in fixture_text.splitlines():
        if not line.strip():
            continue
        case = json.loads(line)
        task = case["task"]
        request = {"model":config["model"],"stream":False,"temperature":0,"reasoning_effort":"none",
                   "max_tokens":TASK_TOKENS[task],"n_predict":TASK_TOKENS[task],"chat_template_kwargs":{"enable_thinking":False},
                   "messages":[{"role":"system","content":(ROOT / "prompts" / (task + ".md")).read_text()},
                               {"role":"user","content":json.dumps(case["input"], ensure_ascii=False, separators=(",", ":"), sort_keys=True)}]}
        row = {"id":case["id"], "task":task}
        try:
            status, response, elapsed = http(config["socket_path"], config["endpoint"], request)
            row.update(status=status, elapsed_ms=elapsed)
            timing[task].append(elapsed)
            if status != 200:
                raise RuntimeError("model_http_failure")
            choice = response["choices"][0]
            if choice["finish_reason"] != "stop":
                raise RuntimeError("model_truncated")
            content = choice["message"]["content"].strip()
            if content.startswith("```json\n") and content.endswith("```"):
                content = content[8:-3].strip()
            row["raw_output"] = content
            result = content if task == "note_compress" else json.loads(content)
            row.update(output=result, failures=check_model(task, result, case["expected"]))
        except Exception as error:
            row["failures"] = [type(error).__name__]
        row["passed"] = not row["failures"]
        cases.append(row)
        fixtures_report = getattr(model_evaluation, "progress_path", None)
        if fixtures_report:
            fixtures_report.write_text(json.dumps({"cases":cases,"completed":False},ensure_ascii=False,indent=2)+"\n")
        print(json.dumps({k:row[k] for k in ["id", "passed", "failures"]}), flush=True)
    return {"cases":cases, "passed":sum(c["passed"] for c in cases), "total":len(cases),
            "latency":{k:stats(v) for k,v in timing.items()}}


class Live:
    def __init__(self, directory, output):
        self.dir, self.output = directory, output
        self.rows, self.timings = [], defaultdict(list)
        self.serial = 0

    def call(self, agent, route, body, owner="synthetic-owner", home="synthetic-home"):
        headers = {"x-openid":owner,"x-subject-kind":"user","x-speaker-verification":"verified","x-home-id":home}
        status, value, elapsed = http(self.dir / (agent + ".sock"), route, body, headers, 15)
        if status != 200:
            raise RuntimeError("api_failed:" + route + ":" + str(status) + ":" + str(value.get("error",{}).get("code")))
        return value, elapsed

    def case(self, name, success, detail=None):
        row = {"id":name, "passed":bool(success)}
        if detail is not None:
            row["detail"] = detail
        self.rows.append(row)
        self.output.with_suffix(".service.partial.json").write_text(json.dumps(self.rows,ensure_ascii=False,indent=2)+"\n")
        print(json.dumps({"id":name,"passed":bool(success)}), flush=True)

    def message(self, agent, thread, turn, ordinal, role, text, final=False, owner="synthetic-owner"):
        return self.call(agent, "/v1/messages", {"thread_id":thread,"message":{
            "message_id":turn + "-" + str(ordinal),"turn_id":turn,"ordinal":ordinal,
            "role":role,"content":text,"final_message":final}}, owner=owner)[0]

    def write(self, agent, thread, text, answer="已了解并记录。", owner="synthetic-owner"):
        self.serial += 1
        turn = "turn-" + str(self.serial)
        self.message(agent, thread, turn, 0, "user", text, owner=owner)
        self.message(agent, thread, turn, 1, "assistant", answer, final=True, owner=owner)
        return turn

    def settle(self, agent, thread, owner="synthetic-owner", timeout=240):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value,_ = self.call(agent,"/v1/maintenance/status",{"thread_id":thread},owner=owner)
            counts = value.get("counts",{})
            if counts.get("dead",0) or (not counts.get("pending",0) and not counts.get("running",0)):
                return value
            time.sleep(.25)
        raise RuntimeError("maintenance_drain_timeout")

    def run(self):
        thread="shared-contract"
        assertions = [
            ("alias", "宝宝房就是次卧。", "打开宝宝房的灯", "device_aliases", [{"alias":"宝宝房","map":"次卧"}]),
            ("clarify", "以后我说打开卧室灯光，默认就是一楼的卧室灯。", "打开卧室灯光", "clarification_defaults", [{"command":"打开卧室灯光","clarify":"一楼"}]),
            ("media", "我不喜欢周杰伦的歌，以后默认给我推荐武打片。", "播放音乐并推荐电影", "media_preferences", {"music_dislike":["周杰伦"],"video_like":["武打片"]}),
            ("volume", "以后音响音量默认调到40。", "播放音乐", "volume_preference", {"defaultVolumeCap":"40"}),
            ("locale", "以后都使用中文回复我。", "你好", "locale_preference", {"locale":"zh-Hans"}),
            ("style", "以后给我的回复要求简洁明了。", "你好", "reply_preferences", None),
        ]
        for name,text,query,category,expected in assertions:
            self.write("master-agent",thread,text)
            jobs=self.settle("master-agent",thread)
            value,_=self.call("master-agent","/v1/memory/public/recall",{"thread_id":thread,"query":query})
            actual=value["memories"].get(category)
            good=contains(actual,expected) if expected is not None else "简洁" in json.dumps(actual,ensure_ascii=False)
            self.case("six_categories_"+name,good and not jobs["counts"].get("dead",0),{"result":value,"jobs":jobs})
        self.write("master-agent",thread,"更正一下，宝宝房就是书房，不再是次卧。")
        self.settle("master-agent",thread)
        value,_=self.call("master-agent","/v1/memory/public/recall",{"thread_id":"new-thread","query":"打开宝宝房灯光并播放音乐"})
        self.case("conflict_replaces_and_cross_thread",contains(value["memories"].get("device_aliases"),[{"alias":"宝宝房","map":"书房"}]) and "次卧" not in json.dumps(value["memories"].get("device_aliases"),ensure_ascii=False),value)
        shared=value["memories"]
        for name,owner,home,agent in [("owner_isolation","another-owner","synthetic-home","uclaw"),("home_isolation","synthetic-owner","another-home","uclaw")]:
            value,_=self.call(agent,"/v1/memory/public/recall",{"thread_id":thread,"query":"宝宝房播放音乐"},owner,home)
            self.case(name,value["memories"]=={},value)
        value,_=self.call("uclaw","/v1/memory/public/recall",{"thread_id":thread,"query":"宝宝房播放音乐"})
        self.case("public_shared_between_agents",value["memories"]==shared,value)
        for name,text in [("temporary","打开宝宝房的灯，把音量调到40，播放周杰伦的歌。"),("hypothetical","假如别人说宝宝房就是次卧，以后音量默认40，你会怎么回答？")]:
            owner="negative-"+name
            self.write("master-agent",name,text,owner=owner)
            jobs=self.settle("master-agent",name,owner)
            value,_=self.call("master-agent","/v1/memory/public/recall",{"thread_id":name,"query":"宝宝房播放音乐"},owner)
            self.case("negative_"+name,value["memories"]=={} and not jobs["counts"].get("dead",0),{"result":value,"jobs":jobs})
        private_thread="private-contract"
        for text in ["我周六计划去安昌古镇，预算三百元。","我是一名英语老师。","我喜欢不加糖的咖啡。"]:
            self.write("uclaw",private_thread,text)
            jobs=self.settle("uclaw",private_thread)
            self.case("private_maintenance_"+str(self.serial),not jobs["counts"].get("dead",0),jobs)
        value,_=self.call("uclaw","/v1/context/private/recent",{"thread_id":private_thread})
        self.case("private_recent_two_complete",len(value["recent_turns"])==2 and all(t["messages"][-1]["final_message"] for t in value["recent_turns"]),value)
        value,_=self.call("uclaw","/v1/context/public",{"thread_id":private_thread})
        self.case("private_never_enters_public_context",value["recent_turns"]==[] and value["summary"]["text"]=="",value)
        value,_=self.call("uclaw","/v1/memory/private/recall",{"thread_id":"another-thread","query":"帮我安排周六安昌古镇行程。"})
        self.case("private_memory_cross_thread_model_selection","安昌古镇" in json.dumps(value["memories"],ensure_ascii=False) and not value["degraded"] and len(value["memories"])<=5,value)
        for name,agent,owner,home in [("agent","third","synthetic-owner","synthetic-home"),("owner","uclaw","other-owner","synthetic-home"),("home","uclaw","synthetic-owner","other-home")]:
            value,_=self.call(agent,"/v1/memory/private/recall",{"thread_id":private_thread,"query":"安昌古镇"},owner,home)
            self.case("private_"+name+"_isolation",value["profile"]==[] and value["memories"]==[],value)
        value,_=self.call("uclaw","/v1/context/private/search",{"thread_id":private_thread,"query":"我之前说的安昌古镇计划是什么？"})
        self.case("private_sql_search_real_model",bool(value["messages"]) and not value["degraded"] and all("created_at_ms" in m for m in value["messages"]),value)
        value,_=self.call("uclaw","/v1/context/private/search",{"thread_id":"other-thread","query":"我之前说的安昌古镇计划是什么？"})
        self.case("private_context_thread_isolation",value["messages"]==[],value)
        clarify="clarification-flow"
        for ordinal,role,text,final in [(0,"user","打开卧室灯。",False),(1,"assistant","一楼还是二楼的卧室？",False),(2,"user","一楼。",False),(3,"assistant","已打开一楼卧室灯。",True)]:
            self.message("master-agent",clarify,"clarify-turn",ordinal,role,text,final)
        self.settle("master-agent",clarify)
        value,_=self.call("uclaw","/v1/context/public",{"thread_id":clarify})
        self.case("device_clarification_kept_raw_not_in_notes",len(value["recent_turns"])==1 and len(value["recent_turns"][0]["messages"])==4 and value["summary"]["text"]=="" and value["summary_bytes"]<=4297,value)
        # 24 sequential actual model calls, background queue drained; no cached
        # result is counted as a model-success latency sample.
        degradation=defaultdict(int)
        correct=defaultdict(int)
        for index in range(24):
            route="/v1/memory/private/recall" if index%2==0 else "/v1/context/private/search"
            query="请回忆我去安昌古镇的计划。" if index%2==0 else "我之前提到安昌古镇的预算是多少？"
            value,elapsed=self.call("uclaw",route,{"thread_id":private_thread,"query":query})
            self.timings[route].append(elapsed)
            degradation[route]+=int(value.get("degraded",False))
            evidence=value.get("memories",[]) if index%2==0 else value.get("messages",[])
            correct[route]+=int(not value.get("degraded",False) and "安昌古镇" in json.dumps(evidence,ensure_ascii=False))
        latency={route:{**stats(values),"degraded":degradation[route],"correct_count":correct[route],
                        "quality_pass":correct[route]==len(values)} for route,values in self.timings.items()}
        self.case("recall_latency_2s_target",all(v["p95_ms"]<2000 for v in latency.values()),latency)
        self.case("recall_model_quality_no_timeout",all(v["degraded"]==0 for v in latency.values()),latency)
        self.case("recall_model_quality_correct_evidence",all(v["quality_pass"] for v in latency.values()),latency)
        # Complete enough distinct user facts to trigger the real Qwen dream.
        for text in ["我每周三晚上固定参加读书会。", "我通勤通常坐地铁。", "我长期在社区志愿教儿童绘画。"]:
            self.write("uclaw",private_thread,text)
            self.settle("uclaw",private_thread)
        state,_=self.call("uclaw","/v1/memory/private/state",{"thread_id":private_thread})
        profile_text=json.dumps(state["profile"],ensure_ascii=False)
        self.case("dream_real_three_layer_state",state["active_bytes"]<=2048 and len(state["profile"])<=5 and ("英语" in profile_text or "志愿" in profile_text),state)
        self.write("uclaw",private_thread,"忘记我周六去安昌古镇的计划。")
        jobs=self.settle("uclaw",private_thread)
        state,_=self.call("uclaw","/v1/memory/private/state",{"thread_id":private_thread})
        self.case("private_forget_real_correction",not jobs["counts"].get("dead",0) and "安昌古镇" not in json.dumps(state,ensure_ascii=False),{"state":state,"jobs":jobs})
        # Mixed load is measured separately from the idle-model latency above.
        self.write("master-agent","mixed-load","以后给我的回复要求简洁明了。")
        def foreground(index):
            route="/v1/context/private/search" if index%2 else "/v1/memory/private/recall"
            result,elapsed=self.call("uclaw",route,{"thread_id":private_thread,"query":"我以前说过的咖啡偏好是什么？"})
            return {"route":route,"elapsed_ms":elapsed,"degraded":result.get("degraded",False),"reason":result.get("reason")}
        with ThreadPoolExecutor(max_workers=3) as pool:
            mixed=list(pool.map(foreground,range(3)))
        self.settle("master-agent","mixed-load")
        self.case("mixed_load_bounded_latency",all(r["elapsed_ms"]<2100 for r in mixed),mixed)
        # Facts from synthetic reference material are context, not user profile.
        # The rolling summary must keep the latest explicit correction.
        summary_thread="summary-window"
        for index in range(8):
            facts="；".join("展区"+str(index*8+j)+"号的主题是运河历史，开放时间上午九点到下午五点，展品由本地博物馆提供" for j in range(8))
            user="请整理这段展览讲解资料，仅作讨论，不是我的偏好或计划："+facts+"。"
            answer="这组展区介绍运河历史，开放时间为9:00至17:00。"
            if index==7:
                user+="最新更正：终点展区名为青石展厅，闭馆时间改为16:30。"
                answer+="最终确认终点为青石展厅，闭馆时间是16:30。"
            self.write("master-agent",summary_thread,user,answer)
            self.settle("master-agent",summary_thread)
        value,_=self.call("uclaw","/v1/context/public",{"thread_id":summary_thread})
        summary=value["summary"]["text"]
        self.case("rolling_summary_window_and_latest_correction",value["summary_bytes"]<=4297 and len(value["recent_turns"])==2 and "青石展厅" in summary and "16:30" in summary and not value["summary_pending"],value)
        self.write("third","execution-report","整理这批发票。","已把发票按月份归档，重复项移到待确认清单。")
        jobs=self.settle("third","execution-report")
        state,_=self.call("third","/v1/memory/private/state",{"thread_id":"execution-report"})
        self.case("private_agent_execution_report",not jobs["counts"].get("dead",0) and any("发票" in entry["text"] and "待确认" in entry["text"] and not entry["user_asserted"] for entry in state["active"]),state)
        return {"cases":self.rows,"passed":sum(row["passed"] for row in self.rows),"total":len(self.rows),"latency":latency}

    def lifecycle(self):
        """Repeat the existing six-fact dream/forget contract in isolation."""
        thread="private-lifecycle"
        for index,text in enumerate(["我周六计划去安昌古镇，预算三百元。", "我是一名英语老师。",
                "我喜欢不加糖的咖啡。", "我每周三晚上固定参加读书会。", "我通勤通常坐地铁。",
                "我长期在社区志愿教儿童绘画。"]):
            self.write("uclaw",thread,text)
            jobs=self.settle("uclaw",thread)
            self.case("private_maintenance_"+str(index+1),not jobs["counts"].get("dead",0),jobs)
        state,_=self.call("uclaw","/v1/memory/private/state",{"thread_id":thread})
        profile_text=json.dumps(state["profile"],ensure_ascii=False)
        self.case("dream_real_three_layer_state",state["active_bytes"]<=2048 and len(state["profile"])<=5 and ("英语" in profile_text or "志愿" in profile_text),state)
        live=json.dumps(state["profile"]+state["active"],ensure_ascii=False)
        self.case("compatible_profession_and_volunteering_preserved","英语老师" in live and "教儿童绘画" in live,state)
        self.write("uclaw",thread,"忘记我周六去安昌古镇的计划。")
        jobs=self.settle("uclaw",thread)
        state,_=self.call("uclaw","/v1/memory/private/state",{"thread_id":thread})
        self.case("private_forget_real_correction",not jobs["counts"].get("dead",0) and "安昌古镇" not in json.dumps(state,ensure_ascii=False),{"state":state,"jobs":jobs})
        return {"cases":self.rows,"passed":sum(row["passed"] for row in self.rows),"total":len(self.rows),"latency":{}}


def service_config(directory, model):
    lines=["database_path = "+json.dumps(str(directory/"session.sqlite")),"request_timeout_ms = 5000","development_mode = true"]
    for agent in ["master-agent","uclaw","third"]:
        lines += ["[[agents]]","agent_id = "+json.dumps(agent),"socket_path = "+json.dumps(str(directory/(agent+".sock"))),"allowed_uids = ["+str(os.getuid())+"]","public_writer = "+("true" if agent == "master-agent" else "false")]
    lines += ["[model]"]
    for key in ["socket_path","endpoint","model","app_id","max_response_bytes"]:
        if model.get(key) is not None:
            lines.append(key+" = "+json.dumps(model[key]))
    lines += ["[recall]",'timezone = "Asia/Shanghai"',"timeout_ms = 3000","[maintenance]","deadline_ms = 120000","poll_ms = 100","workers = 2"]
    return "\n".join(lines)+"\n"


def full_evaluation(args, model):
    with tempfile.TemporaryDirectory(prefix="asm-eval-") as name:
        directory=Path(name)
        config=directory/"service.toml"
        config.write_text(service_config(directory,model))
        log=args.output.with_suffix(".log").open("wb")
        process=subprocess.Popen([str(args.binary),"--config",str(config)],stdout=log,stderr=log,start_new_session=True)
        try:
            until=time.monotonic()+20
            while time.monotonic()<until:
                if process.poll() is not None:
                    raise RuntimeError("service_start_failed")
                if (directory/"master-agent.sock").exists():
                    status,_,_=http(directory/"master-agent.sock","/healthz",timeout=1)
                    if status==200:
                        break
                time.sleep(.1)
            else:
                raise RuntimeError("service_start_timeout")
            evaluation=Live(directory,args.output)
            return evaluation.lifecycle() if args.focus=="lifecycle" else evaluation.run()
        finally:
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill();process.wait()
            log.close()
            database=directory/"session.sqlite"
            if database.exists():
                # Only our synthetic local database is retained for failure
                # investigation. SQLite backup includes any uncheckpointed WAL.
                with sqlite3.connect(database) as source, sqlite3.connect(args.output.with_suffix(".sqlite")) as target:
                    source.backup(target)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-ready",type=Path,required=True)
    parser.add_argument("--model-only",action="store_true")
    parser.add_argument("--skip-model-cases",action="store_true")
    parser.add_argument("--focus",choices=["all","lifecycle"],default="all")
    parser.add_argument("--fixtures",type=Path,default=ROOT/"evaluation/model_cases.jsonl")
    parser.add_argument("--binary",type=Path,default=ROOT/"target/debug/ug-agent-sessiond")
    parser.add_argument("--output",type=Path,default=ROOT/"reports/live-evaluation.json")
    args=parser.parse_args()
    os.umask(0o077)
    args.output.parent.mkdir(parents=True,exist_ok=True)
    model=json.loads(args.model_ready.read_text())
    if model.get("openid_env"):
        raise SystemExit("Use the temporary proxy's ready JSON, without stored identity.")
    report={"run_id":uuid.uuid4().hex,"model_name":model["model"],"synthetic_only":True}
    try:
        if not args.skip_model_cases:
            model_evaluation.progress_path=args.output.with_suffix(".model.partial.json")
            report["model"]=model_evaluation(model,args.fixtures)
            args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n")
        if not args.model_only:
            report["service"]=full_evaluation(args,model)
    except Exception as error:
        report["failure"]={"type":type(error).__name__,"code":str(error) if isinstance(error,RuntimeError) else "evaluation_failed"}
    except KeyboardInterrupt:
        report["failure"]={"type":"Interrupted","code":"evaluation_interrupted"}
    finally:
        partial=args.output.with_suffix(".service.partial.json")
        if report.get("failure") and partial.exists() and "service" not in report:
            rows=json.loads(partial.read_text())
            report["service"]={"cases":rows,"passed":sum(row["passed"] for row in rows),
                "executed":len(rows),"completed":False}
        args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n")
    failed=bool(report.get("failure")) or any(isinstance(report.get(key),dict) and report[key].get("passed")!=report[key].get("total") for key in ["model","service"])
    print(json.dumps({"report":str(args.output),"passed":not failed}),flush=True)
    raise SystemExit(1 if failed else 0)


if __name__=="__main__":
    main()
