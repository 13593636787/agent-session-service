#!/usr/bin/env python3
"""Deterministic UDS model replay from captured real-Qwen public-memory responses."""
import argparse
import asyncio
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def canonical_existing(existing):
    return json.dumps(
        sorted(existing or [], key=lambda item: (str(item.get("category", "")), str(item.get("id", "")))),
        ensure_ascii=False,
        sort_keys=True,
    )


def load_replay(path):
    report = json.loads(path.read_text(encoding="utf-8"))
    by_request = {}
    for row in report["cases"]:
        case_input = row["_case"]["input"]
        key = (
            case_input["messages"][0]["content"],
            canonical_existing(case_input.get("existing_shared", [])),
        )
        if key in by_request:
            raise RuntimeError("duplicate replay request")
        by_request[key] = row
    return by_request


def original_message(body):
    messages = body.get("messages", [])
    if len(messages) < 2 or messages[0].get("role") != "system":
        raise RuntimeError("invalid_messages")
    original = json.loads(messages[1]["content"])
    return (
        original["messages"][0]["content"],
        canonical_existing(original.get("existing_shared", [])),
    )


def content_for(replay, body):
    key = original_message(body)
    row = replay.get(key)
    if row is None:
        raise KeyError("unmapped_message")
    attempts = row.get("attempts", [])
    attempt = sum(item.get("role") == "assistant" for item in body.get("messages", []))
    if attempt >= len(attempts):
        attempt = len(attempts) - 1
    content = attempts[attempt].get("content")
    if content is None:
        raise RuntimeError("missing_replay_content")
    return content, attempt


async def handle(replay, reader, writer):
    try:
        header = await reader.readuntil(b"\r\n\r\n")
        lines = header.decode("ascii").split("\r\n")
        headers = {}
        for line in lines[1:]:
            if line:
                key, value = line.split(":", 1)
                headers[key.lower()] = value.strip()
        length = int(headers.get("content-length", "0"))
        body = json.loads(await reader.readexactly(length))
        content, attempt = content_for(replay, body)
        case_message, _ = original_message(body)
        print(json.dumps({"replay_message": case_message, "attempt": attempt}, ensure_ascii=False), flush=True)
        payload = json.dumps({
            "choices": [{
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": content},
                "replay_attempt": attempt,
            }]
        }, ensure_ascii=False).encode()
        response = (
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n"
            + f"Content-Length: {len(payload)}\r\n\r\n".encode()
            + payload
        )
        writer.write(response)
        await writer.drain()
    except Exception as exc:
        payload = json.dumps({"error": str(exc)}).encode()
        writer.write(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nConnection: close\r\n"
            + f"Content-Length: {len(payload)}\r\n\r\n".encode()
            + payload
        )
        await writer.drain()
    finally:
        writer.close()
        await writer.wait_closed()


async def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--replay", type=Path, default=ROOT / "reports/public-memory-120-final.json")
    parser.add_argument("--socket", type=Path, required=True)
    parser.add_argument("--ready-file", type=Path, required=True)
    args = parser.parse_args()
    replay = load_replay(args.replay)
    if args.socket.exists():
        args.socket.unlink()
    server = await asyncio.start_unix_server(lambda r, w: handle(replay, r, w), path=args.socket, limit=256 * 1024)
    ready = {
        "status": "ready", "socket_path": str(args.socket),
        "endpoint": "/ugreen/v1/aiconsole/openai/chat/completions",
        "model": "Qwen3.5-4B-llm", "app_id": "synthetic-replay",
        "max_response_bytes": 131072, "source": str(args.replay),
    }
    args.ready_file.write_text(json.dumps(ready, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps(ready), flush=True)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main())
