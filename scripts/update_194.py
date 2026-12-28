"""Run on the existing 194 installation as its non-root owner (Python 3.11+)."""
from contextlib import closing
import fcntl
import hashlib
import os
from pathlib import Path
import pwd
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib


def require(ok, why):
    if not ok:
        raise SystemExit(why)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def db_check():
    with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True)) as db:
        version = db.execute('pragma user_version').fetchone()[0]
        require(version in (15, 16, 17), 'Unsupported database version: ' + str(version))
        require(db.execute('pragma application_id').fetchone()[0] == 1095978290, 'Database check failed: application_id')
        require(db.execute('pragma quick_check').fetchone()[0] == 'ok', 'Database check failed: quick_check')
        if version < 17:
            for table in ['dead_jobs', 'maintenance_notifications']:
                require(not db.execute('select 1 from ' + table + ' limit 1').fetchone(), 'Review queue not empty')
        else:
            require(db.execute("select 1 from sqlite_master where type='table' and name='maintenance_queues'").fetchone(), 'Database check failed: maintenance_queues')
        require(not db.execute("select 1 from jobs where state in ('dead','pending','running') limit 1").fetchone(), 'Jobs not drained')


def runtime_db_check():
    with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True)) as db:
        require(db.execute('pragma user_version').fetchone()[0] == 17, 'New database migration did not reach v17')
        require(db.execute('pragma application_id').fetchone()[0] == 1095978290, 'Database check failed: application_id')
        require(db.execute('pragma quick_check').fetchone()[0] == 'ok', 'Database check failed: quick_check')
        require(db.execute("select 1 from sqlite_master where type='table' and name='maintenance_queues'").fetchone(), 'Database check failed: maintenance_queues')


def start():
    subprocess.run(['/usr/bin/python3', 'start-session.py'], check=True)


def replace(path, content, mode):
    tmp = stage / (path.name + '.new')
    tmp.write_bytes(content)
    tmp.chmod(mode)
    tmp.replace(path)


def restore_database(archive):
    with tempfile.TemporaryDirectory(prefix='.restore-', dir=root) as folder:
        out = Path(folder) / 'data'
        out.mkdir(mode=0o700)
        with tarfile.open(archive, 'r:gz') as tar:
            names = [n for n in tar.getnames() if n.startswith('data/session.sqlite3')]
            require(names and set(names) <= {'data/session.sqlite3', 'data/session.sqlite3-wal', 'data/session.sqlite3-shm'}, 'Backup database files missing')
            for name in names:
                stream = tar.extractfile(name)
                require(stream is not None, 'Backup database member missing')
                (out / Path(name).name).write_bytes(stream.read())
        for current in database.parent.glob('session.sqlite3*'):
            current.unlink()
        for saved in out.glob('session.sqlite3*'):
            saved.replace(database.parent / saved.name)


os.umask(0o077)
root = Path.cwd()
require(not sys.flags.optimize and len(sys.argv) == 3, 'Usage: python3 update_194.py upload.XXXXXXXX/session-194.tar.gz SHA256')
require(root.name == 'agent_session_service' and root.parent.name == '@aiconsole' and root.stat().st_uid == os.getuid() != 0, 'Wrong directory or user')
lock = os.open(root, os.O_RDONLY)
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
package = Path(sys.argv[1]).resolve(strict=True)
require(package.parent.parent == root and package.parent.name.startswith('upload.') and digest(package) == sys.argv[2], 'Wrong package or SHA256')
config, launcher, database = root/'service.toml', root/'start-session.py', root/'data/session.sqlite3'
for path in [config, launcher, database, root/'releases', root/'run/pid']:
    require(path.resolve(strict=True) == path and path.stat().st_uid == os.getuid(), 'Unexpected path or owner')
pid = int(Path('run/pid').read_text())
proc = Path('/proc') / str(pid)
old = (proc/'exe').resolve(strict=True)
require(pid > 1 and old.name == 'ug-agent-sessiond' and old.parent.parent == root/'releases' and (proc/'cwd').resolve() == root, 'Wrong service PID')
require(set(p.name for p in old.parent.iterdir()) == {old.name, 'SHA256SUMS'}, 'Unknown release files')
old_sha = digest(old)
old_script, old_config = launcher.read_bytes(), config.read_bytes()
old_rel = str(old.relative_to(root))
require(old_script.count(old_rel.encode()) == old_script.count(old_sha.encode()) == 1, 'Unexpected launcher; review version pin')
ha_pid = int(subprocess.check_output(['systemctl','show','-p','MainPID','--value','ha_agent_serv.service']))
uids = [(Path('/proc')/str(ha_pid)).stat().st_uid, pwd.getpwnam('master-agent').pw_uid, pwd.getpwnam('uclaw').pw_uid]
require(uids[0] == 0 and len(set(uids)) == 3, 'Agent identities changed')
subprocess.run(['sudo','-n','true'], check=True)
require(shutil.disk_usage(root).free > 3 * sum(p.stat().st_size for p in Path('data').glob('session.sqlite3*')) + 100_000_000, 'Insufficient free space')
db_check()
with tempfile.TemporaryDirectory(prefix='.staging-', dir=root) as folder:
    stage = Path(folder)
    with tarfile.open(package, 'r:gz') as tar:
        entries = tar.getmembers()
        require(len(entries) == 3 and {m.name for m in entries} == {old.name,'service.example.toml','SHA256SUMS'}, 'Package contents changed')
        for m in entries:
            require(m.isfile() and m.size < 100_000_000, 'Unexpected archive member')
            (stage/m.name).write_bytes(tar.extractfile(m).read())
    exe = stage/old.name
    template = stage/'service.example.toml'
    sha = digest(exe)
    require((stage/'SHA256SUMS').read_text().splitlines() == [f'{sha}  {old.name}', f'{digest(template)}  service.example.toml'], 'Bad manifest')
    require(exe.read_bytes()[:6] == b'\x7fELF\x02\x01' and exe.read_bytes()[18:20] == b'\xb7\x00', 'Not ARM64')
    prior = tomllib.loads(old_config.decode())
    ids = iter(uids)
    text, count = re.subn(r'(?m)^allowed_uids\s*=\s*\[\d+\]$', lambda m: f'allowed_uids = [{next(ids)}]', template.read_text())
    cfg = tomllib.loads(text)
    require(count == 3 and cfg['agents'] == prior['agents'] and [a['agent_id'] for a in cfg['agents']] == ['ha_agent','master-agent','uclaw'], 'Review socket/UID changes')
    require([a['public_writer'] for a in cfg['agents']] == [False,True,False], 'Wrong public writer')
    require(cfg['database_path'] == prior['database_path'] == 'data/session.sqlite3' and Path(cfg['model']['socket_path']).is_socket(), 'Wrong database or model socket')
    for key in ['socket_path', 'endpoint', 'model', 'app_id', 'openid_env']:
        require(cfg['model'].get(key) == prior['model'].get(key), 'Model identity changed: ' + key)
    for key in ['enabled', 'host', 'public_key_env', 'secret_key_env', 'insecure_skip_verify']:
        require(cfg['langfuse'].get(key) == prior['langfuse'].get(key), 'Langfuse safety setting changed: ' + key)
    if sha == old_sha and cfg == prior:
        print('Already installed:', sha)
        sys.exit(0)
    stamp = time.strftime('%Y%m%d-%H%M%S')
    dest = root/'releases'/f'{stamp}-{sha[:8]}'
    backup = root/f'backup-session-{stamp}.tar.gz'
    new_rel = str((dest/old.name).relative_to(root))
    script = old_script.replace(old_rel.encode(), new_rel.encode()).replace(old_sha.encode(), sha.encode()).replace(b"'readyz'", b"'healthz?ready=true'")
    compile(script, str(launcher), 'exec')
    require(not dest.exists() and not backup.exists(), 'Target already exists')
    require(launcher.read_bytes() == old_script and config.read_bytes() == old_config, 'Configuration changed')
    print('Verified:', old_sha, '->', sha, 'UIDs:', uids, flush=True)
    require((proc/'exe').resolve(strict=True) == old and digest(proc/'exe') == old_sha, 'Process changed')
    os.kill(pid, signal.SIGTERM)
    for _ in range(300):
        if not (proc/'exe').exists():
            break
        time.sleep(.1)
    require(not (proc/'exe').exists(), 'Stop timeout; check current PID')
    try:
        db_check()
        with tarfile.open(backup, 'x:gz') as tar:
            for p in [old.parent, config, launcher, *database.parent.glob('session.sqlite3*')]:
                tar.add(p, arcname=str(p.relative_to(root)))
        with tarfile.open(backup, 'r:gz') as tar:
            for item in tar.getmembers():
                if item.isfile():
                    with tar.extractfile(item) as stream, open(item.name, 'rb') as original:
                        require(hashlib.file_digest(stream, 'sha256').digest() == hashlib.file_digest(original, 'sha256').digest(), 'Backup mismatch')
        print('Backup:', backup, flush=True)
        dest.mkdir(mode=0o700)
        exe.chmod(0o700)
        exe.replace(dest/old.name)
        (dest/'SHA256SUMS').write_text(f'{sha}  {old.name}\n')
        replace(config, text.encode(), 0o600)
        replace(launcher, script, 0o700)
        start()
        runtime_db_check()
    except BaseException:
        print('Update failed; restoring previous program and config', file=sys.stderr)
        if backup.exists():
            restore_database(backup)
        replace(config, old_config, 0o600)
        replace(launcher, old_script, 0o700)
        start()
        if dest.exists():
            shutil.rmtree(dest)
        raise
    running = Path('/proc') / Path('run/pid').read_text().strip() / 'exe'
    require(running.resolve() == dest/old.name and digest(running) == sha, 'Unexpected live program; keeping old release')
    for p in [old, old.parent/'SHA256SUMS']:
        p.unlink()
    old.parent.rmdir()
    print('Updated:', new_rel, 'SHA256:', sha)
