#!/usr/bin/env python3
"""Serial real-Qwen calendar API probe; synthetic SQL fixtures, not extraction proof."""
import argparse
from datetime import datetime, timedelta
import hashlib
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import tempfile
import time
from zoneinfo import ZoneInfo
from evaluate_live import ROOT, Live, service_config, stats


def seed(path, anchor):
    today = anchor.replace(hour=12, minute=0, second=0, microsecond=0)
    monday = today - timedelta(days=today.weekday() + 7)
    previous_month = today.replace(day=1) - timedelta(days=1)
    rows = [
        ('week-mon', monday, '松涛项目预算为三百元。'),
        ('week-fri', monday + timedelta(days=4), '松涛项目预算调整为五百元。'),
        ('this-week', monday + timedelta(days=7), '松涛项目预算调整为七百元。'),
        ('month-five', previous_month.replace(day=5), '海棠项目发票归档在蓝色文件夹。'),
        ('month-six', previous_month.replace(day=6), '海棠项目发票归档在绿色文件夹。'),
    ]
    owner = 'usr:' + hashlib.sha256(b'synthetic-owner').hexdigest()
    with sqlite3.connect(path) as db:
        db.executescript((ROOT / 'src/schema.sql').read_text())
        for ident, stamp, content in rows:
            ms = int(stamp.timestamp() * 1000)
            db.execute('INSERT INTO turns VALUES(?,?,?,?,?,?,?,0,4,1,0)',
                       (owner, 'synthetic-home', 'calendar', 'uclaw', ident, ms, ms + 3))
            for ordinal, (role, text) in enumerate([
                    ('user', content), ('assistant', '正在核对记录。'),
                    ('tool', '记录核对完成。'), ('assistant', '已确认该记录。')]):
                cursor = db.execute('INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,final_message,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
                                    (owner, 'synthetic-home', 'calendar', 'uclaw', ident,
                                     ident + str(ordinal), ordinal, role, text, text.lower(),
                                     int(ordinal == 3), ms + ordinal))
            db.execute('UPDATE turns SET last_seq=? WHERE turn_id=?', (cursor.lastrowid, ident))
    return [{'turn_id': ident, 'local_date': stamp.date().isoformat()} for ident, stamp, _ in rows]


def run(args):
    cases = [json.loads(line) for line in args.fixtures.read_text().splitlines() if line.strip()]
    anchor = datetime.now(ZoneInfo('Asia/Shanghai'))
    report = {'track': 'seeded_calendar_retrieval', 'synthetic_only': True,
              'client_concurrency': 1, 'timezone': 'Asia/Shanghai',
              'anchor_date': anchor.date().isoformat(),
              'binary_sha256': hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              'fixture_sha256': hashlib.sha256(args.fixtures.read_bytes()).hexdigest(),
              'samples': []}
    with tempfile.TemporaryDirectory(prefix='asm-calendar-') as tmp:
        directory = Path(tmp)
        report['seed_dates'] = seed(directory / 'session.sqlite', anchor)
        config = directory / 'service.toml'
        config.write_text(service_config(directory, json.loads(args.model_ready.read_text())).replace('workers = 2', 'workers = 1'))
        with args.output.with_suffix('.log').open('wb') as log:
            process = subprocess.Popen([str(args.binary.resolve()), '--config', str(config)], stdout=log, stderr=log)
            try:
                until = time.monotonic() + 20
                while not (directory / 'uclaw.sock').exists():
                    if process.poll() is not None or time.monotonic() > until:
                        raise RuntimeError('service_start_failed')
                    time.sleep(.1)
                live = Live(directory, args.output)
                for case in cases:
                    if datetime.now(ZoneInfo('Asia/Shanghai')).date() != anchor.date():
                        raise RuntimeError('date_changed_during_evaluation')
                    body = {'thread_id': case.get('thread', 'calendar'), 'query': case['query'], **case.get('options', {})}
                    row = {'id': case['id'], 'expected': case['expected']}
                    started = time.monotonic()
                    try:
                        value, elapsed = live.call('uclaw', '/v1/context/private/search', body, case.get('owner', 'synthetic-owner'))
                        messages = value['messages']
                        actual = sorted({message['turn_id'] for message in messages})
                        size = sum(len(message['content'].encode()) for message in messages)
                        complete = all([m['ordinal'] for m in messages if m['turn_id'] == ident] == [0, 1, 2, 3] for ident in actual)
                        correct = (actual == sorted(case['expected']) and complete
                                   and messages == sorted(messages, key=lambda m: (m['created_at_ms'], m['seq']))
                                   and size == value['content_bytes'] and size <= body.get('max_bytes', 4096)
                                   and len(actual) <= body.get('max_turns', 10)
                                   and all('created_at' in m for m in messages))
                        if 'date_term' in case:
                            correct &= value.get('plan', {}).get('date_term') == case['date_term']
                        row.update(actual=actual, correct=correct, degraded=value.get('degraded', False), elapsed_ms=elapsed, response=value)
                    except Exception as exc:
                        row.update(correct=False, degraded=True, elapsed_ms=round((time.monotonic()-started)*1000, 2), error=type(exc).__name__)
                    report['samples'].append(row)
                    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
                    print(json.dumps({k: row[k] for k in ('id', 'correct', 'degraded', 'elapsed_ms')}), flush=True)
                    time.sleep(.25)
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
    rows = report['samples']
    report['metrics'] = {'samples': len(rows), 'correct': sum(r['correct'] for r in rows),
                         'degraded': sum(r['degraded'] for r in rows),
                         'latency_all': stats([r['elapsed_ms'] for r in rows])}
    report['passed'] = all(r['correct'] and not r['degraded'] for r in rows)
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + '\n')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready', type=Path, required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--fixtures', type=Path, default=ROOT/'evaluation/context_calendar_poc.jsonl')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    os.umask(0o077)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    raise SystemExit(run(args))
