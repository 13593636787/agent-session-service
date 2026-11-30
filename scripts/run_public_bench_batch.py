#!/usr/bin/env python3
"""Serialize authorized pilot/full runs with checkpoints and bounded concurrency."""
import argparse
import json
from pathlib import Path
import signal
import subprocess
import sys
import time

from public_bench.runtime import save

ROOT = Path(__file__).resolve().parents[1]


def wait_for(run, deadline):
    while True:
        if time.monotonic() >= deadline:
            raise TimeoutError('batch_wall_budget_exhausted')
        state_file = run/'run-state.json'
        if state_file.exists():
            state = json.loads(state_file.read_text())
            if state['status'] == 'complete':
                return
            if state['status'] != 'running':
                raise RuntimeError('preceding_run_not_complete:' + run.name)
            if not Path(f"/proc/{state['pid']}").exists():
                raise RuntimeError('preceding_run_process_missing:' + run.name)
        time.sleep(5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--model-ready', type=Path, required=True)
    parser.add_argument('--after-run', type=Path, required=True)
    parser.add_argument('--output-root', type=Path, required=True)
    parser.add_argument('--max-wall-seconds', type=int, default=7*24*3600)
    args = parser.parse_args()
    root = args.output_root.resolve()
    root.mkdir(parents=True, exist_ok=True)
    state_file = root/'batch-state.json'
    deadline = time.monotonic() + args.max_wall_seconds
    child = None

    def stop(signum, frame):
        if child and child.poll() is None:
            child.send_signal(signal.SIGINT)
            try:
                child.wait(timeout=25)
            except subprocess.TimeoutExpired:
                child.terminate()
        save(state_file, {'status':'interrupted'})
        raise SystemExit(130)

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    try:
        save(state_file, {'status':'waiting', 'after':args.after_run.name, 'wall_budget_seconds':args.max_wall_seconds})
        wait_for(args.after_run.resolve(), deadline)
        previous = args.after_run.resolve()
        for suite in ('pilot','full'):
            run = root/suite
            save(state_file, {'status':'running','stage':suite,'run':str(run)})
            command = [sys.executable, str(ROOT/'scripts/run_public_bench.py'), '--dataset','both',
                '--suite',suite,'--model-ready',str(args.model_ready.resolve()),'--output',str(run),
                '--reuse-run',str(previous)]
            with (root/(suite+'.log')).open('ab') as log:
                child = subprocess.Popen(command,cwd=ROOT,stdout=log,stderr=log)
                try:
                    code = child.wait(timeout=max(1, deadline-time.monotonic()))
                except subprocess.TimeoutExpired:
                    child.send_signal(signal.SIGINT)
                    try:
                        child.wait(timeout=25)
                    except subprocess.TimeoutExpired:
                        child.terminate()
                        child.wait(timeout=10)
                    raise TimeoutError('batch_wall_budget_exhausted')
            subprocess.run([sys.executable,str(ROOT/'scripts/report_public_bench.py'),str(run)],check=False)
            if code:
                raise RuntimeError('stage_failed:' + suite)
            previous = run
        save(state_file, {'status':'complete'})
    except Exception as error:
        save(state_file, {'status':'budget_exhausted' if isinstance(error, TimeoutError) else 'blocked','error':str(error)})
        raise


if __name__ == '__main__':
    main()
