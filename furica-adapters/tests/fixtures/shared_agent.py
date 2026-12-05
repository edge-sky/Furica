#!/usr/bin/env python3
"""Deterministic multi-session ACP peer; records process and protocol ownership."""
import json
import os
import sys

log, mode = sys.argv[1:3]
sessions = {}
pending = {}
permissions = {}
next_session = 0
next_question = 1000


def record(value):
    with open(log, 'a') as file:
        file.write(json.dumps(dict(value, pid=os.getpid())) + '\n')


def send(value):
    print(json.dumps(dict(value, jsonrpc='2.0')), flush=True)


def reply(id, result):
    send({'id': id, 'result': result})


record({'method': 'process/start', 'cwd': os.getcwd()})
for line in sys.stdin:
    message = json.loads(line)
    record(message)
    method, id = message.get('method'), message.get('id')
    params = message.get('params', {})
    sid = params.get('sessionId')
    if method == 'initialize' and mode == 'reject-init':
        send({'id': id, 'error': {'code': -32603, 'message': 'agent rejected initialization'}})
    elif method == 'session/new' and mode == 'reject-new':
        send({'id': id, 'error': {'code': -32000, 'message': 'sign in required'}})
    elif method == 'initialize':
        reply(id, {'protocolVersion': 1, 'agentCapabilities': {
            'sessionCapabilities': {} if mode == 'exclusive' else {'close': {}}
        }, 'authMethods': []})
    elif method == 'session/new':
        next_session += 1
        sid = f'{os.getpid()}-{next_session}'
        sessions[sid] = params['cwd']
        reply(id, {'sessionId': sid})
    elif method == 'session/prompt' and mode == 'reject-prompt':
        send({'id': id, 'error': {'code': -32603, 'message': 'agent task failed'}})
    elif method == 'session/prompt':
        assert sid in sessions
        text = params['prompt'][0]['text']
        send({'method': 'session/update', 'params': {'sessionId': sid, 'update': {
            'sessionUpdate': 'agent_message_chunk', 'content': {
                'type': 'text', 'text': sessions[sid] + ':' + text
            }
        }}})
        if text == 'crash':
            sys.exit(7)
        elif text == 'question':
            next_question += 1
            permissions[next_question] = (sid, id)
            pending[sid] = id
            send({'id': next_question, 'method': 'session/request_permission', 'params': {
                'sessionId': sid, 'toolCall': {'toolCallId': sid + '-tool', 'title': 'Approve'},
                'options': [{'optionId': 'allow', 'name': 'Allow', 'kind': 'allow_once'}]
            }})
        elif text == 'hold':
            pending[sid] = id
        else:
            reply(id, {'stopReason': 'end_turn'})
    elif method is None and id in permissions:
        sid, prompt = permissions.pop(id)
        assert message['result']['outcome']['optionId'] == 'allow'
        pending.pop(sid, None)
        reply(prompt, {'stopReason': 'end_turn'})
    elif method == 'session/cancel':
        if sid in pending:
            reply(pending.pop(sid), {'stopReason': 'cancelled'})
    elif method == 'session/close':
        if mode == 'fail-close' and sid.endswith('-1'):
            send({'id': id, 'error': {'code': -32603, 'message': 'cleanup rejected'}})
        else:
            assert sessions.pop(sid, None) is not None
            if sid in pending:
                reply(pending.pop(sid), {'stopReason': 'cancelled'})
            reply(id, {})
record({'method': 'process/eof'})
