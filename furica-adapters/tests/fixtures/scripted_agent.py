#!/usr/bin/env python3
"""Minimal line-delimited ACP agent used by the executor integration test.

It opens one session, asks permission during the first prompt, asks for a form
value during the second prompt, and closes on session/close.
"""

import json
import sys

session_id = "sess-1"
prompt_count = 0
next_request_id = 100


def send(message):
    sys.stdout.write(json.dumps(message, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def respond(request_id, result):
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def notify(method, params):
    send({"jsonrpc": "2.0", "method": method, "params": params})


def read_message():
    line = sys.stdin.readline()
    if not line:
        return None
    line = line.strip()
    if not line:
        return read_message()
    return json.loads(line)


def wait_for_cancel():
    # readline may have already buffered the cancellation with the prompt.
    # select on the descriptor would miss that buffered message.
    while True:
        message = read_message()
        if message is None:
            return False
        if message.get("method") == "session/cancel":
            return True


def request_client(request_id, method, params):
    send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
    while True:
        message = read_message()
        if message is None:
            return None
        if message.get("method") == "session/cancel":
            return "cancelled"
        if message.get("id") == request_id and (
            "result" in message or "error" in message
        ):
            return message


def main():
    global prompt_count, next_request_id
    while True:
        message = read_message()
        if message is None:
            return
        method = message.get("method")
        if method is None:
            continue
        request_id = message.get("id")
        params = message.get("params") or {}

        if method == "initialize":
            respond(
                request_id,
                {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "sessionCapabilities": {"close": {}},
                    },
                    "authMethods": [],
                },
            )
        elif method == "session/new":
            respond(request_id, {"sessionId": session_id})
        elif method == "session/prompt":
            prompt_count += 1
            notify(
                "session/update",
                {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {
                            "type": "text",
                            "text": f"round {prompt_count}",
                        },
                    },
                },
            )
            if prompt_count == 1:
                reaction = request_client(
                    next_request_id,
                    "session/request_permission",
                    {
                        "sessionId": session_id,
                        "toolCall": {
                            "toolCallId": "tool-1",
                            "title": "Run tool",
                        },
                        "options": [
                            {
                                "optionId": "allow",
                                "name": "Allow once",
                                "kind": "allow_once",
                            },
                            {
                                "optionId": "deny",
                                "name": "Deny once",
                                "kind": "reject_once",
                            },
                        ],
                    },
                )
                next_request_id += 1
                if reaction == "cancelled":
                    respond(request_id, {"stopReason": "cancelled"})
                    continue
                assert reaction["result"]["outcome"] == {"outcome": "selected", "optionId": "allow"}
            elif prompt_count == 2:
                reaction = request_client(
                    next_request_id,
                    "elicitation/create",
                    {
                        "mode": "form",
                        "sessionId": session_id,
                        "message": "Please provide a name",
                        "requestedSchema": {
                            "type": "object",
                            "properties": {"name": {"type": "string"}},
                            "required": ["name"],
                        },
                    },
                )
                next_request_id += 1
                if reaction == "cancelled":
                    respond(request_id, {"stopReason": "cancelled"})
                    continue
                assert reaction["result"] == {"action": "accept", "content": {"name": "Ada"}}
            elif prompt_count == 3:
                if wait_for_cancel():
                    respond(request_id, {"stopReason": "cancelled"})
                    continue
            respond(request_id, {"stopReason": "end_turn"})
        elif method == "session/close":
            respond(request_id, {})
        elif method == "session/cancel":
            # The in-flight prompt is the only request that can be cancelled. The
            # test does not exercise this path; keep the process alive.
            pass


if __name__ == "__main__":
    main()
