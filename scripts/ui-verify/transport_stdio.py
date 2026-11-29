#!/usr/bin/env python3
"""验证 stdio JSON-RPC 承载：与 pexus-cli mcp stdio 进程逐行通信。"""
import json, subprocess, sys, tempfile, os

BIN = "/workspace/pexus-unification/target/debug/pexus-cli"
HOME = tempfile.mkdtemp(prefix="px-stdio-")

proc = subprocess.Popen(
    [BIN, "--home", HOME, "mcp", "stdio"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    text=True, bufsize=1,
)

def rpc(method, params=None, rid=1):
    req = {"jsonrpc": "2.0", "id": rid, "method": method, "params": params or {}}
    proc.stdin.write(json.dumps(req, ensure_ascii=False) + "\n")
    proc.stdin.flush()
    while True:
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError(f"进程退出，stderr={proc.stderr.read()[:500]}")
        line = line.strip()
        if not line:
            continue
        try:
            resp = json.loads(line)
        except json.JSONDecodeError:
            continue
        if resp.get("id") == rid:
            return resp

checks = []
def check(name, cond, detail=""):
    checks.append((name, bool(cond)))
    print(f"{'PASS' if cond else 'FAIL'} | {name} | {detail}")

try:
    init = rpc("initialize", {}, 1)
    check("stdio initialize", init.get("result", {}).get("serverInfo", {}).get("name") == "pexus",
          init.get("result", {}).get("protocolVersion", ""))

    ping = rpc("ping", {}, 2)
    check("stdio ping", ping.get("result", {}).get("pong") is True, "")

    tools = rpc("tools/list", {}, 3)
    n = len(tools.get("result", {}).get("tools", []))
    check("stdio tools/list", n > 0, f"{n} tools")

    call = rpc("tools/call", {"name": "echo", "arguments": {"text": "stdio-hello"}}, 4)
    content = call.get("result", {}).get("content", [{}])[0].get("text", "")
    check("stdio tools/call echo", "stdio-hello" in content, content[:80])

    subs = rpc("subagents/list", {}, 5)
    check("stdio subagents/list", "subagents" in subs.get("result", {}), "")

    spawn = rpc("subagents/spawn", {"task": "stdio 自检任务"}, 6)
    check("stdio subagents/spawn", "subagent" in spawn.get("result", {}),
          str(spawn.get("result", {}).get("subagent", {}).get("state", "")))

    unify = rpc("unifychat/status", {}, 7)
    ur = unify.get("result", {})
    check("stdio unifychat/status", "by_source" in ur and "conversations" in ur and "messages" in ur,
          str(ur)[:100])

    model = rpc("model/providers", {}, 8)
    check("stdio model/providers", "providers" in model.get("result", {}), "")

    status = rpc("system/status", {}, 9)
    check("stdio system/status", bool(status.get("result")), str(status.get("result", {}))[:100])

    mode = rpc("pexus/mode", {}, 10)
    check("stdio pexus/mode", "mode" in mode.get("result", {}), str(mode.get("result", {})))

    halt = rpc("pexus/halt", {}, 11)
    check("stdio pexus/halt", halt.get("result", {}).get("halted") is True, "")
finally:
    proc.stdin.close()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.terminate()

passed = sum(1 for _, p in checks if p)
print(f"\n===== stdio 承载: {passed}/{len(checks)} PASS =====")
sys.exit(0 if passed == len(checks) else 1)
