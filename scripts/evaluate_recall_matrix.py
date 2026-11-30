#!/usr/bin/env python3
"""Exact 2048-byte recall fixture across lexical/semantic/context/negative slices.
No extraction quality claims: memories and completed context are seeded locally.
"""
import argparse
from collections import defaultdict
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time
from evaluate_live import ROOT, Live, http, service_config, stats
from evaluate_capacity import capacity_accounting, fixture, seed


def seed_context(path, cases):
    owner='usr:'+hashlib.sha256(b'capacity-owner').hexdigest()
    now=int(time.time()*1000)
    with sqlite3.connect(path) as db:
        for case in cases:
            for n, content in enumerate(case.get('context', [])):
                thread=case['id']
                turn='context-'+str(n)
                db.execute("INSERT INTO turns VALUES(?,?,?,?,?,?,?,0,2,1,0)",(owner,'capacity-home',thread,'uclaw',turn,now+n,now+n))
                for ordinal, role, text in [(0,'user',content),(1,'assistant','好的。')]:
                    cursor=db.execute('INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,final_message,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
                        (owner,'capacity-home',thread,'uclaw',turn,turn+'-'+str(ordinal),ordinal,role,text,text.lower(),ordinal,now+n))
                db.execute('UPDATE turns SET last_seq=? WHERE owner_id=? AND home_id=? AND thread_id=? AND agent_id=? AND turn_id=?',
                    (cursor.lastrowid,owner,'capacity-home',thread,'uclaw',turn))


def summarize(samples):
    grouped=defaultdict(list)
    for sample in samples:
        grouped[sample['slice']].append(sample)
    result={}
    for label, rows in [('all',samples),*grouped.items()]:
        tp=sum(len(set(r['actual']) & set(r['expected'])) for r in rows)
        returned=sum(len(r['actual']) for r in rows)
        relevant=sum(len(r['expected']) for r in rows)
        result[label]={'samples':len(rows),'exact':sum(r['correct'] for r in rows),
            'correct_non_degraded':sum(r['correct'] and not r['degraded'] for r in rows),
            'degraded':sum(r['degraded'] for r in rows), 'http_errors':sum(r['status']!=200 for r in rows),
            'precision':tp/returned if returned else (1 if not relevant else None),
            'recall':tp/relevant if relevant else None,
            'false_positive_queries':sum(bool(r['actual']) for r in rows if not r['expected']),
            'latency_all':stats([r['elapsed_ms'] for r in rows]),
            'latency_correct_non_degraded':stats([r['elapsed_ms'] for r in rows if r['correct'] and not r['degraded']]),
            'latency_degraded':stats([r['elapsed_ms'] for r in rows if r['degraded']])}
    return result


def evaluate(args,model):
    cases=[json.loads(line) for line in args.fixtures.read_text().splitlines() if line.strip()]
    facts,active_bytes=fixture()
    report={'track':'seeded_recall_only','synthetic_only':True,'extraction_evaluated':False,
        'client_concurrency':1,'maintenance_workers':1,'proxy_concurrency_cap':3,
        **capacity_accounting(facts),'candidate_count':len(facts),'samples':[], 'raw_samples':[], 'cold_samples':[],
        'binary_sha256':hashlib.sha256(args.binary.read_bytes()).hexdigest(),
        'fixture_sha256':hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),
        'repetitions':args.repeats,'between_requests_ms':args.between_requests_ms,'recall_deadline_ms':2100,'model_budget_ms':2000}
    def save():
        report['metrics']=summarize(report['samples'])
        args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    with tempfile.TemporaryDirectory(prefix='asm-recall-matrix-') as tmp:
        directory=Path(tmp)
        seed(directory/'session.sqlite',facts)
        seed_context(directory/'session.sqlite',cases)
        conf=directory/'service.toml'
        conf.write_text(service_config(directory,model).replace('workers = 2','workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process=subprocess.Popen([str(args.binary.resolve()),'--config',str(conf)],stdout=log,stderr=log)
            try:
                until=time.monotonic()+20
                while not (directory/'uclaw.sock').exists():
                    if process.poll() is not None or time.monotonic()>until:
                        raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                headers={'x-openid':'capacity-owner','x-home-id':'capacity-home','x-subject-kind':'user','x-speaker-verification':'verified'}
                for repeat in range(args.repeats):
                    # Rotate order to avoid making a single query always the warm-cache case.
                    offset=repeat%len(cases)
                    for case in cases[offset:]+cases[:offset]:
                        time.sleep(args.between_requests_ms / 1000)
                        status,response,elapsed=http(directory/'uclaw.sock','/v1/memory/private/recall',
                            {'thread_id':case['id'],'query':case['query']},headers,10)
                        actual=[m['id'] for m in response.get('memories',[])]
                        row={'id':case['id'],'slice':case['slice'],'repeat':repeat,'query':case['query'],
                             'status':status,'expected':case['expected'],'actual':actual,'elapsed_ms':elapsed,
                             'degraded':response.get('degraded',True),'correct':status==200 and set(actual)==set(case['expected']),
                             'reason':response.get('reason')}
                        report['samples'].append(row)
                        save()
                        print(json.dumps(row,ensure_ascii=False),flush=True)
                state,_=Live(directory,args.output).call('uclaw','/v1/memory/private/state',{'thread_id':'verify'},'capacity-owner','capacity-home')
                report['active_bytes_after']=state['active_bytes']
                cold_cases=[
                    {'id':'cold_direct','query':'我的冬季滑雪训练有哪些安排？','text':'我每周六在雪松场馆参加冬季滑雪训练，需要提前预约教练并携带护目镜。'},
                    {'id':'cold_context','query':'那件事有哪些安排和准备要求？','text':'我每周四在石桥工坊参加铜版雕刻课程，需要提前预约工具并携带防护手套。',
                     'context':['我们继续聊之前的铜版雕刻课程。']},
                ]
                owner='usr:'+hashlib.sha256(b'capacity-owner').hexdigest()
                for case in cold_cases:
                    time.sleep(args.between_requests_ms / 1000)
                    # Reset only this recall fixture, with an explicit seeded-cold track.
                    with sqlite3.connect(directory/'session.sqlite') as db:
                        db.execute('DELETE FROM private_memories')
                        db.execute('DELETE FROM private_state')
                    seed(directory/'session.sqlite',facts)
                    seed_context(directory/'session.sqlite',[case])
                    now=int(time.time()*1000)
                    ident='cold-'+case['id']
                    usage=json.dumps({'recall_count':0,'cold_since_ms':now-10*86400000,'last_promoted_at_ms':None})
                    with sqlite3.connect(directory/'session.sqlite') as db:
                        db.execute('INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,usage_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)',
                            (owner,'capacity-home','uclaw',ident,case['text'],'outdated',now-15*86400000,now-15*86400000,now-15*86400000,'old-thread','old-turn',1,case['text'],usage))
                    status,response,elapsed=http(directory/'uclaw.sock','/v1/memory/private/recall',
                        {'thread_id':case['id'],'query':case['query']},headers,10)
                    state,_=Live(directory,args.output).call('uclaw','/v1/memory/private/state',{'thread_id':case['id']},'capacity-owner','capacity-home')
                    promoted=next((m for m in state['active'] if m['id']==ident),None)
                    report['cold_samples'].append({'id':case['id'],'track':'seeded_cold_recovery','status':status,'elapsed_ms':elapsed,
                        'expected':[ident],'actual':[m['id'] for m in response.get('memories',[])],'degraded':response.get('degraded',True),
                        'promoted':bool(promoted),'usage':promoted['usage'] if promoted else None,'active_bytes_before':active_bytes,
                        'active_bytes_after':state['active_bytes'],'response':response})
                    save()

            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill();process.wait()
        # Full 40 candidate model calls without the foreground deadline; one per query.
        for case in cases:
            if case['slice']=='rule_negative':
                continue
            recent={'messages':[{'role':'user','content':s} for s in case.get('context',[])],'truncated':False}
            request={'model':model['model'],'stream':False,'temperature':0,'reasoning_effort':'none','max_tokens':128,'n_predict':128,
                'messages':[{'role':'system','content':(ROOT/'prompts/select_memory.md').read_text()},
                {'role':'user','content':json.dumps({'query':case['query'],'recent_turns':recent,'candidates':{f'c{i}':text for i,text in enumerate(facts)}},ensure_ascii=False,separators=(',',':'))}]}
            status,response,elapsed=http(model['socket_path'],model['endpoint'],request)
            choice=response.get('choices',[{}])[0]
            expected=['c'+str(int(ident.split('-')[-1])) for ident in case['expected']]
            try:
                selected=json.loads(choice.get('message',{}).get('content',''))
            except json.JSONDecodeError:
                selected=None
            correct=(status==200 and choice.get('finish_reason')=='stop' and isinstance(selected,dict)
                     and set(selected)=={'ids'} and isinstance(selected.get('ids'),list)
                     and all(isinstance(i,str) for i in selected['ids'])
                     and len(selected['ids']) == len(set(selected['ids'])) <= 5
                     and set(selected['ids'])==set(expected))
            report['raw_samples'].append({'id':case['id'],'slice':case['slice'],'elapsed_ms':elapsed,'status':status,
                'correct':correct,'expected':expected,'output':selected,'usage':response.get('usage')})
            save()
        report['raw_latency']=stats([r['elapsed_ms'] for r in report['raw_samples']])
        report['raw_correct']=sum(r['correct'] for r in report['raw_samples'])
    return report


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready',type=Path,required=True)
    parser.add_argument('--binary',type=Path,default=ROOT/'target/release/ug-agent-sessiond')
    parser.add_argument('--fixtures',type=Path,default=ROOT/'evaluation/recall_capacity_matrix.jsonl')
    parser.add_argument('--between-requests-ms',type=int,default=0,choices=range(0,10001))
    parser.add_argument('--repeats',type=int,default=3,choices=range(1,21))
    parser.add_argument('--output',type=Path,default=ROOT/'reports/recall-matrix.json')
    args=parser.parse_args()
    os.umask(0o077)
    args.output.parent.mkdir(parents=True,exist_ok=True)
    report=evaluate(args,json.loads(args.model_ready.read_text()))
    args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    print(json.dumps(report['metrics'],ensure_ascii=False),flush=True)
    passed = (all(r['correct'] and not r['degraded'] for r in report['samples'])
              and all(r['correct'] for r in report['raw_samples'])
              and all(r['actual']==r['expected'] and r['promoted'] and not r['degraded'] for r in report['cold_samples']))
    return 0 if passed else 1

if __name__=='__main__':
    raise SystemExit(main())
