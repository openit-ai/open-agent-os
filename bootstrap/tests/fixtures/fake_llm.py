#!/usr/bin/env python3
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
"""Fake OpenAI-compatible provider for the Company LLM gateway smoke (ADR 0001 R4).

Usage: fake_llm.py NAME PORT STATE_DIR

POST /v1/chat/completions answers by the mode in STATE_DIR/NAME.mode (default `ok`):
`ok` (JSON with usage 10+5), `stream` (server-sent events; the last chunk carries usage when
the request asked for stream_options.include_usage), `503` and `429` (errors). Each request is
appended to STATE_DIR/NAME.log as one JSON line: model, the Authorization header, whether any
X-OAOS-* header arrived, stream options. Nothing else is served.
"""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NAME, PORT, STATE = sys.argv[1], int(sys.argv[2]), sys.argv[3]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):  # noqa: N802 - http.server interface
        length = int(self.headers.get('Content-Length') or 0)
        body = json.loads(self.rfile.read(length) or b'{}')
        mode_path = os.path.join(STATE, NAME + '.mode')
        mode = open(mode_path, encoding='utf-8').read().strip() if os.path.exists(mode_path) else 'ok'
        record = {
            'path': self.path,
            'model': body.get('model'),
            'authorization': self.headers.get('Authorization'),
            'oaos_headers': sorted(k for k in self.headers.keys() if k.lower().startswith('x-oaos')),
            'stream': bool(body.get('stream')),
            'include_usage': bool((body.get('stream_options') or {}).get('include_usage')),
            'messages': len(body.get('messages') or []),
        }
        with open(os.path.join(STATE, NAME + '.log'), 'a', encoding='utf-8') as log:
            log.write(json.dumps(record) + '\n')
        if self.path != '/v1/chat/completions':
            self.send_error(404)
            return
        if mode in ('503', '429'):
            payload = json.dumps({'error': {'message': 'unavailable'}}).encode()
            self.send_response(int(mode))
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if mode == 'stream' or body.get('stream'):
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            for piece in ('hello ', 'from ', NAME):
                chunk = {'object': 'chat.completion.chunk', 'model': body.get('model'),
                         'choices': [{'index': 0, 'delta': {'content': piece}}]}
                self.wfile.write(b'data: ' + json.dumps(chunk).encode() + b'\n\n')
                self.wfile.flush()
            if record['include_usage']:
                usage = {'object': 'chat.completion.chunk', 'choices': [],
                         'usage': {'prompt_tokens': 20, 'completion_tokens': 10, 'total_tokens': 30}}
                self.wfile.write(b'data: ' + json.dumps(usage).encode() + b'\n\n')
            self.wfile.write(b'data: [DONE]\n\n')
            return
        payload = json.dumps({
            'id': 'chatcmpl-fake', 'object': 'chat.completion', 'model': body.get('model'),
            'choices': [{'index': 0, 'message': {'role': 'assistant', 'content': 'hello from ' + NAME},
                         'finish_reason': 'stop'}],
            'usage': {'prompt_tokens': 10, 'completion_tokens': 5, 'total_tokens': 15},
        }).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


ThreadingHTTPServer(('127.0.0.1', PORT), Handler).serve_forever()
