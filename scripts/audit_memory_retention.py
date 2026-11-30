#!/usr/bin/env python3
"""Audit fixed historical fact groups in stored text, independently of provenance.

This supplements per-turn extraction checks. It never regards an evidence string
as proof that a compacted memory still contains the corresponding fact. Pressure
removals are separated from unexplained loss, not claimed as verified eviction.
"""
import argparse
import json
from pathlib import Path
from evaluate_memory_scale import capacity_pressure_before_removal, entries


def contains(state, groups):
    live = [item for item in entries(state) if not item.get('superseded_by')]
    return all(any(all(term in item['text'] for term in group) for item in live) for group in groups)


def audit(report, fixtures):
    cases = {case['id']: case for case in fixtures}
    tracked, previous, events = {}, {}, []
    checks, retained = 0, 0
    for row in report['cases']:
        case = cases[row['id']]
        stream = case['stream']
        state = row['state']
        before = previous.get(stream, {tier: [] for tier in ['profile', 'active', 'outdated']})
        facts = tracked.setdefault(stream, {})
        # Only explicitly independent durable facts enter this audit. Fixtures
        # must not label a later correction/forgetting of those facts as durable.
        # The standard scale corpus changes a separate plan, not these facts.
        for ident, fact in facts.items():
            present = contains(state, fact['groups'])
            checks += 1
            retained += present
            if fact['present'] and not present:
                pressure = capacity_pressure_before_removal(before, state)
                events.append({'at': row['id'], 'fact': ident,
                               'classification': 'capacity_pressure_unverified' if pressure else 'unexplained_loss',
                               'required': fact['groups']})
            fact['present'] = present
        if case['kind'] == 'durable':
            present = contains(state, case['required'])
            facts[case['id']] = {'groups': case['required'], 'present': present}
            if not present:
                events.append({'at': row['id'], 'fact': case['id'], 'classification': 'missing_at_extraction',
                               'required': case['required']})
        previous[stream] = state
    return {'scope': 'independent_durable_fixture_facts',
            'oracle': 'fixed_literal_groups; paraphrases require separate semantic review',
            'source_rows': len(report['cases']),
            'tracked_facts': sum(len(f) for f in tracked.values()),
            'fact_state_checks': checks, 'retained_fact_states': retained,
            'final_retained_facts': sum(f['present'] for fs in tracked.values() for f in fs.values()),
            'events': events, 'unexplained_losses': sum(e['classification']=='unexplained_loss' for e in events),
            'pressure_removals_unverified': sum(e['classification']=='capacity_pressure_unverified' for e in events),
            'missing_at_extraction': sum(e['classification']=='missing_at_extraction' for e in events)}


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('report', type=Path)
    p.add_argument('--fixtures', type=Path, default=Path(__file__).resolve().parents[1]/'evaluation/memory_scale.jsonl')
    p.add_argument('--output', type=Path, required=True)
    args = p.parse_args()
    result = audit(json.loads(args.report.read_text()), [json.loads(line) for line in args.fixtures.read_text().splitlines() if line.strip()])
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2)+'\n')
    raise SystemExit(int(bool(result['unexplained_losses'] or result['missing_at_extraction'])))
