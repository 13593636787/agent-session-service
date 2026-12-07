#!/usr/bin/env python3
"""Validate/export/score household voice fixtures or replay a fresh local service."""
import argparse
import json
from pathlib import Path

from family_voice.corpus import DEFAULT_DATA, inventory, load, probe_input, replay, rows, turns
from family_voice.scoring import summarize


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data', type=Path, default=DEFAULT_DATA)
    commands = parser.add_subparsers(dest='command', required=True)
    commands.add_parser('validate')
    review = commands.add_parser('review')
    review.add_argument('--history', required=True)
    review.add_argument('--output', type=Path, required=True)
    export = commands.add_parser('export')
    export.add_argument('--history', required=True)
    export.add_argument('--through-turn', type=int)
    export.add_argument('--output', type=Path, required=True)
    score = commands.add_parser('score')
    score.add_argument('--observations', type=Path, required=True)
    score.add_argument('--history', required=True)
    score.add_argument('--through-turn', type=int)
    score.add_argument('--output', type=Path, required=True)
    live = commands.add_parser('replay')
    live.add_argument('--history', required=True)
    live.add_argument('--through-turn', type=int)
    live.add_argument('--binary', type=Path, required=True)
    live.add_argument('--model-ready', type=Path, required=True)
    live.add_argument('--faketime', type=Path, required=True)
    live.add_argument('--output', type=Path, required=True)
    live.add_argument('--interval', type=float, default=2, help='Additional pause after each settled turn, 0..60s.')
    live.add_argument('--drain-timeout', type=int, default=360, help='Bounded background wait, 1..600s.')
    live.add_argument('--context-bytes', type=int, default=16384)
    args = parser.parse_args()
    manifest, histories, probes, checks = load(args.data)
    if args.command == 'validate':
        print(json.dumps({'counts': manifest['counts'], **inventory(histories, probes, checks)}, ensure_ascii=False, indent=2))
        return 0
    if args.history not in histories:
        parser.error('unknown history')
    if args.command == 'review':
        from family_voice.review import render
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with args.output.open('x', encoding='utf-8') as out:
            out.write(render(histories[args.history], probes, checks))
        return 0
    limit = args.through_turn if args.through_turn is not None else len(turns(histories[args.history]))
    if not 1 <= limit <= len(turns(histories[args.history])):
        parser.error('through-turn out of range')
    selected = [p for p in probes if p['history_id'] == args.history and p['after_turn'] <= limit]
    if args.command == 'replay':
        from family_voice.live import run
        if not 0 <= args.interval <= 60 or not 1 <= args.drain_timeout <= 600 or not 1 <= args.context_bytes <= 16384:
            parser.error('invalid bounded replay settings')
        for name in ('binary', 'model_ready', 'faketime'):
            if not getattr(args, name).is_file():
                parser.error(name + ' must exist')
        return run(args, manifest, histories[args.history], probes, checks)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    if args.command == 'export':
        value = {'history_id': args.history, 'through_turn': limit,
                 'events': list(replay(histories[args.history], limit)), 'queries': [probe_input(p) for p in selected]}
    else:
        value = summarize(selected, rows(args.observations))
    # Never overwrite the corpus or a previous frozen result.
    with args.output.open('x', encoding='utf-8') as out:
        json.dump(value, out, ensure_ascii=False, indent=2)
        out.write('\n')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
