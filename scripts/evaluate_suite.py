#!/usr/bin/env python3
"""Run isolated real-model evaluation tracks sequentially; retain every failure.
No concurrent test processes. A track's daemon owns at most two background model calls.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import shutil
import sys
import time
from evaluate_live import ROOT


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready',type=Path,required=True)
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--output-dir',type=Path,required=True)
    parser.add_argument('--tracks',nargs='+',choices=['context','public','service','quality','notes','scale','recall','dream','dream_holdout','extraction','dream_merge'],default=['context','public','service','quality','notes','scale','recall','dream','dream_holdout','extraction','dream_merge'])
    args=parser.parse_args()
    os.umask(0o077)
    args.output_dir.mkdir(parents=True,exist_ok=True)
    # Keep every track on the same executable even if a developer rebuilds.
    frozen=args.output_dir/'service-under-test'
    if args.binary.resolve()!=frozen.resolve():shutil.copy2(args.binary,frozen)
    args.binary=frozen
    manifest={'binary_sha256':hashlib.sha256(args.binary.read_bytes()).hexdigest(),
        'source_sha256':{str(p.relative_to(ROOT)):hashlib.sha256(p.read_bytes()).hexdigest() for folder in ['src','prompts','config','evaluation','scripts'] for p in sorted((ROOT/folder).rglob('*')) if p.is_file() and '__pycache__' not in str(p)},
        'client_concurrency':1,'mixed_load_client_concurrency':3,'proxy_concurrency_cap':3,'results':[], 'complete':False}
    manifest_path=args.output_dir/'manifest.json'
    config={'public':('evaluate_public.py',[]),'context':('evaluate_context.py',['--repeats','2']),
        'service':('evaluate_live.py',['--skip-model-cases']),
        'quality':('evaluate_quality.py',['--compressions','3']),
        'notes':('evaluate_notes.py',[]),
        'dream':('evaluate_dream.py',[]),
        'dream_merge':('evaluate_dream.py',['--fixtures',str(ROOT/'evaluation/dream_merge.jsonl')]),
        'dream_holdout':('evaluate_dream.py',['--fixtures',str(ROOT/'evaluation/dream_holdout.jsonl')]),
        'scale':('evaluate_memory_scale.py',[]),
        'extraction':('evaluate_memory_scale.py',['--fixtures',str(ROOT/'evaluation/private_revision.jsonl')]),
        'recall':('evaluate_recall_matrix.py',['--repeats','3'])}
    for track in args.tracks:
        filename,extra=config[track]
        cmd=[sys.executable,str(ROOT/'scripts'/filename),'--model-ready',str(args.model_ready.resolve()),'--binary',str(args.binary.resolve()),'--output',str((args.output_dir/(track+'.json')).resolve()),*extra]
        print(json.dumps({'track':track,'status':'started'}),flush=True)
        started=time.monotonic()
        manifest_path.write_text(json.dumps(manifest,ensure_ascii=False,indent=2)+'\n')
        with (args.output_dir/(track+'-progress.log')).open('wb') as log:
            code=subprocess.call(cmd,stdout=log,stderr=log,cwd=ROOT)
        result={'track':track,'exit_code':code,'elapsed_seconds':round(time.monotonic()-started,2)}
        manifest['results'].append(result)
        manifest_path.write_text(json.dumps(manifest,ensure_ascii=False,indent=2)+'\n')
        print(json.dumps(result),flush=True)
    manifest['complete']=True
    manifest_path.write_text(json.dumps(manifest,ensure_ascii=False,indent=2)+'\n')
    return int(any(r['exit_code'] for r in manifest['results']))


if __name__=='__main__':raise SystemExit(main())
