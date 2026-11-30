#!/usr/bin/env python3
"""Aggregate immutable scale evidence without dropping missing facts or dead jobs."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
from evaluate_live import stats
from evaluate_memory_scale import entries, size


def aggregate(report, fixture, log_paths):
    gold={case['id']:case for case in fixture}
    slices=defaultdict(list)
    for row in report['cases']:
        slices[row['kind']].append(row)
    result={'planned':report['planned_turns'],'executed':len(report['cases']),
        'completed':report.get('completed',False),'passed':sum(row['passed'] for row in report['cases']),
        'maintenance_done':sum(row['checks']['maintenance_done'] for row in report['cases']),
        'interventions':len(report.get('interventions',[])),
        'slices':{key:{'count':len(rows),'passed':sum(row['passed'] for row in rows),
            'maintenance_done':sum(row['checks']['maintenance_done'] for row in rows)} for key,rows in slices.items()},
        'failed_checks':dict(Counter(key for row in report['cases'] for key,value in row['checks'].items() if not value)),
        'max_bytes':{tier:max((row['bytes'][tier] for row in report['cases']),default=0) for tier in ['profile','active','outdated']},
        'max_counts':{tier:max((row['counts'][tier] for row in report['cases']),default=0) for tier in ['profile','active','outdated']},
        'demotion_events':sum(len(t['demoted']) for t in report['transitions']),
        'removal_events':sum(len(t['removed']) for t in report['transitions']),
        'maintenance_latency':stats([row['maintenance_elapsed_ms'] for row in report['cases']]),
        'source_fixture_sha256':report['fixture_sha256'],'binary_sha256':report['binary_sha256']}
    # A missing stored positive remains a failed end-to-end positive even when API returns [].
    recalls=[]
    for row in report.get('recalls',[]):
        row=dict(row)
        row['end_to_end_correct']=row['correct'] and row.get('fact_present',True)
        recalls.append(row)
    result['natural_recall']={'samples':len(recalls),'set_correct':sum(r['correct'] for r in recalls),
        'end_to_end_correct':sum(r['end_to_end_correct'] for r in recalls),
        'missing_stored_positive':sum(r.get('fact_present') is False for r in recalls),
        'degraded':sum(bool(r['degraded']) for r in recalls),
        'latency_all':stats([r['elapsed_ms'] for r in recalls])}
    result['fact_groups']={}
    for kind,rows in slices.items():
        hit=total=0
        lengths=[]
        for row in rows:
            case=gold[row['id']]
            selected=row['state'][case.get('tier','active')]
            for terms in case.get('required',[]):
                total+=1
                hit+=any(all(term in item['text'] for term in terms) for item in selected)
            lengths.extend(len(m['text'].encode()) for m in selected if m['source_turn_id']==row['turn_id'])
        result['fact_groups'][kind]={'retained':hit,'expected':total,'new_entry_bytes':{
            'count':len(lengths),'min':min(lengths,default=0),'max':max(lengths,default=0),
            'mean':sum(lengths)/len(lengths) if lengths else None}}
    events=Counter()
    for path in log_paths:
        for line in path.read_text().splitlines():
            try:
                f=json.loads(line)['fields']
            except (ValueError,KeyError):
                continue
            if f.get('stage')=='maintenance' and f.get('status')=='failed':
                events['maintenance_failure:'+f.get('code','unknown')]+=1
            if f.get('stage') in ['memory_extract','dream_consolidate','private_change_verify','context_relevance','note_refine','note_compress','note_verify']:
                events[f['stage']+':'+f.get('status','unknown')]+=1
    result['model_events']=dict(events)
    result['final_states']={}
    for row in report['cases']:
        result['final_states'][row['stream']]={'counts':row['counts'],'bytes':row['bytes'],
            'texts':{tier:[m['text'] for m in row['state'][tier]] for tier in ['profile','active','outdated']}}
    return result


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--fixtures',type=Path,default=Path('evaluation/memory_scale.jsonl'))
    parser.add_argument('--logs',type=Path,nargs='+',required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    report=json.loads(args.report.read_text())
    fixture=[json.loads(line) for line in args.fixtures.read_text().splitlines() if line.strip()]
    if hashlib.sha256(args.fixtures.read_bytes()).hexdigest()!=report['fixture_sha256']:
        raise SystemExit('fixture hash differs from executed run')
    result=aggregate(report,fixture,args.logs)
    args.output.write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
    print(json.dumps({k:v for k,v in result.items() if k!='final_states'},ensure_ascii=False,indent=2))

if __name__=='__main__':
    main()
