#!/usr/bin/env python3
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
"""Mock Hermes CLI for the Company member profile smokes (ADR 0001 R3/R4).

Implements only the commands `oaos-company profile` calls, with the effects documented for
Hermes 0.23.4 (docs/spec/company-service.md §12.1): `profile create NAME --no-alias
--no-credentials` (profiles/NAME with a 0600 .env, umask-like 0775 directory), `[-p NAME] config
get KEY --json`, `[-p NAME] config set KEY VALUE` (JSON/YAML lists and maps parsed) and `-p NAME
plugins enable PLUGIN`. Configuration lives in `<home>/mock-config.json` per profile. Every call
is appended to `$HERMES_HOME/calls.log` (list values replaced by `<json>`). MOCK_HERMES_FAIL=TEXT
makes any call whose arguments contain TEXT exit 1.
"""
import json
import os
import re
import sys

home = os.environ['HERMES_HOME']
args = sys.argv[1:]
with open(os.path.join(home, 'calls.log'), 'a', encoding='utf-8') as log:
    log.write(' '.join(a if not a.startswith('[') else '<json>' for a in args) + '\n')
if os.environ.get('MOCK_HERMES_FAIL') and os.environ['MOCK_HERMES_FAIL'] in ' '.join(args):
    sys.exit(1)
profile = None
if args[:1] == ['-p']:
    profile, args = args[1], args[2:]
root = home if profile in (None, 'default') else os.path.join(home, 'profiles', profile)
config = os.path.join(root, 'mock-config.json')


def load():
    if os.path.exists(config):
        with open(config, encoding='utf-8') as handle:
            return json.load(handle)
    return {}


def save(data):
    with open(config, 'w', encoding='utf-8') as handle:
        json.dump(data, handle)


def walk(data, key):
    for part in key.split('.'):
        if not isinstance(data, dict):
            return None
        data = data.get(part)
    return data


if args[:2] == ['profile', 'create']:
    name = args[2]
    assert re.fullmatch(r'[a-z0-9][a-z0-9_-]{0,63}', name) and '--no-credentials' in args
    path = os.path.join(home, 'profiles', name)
    os.makedirs(path, mode=0o775)
    os.chmod(path, 0o775)
    fd = os.open(os.path.join(path, '.env'), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    os.write(fd, b'# Hermes profile environment\nHERMES_LANGUAGE=ko\n')
    os.close(fd)
elif args[:2] == ['config', 'get']:
    print('hermes: noise before the value', file=sys.stderr)
    value = walk(load(), args[2])
    if value is None and args[2].endswith('routes'):
        value = []
    print(json.dumps(value))
elif args[:2] == ['config', 'set']:
    data = load()
    node = data
    parts = args[2].split('.')
    for part in parts[:-1]:
        node = node.setdefault(part, {})
    value = args[3]
    if value[:1] in '[{':
        value = json.loads(value)
    elif value in ('true', 'false'):
        value = value == 'true'
    node[parts[-1]] = value
    save(data)
elif args[:2] == ['plugins', 'enable']:
    assert profile and os.path.isdir(os.path.join(root, 'plugins', args[2]))
    data = load()
    enabled = data.setdefault('plugins', {}).setdefault('enabled', [])
    if args[2] not in enabled:
        enabled.append(args[2])
    save(data)
else:
    sys.exit(2)
