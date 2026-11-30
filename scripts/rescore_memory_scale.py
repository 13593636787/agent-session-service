#!/usr/bin/env python3
"""Re-evaluate saved state with corrected whole-row capacity accounting; never overwrite raw evidence."""
import argparse
import hashlib
import json
from pathlib import Path
from evaluate_memory_scale import capacity_pressure_before_removal, entries, metrics


def rescore(report):
    states={};changes=[]
    for row in report['cases']:
        before=states.get(row['stream'],{tier:[] for tier in ['profile','active','outdated']})
        after=row['state']
        key='unpressured_old_facts_preserved'
        if key in row['checks']:
            old=[m for m in entries(before) if not m.get('superseded_by')]
            removed=[m for m in old if not any(m['text'] in new['text'] for new in entries(after))]
            revised=not removed or capacity_pressure_before_removal(before,after)
            if revised!=row['checks'][key]:
                changes.append({'id':row['id'],'check':key,'before':row['checks'][key],'after':revised,
                    'reason':'whole_row_demotion_can_exceed_cold_capacity_below_combined_limit'})
            row['checks'][key]=revised
            row['passed']=all(row['checks'].values())
        states[row['stream']]=after
    report['passed']=sum(row['passed'] for row in report['cases'])
    report['metrics']=metrics(report['cases'],report['recalls'])
    report['evaluation_corrections']=changes
    return report


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('source',type=Path);p.add_argument('--output',type=Path,required=True)
    a=p.parse_args()
    if a.source.resolve()==a.output.resolve():p.error('raw evidence must be preserved')
    report=rescore(json.loads(a.source.read_text()))
    report['rescore_source_sha256']=hashlib.sha256(a.source.read_bytes()).hexdigest()
    report['rescore_implementation_sha256']=hashlib.sha256(Path(__file__).read_bytes()+Path(__file__).with_name('evaluate_memory_scale.py').read_bytes()).hexdigest()
    a.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    print(json.dumps({'passed':report['passed'],'executed':report['executed'],'corrected_evaluator_results':len(report['evaluation_corrections'])}))
