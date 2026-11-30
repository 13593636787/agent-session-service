#!/usr/bin/env python3
"""Independent synthetic owners for each public-memory category; no failure masks another."""
import argparse
import json
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time
from evaluate_live import ROOT, Live, service_config, contains, stats


def evaluate(args):
    cases=[json.loads(line) for line in (ROOT/'evaluation/public_quality.jsonl').read_text().splitlines()]
    report={'synthetic_only':True,'client_concurrency':1,'cases':[]}
    blocked=set()
    with tempfile.TemporaryDirectory(prefix='asm-public-') as tmp:
        directory=Path(tmp)
        config=directory/'service.toml'
        config.write_text(service_config(directory,json.loads(args.model_ready.read_text())).replace('workers = 2','workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process=subprocess.Popen([str(args.binary.resolve()),'--config',str(config)],stdout=log,stderr=log)
            try:
                until=time.monotonic()+20
                while not (directory/'uclaw.sock').exists():
                    if process.poll() is not None or time.monotonic()>until:raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                live=Live(directory,args.output)
                for case in cases:
                    owner='public-'+case['stream']
                    if owner in blocked:
                        report['cases'].append({'id':case['id'],'passed':False,'blocked_by_previous_failure':True});continue
                    started=time.monotonic()
                    live.write('master-agent','write',case['text'],owner=owner)
                    jobs=live.settle('master-agent','write',owner=owner)
                    if jobs['counts'].get('dead',0):blocked.add(owner)
                    result,elapsed=live.call('master-agent','/v1/memory/public/recall',{'thread_id':'other-thread','query':case['query']},owner=owner)
                    actual=result['memories']
                    good=contains(actual,case['expected']) and not jobs['counts'].get('dead',0)
                    encoded=json.dumps(actual,ensure_ascii=False)
                    good &= not any(term in encoded for term in case.get('absent',[]))
                    row={'id':case['id'],'passed':good,'response':result,'jobs':jobs,'recall_ms':elapsed,'maintenance_ms':round((time.monotonic()-started)*1000,2)}
                    report['cases'].append(row)
                    args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
                    print(json.dumps({'id':case['id'],'passed':good}),flush=True)
            finally:
                process.send_signal(signal.SIGTERM)
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.kill();process.wait()
                with sqlite3.connect(directory/'session.sqlite') as src,sqlite3.connect(args.output.with_suffix('.sqlite')) as dst:src.backup(dst)
    report['passed']=sum(c['passed'] for c in report['cases']);report['total']=len(cases)
    report['recall_latency']=stats([c['recall_ms'] for c in report['cases'] if 'recall_ms' in c])
    args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    return report['passed']==report['total']


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--model-ready',type=Path,required=True);p.add_argument('--binary',type=Path,required=True);p.add_argument('--output',type=Path,required=True)
    a=p.parse_args();a.output.parent.mkdir(parents=True,exist_ok=True)
    raise SystemExit(0 if evaluate(a) else 1)
