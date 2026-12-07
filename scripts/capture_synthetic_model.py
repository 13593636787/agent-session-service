#!/usr/bin/env python3
"""Opt-in synthetic evaluation capture proxy. Never point production callers at it.
Stores model request/response bodies only; no auth headers or NAS credentials.
"""
import argparse
import http.server
import json
from pathlib import Path
import socketserver
import threading
import time
from evaluate_live import UDS

class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    allow_reuse_address=False
    daemon_threads=True


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--model-ready',type=Path,required=True)
    p.add_argument('--socket',type=Path,required=True)
    p.add_argument('--output',type=Path,required=True)
    p.add_argument('--ready-file',type=Path,required=True)
    a=p.parse_args();model=json.loads(a.model_ready.read_text())
    log_lock=threading.Lock()
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            length=int(self.headers.get('content-length','0'))
            if not 0<length<=262144:self.send_error(413);return
            body=json.loads(self.rfile.read(length))
            connection=UDS(model['socket_path'],150)
            started=time.monotonic()
            try:
                connection.request('POST',model['endpoint'],json.dumps(body,ensure_ascii=False).encode(),{'content-type':'application/json'})
                response=connection.getresponse();status=response.status
                raw=response.read(4*1024*1024+1)
                if len(raw)>4*1024*1024:raise RuntimeError('response_limit')
            finally:connection.close()
            elapsed=round((time.monotonic()-started)*1000,2)
            # Preserve the exact wire response; JSON reserialization can hide
            # duplicate keys or other transport-level decoding failures.
            record=json.dumps({'request':body,'raw_response':raw.decode('utf-8',errors='replace'),'status':status,'elapsed_ms':elapsed},ensure_ascii=False)+'\n'
            with log_lock, a.output.open('a') as log:
                log.write(record)
                log.flush()
            self.send_response(status);self.send_header('content-type','application/json');self.send_header('content-length',str(len(raw)));self.end_headers();self.wfile.write(raw)
        def log_message(self,*args):pass
    if a.socket.exists():raise RuntimeError('socket_exists')
    try:
        with Server(str(a.socket),Handler) as server:
            a.socket.chmod(0o600)
            copied={**model,'socket_path':str(a.socket)}
            a.ready_file.write_text(json.dumps(copied)+'\n')
            a.ready_file.chmod(0o600)
            print('synthetic capture ready',flush=True)
            server.serve_forever()
    finally:
        a.socket.unlink(missing_ok=True);a.ready_file.unlink(missing_ok=True)

if __name__=='__main__':main()
