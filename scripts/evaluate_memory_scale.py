#!/usr/bin/env python3
"""Sequential real-model lifecycle evaluation; no seeded memories in the write track.

Fixtures are synthetic. Only the disposable local database is written. Every
completed turn drains before the next: assertions measure maintenance, not ACKs.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time

from evaluate_live import ROOT, Live, stats

TIERS = ('profile', 'active', 'outdated')


def entries(state):
    return [item for tier in TIERS for item in state.get(tier, [])]


def text_of(items):
    return '\n'.join(item['text'] for item in items)


def size(items):
    return sum(len(item['text'].encode('utf-8')) + 1 for item in items)


def capacity_pressure_before_removal(before, after):
    """Reconstruct whole-row demotion; aggregate spare bytes are not fungible."""
    union={m['id']:dict(m) for m in entries(before)}
    union.update({m['id']:dict(m) for m in entries(after)})
    hot=[m for m in union.values() if m['tier']=='active']
    cold=[m for m in union.values() if m['tier']=='outdated']
    def last(m):
        u=m.get('usage',{})
        return max(m.get('created_at_ms',0),m.get('last_accessed_at_ms',0),u.get('last_recalled_at_ms') or 0)
    now=max((last(m) for m in union.values()),default=0)
    def rank(m):
        import math
        return (math.log(max(1,m.get('usage',{}).get('access_count',1)))-.1*((now-last(m))//86400000),last(m),m.get('created_at_ms',0),m['id'])
    while size(hot)>2048:
        item=min(hot,key=rank);hot.remove(item);cold.append(item)
    return size(cold)>10240 or len(union)>256


def checks(case, before, after, source_clauses):
    all_items = entries(after)
    current = after.get('profile', []) + after.get('active', [])
    selected = after.get(case.get('tier', 'active'), [])
    # Required facts can be split into several independently source-grounded entries.
    facts = [all(any(all(term in item['text'] for term in group) for item in selected)
                 for group in case.get('required', []))]
    known_sources = source_clauses + '\n' + '\n'.join(m['text'] + '\n' + m.get('evidence', '') for m in entries(before))
    results = {
        'profile_limit': len(after['profile']) <= 5 and size(after['profile']) <= 4096,
        'active_limit': size(after['active']) <= 2048,
        'outdated_limit': size(after['outdated']) <= 10240,
        'total_limit': len(all_items) <= 256,
        'required_facts': all(facts),
        'conflict_current': not any(term in text_of(current) for term in case.get('absent_current', [])),
        'forget_all_layers': not any(term in text_of(all_items) for term in case.get('absent_all', [])),
        'profile_domain': not any(term in text_of(after['profile']) for term in case.get('absent_profile', [])),
        'superseded_cold': all(item['tier'] == 'outdated' for item in all_items if item.get('superseded_by')),
        'evidence_provenance': all(bool(item.get('evidence')) and all(clause in known_sources for clause in item['evidence'].splitlines()) for item in all_items),
    }
    if 'max_entry_bytes' in case:
        results['concise_entries'] = all(len(m['text'].encode()) <= case['max_entry_bytes'] for m in all_items)
    if 'max_active_bytes' in case:
        results['concise_window'] = size(after['active']) <= case['max_active_bytes']
    if case.get('kind') == 'durable':
        # Independent new facts must not erase prior unrelated facts while both
        # windows still have room. This catches spurious dream conflicts, which
        # per-turn extraction checks alone cannot detect.
        old = [m for m in entries(before) if not m.get('superseded_by')]
        removed = [m for m in old if not any(m['id'] == new['id'] or m['text'] in new['text'] or m['text'] in new.get('evidence', '').splitlines() for new in all_items)]
        results['unpressured_old_facts_preserved'] = not removed or capacity_pressure_before_removal(before, after)
    if case.get('no_new'):
        results['noise_rejected'] = {(m['id'], m['text'], m['tier']) for m in entries(before)} == {(m['id'], m['text'], m['tier']) for m in all_items}
    if case.get('no_duplicate_increase'):
        def occurrences(state):
            return sum(all(term in m['text'] for term in case['required'][0])
                       for m in entries(state) if not m.get('superseded_by'))
        results['duplicate_not_increased'] = occurrences(after) <= occurrences(before)
    return results


def metrics(cases, recalls):
    keys = sorted({key for row in cases for key in row['checks']})
    result = {key: {'passed': sum(row['checks'].get(key) is True for row in cases),
                    'total': sum(key in row['checks'] for row in cases)} for key in keys}
    tp = sum(row['true_positive'] for row in recalls)
    returned = sum(row['returned'] for row in recalls)
    relevant = sum(row['relevant'] for row in recalls)
    # A lost positive has no stored target IDs, but is still a maintenance
    # failure, not a semantic negative. Keep its failure in overall metrics.
    negative = [row for row in recalls if not row['relevant'] and row.get('fact_present') is not False]
    result['recall'] = {
        'precision': tp / returned if returned else (1.0 if recalls else None),
        'recall': tp / relevant if relevant else None,
        'negative_false_positive_rate': sum(row['returned'] > 0 for row in negative) / len(negative) if negative else None,
        'degraded': sum(bool(row['degraded']) for row in recalls),
        'exact_sets': sum(row['correct'] for row in recalls), 'total': len(recalls),
        'missing_stored_positive': sum(row.get('fact_present') is False for row in recalls),
        'end_to_end_correct': sum(row.get('end_to_end_correct', row['correct']) for row in recalls),
        'latency_all': stats([row['elapsed_ms'] for row in recalls]),
        'latency_correct_non_degraded': stats([row['elapsed_ms'] for row in recalls if row['correct'] and not row['degraded']]),
    }
    return result


def recall(live, owner, query, expected, label, thread='recall-new-thread'):
    response, elapsed = live.call('uclaw', '/v1/memory/private/recall', {'thread_id': thread, 'query': query}, owner=owner)
    actual = {m['id'] for m in response.get('memories', [])}
    expected = set(expected)
    return {'id': label, 'query': query, 'expected': sorted(expected), 'actual': sorted(actual),
            'true_positive': len(actual & expected), 'returned': len(actual), 'relevant': len(expected),
            'correct': actual == expected, 'elapsed_ms': elapsed, 'degraded': response.get('degraded', False),
            'response': response}


def evaluate(args, model):
    from evaluate_live import service_config
    fixture = args.fixtures.read_bytes()
    cases = [json.loads(line) for line in fixture.decode().splitlines() if line.strip()]
    report = {'synthetic_only': True, 'track': 'sequential_api_writes_real_model', 'memory_seeding': False, 'active_byte_limit': 2048,
              'client_concurrency': 1, 'maintenance_workers': 1, 'proxy_concurrency_cap': 3,
              'fixture_sha256': hashlib.sha256(fixture).hexdigest(),
              'binary_sha256': hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              'planned_turns': len(cases), 'cases': [], 'recalls': [], 'transitions': [], 'blocked_streams': [],
              'test_only_failed_job_cancellation': args.continue_after_dead, 'interventions': [],
              'source_sha256': {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
                                for directory in ['src', 'prompts', 'config'] for p in sorted((ROOT/directory).rglob('*')) if p.is_file()}}
    def save():
        report['metrics'] = metrics(report['cases'], report['recalls'])
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
    with tempfile.TemporaryDirectory(prefix='asm-scale-') as temporary:
        directory = Path(temporary)
        prior = None
        if args.resume_report:
            prior = json.loads(args.resume_report.read_text())
            if prior['fixture_sha256'] != report['fixture_sha256'] or prior['binary_sha256'] != report['binary_sha256']:
                raise RuntimeError('resume_fixture_or_binary_mismatch')
            if [row['id'] for row in prior['cases']] != [c['id'] for c in cases[:len(prior['cases'])]]:
                raise RuntimeError('resume_requires_contiguous_prefix')
            with sqlite3.connect(args.resume_report.with_suffix('.sqlite')) as source, sqlite3.connect(directory/'session.sqlite') as target:
                source.backup(target)
            report['resumed_from'] = str(args.resume_report)
            report['cases'] = prior['cases']
            report['transitions'] = prior['transitions']
        def cancel_dead():
            # Fault-injection/recovery only: no memory rows are inserted or edited.
            with sqlite3.connect(directory/'session.sqlite') as db:
                dead = db.execute("SELECT id,turn_id,last_error FROM jobs WHERE state='dead'").fetchall()
                for ident, turn, error in dead:
                    db.execute("UPDATE jobs SET state='canceled',lease_until_ms=0 WHERE id=? AND state='dead'", (ident,))
                    report['interventions'].append({'job_id':ident,'turn_id':turn,'error':error,
                        'action':'test_only_cancel_dead_to_measure_later_turns'})
        if prior:
            if not args.continue_after_dead:
                raise RuntimeError('resume_requires_explicit_recovery_flag')
            cancel_dead()
        conf = directory/'service.toml'
        conf.write_text(service_config(directory, model).replace('workers = 2', 'workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process = subprocess.Popen([str(args.binary.resolve()), '--config', str(conf)], stdout=log, stderr=log)
            try:
                until = time.monotonic()+20
                while not (directory/'uclaw.sock').exists():
                    if process.poll() is not None or time.monotonic() > until:
                        raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                live = Live(directory, args.output)
                states, sources = {}, {}
                prefix = len(report['cases'])
                live.serial = prefix
                for case, row in zip(cases[:prefix], report['cases']):
                    states[case['stream']] = row['state']
                    sources[case['stream']] = sources.get(case['stream'], '')+'\n'+case['text']
                for index, case in enumerate(cases):
                    if index < prefix:
                        continue
                    stream = case['stream']
                    if stream in report['blocked_streams']:
                        continue
                    owner = 'scale-'+stream
                    thread = stream+'-'+str(index//20)
                    before = states.get(stream, {tier: [] for tier in TIERS})
                    sources[stream] = sources.get(stream, '')+'\n'+case['text']
                    started = time.monotonic()
                    turn = live.write('uclaw', thread, case['text'], answer='收到。', owner=owner)
                    jobs = live.settle('uclaw', thread, owner=owner, timeout=420)
                    after, _ = live.call('uclaw', '/v1/memory/private/state', {'thread_id': thread}, owner=owner)
                    result = checks(case, before, after, sources[stream])
                    result['maintenance_done'] = not jobs['counts'].get('dead', 0)
                    if not result['maintenance_done']:
                        if args.continue_after_dead:
                            cancel_dead()
                        else:
                            report['blocked_streams'].append(stream)
                    old_by_id = {m['id']: m for m in entries(before)}
                    new_by_id = {m['id']: m for m in entries(after)}
                    transition = {'case': case['id'], 'demoted': [ident for ident in old_by_id.keys() & new_by_id.keys()
                        if old_by_id[ident]['tier']=='active' and new_by_id[ident]['tier']=='outdated'],
                        'removed': sorted(old_by_id.keys()-new_by_id.keys()),
                        'new': sorted(new_by_id.keys()-old_by_id.keys())}
                    report['transitions'].append(transition)
                    row = {'id': case['id'], 'stream': stream, 'kind': case['kind'], 'text': case['text'],
                           'turn_id': turn, 'checks': result, 'passed': all(result.values()),
                           'maintenance_elapsed_ms': round((time.monotonic()-started)*1000,2),
                           'counts': {tier: len(after[tier]) for tier in TIERS},
                           'bytes': {tier: size(after[tier]) for tier in TIERS}, 'jobs': jobs, 'state': after}
                    report['cases'].append(row)
                    states[stream] = after
                    save()
                    print(json.dumps({'index': index+1, 'planned': len(cases), 'id': case['id'], 'passed': row['passed'],
                                      'failed': [k for k,v in result.items() if not v], 'bytes': row['bytes'],
                                      'elapsed_ms': row['maintenance_elapsed_ms']}), flush=True)
                # Recall against the accumulated, naturally maintained window.
                if 'bulk' in states:
                    state = states['bulk']
                    facts = [case for case in cases if case['kind']=='durable']
                    for case in facts[-8:]:
                        target = [m['id'] for m in entries(state) if not m.get('superseded_by')
                                  and all(term in m['text'] for term in case['required'][0])]
                        # Missing stored facts are maintenance failures, not recall positives.
                        query = '我之前说的'+case['topic']+'有什么安排和限制？'
                        row = recall(live, 'scale-bulk', query, target, 'natural_'+case['id'])
                        row['fact_present'] = bool(target)
                        row['end_to_end_correct'] = bool(target) and row['correct']
                        report['recalls'].append(row)
                        save()
                    for n, query in enumerate(['你好', '打开卧室灯', '什么是光合作用', '我之前的火星移民计划是什么？']):
                        report['recalls'].append(recall(live, 'scale-bulk', query, [], 'negative_'+str(n)))
                        save()
                    # Cold candidates were produced by actual capacity demotion, never manually seeded.
                    state, _ = live.call('uclaw', '/v1/memory/private/state', {'thread_id': 'cold'}, owner='scale-bulk')
                    cold = [m for m in state['outdated'] if not m.get('superseded_by')]
                    if cold:
                        target = cold[len(cold)//2]
                        fact = next((c for c in facts if all(t in target['text'] for t in c['required'][0])), None)
                        if fact:
                            query = '我之前说的'+fact['topic']+'有什么安排和限制？'
                            row = recall(live, 'scale-bulk', query, [target['id']], 'natural_cold_promotion')
                            after, _ = live.call('uclaw', '/v1/memory/private/state', {'thread_id': 'cold'}, owner='scale-bulk')
                            promoted = next((m for m in after['active'] if m['id']==target['id']), None)
                            row['promoted'] = promoted is not None
                            row['usage_recorded'] = bool(promoted and promoted['usage']['recall_count'] > target['usage']['recall_count'])
                            report['recalls'].append(row)
                            save()
                            # Select a different still-cold fact for context-only retrieval.
                            remaining_cold = [m for m in after['outdated'] if not m.get('superseded_by') and m['id'] != target['id']]
                            context_fact = next(((m,c) for m in remaining_cold for c in facts if all(t in m['text'] for t in c['required'][0])), None)
                            if not context_fact:
                                raise RuntimeError('context_cold_fixture_missing')
                            context_target, fact = context_fact
                            # A question adds context but should add no new memory.
                            thread='cold-context'
                            live.write('uclaw', thread, '你还记得我之前的'+fact['topic']+'吗？', owner='scale-bulk')
                            context_jobs = live.settle('uclaw', thread, owner='scale-bulk', timeout=420)
                            report['context_probe_jobs'] = context_jobs
                            if args.continue_after_dead:
                                cancel_dead()
                            state, _ = live.call('uclaw', '/v1/memory/private/state', {'thread_id': thread}, owner='scale-bulk')
                            target_ids=[m['id'] for m in entries(state) if not m.get('superseded_by') and all(t in m['text'] for t in fact['required'][0])]
                            context_row = recall(live,'scale-bulk','那件事有哪些安排和限制？',target_ids,'context_only',thread)
                            context_row['fact_present'] = bool(target_ids)
                            context_row['end_to_end_correct'] = bool(target_ids) and context_row['correct']
                            context_row['target_was_cold_before_query'] = any(m['id']==context_target['id'] for m in state['outdated'])
                            report['recalls'].append(context_row)
                            save()
                report['completed'] = len(report['cases']) == len(cases)
            except Exception as error:
                report['failure'] = {'type': type(error).__name__, 'message': str(error) if isinstance(error, RuntimeError) else 'evaluation_error'}
                report['completed'] = False
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
                database=directory/'session.sqlite'
                if database.exists():
                    with sqlite3.connect(database) as source, sqlite3.connect(args.output.with_suffix('.sqlite')) as target:
                        source.backup(target)
                save()
    report['passed'] = sum(row['passed'] for row in report['cases'])
    report['executed'] = len(report['cases'])
    report['maintenance_latency'] = stats([row['maintenance_elapsed_ms'] for row in report['cases']])
    return report


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready', type=Path, required=True)
    parser.add_argument('--resume-report', type=Path)
    parser.add_argument('--continue-after-dead', action='store_true', help='Record and cancel dead jobs only in the disposable test DB; never counted as natural success')
    parser.add_argument('--fixtures', type=Path, default=ROOT/'evaluation/memory_scale.jsonl')
    parser.add_argument('--binary', type=Path, default=ROOT/'target/release/ug-agent-sessiond')
    parser.add_argument('--output', type=Path, default=ROOT/'reports/memory-scale.json')
    args=parser.parse_args()
    os.umask(0o077)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report=evaluate(args,json.loads(args.model_ready.read_text()))
    args.output.write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    print(json.dumps({k:report.get(k) for k in ['completed','passed','executed','failure']}),flush=True)
    return 0 if report['completed'] and report['passed']==report['executed'] and all(r['correct'] for r in report['recalls']) else 1

if __name__=='__main__':
    raise SystemExit(main())
