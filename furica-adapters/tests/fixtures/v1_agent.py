#!/usr/bin/env python3
"""Strict ACP V1 peer for negotiation, cancellation and failure-path tests.

The transcript records client traffic so tests assert wire behavior, including
that unsupported methods were never sent. No model service is involved.
"""
import argparse
import json
import sys
import time

parser = argparse.ArgumentParser()
parser.add_argument("scenario")
parser.add_argument("transcript")
parser.add_argument("--close", action="store_true")
args = parser.parse_args()
session_id = "v1-session"
prompt_id = None
prompt = None
question = None
authenticated = False


def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def respond(request_id, result):
    send({"id": request_id, "result": result})


def update(text):
    send({"method": "session/update", "params": {
        "sessionId": session_id,
        "update": {"sessionUpdate": "agent_message_chunk",
                   "content": {"type": "text", "text": text}},
    }})


for line in sys.stdin:
    message = json.loads(line)
    with open(args.transcript, "a") as log:
        log.write(json.dumps(message) + "\n")
    method = message.get("method")
    request_id = message.get("id")
    params = message.get("params", {})
    if method == "initialize":
        assert params["protocolVersion"] == 1
        assert params["clientInfo"]["name"] == "furica-executor"
        assert params["clientInfo"]["version"]
        caps = params["clientCapabilities"]
        assert not caps.get("fs", {}).get("readTextFile", False)
        assert not caps.get("fs", {}).get("writeTextFile", False)
        assert not caps.get("terminal", False)
        assert not caps.get("auth", {}).get("terminal", False)
        assert caps["elicitation"]["form"] == {}
        assert caps["elicitation"].get("url") is None
        if args.scenario == "stall-init":
            time.sleep(30)
        auth_methods = []
        if args.scenario in ("auth", "terminal-auth"):
            auth_methods = [{"id": "login", "name": "Login"}]
            if args.scenario == "terminal-auth":
                auth_methods[0].update({"type": "terminal", "args": ["login"]})
        caps = {"futureFeature": {"enabled": True}}
        if args.scenario == "records":
            caps["loadSession"] = True
        if args.close:
            caps["sessionCapabilities"] = {"close": {}}
        respond(request_id, {
            "protocolVersion": 2 if args.scenario == "v2" else 1,
            "agentCapabilities": caps,
            "authMethods": auth_methods,
            "_meta": {"example.test/future": True},
        })
    elif method == "authenticate":
        assert args.scenario == "auth", "unsupported authentication was attempted"
        assert params["methodId"] == "login"
        authenticated = True
        respond(request_id, {})
    elif method == "session/load":
        assert args.scenario == "records"
        assert params["sessionId"] == session_id
        assert params["cwd"].startswith("/")
        update("remote only")
        send({"method": "session/update", "params": {"sessionId": session_id,
              "update": {"sessionUpdate": "tool_call", "toolCallId": "read-1", "title": "Read file"}}})
        respond(request_id, {})
    elif method == "session/new":
        assert params["cwd"].startswith("/")
        assert params["mcpServers"] == []
        if args.scenario == "stall-new":
            time.sleep(30)
        if args.scenario == "auth":
            assert authenticated, "session opened before authentication"
        if args.scenario == "auth-required":
            send({"id": request_id, "error": {"code": -32000, "message": "Authentication required"}})
        else:
            respond(request_id, {"sessionId": session_id})
    elif method == "session/prompt":
        assert prompt_id is None, "overlapping prompts"
        assert params["sessionId"] == session_id
        assert len(params["prompt"]) == 1
        assert params["prompt"][0]["type"] == "text"
        prompt_id = request_id
        prompt = params["prompt"][0]["text"]
        update("ready")
        if prompt == "overflow":
            for _ in range(72):
                send({"method": "session/update", "params": {"sessionId": session_id,
                    "update": {"sessionUpdate": "agent_message_chunk", "messageId": "too-long",
                    "content": {"type": "text", "text": "X" * 60000}}}})
            respond(prompt_id, {"stopReason": "end_turn"})
            prompt_id = None
        elif prompt == "records":
            for part in ["A" * 10000, "B" * 10000, "C" * 10000]:
                send({"method": "session/update", "params": {"sessionId": session_id,
                    "update": {"sessionUpdate": "agent_message_chunk", "messageId": "long-message",
                    "content": {"type": "text", "text": part}}}})
            for note in ["first", "second"]:
                send({"method": "session/update", "params": {"sessionId": session_id,
                    "update": {"sessionUpdate": "agent_message_chunk", "messageId": "annotated-message",
                    "content": {"type": "text", "text": note, "_meta": {"example.test/note": note}}}}})
            send({"method": "session/update", "params": {"sessionId": session_id,
                "update": {"sessionUpdate": "agent_thought_chunk", "messageId": "reported-thought",
                "content": {"type": "text", "text": "reported thought", "_meta": {"example.test/note": "keep"}}}}})
            send({"method": "session/update", "params": {"sessionId": session_id,
                "update": {"sessionUpdate": "tool_call", "toolCallId": "read-1", "name": "read_file",
                    "title": "Read file", "kind": "read", "status": "in_progress", "rawInput": {"path": "main.rs"}}}})
            send({"method": "session/update", "params": {"sessionId": session_id,
                "update": {"sessionUpdate": "tool_call_update", "toolCallId": "read-1", "status": "completed",
                    "rawOutput": {"text": "whole file"}, "content": [{"type": "content", "content": {"type": "text", "text": "whole file"}}],
                    "locations": [{"path": "/workspace/main.rs", "line": 1}]}}})
            respond(prompt_id, {"stopReason": "end_turn"})
            prompt_id = None
        elif prompt in ("permission", "cancel-permission", "foreign-permission"):
            question = "permission"
            send({"id": 100, "method": "session/request_permission", "params": {
                "sessionId": "foreign" if prompt == "foreign-permission" else session_id,
                "toolCall": {"toolCallId": "tool-1", "title": "Run tool"},
                "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}],
            }})
        elif prompt == "unsupported":
            question = "unsupported"
            send({"id": 100, "method": "fs/read_text_file", "params": {
                "sessionId": session_id, "path": "/unused",
            }})
        elif prompt == "exit":
            sys.exit(7)
        elif prompt not in ("hold", "ignore-cancel", "cancel-end-turn"):
            update(" final")
            respond(prompt_id, {"stopReason": prompt.removeprefix("stop:") if prompt.startswith("stop:") else "end_turn"})
            prompt_id = None
    elif method == "session/cancel":
        assert "id" not in message, "cancellation must be a notification"
        assert params["sessionId"] == session_id
        if prompt == "ignore-cancel":
            continue
        # Pending permission must be answered before the prompt can finish.
        if question is None:
            update(" cancelled")
            respond(prompt_id, {"stopReason": "end_turn" if prompt == "cancel-end-turn" else "cancelled"})
            prompt_id = None
    elif method == "session/close":
        assert args.close, "session/close sent without advertised support"
        assert prompt_id is None, "session closed before the prompt settled"
        assert params["sessionId"] == session_id
        respond(request_id, {})
    elif method is None and request_id == 100:
        if question == "permission":
            expected = {"outcome": "selected", "optionId": "allow"} if prompt == "permission" else {"outcome": "cancelled"}
            assert message["result"]["outcome"] == expected, message
        else:
            assert message["error"]["code"] == -32601, message
        question = None
        update(" final")
        respond(prompt_id, {"stopReason": "cancelled" if prompt == "cancel-permission" else "end_turn"})
        prompt_id = None
    else:
        raise AssertionError(f"Unexpected client method: {method}")
