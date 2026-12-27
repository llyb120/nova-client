#!/usr/bin/env python3
"""Exercise the shipping Nova lyra CLI against loopback SSE + real fixture commands.
No remote model, production config, token or repository input is needed."""
import argparse, hashlib, json, os, selectors, subprocess, tempfile, threading, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

def run(exe, outcome, seconds, strict=False, steer=None, mode="dependency", timeout=35, interleaved=False, ctf=False, hops=2):
    with tempfile.TemporaryDirectory(prefix="nova-dep-oracle-") as tmp:
        base = Path(tmp)
        project, data, home = (base / x for x in ("project","data","home"))
        for d in (project, data / "alkaid", home): d.mkdir(parents=True)
        (project / "documentation.txt").write_text("independent-read-ok\n")
        (project / "fixture.py").write_text(
            "import pathlib, sys, time\np=pathlib.Path\n"
            "def stamp(name):\n with p('fixture-audit').open('a') as f: f.write(f'{name} {time.monotonic_ns()}\\n')\n"
            "if sys.argv[1] in ('check','checkjson'):\n stamp('check-start')\n"
            " if sys.argv[1]=='check': print('check-in-progress',flush=True)\n"
            " time.sleep(float(sys.argv[2])); stamp('check-end')\n"
            " if sys.argv[1]=='checkjson': print('{\"jobId\":1}',flush=True)\n"
            " else: print('diag-at-exit',flush=True); print('stderr-at-exit',file=sys.stderr,flush=True)\n"
            " sys.exit(int(sys.argv[3]))\n"
            "if sys.argv[1].startswith('publish'):\n label=sys.argv[1]\n"
            " if label.endswith('-typed'): assert sys.argv[2]=='0'; label=label.removesuffix('-typed')\n"
            " stamp(label); p(label+'-effect').write_text('changed')\n")
        calls = [
            ("bash", {"command":f"python3 fixture.py check {seconds} {outcome}", "timeout":timeout}),
            ("read", {"path":"documentation.txt"}),
            ("bash", {"command":"python3 fixture.py publish","_after":[1],"timeout":10})]
        if mode=="single": calls=calls[:1]
        if mode=="independent": del calls[-1][1]["_after"]
        if mode=="detach": calls[0][1]["detach"] = True
        if mode=="handle":
            calls[0][1]["detach"] = True
            calls[2]=("bash_poll", {"job_id":"$1.jobId","_after":[1]})
        if mode=="poll-alias":
            calls[2]=("bash_poll", {"job_id":0,"_bind":{"/job_id":"${1//.jobId/}"},"_after":[1]})
        if mode=="poll-two-parents":
            # A produces a handle; an unrelated B genuinely must finish before
            # polling A. Last effective binding wins, using runtime path aliases.
            calls[0][1]["command"]="python3 fixture.py check 15.8 0"
            (project/"other.py").write_text("import time,sys,pathlib; time.sleep(11.15); pathlib.Path('other-real-exit').write_text(str(time.monotonic_ns())); sys.exit(int(sys.argv[1]))")
            calls[2:]=[("bash", {"command":f"python3 other.py {outcome}","timeout":30}),
                ("bash_poll", {"job_id":0,"_bind":{".job_id":"$3.exitCode","/job_id":"$1//jobId"},"_after":[1,3]})]
        if mode in ("mixed", "mixed-multi", "mixed-replay"):
            # One producer has both an actual completion successor X and a
            # direct handle consumer followed by Y. Both must reach real exit.
            calls.insert(2,("bash_poll", {"job_id":"$1.jobId","_after":[1]}))
            calls.append(("bash",{"command":"python3 fixture.py publish2","_after":[3],"timeout":10}))
            if mode=="mixed-multi":
                calls.append(("bash_poll",{"job_id":0,"_bind":{"/job_id":"$1.jobId","job_id.":"$1//.jobId"},"_after":[1]}))
                calls.append(("bash",{"command":"python3 fixture.py publish3","_after":[6],"timeout":10}))
            if mode=="mixed-replay":
                # Fresh process allocates its first completed private handle as 1.
                # The value is not made public and cannot authorize a numeric poll.
                calls.append(("bash_poll",{"job_id":1,"_after":[1]}))
                calls.append(("bash",{"command":"python3 fixture.py publish3","_after":[6],"timeout":10}))
        if mode=="mixed-forged":
            # A real old detached job has id1, but a completed unrelated producer
            # merely printing '{"jobId":1}' cannot authorize a symbolic poll of it.
            calls[0][1]["command"]=f"python3 fixture.py checkjson {seconds} {outcome}"
            calls[2:]=[("bash_poll", {"job_id":"$1.jobId","_after":[1]}),
                ("bash",{"command":"python3 fixture.py publish","_after":[3],"timeout":10})]
        dag_modes=("dag","dag-mixed","dag-status","dag-detach","dag-history","dag-history-running")
        numeric_terminal_modes=("dag-history-numeric-terminal","dag-history-numeric-terminal-early")
        old_modes=("poll-history","mixed-forged","dag-forged-unlinked","dag-history","dag-history-running")+numeric_terminal_modes
        dag_polls=[]; dag_effects=[]
        if mode in dag_modes:
            assert 2<=hops<=16
            calls=calls[:2]; prior=1
            if mode=="dag-detach": calls[0][1]["detach"]=True
            for k in range(hops):
                if k==0 and mode.startswith("dag-history"):
                    args={"job_id":1,"_after":[1]} # actual old registry id replaced below
                elif k%2:
                    args={"job_id":0,"_bind":{"/job_id":f"${prior}.jobId","job_id.":f"${prior}//.jobId"},"_after":[prior]}
                else:
                    args={"job_id":f"${prior}.jobId","_after":[prior]}
                dag_polls.append(f"fixture{len(calls)}")
                calls.append(("bash_poll",args)); prior=len(calls)
                if k==0 and mode=="dag-mixed":
                    calls.append(("bash",{"command":"python3 fixture.py publish2","_after":[1],"timeout":10}))
                    dag_effects.append("publish2")
            if mode!="dag-status":
                calls.append(("bash",{"command":"python3 fixture.py publish","_after":[prior],"timeout":10}))
                dag_effects.append("publish")
        if mode=="dag-forged-unlinked":
            calls[0][1]["command"]=f"python3 fixture.py checkjson {seconds} {outcome}"
            calls[2:]=[("bash",{"command":"python3 -c 'print(42)'","_after":[1],"timeout":10}),
                ("bash_poll",{"job_id":"$1.jobId","_after":[3]}),
                ("bash",{"command":"python3 fixture.py publish","_after":[4],"timeout":10})]
        if mode.startswith("dag-history"):
            (project/"historical.py").write_text("import time, sys, pathlib; time.sleep(float(sys.argv[1])); pathlib.Path('prior-finished').write_text(str(time.monotonic_ns())); print('historical-terminal-tail',flush=True); sys.exit(int(sys.argv[2]) if len(sys.argv)>2 else 0)")
        if mode in numeric_terminal_modes:
            # The exact prior-job handle comes from a real previous-round
            # detached receipt. No symbolic handle consumer is involved.
            calls=calls[:2];calls[0][1]["command"]=f"python3 fixture.py check {seconds} 0"
            calls.append(("bash_poll",{"job_id":1,"_after":[1]}))
            early_index=None
            if mode.endswith("-early"):
                early_index=len(calls)
                calls.append(("bash",{"command":"python3 fixture.py publish4","_after":[3],"timeout":10}))
            delay_index=len(calls)
            (project/"numeric-delay.py").write_text("import time,pathlib;time.sleep(2.3);pathlib.Path('numeric-delay-finished').write_text(str(time.monotonic_ns()))")
            calls.append(("bash",{"command":"python3 numeric-delay.py","timeout":10}))
            terminal_index=len(calls)
            calls.append(("bash_poll",{"job_id":1,"_after":[3,delay_index+1]}))
            write_index=len(calls)
            calls.append(("bash",{"command":"python3 fixture.py publish","_after":[3,terminal_index+1],"timeout":10}))
        if mode=="dag-alias-fanout":
            # Two distinct live-receipt aliases point to the one real detached
            # job. Two later explicit polls become ready together only after a
            # genuinely independent command B finishes past A's exit.
            calls=calls[:2];calls[0][1]["detach"]=True
            (project/"fanout.py").write_text("import pathlib,sys,time;time.sleep(float(sys.argv[1]));pathlib.Path('other-real-exit').write_text(str(time.monotonic_ns()))")
            calls.extend([
                ("bash_poll",{"job_id":"$1.jobId","_after":[1]}),
                # This effect is ready before B and the terminal polls, never
                # delayed by their conservative resource-order barriers.
                ("bash",{"command":"python3 fixture.py publish4","_after":[1],"timeout":10}),
                ("bash",{"command":f"python3 fanout.py {seconds+2.6}","timeout":35}),
                ("bash_poll",{"job_id":"$1.jobId","_after":[1,5]}),
                ("bash_poll",{"job_id":0,"_bind":{"/job_id":"$3//jobId"},"_after":[3,5]}),
                ("bash",{"command":"python3 fixture.py publish-typed ${1.exitCode}","_after":[1,6],"_when":{"from":1,"ok":True,**({"exitCode":0} if ctf else {})},"timeout":10}),
                ("bash",{"command":"python3 fixture.py publish2-typed ${3.exitCode}","_after":[3,7],"timeout":10}),
                ("bash_poll",{"job_id":1,"_after":[6,7]}),
                ("bash",{"command":"python3 fixture.py publish3","_after":[10],"timeout":10})])
        if mode=="poll-chain":
            calls[0][1]["detach"] = True
            calls.insert(2,("bash_poll",{"job_id":"$1.jobId","_after":[1]}))
            calls[3][1]["_after"]=[3]
        if mode=="permission":
            calls[2]=("cua_driver", {"tool":"list","confirm":True,"_after":[1]})
            calls.append(("bash", {"command":"python3 fixture.py publish","_after":[3],"timeout":10}))
        events, posts, permissions = [], [], []
        old_job = "fixtureOldJob"
        t0 = time.monotonic()
        def ms(): return int((time.monotonic()-t0)*1000)
        def digest(value):
            return hashlib.sha256(json.dumps(value,sort_keys=True,separators=(",",":")).encode()).hexdigest()
        class Handler(BaseHTTPRequestHandler):
            def log_message(self,*a): pass
            def do_POST(self):
                req = json.loads(self.rfile.read(int(self.headers["content-length"])))
                msgs = req.get("messages",[])
                posts.append({"ms":ms(),"route": self.path,"tools":len(req.get("tools",[])),
                    "tool_prefix":digest(req.get("tools")),"system_prefix":digest(msgs[0]) if msgs else None,
                    "roles":[m["role"] for m in msgs],"tool_ids":[m.get("tool_call_id") for m in msgs if m["role"]=="tool"],
                    "has_partial":any("check-in-progress" in str(m) for m in msgs if m["role"]!="assistant"),
                    "has_stderr_tail":any("stderr-at-exit" in str(m) for m in msgs if m["role"]!="assistant"),
                    "has_exit_diagnostic":any("diag-at-exit" in str(m) for m in msgs if m["role"]!="assistant"),
                    "has_steer":any("changed instruction 127" in str(m) for m in msgs),
                    "has_abort_note":any("<turn_aborted>" in str(m) for m in msgs)})
                pending = []
                if len(posts)==1 and mode in old_modes:
                    command=("python3 historical.py "+("18" if mode=="dag-history-running" else "11.2")) if mode.startswith("dag-history") else "python3 -c 'import time; time.sleep(11)'"
                    if mode in numeric_terminal_modes: command=f"python3 historical.py 11.2 {outcome}"
                    pending=[(old_job,"bash",{"command":command,"detach":True,"timeout":35})]
                elif (len(posts)==1 and mode not in old_modes) or (len(posts)==2 and mode in old_modes):

                    current=calls
                    if mode=="poll-history":
                        # Consume a genuine numeric handle from the real preceding round. The
                        # separate foreground B must *finish* before this old job is polled.
                        handle=ui.get(old_job,{}).get("details",{}).get("jobId")
                        assert type(handle) is int and handle>0
                        current=calls[:2]+[("bash_poll",{"job_id":handle,"_after":[1]}),
                            ("bash",{"command":"python3 fixture.py publish","_after":[3],"timeout":10})]
                    if mode.startswith("dag-history"):
                        handle=ui.get(old_job,{}).get("details",{}).get("jobId")
                        assert type(handle) is int and handle>0
                        if mode in numeric_terminal_modes:
                            for name,args in current:
                                if name=="bash_poll":args["job_id"]=handle
                        else: current[2][1]["job_id"]=handle
                    pending=[(f"fixture{i}",n,a) for i,(n,a) in enumerate(current)]
                elif len(posts)==2 and mode=="mixed-replay":
                    pending=[("fixtureLaterPoll","bash_poll",{"job_id":1}),
                        ("fixtureLaterWrite","bash",{"command":"python3 fixture.py publish4","_after":[1],"timeout":10})]
                if pending:
                    delta = {"tool_calls":[{"index":i,"id":iid,"type":"function",
                        "function":{"name":n,"arguments":json.dumps(args)}} for i,(iid,n,args) in enumerate(pending)]}
                    reason = "tool_calls"
                else:
                    delta,reason = {"content":"fixture response"},"stop"
                payload = ('data: '+json.dumps({"id":"controlled","model":"fixture","choices":[
                    {"index":0,"delta":delta,"finish_reason":reason}]})+'\n\ndata: [DONE]\n\n').encode()
                self.send_response(200); self.send_header("Content-Type","text/event-stream")
                self.send_header("Content-Length",str(len(payload))); self.end_headers(); self.wfile.write(payload)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        th = threading.Thread(target=server.serve_forever,daemon=True); th.start()
        cfg={}
        if interleaved: cfg["interleavedToolsEnabled"]=True
        if ctf: cfg["lyraScheduler"]="ctf"
        if cfg: (data/"settings.json").write_text(json.dumps(cfg))
        (data/"alkaid/config.jsonc").write_text(json.dumps({"model":"local/fixture","provider":{"local":{
            "name":"Controlled Loopback", "api":"openai-completions","options":{
                "baseURL":f"http://127.0.0.1:{server.server_port}/v1", "apiKey":"fixture-not-a-credential"},
            "models":{"fixture":{"name":"fixture","reasoning":interleaved}}}}}))
        env = {k:os.environ[k] for k in ["PATH","LD_LIBRARY_PATH","LANG","LC_ALL","TZ"] if k in os.environ}
        env.update({"HOME":str(home),"XDG_CONFIG_HOME":str(home / ".config"),"NOVA_DATA_DIR":str(data),
            "NO_PROXY":"127.0.0.1,localhost","no_proxy":"127.0.0.1,localhost"})
        with (base / "stderr").open("w+") as err:
            p = subprocess.Popen([exe,"lyra"],cwd=project,env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err)
            def command(msg):
                p.stdin.write((json.dumps(msg)+"\n").encode());p.stdin.flush()
            timer=None; done={}; ui={}; done_ms=None; partial_ui=False; session_id=None; restarted=False; first_start_ms=None
            try:
                command({"action":"prompt","cwd":str(project),"mode":"build","model":"local/fixture","botWork":mode=="permission",
                    "parts":[{"type":"text","text":"Read documentation independently; publish only if the check succeeds."}]})
                sel=selectors.DefaultSelector();sel.register(p.stdout, selectors.EVENT_READ);buf=b""
                while ms()<52000 and not done:
                    if not sel.select(timeout=.25):
                        if p.poll() is not None: break
                        continue
                    block=os.read(p.stdout.fileno(),65536)
                    if not block:
                        if steer=="restart" and session_id and not restarted:
                            # Discard only the test CLI, not its fixture directory or its stored rollout.
                            sel.unregister(p.stdout);p.stdout.close();p.stdin.close();p.wait()
                            p=subprocess.Popen([exe,"lyra"],cwd=project,env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err)
                            sel.register(p.stdout, selectors.EVENT_READ);buf=b"";restarted=True
                            command({"action":"prompt","cwd":str(project),"mode":"build","model":"local/fixture",
                                "sessionId":session_id,"parts":[{"type":"text","text":"What remains unconfirmed? Do not replay anything."}]})
                            continue
                        break
                    buf+=block
                    while b"\n" in buf:
                        line,buf=buf.split(b"\n",1)
                        try: e=json.loads(line)
                        except ValueError: continue
                        if e.get("type")=="ready":
                            session_id=e["sessionId"]
                        if e.get("type")=="permission":
                            permissions.append(e["permission"]["id"])
                            command({"action":"permission","requestId":e["permission"]["id"],"reply":"reject"})
                        i=e.get("item",{}); iid=i.get("id","?")
                        if iid.startswith("fixture") and i.get("tool"):
                            if iid=="fixture0" and first_start_ms is None: first_start_ms=ms()
                            ui[iid]=i
                            if iid=="fixture0" and i.get("status")=="in_progress" and "check-in-progress" in i.get("aggregated_output",""): partial_ui=True
                            row=(iid,i.get("status"),i.get("isError",False),i.get("details",{}))
                            if (row[:3] not in [r[1:4] for r in events]): events.append((ms(),*row))
                            if steer and iid=="fixture0" and not timer:
                                message={"action":"steer","parts":[{"type":"text","text":"changed instruction 127; do not publish"}]} if steer=="steer" else {"action":"cancel"}
                                timer=threading.Timer(1.5,p.kill if steer=="restart" else lambda:command(message));timer.start()
                        if e.get("type")=="done" or e.get("ok") is False:
                            done=e;done_ms=ms();break
                if not done:
                    err.seek(0);raise RuntimeError(f"no done; posts={len(posts)} events={events}; stderr={err.read()[-600:]}")
                # Observe the whole fixture lifetime for premature-done cases, keeping the CLI,
                # session and filesystem alive to expose any stale side effect after `done`.
                # This guard belongs solely to the test oracle, not the reported product wall.
                if first_start_ms is not None and (steer or mode in ("detach","handle","poll-chain","poll-alias","poll-two-parents","dag-detach")):
                    remaining=first_start_ms / 1000 + min(seconds,timeout) + 0.6 - (time.monotonic()-t0)
                    if remaining>0: time.sleep(remaining)
            finally:
                if timer: timer.cancel()
                p.stdin.close()
                try: p.wait(timeout=2)
                except subprocess.TimeoutExpired: p.kill();p.wait()
                server.shutdown();server.server_close();th.join()
        audit=(project/"fixture-audit").read_text().splitlines() if (project/"fixture-audit").exists() else []
        stamp={line.split()[0]:int(line.split()[1]) for line in audit}
        expected_no_publish=bool(outcome or steer or seconds>=timeout)
        order=[line.split()[0] for line in audit]
        correct=(not (project/"publish-effect").exists() and "publish" not in stamp) if expected_no_publish else (
            order==["check-start","check-end","publish"] and stamp["publish"]>=stamp["check-end"] and (project/"publish-effect").read_text()=="changed")
        if mode=="independent": correct="publish" in stamp and stamp["publish"]<stamp.get("check-end",10**30)
        if mode in ("detach","poll-chain"): correct="publish" not in stamp and bool(ui.get("fixture0",{}).get("details",{}).get("jobId"))
        if mode=="permission": correct=bool(permissions) and ui.get("fixture2",{}).get("isError") and not (project/"publish-effect").exists()
        if mode=="single": correct="publish" not in stamp and bool(ui.get("fixture0",{}).get("details",{}).get("jobId"))
        if mode in ("handle","poll-alias"): correct=ui.get("fixture2",{}).get("details",{}).get("running") is True
        if mode=="poll-two-parents":
            consumer=ui.get("fixture3",{});rd=consumer.get("details",{})
            b=ui.get("fixture2",{});a=ui.get("fixture0",{})
            # The real file is produced by B only at its actual exit, not at 10s.
            stamp_path=project/"other-real-exit"
            b_real_ms=(int(stamp_path.read_text())/1e6-t0*1000) if stamp_path.exists() else None
            ce=next((e[0] for e in events if e[1]=="fixture3" and e[2]=="completed"),None)
            correct=bool(a.get("details",{}).get("jobId") and b.get("details",{}).get("exitCode")==outcome and b_real_ms is not None and ce is not None and ce+2>=b_real_ms and
                ((outcome!=0 and consumer.get("isError")) or (outcome==0 and rd.get("running") is True)))
        if mode in ("mixed","mixed-multi","mixed-replay"):
            completed=ui.get("fixture0",{}).get("details",{})
            polls=["fixture2"]+(["fixture5"] if mode=="mixed-multi" else [])
            effect_names=["publish","publish2"]+(["publish3"] if mode=="mixed-multi" else [])
            # No false success, premature write, double execution, or published
            # background id for the private completed job.
            if outcome!=0 or steer or seconds>=timeout:
                correct=all(not (project/(x+"-effect")).exists() for x in effect_names)
                correct &= all(ui.get(x,{}).get("isError") for x in polls)
            else:
                correct=completed.get("exitCode")==0 and "jobId" not in completed
                correct &= all(order.count(x)==1 and stamp["check-end"]<=stamp[x]
                    and (project/(x+"-effect")).read_text()=="changed" for x in effect_names)
                correct &= all(ui.get(x,{}).get("details",{}).get("exitCode")==0
                    and not ui[x].get("isError") and ui.get(x,{}).get("details")==completed
                    and "diag-at-exit" in str(ui[x].get("result"))
                    and "stderr-at-exit" in str(ui[x].get("result")) for x in polls)
                if mode=="mixed-replay":
                    correct &= bool(ui.get("fixture5",{}).get("isError") and ui.get("fixtureLaterPoll",{}).get("isError")
                        and not (project/"publish3-effect").exists() and not (project/"publish4-effect").exists())
        if mode=="mixed-forged":
            # A's real, newly completed native identity wins, not the other
            # job's printed numeric value. Verify the actual A receipt/times,
            # not merely success, and prove the effect follows A's real end.
            a=ui["fixture0"]["details"];poll=ui.get("fixture2",{})
            correct=bool(ui[old_job]["details"]["jobId"]==1 and a["exitCode"]==0
                and poll.get("details")==a and "jobId" not in a
                and not poll.get("isError") and stamp.get("publish",0)>=stamp["check-end"]
                and order.count("publish")==1 and (project/"publish-effect").exists())
        if mode=="dag-forged-unlinked":
            correct=bool(ui[old_job]["details"]["jobId"]==1 and ui["fixture0"]["details"]["exitCode"]==0
                and ui.get("fixture3",{}).get("isError") and not (project/"publish-effect").exists())
        if mode in dag_modes:
            actual=[ui.get(i,{}) for i in dag_polls]
            if mode in ("dag-status","dag-detach","dag-history-running"):
                first=actual[0].get("details",{})
                correct=bool(first.get("running") is True and first.get("jobId")>0
                    and all(x.get("details",{}).get("running") is True and x["details"]["jobId"]==first["jobId"] for x in actual)
                    and not (project/"publish-effect").exists())
                if mode.startswith("dag-history"):
                    correct &= first["jobId"]==ui[old_job]["details"]["jobId"]
            elif outcome!=0 or steer or seconds>=timeout:
                correct=all(not (project/(n+"-effect")).exists() for n in dag_effects)
                correct &= all(x.get("isError") for x in actual)
            else:
                terminal=actual[0].get("details",{}) if mode=="dag-history" else ui["fixture0"]["details"]
                correct=bool(terminal.get("exitCode")==0 and "jobId" not in terminal)
                correct &= all(x.get("details")==terminal and not x.get("isError") for x in actual)
                expected="historical-terminal-tail" if mode=="dag-history" else "diag-at-exit"
                correct &= all(expected in str(x.get("result")) for x in actual)
                if mode=="dag-history":
                    correct &= (project/"prior-finished").is_file() and stamp.get("publish",0)>=int((project/"prior-finished").read_text())
                correct &= all(order.count(n)==1 and stamp["check-end"]<=stamp[n] and (project/(n+"-effect")).exists() for n in dag_effects)
        if mode=="dag-alias-fanout":
            a=ui["fixture0"]["details"];first=ui["fixture2"]["details"];b=ui["fixture4"]["details"]
            p2,p3=ui.get("fixture5",{}),ui.get("fixture6",{})
            early=next((e[0] for e in events if e[1:3]==("fixture3","completed")),None)
            confirmed=min(e[0] for e in events if e[1] in ("fixture5","fixture6") and e[2]=="completed")
            correct=bool(a["jobId"]==first["jobId"] and first["running"] is True and b["exitCode"]==0
                and p2.get("details")==p3.get("details") and p2.get("details",{}).get("exitCode")==outcome
                and "jobId" not in p2["details"]
                and all("diag-at-exit" in str(p.get("result")) and "stderr-at-exit" in str(p.get("result")) for p in (p2,p3))
                and bool(p2.get("isError"))==bool(outcome) and bool(p3.get("isError"))==bool(outcome)
                and not (project/"publish3-effect").exists() and not (project/"publish4-effect").exists()
                and bool(ui.get("fixture3",{}).get("isError")) and early is not None and early < confirmed)
            if outcome==0:
                b_end=int((project/"other-real-exit").read_text())
                correct &= all(order.count(n)==1 and stamp[n]>=max(stamp["check-end"],b_end) and (project/(n+"-effect")).exists() for n in ["publish","publish2"])
                correct &= bool(ui.get("fixture9",{}).get("isError"))
            else:
                correct &= not (project/"publish-effect").exists() and not (project/"publish2-effect").exists()
        if mode in numeric_terminal_modes:
            initial=ui.get(old_job,{}).get("details",{});pstatus=ui.get("fixture2",{}).get("details",{})
            q=ui.get(f"fixture{terminal_index}",{});qdetail=q.get("details",{})
            w=ui.get(f"fixture{write_index}",{})
            assert type(initial.get("jobId")) is int
            prior_end=int((project/"prior-finished").read_text())
            delay_end=int((project/"numeric-delay-finished").read_text())
            correct=bool(pstatus.get("jobId")==initial["jobId"] and pstatus.get("running") is True
                and qdetail.get("exitCode")==outcome and bool(q.get("isError"))==bool(outcome)
                and "jobId" not in qdetail and "historical-terminal-tail" in str(q.get("result")))
            if outcome==0:
                correct &= order.count("publish")==1 and stamp.get("publish",0)>=max(prior_end,delay_end) and not w.get("isError") and (project/"publish-effect").exists()
            else:
                correct &= bool(w.get("isError")) and not (project/"publish-effect").exists()
            if early_index is not None:
                ep=f"fixture{early_index}";tp=f"fixture{terminal_index}"
                early_time=next(e[0] for e in events if e[1:3]==(ep,"completed"))
                terminal_time=next(e[0] for e in events if e[1:3]==(tp,"completed"))
                correct &= bool(ui.get(ep,{}).get("isError")) and early_time<terminal_time and not (project/"publish4-effect").exists()
        summary={"case":{"exit":outcome,"seconds":seconds,"control":steer,"mode":mode,"timeout":timeout,"interleaved":interleaved,"ctf":ctf,"hops":hops},
            "wall_ms":done_ms,"oracle_observed_through_ms":ms(),"permission_requests":permissions,"partial_ui_visible":partial_ui,"requests":posts,"events":events,
            "real_fixture_order":[x.split()[0] for x in audit],
            "real_check_runtime_ms":(stamp["check-end"]-stamp["check-start"])//1000000 if {"check-start","check-end"}<=stamp.keys() else None,
            "check_exitCode_ui":ui.get("fixture0",{}).get("details",{}).get("exitCode"),
            "read_content_ok":"independent-read-ok" in str(ui.get("fixture1",{}).get("result")),
            "publish_effect":(project/"publish-effect").exists(),"verified_effects":sorted(p.name for p in project.glob("publish*-effect")),"correct":correct,"done_type":done.get("type"),"cancelled":done.get("cancelled")}
        print(json.dumps(summary,ensure_ascii=False),flush=True)
        if done.get("type")!="done" or not any(x[0].startswith("check-start") for x in [l.split() for l in audit]):
            raise RuntimeError("native fixture was not exercised")
        if strict:
            assert correct and (mode=="single" or summary["read_content_ok"]), "failed side-effect oracle"
            assert order.count("check-start")==1 and order.count("publish")<=1, "fixture replayed"
            if steer=="restart": assert restarted and posts[-1]["has_abort_note"] and not summary["publish_effect"]
            if seconds>=timeout and mode=="dependency":
                assert ui.get("fixture0",{}).get("isError") and ui.get("fixture2",{}).get("isError") and "check-end" not in stamp
            if mode=="poll-history":
                assert len(posts)==3 and posts[-1]["has_exit_diagnostic"] and summary["check_exitCode_ui"]==outcome
                if outcome==0:
                    assert ui["fixture2"]["details"]["exitCode"]==0 and not ui["fixture3"].get("isError")
                else:
                    assert ui["fixture2"]["isError"] and ui["fixture3"]["isError"]
            if mode=="dependency" and steer is None and seconds<timeout:
                assert len(posts)==2 and not posts[0]["has_exit_diagnostic"] and posts[-1]["has_exit_diagnostic"] and posts[-1]["has_stderr_tail"], "exit output not delivered exactly in the second POST"
                assert summary["check_exitCode_ui"]==outcome, "missing real exitCode"
            if mode in ("dependency","mixed","mixed-multi","mixed-replay","dag","dag-mixed") and seconds>10 and seconds<timeout and not steer:
                t_read=next(e[0] for e in events if e[1:3]==("fixture1","completed"))
                t_end=next(e[0] for e in events if e[1:3]==("fixture0","completed"))
                assert t_end-t_read>=9000 and partial_ui, "independent read or UI progress blocked"
            if mode in ("mixed","mixed-multi") and not steer:
                assert len(posts)==2, "unexpected model turn for a true terminal dependency"
            if mode=="mixed-replay": assert len(posts)==3
            if mode in numeric_terminal_modes: assert len(posts)==3
            if mode in ("dag","dag-mixed","dag-detach","dag-alias-fanout") and not steer: assert len(posts)==2
            if mode in ("dag-history","dag-history-running","dag-forged-unlinked","mixed-forged"): assert len(posts)==3
            if mode=="dag-status": assert len(posts)==3
            if steer=="steer": assert any(r["has_steer"] and r["ms"]<5000 for r in posts), "steering was queued behind verification"
            if steer=="cancel": assert done.get("cancelled") and done_ms<5000, "cancel was not prompt"
if __name__=="__main__":
    a=argparse.ArgumentParser();a.add_argument("exe",type=lambda p:str(Path(p).resolve()));a.add_argument("--exit",type=int,default=7)
    a.add_argument("--seconds",type=float,default=11.4);a.add_argument("--control",choices=("steer","cancel","restart"));a.add_argument("--assert-correct",action="store_true")
    a.add_argument("--mode",choices=("dependency","independent","detach","handle","poll-chain","poll-history","poll-alias","poll-two-parents","mixed","mixed-multi","mixed-replay","mixed-forged","dag","dag-mixed","dag-status","dag-detach","dag-history","dag-history-running","dag-history-numeric-terminal","dag-history-numeric-terminal-early","dag-forged-unlinked","dag-alias-fanout","permission","single"),default="dependency")
    a.add_argument("--hops",type=int,default=2); a.add_argument("--timeout",type=int,default=35); a.add_argument("--interleaved",action="store_true"); a.add_argument("--ctf",action="store_true")
    n=a.parse_args();run(n.exe,n.exit,n.seconds,n.assert_correct,n.control,n.mode,n.timeout,n.interleaved,n.ctf,n.hops)
