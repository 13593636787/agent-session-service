#!/usr/bin/env python3
"""Summarize fixed synthetic single-memory cases without hiding failures."""
import argparse
import json
import math
from pathlib import Path


def latency(rows):
    values=sorted(row['elapsed_ms'] for row in rows)
    def pct(p): return values[max(0,math.ceil(len(values)*p)-1)] if values else 0
    return {'samples':len(values),'p50_ms':pct(.5),'p95_ms':pct(.95),'max_ms':max(values,default=0)}


def summarize(report):
    result={}
    rows=report['cases']
    for stage in ('extract','dream','recall'):
        group=[row for row in rows if row['stage']==stage]
        normal=[row for row in group if not row['id'].startswith(('scale200','short200'))]
        result[stage]={ 'total':len(group),'passed':sum(row['passed'] for row in group),
            'ordinary_total':len(normal),'ordinary_passed':sum(row['passed'] for row in normal),
            'latency':latency(group),'ordinary_latency':latency(normal),
            'failures':[{'id':row['id'],'errors':row['errors']} for row in group if not row['passed']]}
    recall=[row for row in rows if row['stage']=='recall']
    tp=fp=fn=0
    for row in recall:
        selected={m['id'] for m in row['response'].get('memories',[])}
        expected=set() if row['id'].startswith('no-answer-') else {'target'}
        tp+=len(selected&expected);fp+=len(selected-expected);fn+=len(expected-selected)
    precision=tp/(tp+fp) if tp+fp else 0
    coverage=tp/(tp+fn) if tp+fn else 0
    result['recall'].update(tp=tp,fp=fp,fn=fn,precision=precision,recall=coverage,
        f1=2*precision*coverage/(precision+coverage) if precision+coverage else 0,
        degraded=sum(bool(row['response'].get('degraded')) for row in recall))
    return result


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    report=json.loads(args.report.read_text())
    if not report.get('completed'): raise SystemExit('evaluation has not completed')
    args.output.parent.mkdir(parents=True,exist_ok=True)
    args.output.write_text(json.dumps(summarize(report),ensure_ascii=False,indent=2)+'\n')
    print(json.dumps(summarize(report),ensure_ascii=False,indent=2))


if __name__=='__main__':main()
