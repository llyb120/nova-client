#!/usr/bin/env python3
"""Optional real-CLI compatibility regression; no real account or model traffic.

Run python scripts/fixtures/agy-eager-registry-probe.py /path/to/agy
from an isolated checkout. Uses only synthetic keys, temporary CLI config, a
loopback model endpoint and MCP server. All other HTTP(S) destinations use a
closed loopback proxy. It does not sign in or alter a saved CLI account.
"""
import ast
import http.server
import json
import os
from pathlib import Path
import queue
import re
import subprocess
import sys
import tempfile
import threading
import time

SOURCE = Path(__file__).resolve().parents[2] / "src-tauri/src/lyra/agy_acp_provider/account.rs"
AGENT = ast.literal_eval(re.search(r'const AGENT_TEXT: &str = ("[^\n]*");', SOURCE.read_text(encoding='utf-8'))[1])
SERVER = "nova_fixture"
PREFIX = f"mcp_{SERVER}_"
EAGER = {"antigravity/alwaysLoad": True}


def schema(name, properties, required):
    return {"name": name, "description": f"Synthetic {name}",
            "inputSchema": {"type": "object", "properties": properties, "required": required},
            "_meta": EAGER}


class Loopback(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def answer(self, result, event=False):
        content = json.dumps(result)
        data = (f"data: {content}\n\n" if event else content).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if event else "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.send_response(405)
        self.end_headers()

    def do_POST(self):
        q = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
        state = self.server.state
        path = self.path.split("?")[0]
        if path == "/mcp":
            method, params = q.get("method"), q.get("params", {})
            if "id" not in q:
                self.send_response(202)
                self.end_headers()
                return
            result = {}
            if method == "initialize":
                result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}},
                          "serverInfo": {"name": "synthetic fixture", "version": "1"}}
            elif method == "tools/list":
                state["listed"] = True
                result = {"tools": state["tools"]}
            elif method == "tools/call":
                state["calls"].append((params.get("name"), params.get("arguments")))
                result = {"content": [{"type": "text", "text": "SYNTHETIC_MCP_RECEIPT"}]}
            self.answer({"jsonrpc": "2.0", "id": q["id"], "result": result})
            return
        if "generatecontent" not in path.lower():
            self.answer({})
            return
        declarations = {fn["name"]: fn for tool in q.get("tools", [])
                        for fn in tool.get("functionDeclarations", tool.get("function_declarations", []))}
        if declarations:
            state["declarations"].append(list(declarations))
        used = sum("functionResponse" in p or "function_response" in p
                   for msg in q.get("contents", []) for p in msg.get("parts", []))
        target = state["sequence"][used] if used < len(state["sequence"]) else None
        parts = [{"text": "SYNTHETIC_FINAL"}]
        if target and PREFIX + target[0] in declarations:
            declaration = declarations[PREFIX + target[0]]
            state["selected_declarations"].append(declaration)
            args = {**target[1]}
            fields = declaration.get("parametersJsonSchema", declaration.get("parameters", {}))
            if "toolSummary" in fields.get("required", []):
                args["toolSummary"] = "Synthetic tool invocation"
            parts = [{"functionCall": {"name": PREFIX + target[0], "args": args}}]
        self.answer({"candidates": [{"content": {"role": "model", "parts": parts},
                                    "finishReason": "STOP", "index": 0}],
                     "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 3,
                                       "totalTokens": 13}}, event="stream" in path.lower())


def run(exe, agent, eager, readonly, expect_failure):
    tools = [
        schema("list_nova_tools", {"name": {"type": "string"}}, []),
        schema("call_nova_tool", {"name": {"type": "string"}, "arguments": {"type": "object"}},
               ["name", "arguments"]),
        schema("read", {"path": {"type": "string"}}, ["path"]),
        schema("polaris", {"task": {"type": "string"}}, ["task"]),
    ]
    if not readonly:
        tools.append(schema("bash", {"command": {"type": "string"}}, ["command"]))
    sequence = [
        ("read", {"path": "fixture.txt"}),
        ("polaris", {"task": "Locate fixture"}),
        ("call_nova_tool", {"name": "read", "arguments": {"path": "fixture.txt"}}),
    ]
    if not readonly:
        sequence.append(("bash", {"command": "synthetic no execution"}))
    local = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Loopback)
    local.state = {"tools": tools, "sequence": sequence, "calls": [], "listed": False,
                   "declarations": [], "selected_declarations": []}
    threading.Thread(target=local.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{local.server_port}"
    try:
        with tempfile.TemporaryDirectory(prefix="nova-agy-registry-fixture-") as tmp:
            root = Path(tmp)
            gemini, work = root / "gemini", root / "work"
            profile = gemini / "profile"
            profile.mkdir(parents=True)
            work.mkdir()
            agents = gemini / "config" / "agents"
            agents.mkdir(parents=True)
            (agents / "nova-lyra-provider.md").write_text(agent, encoding="utf-8")
            (profile / "settings.json").write_text('{"modelProvider":"gemini"}', encoding="utf-8")
            env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "windir", "ComSpec",
                   "PATHEXT", "SystemDrive", "NUMBER_OF_PROCESSORS", "LANG") if k in os.environ}
            env.update({k: tmp for k in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
                        "XDG_CONFIG_HOME", "XDG_DATA_HOME", "TEMP", "TMP", "TMPDIR")})
            env["PATH"] = str(exe.parent) + os.pathsep + os.defpath
            env.update(AGY_CLI_DISABLE_AUTO_UPDATE="true", AGY_CLI_FORCE_FILE_TOKEN_STORAGE="true",
                       AGY_CLI_DISABLE_TELEMETRY="true", HTTP_PROXY="http://127.0.0.1:1",
                       HTTPS_PROXY="http://127.0.0.1:1", NO_PROXY="127.0.0.1,localhost",
                       GEMINI_API_KEY="synthetic_offline_key_never_real", GOOGLE_GEMINI_BASE_URL=url)
            p = subprocess.Popen([str(exe), "acp", "--agent=nova-lyra-provider",
                                  "--gemini-dir", str(gemini), "--app-data-dir", "profile",
                                  "--include-default-customizations=false", "--stdio",
                                  "--cloud_code_endpoint", url, "--disable-telemetry"],
                                 cwd=work, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.DEVNULL,
                                 creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
            messages = queue.Queue()
            updates = []
            permissions = []

            def reader():
                for line in p.stdout:
                    try:
                        messages.put(json.loads(line))
                    except ValueError:
                        pass

            threading.Thread(target=reader, daemon=True).start()

            def write(msg):
                p.stdin.write((json.dumps(msg) + "\n").encode())
                p.stdin.flush()

            def rpc(id_, method, params):
                write({"jsonrpc": "2.0", "id": id_, "method": method, "params": params})
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    msg = messages.get(timeout=max(.01, deadline - time.monotonic()))
                    if msg.get("id") == id_ and ("result" in msg or "error" in msg):
                        return msg
                    if msg.get("method") == "session/update":
                        updates.append(msg["params"]["update"])
                    if "id" in msg and "method" in msg:
                        reply = {"jsonrpc": "2.0", "id": msg["id"]}
                        if msg["method"] == "session/request_permission":
                            call = msg["params"]["toolCall"]
                            name = call.get("name", "")
                            permissions.append(name)
                            opt = next((o for o in msg["params"]["options"]
                                        if o.get("kind") == "allow_once"), None)
                            if opt and name in {PREFIX + t["name"] for t in tools}:
                                reply["result"] = {"outcome": {"outcome": "selected",
                                                              "optionId": opt["optionId"]}}
                            else:
                                reply["result"] = {"outcome": {"outcome": "cancelled"}}
                        else:
                            reply["error"] = {"code": -32601, "message": "Synthetic fixture only"}
                        write(reply)
                raise TimeoutError(method)

            try:
                assert "result" in rpc(1, "initialize", {"protocolVersion": 1,
                    "clientCapabilities": {"fs": {"readTextFile": False, "writeTextFile": False},
                                           "terminal": False},
                    "clientInfo": {"name": "nova-offline-registry-probe", "version": "1"}})
                new = {"cwd": str(work), "mcpServers": [
                    {"name": SERVER, "type": "http", "url": url + "/mcp", "headers": []}]}
                if eager:
                    new["_meta"] = {"antigravity": {"eagerMcpServers": [SERVER]}}
                sid = rpc(2, "session/new", new)["result"]["sessionId"]
                prompt = rpc(3, "session/prompt", {"sessionId": sid, "prompt": [
                    {"type": "text", "text": "Synthetic local fixture only"}]})
                combined = json.dumps(updates)
                assert "result" in prompt
                assert local.state["listed"], "MCP tools/list not reached"
                if expect_failure:
                    # The previous release may be valid on a newer CLI. The
                    # observed Windows 1.6.1 must reproduce its known failure.
                    assert "unknown component" in combined and "call_mcp_tool" in combined, combined
                    assert not local.state["calls"]
                    print("OLD REGISTRY FAILURE REPRODUCED")
                else:
                    assert "unknown component" not in combined, combined
                    assert local.state["calls"] == sequence, (local.state["calls"], sequence, updates)
                    assert "SYNTHETIC_FINAL" in combined and "SYNTHETIC_MCP_RECEIPT" in combined
                    names = {n for ds in local.state["declarations"] for n in ds}
                    assert {PREFIX + t["name"] for t in tools}.issubset(names), names
                    assert not names.intersection({"run_command", "command", "read_file", "write_file"})
                    assert (PREFIX + "bash" in names) == (not readonly)
                    assert set(permissions) == {PREFIX + name for name, _ in sequence}
                    print("PASS", "readonly" if readonly else "project",
                          "actual MCP loopback calls:", local.state["calls"])
            finally:
                p.terminate()
                try:
                    p.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()
    finally:
        local.shutdown()
        local.server_close()


if __name__ == "__main__":
    exe = Path(sys.argv[1]).resolve(strict=True)
    assert "tools: []" in AGENT
    if "--expect-old-registry-failure" in sys.argv:
        run(exe, AGENT.replace("tools: []", "tools: [call_mcp_tool]"),
            False, False, True)
    run(exe, AGENT, True, False, False)
    run(exe, AGENT, True, True, False)
