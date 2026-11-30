#!/usr/bin/env python3
"""Sequential synthetic probe; a request for thinking is not proof it was enabled."""
import argparse
import hashlib
import json
from pathlib import Path
from evaluate_live import ROOT, http


def evaluate(args):
    model=json.loads(args.model_ready.read_text())
    fixtures=[json.loads(line) for line in args.fixtures.read_text().splitlines() if line.strip()]
    report={'synthetic_only':True,'client_concurrency':1,'equal_max_tokens':2048,
            'fixture_sha256':hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),
            'scope':'direct model probe, not API or production SLA','samples':[]}
    for case in fixtures:
        for thinking in [False,True]:
            task=case['task'];prompt=(ROOT/'prompts'/(task+'.md')).read_text()
            request={'model':model['model'],'stream':False,'temperature':0,
                     'reasoning_effort':'low' if thinking else 'none',
                     'chat_template_kwargs':{'enable_thinking':thinking},
                     'max_tokens':2048,'n_predict':2048,
                     'messages':[{'role':'system','content':prompt},{'role':'user','content':json.dumps(case['input'],ensure_ascii=False,sort_keys=True)}]}
            row={'id':case['id'],'task':task,'thinking_requested':thinking,
                 'prompt_sha256':hashlib.sha256(prompt.encode()).hexdigest(),'passed':False}
            try:
                status, response, elapsed=http(model['socket_path'],model['endpoint'],request)
                row.update(status=status,elapsed_ms=elapsed,response=response)
                choice=response['choices'][0];message=choice['message'];raw=message.get('content','') or ''
                row['reasoning_chars']=len(message.get('reasoning_content',message.get('reasoning','')) or '')
                row['thinking_observed']=bool(row['reasoning_chars'] or '<think>' in raw)
                if status!=200 or choice.get('finish_reason')!='stop':raise ValueError('http_or_truncated')
                text=raw.strip()
                if task=='note_compress':
                    row['passed']=all(term in text for term in case['contains']) and len(text.encode())<=case['input']['max_bytes'] and '<think>' not in text
                else:
                    if text.startswith('```') and text.endswith('```'):
                        text=text[3:-3].strip();text=text.removeprefix('json').strip()
                    def unique(pairs):
                        if len({key for key,_ in pairs}) != len(pairs): raise ValueError('duplicate_key')
                        return dict(pairs)
                    output=json.loads(text,object_pairs_hook=unique);merges=output['merges'];used=set()
                    valid=set(output)<=set(['merges','conflicts']) and isinstance(merges,list) and not output.get('conflicts')
                    originals={m['id']:m['text'] for m in case['input']['memories']}
                    for merge in merges:
                        ids=merge['source_ids'];summary=merge['text']
                        valid &= set(merge)==set(['source_ids','text']) and 2<=len(ids)<=8 and len(set(ids))==len(ids) and not (set(ids)&used) and set(ids)<=set(case['facts'])
                        if not valid:break
                        used.update(ids)
                        valid &= len(summary.encode())+1 < sum(len(originals[i].encode())+1 for i in ids)
                        valid &= all(all(all(term in summary for term in group) for group in case['facts'][ident]) for ident in ids)
                    row['passed']=bool(valid and (merges or not case['must_merge']))
            except Exception as error:
                row['error_type']=type(error).__name__
            report['samples'].append(row)
            args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
            print(json.dumps({k:row.get(k) for k in ['id','thinking_requested','thinking_observed','passed','elapsed_ms','error_type']}),flush=True)
    return report


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready',type=Path,required=True)
    parser.add_argument('--fixtures',type=Path,default=ROOT/'evaluation/maintenance_mode_probe.jsonl')
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args();args.output.parent.mkdir(parents=True,exist_ok=True)
    evaluate(args)
