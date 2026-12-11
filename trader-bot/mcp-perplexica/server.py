#!/usr/bin/env python3
"""Minimal MCP stdio server over the Perplexica HTTP API.

Exposes one tool, ``search``, which POSTs to ``$PERPLEXICA_URL/api/search``
(default ``http://localhost:3000``) and returns the JSON body as text.

Written against the MCP stdio spec (newline-delimited JSON-RPC 2.0) using only
the standard library: the repo ships no Python MCP SDK and pulling one in for a
single tool is not worth a dependency. Protocol version is echoed back from the
client, which is what the spec asks a server that supports the revision to do.

stdout carries JSON-RPC only; every diagnostic goes to stderr.
"""

import json
import os
import sys
import urllib.error
import urllib.request

SERVER_NAME = "perplexica-mcp"
SERVER_VERSION = "0.1.0"
# Fallback for clients that name a revision we do not recognise.
DEFAULT_PROTOCOL_VERSION = "2025-06-18"
HTTP_TIMEOUT_SECS = float(os.environ.get("PERPLEXICA_TIMEOUT_SECS", "60"))

SEARCH_TOOL = {
    "name": "search",
    "description": (
        "Search the web through Perplexica and return an answer with its "
        "sources. Use for company info, latest news and analyst ratings."
    ),
    "inputSchema": {
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "Search query"},
            "focus_mode": {
                "type": "string",
                "description": "Perplexica focus mode",
                "enum": [
                    "webSearch",
                    "academicSearch",
                    "youtubeSearch",
                    "redditSearch",
                    "writingAssistant",
                ],
                "default": "webSearch",
            },
            "optimization_mode": {
                "type": "string",
                "description": "Quality/speed trade-off",
                "enum": ["speed", "balanced", "quality"],
                "default": "balanced",
            },
        },
        "required": ["query"],
    },
}


def base_url() -> str:
    return os.environ.get("PERPLEXICA_URL", "http://localhost:3000").rstrip("/")


def models() -> tuple[dict, dict]:
    """Chat/embedding models for the request, from env with Perplexica's defaults."""
    chat = {
        "provider": os.environ.get("PERPLEXICA_CHAT_PROVIDER", "ollama"),
        "key": os.environ.get("PERPLEXICA_CHAT_MODEL", "llama3"),
    }
    embedding = {
        "provider": os.environ.get("PERPLEXICA_EMBEDDING_PROVIDER", "ollama"),
        "key": os.environ.get("PERPLEXICA_EMBEDDING_MODEL", "nomic-embed-text"),
    }
    return chat, embedding


def build_payload(query: str, focus_mode: str, optimization_mode: str) -> dict:
    """Body for `/api/search`, the same shape the REST Perplexica client sends.

    `/api/search` validates `chatModel` and `embeddingModel`, so they cannot be
    dropped from the request.
    """
    chat, embedding = models()
    return {
        "query": query,
        "focusMode": focus_mode,
        "optimizationMode": optimization_mode,
        "chatModel": chat,
        "embeddingModel": embedding,
        "sources": ["web"],
        "stream": False,
    }


def search(query: str, focus_mode: str, optimization_mode: str) -> dict:
    """POST one search to Perplexica and return the decoded response body."""
    request = urllib.request.Request(
        f"{base_url()}/api/search",
        data=json.dumps(build_payload(query, focus_mode, optimization_mode)).encode(),
        headers={"Content-Type": "application/json", "User-Agent": "AI-Trading-Bot/1.0"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=HTTP_TIMEOUT_SECS) as response:
            body = response.read().decode()
    except urllib.error.HTTPError as e:
        # The body usually says what Perplexica disliked; the status alone does not.
        detail = e.read().decode(errors="replace").strip()
        raise RuntimeError(f"Perplexica HTTP {e.code}: {detail or e.reason}") from e
    except urllib.error.URLError as e:
        raise RuntimeError(f"Perplexica unreachable at {base_url()}: {e.reason}") from e

    try:
        return json.loads(body)
    except json.JSONDecodeError as e:
        raise RuntimeError(f"Perplexica returned non-JSON: {body[:200]}") from e


def handle(request: dict) -> dict | None:
    """Answer one JSON-RPC request; `None` for notifications (no reply)."""
    method = request.get("method")
    request_id = request.get("id")
    params = request.get("params") or {}

    if method == "initialize":
        return result(request_id, {
            "protocolVersion": params.get("protocolVersion") or DEFAULT_PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
        })
    if method == "tools/list":
        return result(request_id, {"tools": [SEARCH_TOOL]})
    if method == "tools/call":
        return tool_call(request_id, params)
    if method == "ping":
        return result(request_id, {})
    if request_id is None:
        # Notification we have nothing to do about (initialized, cancelled).
        return None
    return error(request_id, -32601, f"method not found: {method}")


def tool_call(request_id, params: dict) -> dict:
    name = params.get("name")
    args = params.get("arguments") or {}
    if name != "search":
        return error(request_id, -32602, f"unknown tool: {name}")
    if not args.get("query"):
        return error(request_id, -32602, "search requires a non-empty `query`")

    try:
        body = search(
            args["query"],
            args.get("focus_mode") or "webSearch",
            args.get("optimization_mode") or "balanced",
        )
    except RuntimeError as e:
        # A tool failure is a result with isError, not a JSON-RPC error: the
        # client must see it as "this call failed", not "the server broke".
        log(f"search failed: {e}")
        return result(request_id, {
            "content": [{"type": "text", "text": str(e)}],
            "isError": True,
        })

    return result(request_id, {
        "content": [{"type": "text", "text": json.dumps(body)}],
    })


def result(request_id, payload: dict) -> dict:
    return {"jsonrpc": "2.0", "id": request_id, "result": payload}


def error(request_id, code: int, message: str) -> dict:
    return {"jsonrpc": "2.0", "id": request_id, "error": {"code": code, "message": message}}


def log(message: str) -> None:
    print(f"[{SERVER_NAME}] {message}", file=sys.stderr, flush=True)


def serve() -> None:
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except json.JSONDecodeError as e:
            log(f"dropping non-JSON line: {e}")
            continue

        response = handle(request)
        if response is not None:
            sys.stdout.write(json.dumps(response) + "\n")
            sys.stdout.flush()


def selftest() -> None:
    """Exercise the protocol and the tool wiring without a Perplexica server."""
    assert handle({"method": "initialize", "id": 1, "params": {"protocolVersion": "2025-06-18"}})[
        "result"
    ]["protocolVersion"] == "2025-06-18"
    assert (
        handle({"method": "initialize", "id": 1, "params": {}})["result"]["protocolVersion"]
        == DEFAULT_PROTOCOL_VERSION
    )
    tools = handle({"method": "tools/list", "id": 2})["result"]["tools"]
    assert [t["name"] for t in tools] == ["search"]
    assert handle({"method": "notifications/initialized"}) is None
    assert handle({"method": "bogus", "id": 3})["error"]["code"] == -32601
    assert handle({"method": "tools/call", "id": 4, "params": {"name": "nope"}})["error"]["code"] == -32602
    assert handle({"method": "tools/call", "id": 5, "params": {"name": "search", "arguments": {}}})[
        "error"
    ]["code"] == -32602

    # A dead endpoint must surface as a tool error, never as an empty success.
    os.environ["PERPLEXICA_URL"] = "http://127.0.0.1:1"
    failed = handle({
        "method": "tools/call",
        "id": 6,
        "params": {"name": "search", "arguments": {"query": "SBER"}},
    })["result"]
    assert failed["isError"] is True, failed
    assert "unreachable" in failed["content"][0]["text"], failed
    print("selftest ok")


if __name__ == "__main__":
    if "--selftest" in sys.argv:
        selftest()
    else:
        serve()
