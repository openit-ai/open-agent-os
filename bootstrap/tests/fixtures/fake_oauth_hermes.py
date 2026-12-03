#!/usr/bin/env python3
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
"""Local fake OAuth provider and Hermes webhook receiver for the ADR 0001 R5 smoke.

Usage: fake_oauth_hermes.py PORT STATE_DIR CLIENT_ID CLIENT_SECRET HERMES_SECRET

OAuth (what a real provider does after the browser consent):
  POST /admin/code  JSON {code, challenge, sub, hd, expires_in}: the consent the browser would
                    have given (the smoke reads code_challenge from the console's redirect).
  POST /token       form: authorization_code (client credentials, redirect_uri, PKCE S256
                    verifier checked against the registered challenge, code used once) or
                    refresh_token. Issues random access/refresh tokens.
  GET  /userinfo    Bearer access token -> {sub, hd} of its consent, else 401.
Hermes webhook (generic V2 signature, X-Webhook-Timestamp within 300 s):
  POST /p/<profile>/webhooks/<route>  verifies the signature, records the delivery; answers
                    the status in STATE_DIR/hermes.status (default 200).
Every request is appended to STATE_DIR/calls.log (no token values).
"""
import base64
import hashlib
import hmac
import json
import os
import secrets
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs

PORT, STATE, CLIENT_ID, CLIENT_SECRET, HERMES_SECRET = (
    int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5])
CODES, ACCESS, REFRESH = {}, {}, {}


def log(entry):
    with open(os.path.join(STATE, 'calls.log'), 'a', encoding='utf-8') as handle:
        handle.write(json.dumps(entry, sort_keys=True) + '\n')


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def reply(self, status, payload):
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def body(self):
        return self.rfile.read(int(self.headers.get('Content-Length') or 0))

    def issue(self, consent):
        access, refresh = 'ya29.' + secrets.token_urlsafe(24), '1//' + secrets.token_urlsafe(24)
        ACCESS[access] = consent
        REFRESH[refresh] = consent
        with open(os.path.join(STATE, 'issued.log'), 'a', encoding='utf-8') as handle:
            handle.write(json.dumps({'access': access, 'refresh': refresh, 'sub': consent['sub']}) + '\n')
        return {'access_token': access, 'refresh_token': refresh, 'token_type': 'Bearer',
                'expires_in': consent.get('expires_in', 3599), 'scope': 'gmail.readonly openid email'}

    def do_POST(self):  # noqa: N802 - http.server interface
        raw = self.body()
        if self.path == '/admin/code':
            consent = json.loads(raw)
            CODES[consent['code']] = consent
            self.reply(200, {'ok': True})
            return
        if self.path == '/token':
            form = {k: v[-1] for k, v in parse_qs(raw.decode()).items()}
            entry = {'path': '/token', 'grant_type': form.get('grant_type'),
                     'client_ok': form.get('client_id') == CLIENT_ID and form.get('client_secret') == CLIENT_SECRET,
                     'redirect_uri': form.get('redirect_uri')}
            if not entry['client_ok']:
                log(entry)
                self.reply(401, {'error': 'invalid_client'})
                return
            if form.get('grant_type') == 'authorization_code':
                consent = CODES.pop(form.get('code', ''), None)
                verifier = form.get('code_verifier', '')
                challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b'=').decode()
                entry['pkce_ok'] = bool(consent) and challenge == consent.get('challenge')
                log(entry)
                if not consent or not entry['pkce_ok']:
                    self.reply(400, {'error': 'invalid_grant'})
                    return
                self.reply(200, self.issue(consent))
                return
            if form.get('grant_type') == 'refresh_token':
                consent = REFRESH.get(form.get('refresh_token', ''))
                log(entry)
                if not consent:
                    self.reply(400, {'error': 'invalid_grant'})
                    return
                answer = self.issue(dict(consent, expires_in=3599))
                del answer['refresh_token']  # Google keeps the refresh token unchanged
                self.reply(200, answer)
                return
            log(entry)
            self.reply(400, {'error': 'unsupported_grant_type'})
            return
        if self.path.startswith('/p/') and '/webhooks/' in self.path:
            stamp = self.headers.get('X-Webhook-Timestamp', '')
            given = self.headers.get('X-Webhook-Signature-V2', '')
            expected = hmac.new(HERMES_SECRET.encode(), stamp.encode() + b'.' + raw, hashlib.sha256).hexdigest()
            fresh = stamp.isdigit() and abs(time.time() - int(stamp)) <= 300
            entry = {'path': self.path, 'signature_ok': hmac.compare_digest(expected, given) and fresh,
                     'request_id': self.headers.get('X-Request-ID'), 'body': json.loads(raw or b'{}')}
            log(entry)
            status_path = os.path.join(STATE, 'hermes.status')
            status = int(open(status_path).read().strip()) if os.path.exists(status_path) else 200
            if not entry['signature_ok']:
                status = 401
            self.reply(status, {'ok': status == 200})
            return
        self.reply(404, {'error': 'not_found'})

    def do_GET(self):  # noqa: N802 - http.server interface
        if self.path == '/userinfo':
            token = self.headers.get('Authorization', '').removeprefix('Bearer ')
            consent = ACCESS.get(token)
            log({'path': '/userinfo', 'known_token': bool(consent)})
            if not consent:
                self.reply(401, {'error': 'invalid_token'})
                return
            info = {'sub': consent['sub'], 'email': consent['sub'] + '@' + consent.get('hd', 'x')}
            if consent.get('hd'):
                info['hd'] = consent['hd']
            self.reply(200, info)
            return
        self.reply(404, {'error': 'not_found'})


ThreadingHTTPServer(('127.0.0.1', PORT), Handler).serve_forever()
