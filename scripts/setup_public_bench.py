#!/usr/bin/env python3
"""Download pinned authors' datasets/scorers and install local eval dependencies."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]


def digest(path):
    result = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024*1024), b''):
            result.update(block)
    return result.hexdigest()


def download(url, path, expected=None):
    if path.exists() and expected and digest(path) == expected:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_suffix(path.suffix + '.part')
    with urllib.request.urlopen(url, timeout=90) as src, temp.open('wb') as dest:
        shutil.copyfileobj(src, dest)
    if expected and digest(temp) != expected:
        raise RuntimeError('source_hash_mismatch:' + path.name)
    temp.replace(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data', type=Path, default=ROOT/'data/benchmarks')
    parser.add_argument('--mirror', action='store_true', help='Use the locked HF mirror with identical SHA-256')
    args = parser.parse_args()
    os.umask(0o077)
    lock = json.loads((ROOT/'scripts/public_bench/sources.lock.json').read_text())
    for entry in lock['files']:
        url = entry.get('mirror', entry['url']) if args.mirror else entry['url']
        download(url, args.data/entry['path'], entry['sha256'])
        print('verified', entry['path'], flush=True)
    repo = lock['repositories']['libfaketime']
    archive = args.data/'libfaketime-source.tar.gz'
    download(f"https://codeload.github.com/{repo['repo']}/tar.gz/{repo['commit']}", archive)
    destination = args.data/'libfaketime'
    with tarfile.open(archive) as stream:
        for member in stream.getmembers():
            parts = Path(member.name).parts[1:]
            if not member.isfile() or not parts:
                continue
            path = destination.joinpath(*parts)
            if not path.resolve().is_relative_to(destination.resolve()):
                raise RuntimeError('unsafe_archive_path')
            path.parent.mkdir(parents=True, exist_ok=True)
            with stream.extractfile(member) as src, path.open('wb') as out:
                shutil.copyfileobj(src, out)
    subprocess.run(['make', '-C', str(destination/'src'), 'all', '-j2'], check=True)
    # Bootstrap is confined to data/, never install into the host Python.
    pip = args.data/'pip.pyz'
    if not pip.exists():
        download('https://bootstrap.pypa.io/pip/pip.pyz', pip)
    subprocess.run([sys.executable, str(pip), 'install', '--target', str(args.data/'python'),
                    '-r', str(ROOT/'scripts/public_bench/requirements.txt')], check=True)
    print('Public benchmark environment ready', flush=True)


if __name__ == '__main__':
    main()
