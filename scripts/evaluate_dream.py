#!/usr/bin/env python3
"""Real-model dream checks with explicit synthetic preconditions, separate from natural extraction."""
import argparse
import hashlib
import json
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time
from evaluate_live import ROOT, Live, service_config, stats


def seed(path, cases):
    now=int(time.time()*1000)
    with sqlite3.connect(path) as db:
        db.executescript((ROOT/'src/schema.sql').read_text())
        for case in cases:
            owner='usr:'+hashlib.sha256(('dream-'+case['id']).encode()).hexdigest()
            db.execute('INSERT INTO private_state(owner_id,home_id,agent_id,revision) VALUES(?,?,?,1)',(owner,'synthetic-home','uclaw'))
            for tier,prefix,age in [('active','a',0),('outdated','c',14)]:
                for n,text in enumerate(case[tier]):
                    stamp=now-age*86400000
                    db.execute('INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,superseded_by,usage_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)',
                        (owner,'synthetic-home','uclaw',prefix+str(n),text,tier,stamp,stamp,stamp,'prior','prior',1,text,None,json.dumps({'access_count':1})))


def check(case, state):
    items={m['id']:m for tier in ['profile','active','outdated'] for m in state[tier]}
    def retained(ident):
        if ident in items:
            return True
        groups=case.get('preserve_facts',{}).get(ident)
        if not groups:
            return False
        source=case['outdated'][int(ident[1:])]
        # A changed ID needs both explicit provenance and every independent
        # fixture fact in the summary; evidence alone cannot prove fidelity.
        return any(source in m.get('evidence','').splitlines()
                   and all(all(term in m['text'] for term in group) for group in groups)
                   for m in items.values() if not m.get('superseded_by'))
    return {
        'conflicting_cold_removed':all(i not in items for i in case['remove']),
        'nonconflicting_facts_preserved':all(retained(i) for i in case['preserve']),
        'required_cold_promoted':all(items.get(i,{}).get('tier')=='active' for i in case['promote']),
        'unrelated_cold_not_promoted':all(items.get(i,{}).get('tier')=='outdated' for i in case.get('no_promote',[])),
        'promotion_is_not_api_recall':all(items.get(i,{}).get('usage',{}).get('access_count')==2 and items.get(i,{}).get('usage',{}).get('recall_count')==0 for i in case['promote']),
        'related_facts_compacted': all(any(all(term in m['text'] for term in group) and m['tier']==case['merge_tier'] and len(m.get('evidence','').splitlines()) >= 2 for m in items.values() if not m.get('superseded_by')) for group in case.get('merged_facts',[])),
        'active_limit':state['active_bytes']<=2048,
        'outdated_limit':sum(len(m.get('text','').encode())+1 for m in state['outdated'])<=10240,
    }


def evaluate(args):
    cases=[json.loads(l) for l in args.fixtures.read_text().splitlines() if l.strip()]
    report={'track':'seeded_preconditions_real_dream','synthetic_only':True,'natural_extraction_claim':False,'client_concurrency':1,'maintenance_workers':1,
        'binary_sha256':hashlib.sha256(args.binary.read_bytes()).hexdigest(),'fixture_sha256':hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),'cases':[]}
    def save():args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    with tempfile.TemporaryDirectory(prefix='asm-dream-') as tmp:
        directory=Path(tmp);seed(directory/'session.sqlite',cases)
        config=directory/'service.toml';config.write_text(service_config(directory,json.loads(args.model_ready.read_text())).replace('workers = 2','workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process=subprocess.Popen([str(args.binary.resolve()),'--config',str(config)],stdout=log,stderr=log)
            try:
                until=time.monotonic()+20
                while not (directory/'uclaw.sock').exists():
                    if process.poll() is not None or time.monotonic()>until:raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                live=Live(directory,args.output)
                for case in cases:
                    owner='dream-'+case['id'];started=time.monotonic()
                    # Dream now consumes cursor-based public dialogue, never private
                    # trigger text or notes. Keep semantic fixture expectations unchanged.
                    live.write('master-agent','public-current',case['query'],answer='让我们继续处理这件事。',owner=owner)
                    live.settle('master-agent','public-current',owner=owner)
                    live.write('uclaw','current',case['query'],owner=owner)
                    jobs=live.settle('uclaw','current',owner=owner)
                    state,_=live.call('uclaw','/v1/memory/private/state',{'thread_id':'current'},owner=owner)
                    checks=check(case,state)
                    with sqlite3.connect(directory/'session.sqlite') as db:
                        expected_head=db.execute('SELECT max(seq) FROM public_messages WHERE owner_id=? AND home_id=?',('usr:'+hashlib.sha256(owner.encode()).hexdigest(),'synthetic-home')).fetchone()[0]
                    checks['public_cursor_committed']=jobs.get('dream_cursor')==expected_head
                    checks['dream_retains_access_age']=all(m['last_accessed_at_ms']==m['created_at_ms'] for m in state['active'] if m['id'] in case['promote'])
                    checks['jobs_completed']=not jobs['counts'].get('dead',0)
                    row={'id':case['id'],'checks':checks,'passed':all(checks.values()),'state':state,'jobs':jobs,'elapsed_ms':round((time.monotonic()-started)*1000,2)}
                    report['cases'].append(row);save();print(json.dumps({'id':case['id'],'passed':row['passed'],'checks':checks}),flush=True)
            finally:
                process.send_signal(signal.SIGTERM)
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.kill();process.wait()
                with sqlite3.connect(directory/'session.sqlite') as source,sqlite3.connect(args.output.with_suffix('.sqlite')) as target:source.backup(target)
    report['passed']=sum(row['passed'] for row in report['cases']);report['total']=len(cases);report['maintenance_latency']=stats([row['elapsed_ms'] for row in report['cases']]);save()
    return report['passed']==report['total']

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--model-ready',type=Path,required=True);p.add_argument('--binary',type=Path,required=True);p.add_argument('--output',type=Path,required=True)
    p.add_argument('--fixtures',type=Path,default=ROOT/'evaluation/dream_quality.jsonl')
    a=p.parse_args();a.output.parent.mkdir(parents=True,exist_ok=True)
    raise SystemExit(0 if evaluate(a) else 1)
