#!/usr/bin/env python3
"""Serial real-model private-context API evaluation with isolated synthetic SQL history.
History seeding isolates retrieval quality; it does not claim write/extraction quality.
"""
import argparse
from datetime import datetime, timedelta
import hashlib
import json
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time
from zoneinfo import ZoneInfo
from evaluate_live import ROOT, Live, service_config, stats


def seed(path):
    owner = 'usr:' + hashlib.sha256(b'synthetic-owner').hexdigest()
    start = datetime.now(ZoneInfo('Asia/Shanghai')).replace(hour=0, minute=0, second=0, microsecond=0)
    today = int(start.timestamp()*1000)
    yesterday = int((start-timedelta(days=1)).timestamp()*1000)
    rows = [('old-project', yesterday+1000, '星海项目会议约在北楼，预算200元。'),
            ('project', today+1000, '今天星海项目会议改在西楼，预算300元。'),
            ('camp', today+2000, '今天露营预算定为600元，地点是青岚营地。'),
            ('camera', today+3000, '客厅摄像头安装在书架上方。'),
            ('dentist', today+4000, 'My dentist appointment is at Oak Clinic.'),
            ('de-dentist', today+5000, 'Mein Zahnarzttermin ist in der Lindenpraxis.')]
    with sqlite3.connect(path) as db:
        db.executescript((ROOT/'src/schema.sql').read_text())
        for ident, stamp, text in rows:
            db.execute('INSERT INTO turns VALUES(?,?,?,?,?,?,?,0,4,1,0)', (owner,'synthetic-home','search','uclaw',ident,stamp,stamp+3))
            for ordinal,(role,content) in enumerate([('user',text),('assistant','正在核对。'),('tool','记录已保存。'),('assistant','已确认。')]):
                cursor=db.execute('INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,final_message,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
                    (owner,'synthetic-home','search','uclaw',ident,ident+str(ordinal),ordinal,role,content,content.lower(),int(ordinal==3),stamp+ordinal))
            db.execute('UPDATE turns SET last_seq=? WHERE turn_id=?',(cursor.lastrowid,ident))
    return [r[0] for r in rows if r[0]!='old-project']


def evaluate(args):
    fixture=[json.loads(s) for s in (ROOT/'evaluation/context_api.jsonl').read_text().splitlines()]
    report={'synthetic_only':True,'history_seeded':True,'client_concurrency':1,'samples':[],
            'binary_sha256':hashlib.sha256(args.binary.read_bytes()).hexdigest(),
            'fixture_sha256':hashlib.sha256((ROOT/'evaluation/context_api.jsonl').read_bytes()).hexdigest()}
    with tempfile.TemporaryDirectory(prefix='asm-context-') as tmp:
        directory=Path(tmp)
        today_ids=seed(directory/'session.sqlite')
        config=directory/'service.toml'
        config.write_text(service_config(directory,json.loads(args.model_ready.read_text())).replace('workers = 2','workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process=subprocess.Popen([str(args.binary.resolve()),'--config',str(config)],stdout=log,stderr=log)
            try:
                deadline=time.monotonic()+20
                while not (directory/'uclaw.sock').exists():
                    if process.poll() is not None or time.monotonic()>deadline:raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                live=Live(directory,args.output)
                for repetition in range(args.repeats):
                    for case in fixture:
                        body={'thread_id':'search','query':case['query'],**case.get('options',{})}
                        started=time.monotonic()
                        row={'id':case['id'],'repeat':repetition,'query':case['query']}
                        try:
                            value,elapsed=live.call('uclaw','/v1/context/private/search',body,owner=case.get('owner','synthetic-owner'))
                            messages=value['messages']
                            actual=sorted(set(m['turn_id'] for m in messages))
                            expected=sorted(today_ids if case['expected']=='today_all' else case['expected'])
                            chronological=messages==sorted(messages,key=lambda m:(m['created_at_ms'],m['seq']))
                            complete=all([m['ordinal'] for m in messages if m['turn_id']==ident]==[0,1,2,3] for ident in actual)
                            size=sum(len(m['content'].encode()) for m in messages)
                            good=actual==expected and complete and chronological and size==value['content_bytes'] and size<=body.get('max_bytes',4096)
                            if 'retrieval_required' in case:good &= value['retrieval_required']==case['retrieval_required']
                            if 'date_term' in case:good &= value.get('plan',{}).get('date_term')==case['date_term']
                            row.update(actual=actual,expected=expected,correct=good,degraded=value.get('degraded',False),elapsed_ms=elapsed,response=value)
                        except Exception as exc:
                            row.update(correct=False,degraded=True,elapsed_ms=round((time.monotonic()-started)*1000,2),error=type(exc).__name__)
                        report['samples'].append(row)
                        args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
                        print(json.dumps({k:row[k] for k in ['id','correct','degraded','elapsed_ms']}),flush=True)
                        time.sleep(.1)
            finally:
                process.send_signal(signal.SIGTERM)
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.kill();process.wait()
    rows=report['samples']
    report['metrics']={'samples':len(rows),'correct':sum(r['correct'] for r in rows),
        'correct_non_degraded':sum(r['correct'] and not r['degraded'] for r in rows),
        'degraded':sum(r['degraded'] for r in rows),'latency_all':stats([r['elapsed_ms'] for r in rows]),
        'negative_false_positives':sum(bool(r.get('actual')) for r in rows if r.get('expected')==[])}
    report['passed']=all(r['correct'] and not r['degraded'] for r in rows)
    args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    return report


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready',type=Path,required=True)
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--repeats',type=int,default=2,choices=range(1,5))
    args=parser.parse_args()
    args.output.parent.mkdir(parents=True,exist_ok=True)
    raise SystemExit(0 if evaluate(args)['passed'] else 1)
