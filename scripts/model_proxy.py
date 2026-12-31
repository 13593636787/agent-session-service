#!/usr/bin/env python3
"""Transient local UDS model proxy. No NAS files, services or memories are changed.

Credentials are read only from an existing ignored env file. A trusted business
OpenID is resolved remotely and retained in memory; it is never logged/written.
"""
import argparse
import asyncio
import json
import os
from pathlib import Path
import shlex
import signal
import sys
import tempfile
import time


def read_env(path):
    result = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        parsed = shlex.split(value, comments=True)
        result[key.strip()] = " ".join(parsed)
    return result


DISCOVER = r'''
import json,os,pwd,re,subprocess,sys
from pathlib import Path
owner=sys.stdin.readline().strip()
entry=pwd.getpwnam(owner)
if entry.pw_uid==0: raise SystemExit(2)
fields={}
for unit in ('ha_agent_serv.service','ha-agent.service'):
 p=subprocess.run(['systemctl','show',unit,'-p','MainPID','--value'],capture_output=True,text=True,timeout=10).stdout.strip()
 if not p.isdigit() or int(p)<=0: continue
 argv=Path('/proc/'+p+'/cmdline').read_bytes().decode().split('\0')
 if '--config' not in argv: continue
 path=(Path(os.readlink('/proc/'+p+'/cwd'))/argv[argv.index('--config')+1]).resolve()
 section=''
 for line in path.read_text().splitlines():
  line=line.strip()
  if line.startswith('['): section=line
  if section=='[dependencies.model]':
   m=re.match(r'(name|socket|endpoint|app_id)\s*=\s*"([^\"]*)"',line)
   if m: fields[m[1]]=m[2]
 if fields: break
if not all(k in fields for k in ['socket','endpoint','name']): raise SystemExit(3)
r=subprocess.run(['sudo','-n','-u',owner,'--','/usr/bin/cli-loader','-get-openid'],capture_output=True,text=True,timeout=15)
if r.returncode or not r.stdout.strip(): raise SystemExit(4)
fields['openid']=r.stdout.strip()
print(json.dumps(fields))
'''

FORWARD = r'''
import http.client,json,socket,sys
data=json.load(sys.stdin)
class UDS(http.client.HTTPConnection):
 def connect(self):
  self.sock=socket.socket(socket.AF_UNIX)
  self.sock.settimeout(self.timeout)
  self.sock.connect(data['socket'])
conn=UDS('localhost',timeout=data['timeout'])
try:
 headers={'content-type':'application/json','x-openid':data['openid'],'connection':'close'}
 if data.get('app_id'): headers['x-ugreen-app-id']=data['app_id']
 if data['body'].get('stream'): headers['accept']='text/event-stream'
 conn.request('POST',data['endpoint'],body=json.dumps(data['body'],ensure_ascii=False).encode(),headers=headers)
 response=conn.getresponse()
 ct=response.getheader('Content-Type') or ('text/event-stream' if data['body'].get('stream') else 'application/json')
 if data['body'].get('stream') or 'text/event-stream' in ct.lower():
  head=('HTTP/1.1 '+str(response.status)+' Response\r\nContent-Type: '+ct+'\r\nConnection: close\r\n\r\n').encode()
  sys.stdout.buffer.write(head)
  sys.stdout.buffer.flush()
  total=0
  while True:
   chunk=response.read1(1024) if hasattr(response,'read1') else response.read(1024)
   if not chunk: break
   total+=len(chunk)
   if total>8388608: raise SystemExit(5)
   sys.stdout.buffer.write(chunk)
   sys.stdout.buffer.flush()
 else:
  body=response.read(4194305)
  if len(body)>4194304: raise SystemExit(5)
  head=('HTTP/1.1 '+str(response.status)+' Response\r\nContent-Type: '+ct+'\r\nConnection: close\r\nContent-Length: '+str(len(body))+'\r\n\r\n').encode()
  sys.stdout.buffer.write(head+body)
  sys.stdout.buffer.flush()
except BrokenPipeError:
 pass
finally: conn.close()
'''


class Proxy:
    def __init__(self, args, values, control):
        self.args, self.values, self.control = args, values, control
        self.destination = values["HA_A35_TARGET_SSH_USER"] + "@" + values["HA_A35_TARGET_HOST"]
        self.ssh = ["ssh", "-T", "-S", str(control), "-p", values.get("HA_A35_TARGET_SSH_PORT") or "22",
                    "-o", "ConnectTimeout=8", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2",
                    "-o", "NumberOfPasswordPrompts=1", "-o", "LogLevel=ERROR",
                    "-o", "StrictHostKeyChecking=accept-new", "-o", "UserKnownHostsFile=" + str(args.known_hosts)]
        if values.get("HA_A35_TARGET_SSH_KEY_PATH"):
            self.ssh += ["-i", values["HA_A35_TARGET_SSH_KEY_PATH"]]
        self.env = dict(os.environ, SSH_ASKPASS=str(Path(__file__).resolve()),
                        SSH_ASKPASS_REQUIRE="force", DISPLAY=os.environ.get("DISPLAY", ":0"),
                        SESSION_PROXY_ASKPASS="1", SESSION_PROXY_ENV_PATH=str(args.env_file))
        self.tasks, self.processes = set(), set()
        self.capacity = asyncio.Semaphore(4)
        self.contract = None
        self.master = None
        self.master_lock = asyncio.Lock()

    async def command(self, argv, data=b"", timeout=30):
        proc = await asyncio.create_subprocess_exec(*argv, stdin=asyncio.subprocess.PIPE,
                    stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
                    env=self.env, start_new_session=True)
        self.processes.add(proc)
        try:
            output, _ = await asyncio.wait_for(proc.communicate(data), timeout)
            if proc.returncode:
                raise RuntimeError("ssh_operation_failed")
            return output
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
            self.processes.discard(proc)

    async def connect(self):
        self.master = await asyncio.create_subprocess_exec(*self.ssh, "-M", "-N", self.destination,
                    stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
                    stderr=asyncio.subprocess.DEVNULL, env=self.env, start_new_session=True)
        until = time.monotonic() + 20
        while time.monotonic() < until:
            if self.master.returncode is not None:
                raise RuntimeError("ssh_master_failed")
            try:
                await self.command([*self.ssh, "-O", "check", self.destination], timeout=2)
                break
            except (RuntimeError, asyncio.TimeoutError):
                await asyncio.sleep(0.2)
        else:
            raise RuntimeError("ssh_master_timeout")
        owner = self.values.get("HA_TEST_OWNER_ACCOUNT", "")
        if not owner or "\n" in owner:
            raise RuntimeError("missing_business_owner")
        command = "sudo -n python3 -c " + shlex.quote(DISCOVER)
        raw = await self.command([*self.ssh, self.destination, command], (owner + "\n").encode(), timeout=45)
        self.contract = json.loads(raw)
        if not all(self.contract.get(k) for k in ["socket", "endpoint", "name", "openid"]):
            raise RuntimeError("invalid_model_contract")

    async def _terminate_master_unlocked(self):
        master = getattr(self, "master", None)
        self.master = None
        if master and master.returncode is None:
            master.terminate()
            try:
                await asyncio.wait_for(master.wait(), 2)
            except asyncio.TimeoutError:
                master.kill()
                try:
                    await asyncio.wait_for(master.wait(), 2)
                except asyncio.TimeoutError:
                    pass
        try:
            self.control.unlink(missing_ok=True)
        except Exception:
            pass

    async def ensure_master(self):
        async with self.master_lock:
            alive = self.master is not None and self.master.returncode is None
            if alive:
                try:
                    await self.command([*self.ssh, "-O", "check", self.destination], timeout=4)
                    return
                except Exception:
                    pass
            await self._terminate_master_unlocked()
            await self.connect()

    async def handle(self, reader, writer):
        task = asyncio.current_task()
        self.tasks.add(task)
        try:
            await asyncio.wait_for(self.forward(reader, writer), self.args.timeout)
        except (Exception, asyncio.CancelledError):
            try:
                body = b'{"error":"model_proxy_unavailable"}'
                writer.write(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Length: "
                             + str(len(body)).encode() + b"\r\n\r\n" + body)
                await writer.drain()
            except Exception:
                pass
        finally:
            writer.close()
            try:
                await writer.wait_closed()
            except (BrokenPipeError, ConnectionResetError):
                pass
            self.tasks.discard(task)

    async def forward(self, reader, writer):
        async with self.capacity:
            await self.ensure_master()
            header = await reader.readuntil(b"\r\n\r\n")
            if len(header) > 16384:
                raise RuntimeError("request_header_limit")
            lines = header.decode("ascii").split("\r\n")
            if lines[0].split()[:2] != ["POST", self.contract["endpoint"]]:
                raise RuntimeError("invalid_endpoint")
            headers = {}
            for line in lines[1:]:
                if not line:
                    continue
                key, value = line.split(":", 1)
                key = key.lower()
                if key in headers:
                    raise RuntimeError("duplicate_header")
                headers[key] = value.strip()
            length = int(headers.get("content-length", "0"))
            if not 0 < length <= 256 * 1024 or "transfer-encoding" in headers:
                raise RuntimeError("request_body_limit")
            body = json.loads(await reader.readexactly(length))
            if body.get("model") != self.contract["name"]:
                raise RuntimeError("invalid_model_request")
            payload = {**self.contract, "body": body, "timeout": self.args.timeout}
            command = "sudo -n python3 -c " + shlex.quote(FORWARD)
            proc = await asyncio.create_subprocess_exec(
                *self.ssh, self.destination, command,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.DEVNULL,
                env=self.env,
                start_new_session=True,
            )
            self.processes.add(proc)
            assert proc.stdin is not None and proc.stdout is not None
            proc.stdin.write(json.dumps(payload, ensure_ascii=False).encode())
            await proc.stdin.drain()
            proc.stdin.close()

            async def pump():
                sent_any = False
                while True:
                    chunk = await proc.stdout.read(4096)
                    if not chunk:
                        break
                    sent_any = True
                    writer.write(chunk)
                    await writer.drain()
                rc = await proc.wait()
                if rc == 255:
                    self.master = None
                if rc != 0 and not sent_any:
                    raise RuntimeError("ssh_operation_failed")

            operation = asyncio.create_task(pump())
            disconnected = asyncio.create_task(reader.read(1))
            try:
                completed, _ = await asyncio.wait(
                    [operation, disconnected],
                    return_when=asyncio.FIRST_COMPLETED,
                    timeout=self.args.timeout + 15,
                )
                if not completed:
                    self.master = None
                    raise RuntimeError("ssh_forward_timeout")
                if operation not in completed:
                    raise RuntimeError("caller_disconnected")
                operation.result()
            finally:
                for pending in [operation, disconnected]:
                    if not pending.done():
                        pending.cancel()
                await asyncio.gather(operation, disconnected, return_exceptions=True)
                if proc.returncode is None:
                    proc.kill()
                    try:
                        await asyncio.wait_for(proc.wait(), 3)
                    except asyncio.TimeoutError:
                        pass
                self.processes.discard(proc)

    async def close(self):
        for task in tuple(self.tasks):
            task.cancel()
        await asyncio.gather(*self.tasks, return_exceptions=True)
        master = getattr(self, "master", None)
        if master and master.returncode is None:
            master.terminate()
            try:
                await asyncio.wait_for(master.wait(), 3)
            except asyncio.TimeoutError:
                master.kill()
                await master.wait()


async def run(args):
    os.umask(0o077)
    args.socket.parent.mkdir(parents=True, exist_ok=True)
    args.known_hosts.parent.mkdir(parents=True, exist_ok=True)
    if args.socket.exists():
        raise RuntimeError("socket_already_exists")
    with tempfile.TemporaryDirectory(prefix="session-model-") as directory:
        proxy = Proxy(args, read_env(args.env_file), Path(directory) / "control")
        try:
            await proxy.connect()
            server = await asyncio.start_unix_server(proxy.handle, path=args.socket, limit=16384)
            args.socket.chmod(0o600)
            ready = {"socket_path": str(args.socket), "endpoint": proxy.contract["endpoint"],
                     "model": proxy.contract["name"], "app_id": proxy.contract.get("app_id"),
                     "openid_env": None, "max_response_bytes": 262144}
            if args.ready_file:
                args.ready_file.write_text(json.dumps(ready, indent=2) + "\n")
                args.ready_file.chmod(0o600)
            print(json.dumps({"status":"ready", "socket_path":str(args.socket)}), flush=True)
            stop = asyncio.Event()
            loop = asyncio.get_running_loop()
            for sig in [signal.SIGTERM, signal.SIGINT]:
                loop.add_signal_handler(sig, stop.set)
            async with server:
                await stop.wait()
        finally:
            await proxy.close()
            args.socket.unlink(missing_ok=True)
            if args.ready_file:
                args.ready_file.unlink(missing_ok=True)


def main():
    if os.environ.get("SESSION_PROXY_ASKPASS") == "1":
        value = read_env(Path(os.environ["SESSION_PROXY_ENV_PATH"]))
        sys.stdout.write(value.get("HA_A35_TARGET_SSH_PASSWORD", "") + "\n")
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env-file", type=Path, required=True)
    parser.add_argument("--socket", type=Path, required=True)
    parser.add_argument("--ready-file", type=Path)
    parser.add_argument("--known-hosts", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=90)
    args = parser.parse_args()
    if not args.socket.is_absolute() or not 1 <= args.timeout <= 180:
        parser.error("absolute socket path and timeout 1..180 required")
    try:
        asyncio.run(run(args))
    except Exception as error:
        # Never print arbitrary SSH/model errors: they may contain credentials.
        print(json.dumps({"status":"failed", "error_type":type(error).__name__}), file=sys.stderr)
        raise SystemExit(1)


if __name__ == "__main__":
    main()
