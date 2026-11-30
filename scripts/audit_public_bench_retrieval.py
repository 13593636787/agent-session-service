#!/usr/bin/env python3
"""Full-data raw-history BM25 evidence audit; NOT service memory recall accuracy."""
import argparse
from collections import defaultdict
import hashlib
import json
from pathlib import Path
import time

from public_bench.adapters import load_samples, history, questions, sample_id
from public_bench.scoring import BM25
from public_bench.runtime import save, append
from evaluate_live import stats

ROOT = Path(__file__).resolve().parents[1]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--data', type=Path, default=ROOT/'data/benchmarks')
    p.add_argument('--output', type=Path, required=True)
    args = p.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    all_rows, hashes = [], {}
    for dataset in ('locomo', 'longmemeval'):
        samples, path = load_samples(args.data, dataset)
        hashes[dataset] = hashlib.sha256(path.read_bytes()).hexdigest()
        for sample in samples:
            try:
                events = [e for e in history(sample, dataset) if e.source_ids]
                bm25 = BM25([f'[{e.date}] {e.role}: {e.content}' for e in events])
            except ValueError as error:
                row = {'dataset': dataset, 'sample_id': sample_id(sample,dataset),
                       'status':'unsupported', 'error':str(error)}
                all_rows.append(row);append(args.output/'queries.jsonl',row)
                continue
            for question in questions(sample, dataset):
                started = time.monotonic()
                selected = bm25.retrieve_indices(question['question'])
                elapsed = (time.monotonic()-started)*1000
                ids = {v for i in selected for v in events[i].source_ids}
                # Gold is consulted only AFTER retrieval, never to select docs.
                expected = set(question.get('evidence', [])) if dataset=='locomo' else set(sample['answer_session_ids'])
                observed = ids if dataset=='locomo' else {v.rsplit(':',1)[0] for v in ids}
                row = {'dataset':dataset,'sample_id':sample_id(sample,dataset),'question_id':question['id'],
                       'category':question['category'],'status':'ok','latency_ms':elapsed,
                       'abstention_question':question['category']==5 if dataset=='locomo' else '_abs' in question['id'],
                       'selected_blocks':len(selected),'expected_evidence':len(expected),
                       'matched_evidence':len(expected & observed),
                       'source_coverage':len(expected & observed)/len(expected) if expected else None,
                       'all_evidence_covered':expected <= observed if expected else None,
                       'evidence_unit':'dialogue_id' if dataset=='locomo' else 'session_id'}
                all_rows.append(row);append(args.output/'queries.jsonl',row)
        print(dataset,'audit finished',flush=True)
    result = {'label':'raw_history_BM25_source_coverage_NOT_service_memory_accuracy',
              'data_sha256':hashes,'body_budget_bytes':4096,'datasets':{}}
    for dataset in ('locomo','longmemeval'):
        values=[r for r in all_rows if r['dataset']==dataset]
        measured=[r for r in values if r.get('source_coverage') is not None]
        result['datasets'][dataset]={'queries':len(values),'unsupported':sum(r['status']!='ok' for r in values),
            'annotated_queries':len(measured),'mean_source_coverage':sum(r['source_coverage'] for r in measured)/max(len(measured),1),
            'all_evidence_covered':sum(r['all_evidence_covered'] for r in measured),
            'latency':stats([r['latency_ms'] for r in values if 'latency_ms' in r])}
        for abstention in (False,True):
            subset=[r for r in measured if r['abstention_question']==abstention]
            result['datasets'][dataset]['abstention' if abstention else 'answerable']={
                'annotated_queries':len(subset),'mean_source_coverage':sum(r['source_coverage'] for r in subset)/max(len(subset),1),
                'all_evidence_covered':sum(r['all_evidence_covered'] for r in subset)}
    save(args.output/'summary.json',result)
    print(json.dumps(result,indent=2))


if __name__=='__main__':
    main()
