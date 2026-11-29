#!/usr/bin/env python3
"""验证 loopback HTTP JSON-RPC 承载，含并发请求与全部 RPC 方法。"""
import json, urllib.request, concurrent.futures, sys

URL = "http://127.0.0.1:8791/mcp"

def rpc(method, params=None, rid=1):
    data = json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params or {}}).encode()
    req = urllib.request.Request(URL, data=data, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as r:
        return json.loads(r.read())

checks = []
def check(name, cond, detail=""):
    checks.append((name, bool(cond)))
    print(f"{'PASS' if cond else 'FAIL'} | {name} | {detail}")

init = rpc("initialize", {}, 1)
check("HTTP initialize", init["result"]["serverInfo"]["name"] == "pexus", init["result"]["protocolVersion"])

tools = rpc("tools/list", {}, 2)
check("HTTP tools/list", len(tools["result"]["tools"]) > 0, f'{len(tools["result"]["tools"])} tools')

call = rpc("tools/call", {"name": "echo", "arguments": {"text": "http-hello"}}, 3)
check("HTTP tools/call echo", "http-hello" in call["result"]["content"][0]["text"], "")

spawn = rpc("subagents/spawn", {"task": "HTTP 派生测试"}, 4)
check("HTTP subagents/spawn", "subagent" in spawn["result"], str(spawn["result"].get("subagent", {}).get("state", "")))

subs = rpc("subagents/list", {}, 5)
check("HTTP subagents/list", len(subs["result"]["subagents"]) >= 1, f'{len(subs["result"]["subagents"])} subagents')

mode_switch = rpc("pexus/mode", {"target": "ptc"}, 6)
check("HTTP mode switch ptc", mode_switch["result"].get("mode") == "ptc", str(mode_switch["result"]))

tools_ptc = rpc("tools/list", {}, 7)
check("HTTP PTC 下工具收缩", len(tools_ptc["result"]["tools"]) < len(tools["result"]["tools"]),
      f'{len(tools["result"]["tools"])} → {len(tools_ptc["result"]["tools"])}')

mode_back = rpc("pexus/mode", {"target": "standard"}, 8)
check("HTTP mode back standard", mode_back["result"].get("mode") == "standard", "")

unify = rpc("unifychat/status", {}, 9)
check("HTTP unifychat/status", "by_source" in unify["result"], str(unify["result"])[:80])

model = rpc("model/providers", {}, 10)
check("HTTP model/providers", "providers" in model["result"], "")

status = rpc("system/status", {}, 11)
check("HTTP system/status", bool(status["result"]), f'ledger events={status["result"].get("ledger",{}).get("events","?")}')

# 并发请求：验证 loopback server 能处理并发连接
def conc(i):
    r = rpc("tools/call", {"name": "echo", "arguments": {"text": f"c{i}"}}, 100 + i)
    return f"c{i}" in r["result"]["content"][0]["text"]

with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
    results = list(ex.map(conc, range(12)))
check("HTTP 并发 12 请求", all(results), f"{sum(results)}/12")

passed = sum(1 for _, p in checks if p)
print(f"\n===== HTTP 承载: {passed}/{len(checks)} PASS =====")
sys.exit(0 if passed == len(checks) else 1)
