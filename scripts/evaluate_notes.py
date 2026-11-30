#!/usr/bin/env python3
"""Serial NAS model evaluation of two-stage notes in a disposable local database.
Only the initial legacy note window is seeded. New turns use the real HTTP API.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import signal
import sqlite3
import subprocess
import tempfile
import time
from evaluate_live import ROOT, Live, service_config
from evaluate_quality import settle_summary
from note_fidelity import compression_fidelity, refinement_contains


def numbers(text):
    return set(re.findall(r'\d+',text))


def evaluate(args,model):
    fixture=json.loads(args.fixtures.read_text())
    report={'synthetic_only':True,'initial_note_seeded':True,'client_concurrency':1,'memory_workers':1,'summary_workers':1,
        'binary_sha256':hashlib.sha256(args.binary.read_bytes()).hexdigest(),
        'fixture_sha256':hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),'cases':[]}
    def record(name,passed,detail):
        report['cases'].append({'id':name,'passed':bool(passed),'detail':detail})
        args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
        print(json.dumps({'id':name,'passed':bool(passed)}),flush=True)
    with tempfile.TemporaryDirectory(prefix='asm-notes-') as name:
        directory=Path(name)
        config=directory/'service.toml'
        config.write_text(service_config(directory,model).replace('workers = 2','workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process=subprocess.Popen([str(args.binary.resolve()),'--config',str(config)],stdout=log,stderr=log)
            try:
                until=time.monotonic()+20
                while not (directory/'master-agent.sock').exists():
                    if process.poll() is not None or time.monotonic()>until:raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                live=Live(directory,args.output)
                # Pure noise should complete with no semantic facts and no refiner invocation.
                for text in fixture['noise']:
                    live.write('master-agent','noise',text,owner='notes-noise')
                    jobs=live.settle('master-agent','noise',owner='notes-noise')
                value,_=live.call('master-agent','/v1/context/public',{'thread_id':'noise'},owner='notes-noise')
                doc=value['summary']['document']
                record('noise_filter',not doc['refined'] and not doc['summaries'] and not jobs['counts'].get('dead',0),value)
                owner='usr:'+hashlib.sha256(b'notes-compression').hexdigest()
                initial=fixture['initial']
                assert len(initial.encode())<=4096
                with sqlite3.connect(directory/'session.sqlite') as db:
                    db.execute('INSERT INTO summaries(owner_id,home_id,thread_id,text,through_seq,revision,updated_at_ms) VALUES(?,?,?,?,0,1,?)',
                        (owner,'synthetic-home','compression',initial,int(time.time()*1000)))
                prior=initial
                count=0
                for index,case in enumerate(fixture['rounds']):
                    started=time.monotonic()
                    live.write('master-agent','compression',case['text'],owner='notes-compression')
                    jobs=settle_summary(live,'compression','notes-compression')
                    value,_=live.call('master-agent','/v1/context/public',{'thread_id':'compression'},owner='notes-compression')
                    summary=value['summary'];doc=summary['document'];text=summary['text']
                    summary_jobs=[j for j in jobs['recent'] if j['kind']=='summary']
                    checks={'summary_jobs_done':bool(summary_jobs) and all(j['state']=='done' for j in summary_jobs),
                        'byte_bound':len(text.encode())<=4297,
                        'compression_timing':doc['compression_count']==count+int(len(prior.encode())>4096),
                        'refinement_bound':all(len(n['text'].encode())<=200 for n in doc['refined']),
                        'key_facts':refinement_contains(summary, case['required']),
                        'required_headers':doc['compression_count']==0 or text.startswith('##已经总结过的对话摘要:\n') and '\n\n##已经进行的对话精炼:\n' in text}
                    fidelity = None
                    if doc['compression_count'] > count:
                        compressed = '\n'.join(item['text'] for item in doc['summaries'])
                        fidelity = compression_fidelity(prior, compressed,
                            fixture.get('historical_required_groups', []), fixture.get('unsupported_qualifiers', []))
                        checks['historical_fidelity'] = fidelity['passed']
                    record('compression_'+str(index),all(checks.values()),{'checks':checks,'historical_fidelity':fidelity,'input_bytes':len((prior+case['text']).encode()),
                        'output_bytes':len(text.encode()),'elapsed_ms':round((time.monotonic()-started)*1000,2),
                        'summary':summary,'jobs':jobs})
                    prior=text;count=doc['compression_count']
                    if not checks['summary_jobs_done']:
                        report['blocked_at']=index
                        break
                    if fixture.get('stop_after_minimum') and count >= fixture['minimum_compressions']:
                        break
                report['compression_count']=count
                record('multiple_compressions_observed',count>=fixture['minimum_compressions'],{'actual':count,'minimum':fixture['minimum_compressions']})
                complete = len(report['cases'])==len(fixture['rounds'])+2 or fixture.get('stop_after_minimum') and count>=fixture['minimum_compressions']
                report['planned_rounds']=len(fixture['rounds'])
                report['executed_rounds']=index+1
                report['passed']=all(c['passed'] for c in report['cases']) and bool(complete)
            except Exception as e:
                report['error']=type(e).__name__
                report['passed']=False
            finally:
                process.send_signal(signal.SIGTERM)
                try:process.wait(timeout=15)
                except subprocess.TimeoutExpired:process.kill();process.wait()
                if (directory/'session.sqlite').exists():
                    with sqlite3.connect(directory/'session.sqlite') as src,sqlite3.connect(args.output.with_suffix('.sqlite')) as dst:src.backup(dst)
                args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    return report


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--model-ready',type=Path,required=True)
    p.add_argument('--binary',type=Path,default=ROOT/'target/release/ug-agent-sessiond')
    p.add_argument('--fixtures',type=Path,default=ROOT/'evaluation/note_message_flows.json')
    p.add_argument('--output',type=Path,default=ROOT/'reports/note-compression.json')
    a=p.parse_args();a.output.parent.mkdir(parents=True,exist_ok=True)
    result=evaluate(a,json.loads(a.model_ready.read_text()))
    raise SystemExit(0 if result.get('passed') else 1)
