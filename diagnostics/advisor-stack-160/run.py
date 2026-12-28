"""Dedicated never-merge Windows diagnosis; no application credentials or models."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib
import trace_sources

BASE = "f674925841d2c947dbe8794389715a6a1ed806dc"
CURRENT = "278695371f14ae06a00dc79bb03209733ebe2cc8"
TREE = {BASE: "e1d85f4e07ed7fdf361e89f40c256a583c36d56e",
        CURRENT: "2353270718299ae68198f31ef367534c42c019ff"}
PARENT = {BASE: "f395e531f90ca2680d498bcc849d05b45938c325", CURRENT: BASE}
TURN = "src-tauri/src/lyra/turn.rs"
GATE = "src-tauri/src/lyra/turn/advisor_gate.rs"
DELEGATE = "src-tauri/src/orchestrator/delegate.rs"
FIXTURE = "src-tauri/src/lyra/response_state_tests.rs"
PROVIDER = "src-tauri/src/lyra/provider.rs"
CARGO_CONFIG = ".cargo/config.toml"
CARGO_LOCK = "src-tauri/Cargo.lock"
RUNNER_CARGO_CONFIG = b"[net]\ngit-fetch-with-cli = true\n"
CARGO_CONFIG_PIN = "e15d71434e2183e1bf45b568677dcede2e45bddf"
FIXTURE_TEST = "lyra::provider::response_state_tests::builtin_skill_activation_keeps_responses_checkpoint"
WIRE_FIXTURE_TEST = "lyra::provider::response_state_tests::builtin_skill_wire_and_rollout"
PIN = {
    PROVIDER: "7886b74a0472e92cc069d0b9f8f118b4ad4b0bbe",
    FIXTURE: "067031bec31baa42d223dd2f382e9811fc532c87",
    CARGO_CONFIG: CARGO_CONFIG_PIN,
}
PROBE_DIR = Path(__file__).resolve().parent


def git(source: Path, *args: str) -> bytes:
    return subprocess.check_output(["git", "-C", str(source), *args])


def assert_once_replace(data: bytes, old: bytes, new: bytes) -> bytes:
    assert data.count(old) == 1, "exact source fragment changed"
    return data.replace(old, new, 1)


def boxed_delegate(original: bytes) -> bytes:
    # Heap-place only the new mandatory advisor adapter state at its public
    # async boundary; no spawn, no timeout, no budget, no changed execution.
    # This is a hypothesis arm, not a presumed product fix.
    start = b"""pub(crate) async fn execute_bound_advisor(
    thread_id: &str,
    config_revision: u64,
    expected_scope: &str,
    role: AdvisorRole,
    prompt: String,
    cancelled: Arc<AtomicBool>,
    on_progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> Result<BoundAdvisorReceipt, String> {
"""
    changed = b"""pub(crate) fn execute_bound_advisor<'a>(
    thread_id: &'a str,
    config_revision: u64,
    expected_scope: &'a str,
    role: AdvisorRole,
    prompt: String,
    cancelled: Arc<AtomicBool>,
    on_progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundAdvisorReceipt, String>> + Send + 'a>> {
    Box::pin(async move {
"""
    end = b"""    result
}

/// MCP tool dispatcher invoked from `automation_mcp.rs`."""
    changed_end = b"""    result
    })
}

/// MCP tool dispatcher invoked from `automation_mcp.rs`."""
    out = assert_once_replace(original, start, changed)
    out = assert_once_replace(out, end, changed_end)
    # Prove all code inside the original execution adapter stayed byte exact.
    assert assert_once_replace(assert_once_replace(out, changed, start), changed_end, end) == original
    return out


def raw_blob(source: Path, path: str) -> bytes:
    return git(source, "cat-file", "blob", f"HEAD:{path}")


def raw_commit_parents(source: Path) -> list[str]:
    # actions/checkout uses fetch-depth=1 by default. Rev traversal
    # intentionally hides a shallow boundary's parents, but the actual
    # commit object's cryptographic header retains its exact parent(s).
    headers, separator, _message = git(source, "cat-file", "-p", "HEAD").partition(b"\n\n")
    assert separator, "malformed commit header"
    return [line[len(b"parent "):].decode("ascii")
            for line in headers.splitlines() if line.startswith(b"parent ")]


def validate(source: Path, arm: str) -> dict:
    ref = BASE if arm == "base" else CURRENT
    assert git(source, "rev-parse", "HEAD").strip().decode() == ref
    assert git(source, "rev-parse", "HEAD^{tree}").strip().decode() == TREE[ref]
    assert raw_commit_parents(source) == [PARENT[ref]]
    assert not git(source, "diff", "--name-only", "HEAD").strip()
    pins = dict(PIN)
    pins[TURN] = "bbb89a6a480326c1dc26b02cd62a45f8eecd35a9" if arm == "base" else "69b80d8ad7debdda5f93421be0675d089bfe6f80"
    if arm != "base":
        pins[GATE] = "c97835bc1a17153fed514046df1053673082f2f1"
        pins[DELEGATE] = "6f541e8b0a41edecd739455a96547eedb1835484"
    for path, sha in pins.items():
        actual = git(source, "rev-parse", f"HEAD:{path}").strip().decode()
        assert actual == sha, (path, actual, sha)
    return {"arm": arm, "ref": ref, "tree": TREE[ref], "parent": PARENT[ref], "pins": pins}


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def configure_runner_cargo(source: Path) -> dict:
    # This is the exact disposable replacement in both official generic CI
    # workflows, applied only after untouched source identity validation.
    official = raw_blob(source, ".github/workflows/ci.yml")
    assert b"printf '%s\\n' '[net]' 'git-fetch-with-cli = true' > .cargo/config.toml" in official
    original = raw_blob(source, CARGO_CONFIG)
    assert git(source, "rev-parse", f"HEAD:{CARGO_CONFIG}").strip().decode() == CARGO_CONFIG_PIN
    (source / CARGO_CONFIG).write_bytes(RUNNER_CARGO_CONFIG)
    assert (source / CARGO_CONFIG).read_bytes() == RUNNER_CARGO_CONFIG
    assert git(source, "diff", "--name-only", "HEAD").decode().splitlines() == [CARGO_CONFIG]
    return {"path": CARGO_CONFIG, "original_blob": CARGO_CONFIG_PIN,
            "original_sha256": sha256(original),
            "replacement_sha256": sha256(RUNNER_CARGO_CONFIG),
            "replacement_bytes": len(RUNNER_CARGO_CONFIG),
            "replacement_text": RUNNER_CARGO_CONFIG.decode()}


def manifest_paths(source: Path) -> list[str]:
    return sorted(x for x in git(source, "ls-tree", "-r", "--name-only", "HEAD").decode().splitlines()
                  if x == "Cargo.toml" or x.endswith("/Cargo.toml"))


def compare_cargo_manifests(base: Path, current: Path) -> list[dict]:
    paths = manifest_paths(base)
    assert paths == manifest_paths(current)
    assert "src-tauri/Cargo.toml" in paths
    report = []
    for path in paths:
        a, b = raw_blob(base, path), raw_blob(current, path)
        old = git(base, "rev-parse", f"HEAD:{path}").strip().decode()
        new = git(current, "rev-parse", f"HEAD:{path}").strip().decode()
        if a != b:
            # The known change is ordering/comment placement only; assert
            # actual parsed TOML equality rather than assuming it.
            assert path == "src-tauri/Cargo.toml"
            assert old == "1555c628d8e9e86a213e974cfc19310738b1c586"
            assert new == "3eef8d94eeda97eb61dc905f79bfcf217d1132f1"
        assert tomllib.loads(a.decode()) == tomllib.loads(b.decode()), path
        report.append({"path": path, "base_blob": old, "current_blob": new,
                       "byte_equal": a == b, "toml_equal": True})
    return report


def check_ignored_untracked_lock(source: Path) -> None:
    assert not git(source, "ls-tree", "-r", "--name-only", "HEAD", CARGO_LOCK).strip()
    assert git(source, "check-ignore", CARGO_LOCK).strip().decode() == CARGO_LOCK
    assert not (source / CARGO_LOCK).exists()


def resolve_shared_lock(base: Path, current: Path, out: Path, env: dict, compiler: str) -> int:
    # Both pins are independently untouched and strictly validated before any
    # resolver configuration or ignored lock is written to the checked-out source.
    base_info = validate(base, "base")
    current_info = validate(current, "current")
    manifests = compare_cargo_manifests(base, current)
    check_ignored_untracked_lock(base)
    check_ignored_untracked_lock(current)
    infra = configure_runner_cargo(current)
    log = out / "cargo-generate-lockfile.log"
    command = ["cargo", "generate-lockfile", "--manifest-path", "src-tauri/Cargo.toml"]
    print("ADVISOR_STACK_RESOLVE_LOCK", json.dumps(command), flush=True)
    with log.open("wb") as f:
        result = subprocess.run(command, cwd=current, env=env, stdout=f, stderr=subprocess.STDOUT)
        f.write(f"\nADVISOR_STACK_EXIT {result.returncode}\n".encode())
    data = {"schema": "nova-advisor-stack-shared-lock-v1", "compiler": compiler,
            "base": base_info, "current": current_info, "manifest_comparison": manifests,
            "infrastructure_override": infra, "lock_generate_exit": result.returncode,
            "resolver_log_sha256": sha256(log.read_bytes())}
    if result.returncode != 0:
        (out / "lock.json").write_text(json.dumps(data, indent=2), encoding="utf-8")
        return result.returncode
    lock = (current / CARGO_LOCK).read_bytes()
    assert any(p.get("name") == "nova" for p in tomllib.loads(lock.decode()).get("package", []))
    assert git(current, "diff", "--name-only", "HEAD").decode().splitlines() == [CARGO_CONFIG]
    data["lock_sha256"] = sha256(lock)
    data["lock_bytes"] = len(lock)
    (out / "Cargo.lock").write_bytes(lock)
    (out / "lock.json").write_text(json.dumps(data, indent=2), encoding="utf-8")
    print("ADVISOR_STACK_LOCK", data["lock_sha256"], len(lock), flush=True)
    return 0


def install_shared_lock(source: Path, arm: str, lock_dir: Path, infra: dict, compiler: str) -> tuple[bytes, dict]:
    # Current and boxed (and baseline, whose complete Cargo manifests were
    # shown semantically identical) consume one actual resolved dependency set.
    # --locked in each real test prevents any new resolution.
    meta = json.loads((lock_dir / "lock.json").read_text(encoding="utf-8"))
    lock = (lock_dir / "Cargo.lock").read_bytes()
    assert meta["schema"] == "nova-advisor-stack-shared-lock-v1"
    assert meta["compiler"] == compiler and meta["lock_generate_exit"] == 0
    assert meta["base"]["ref"] == BASE and meta["base"]["tree"] == TREE[BASE]
    assert meta["current"]["ref"] == CURRENT and meta["current"]["tree"] == TREE[CURRENT]
    assert meta["infrastructure_override"] == infra
    assert meta["lock_sha256"] == sha256(lock) and meta["lock_bytes"] == len(lock)
    rows = meta["manifest_comparison"]
    assert sorted(x["path"] for x in rows) == manifest_paths(source)
    assert all(x["toml_equal"] and
               git(source, "rev-parse", f"HEAD:{x['path']}").strip().decode() ==
                   x["base_blob" if arm == "base" else "current_blob"] for x in rows)
    assert any(p.get("name") == "nova" for p in tomllib.loads(lock.decode()).get("package", []))
    check_ignored_untracked_lock(source)
    (source / CARGO_LOCK).write_bytes(lock)
    assert (source / CARGO_LOCK).read_bytes() == lock
    return lock, {"sha256": sha256(lock), "bytes": len(lock),
                  "resolved_source": CURRENT, "manifest_comparison": rows}


def test(source: Path, out: Path, env: dict, label: str, filters: list[str]) -> dict:
    args = ["cargo", "test", "--manifest-path", "src-tauri/Cargo.toml",
            "--locked", "--lib", *filters]
    log = out / (label + ".log")
    print("ADVISOR_STACK_COMMAND", label, json.dumps(args), flush=True)
    with log.open("wb") as f:
        proc = subprocess.Popen(args, cwd=source, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT)
        assert proc.stdout is not None
        for line in iter(proc.stdout.readline, b""):
            f.write(line)
            # stdout in Actions receives only the synthetic test's official log.
            print(line.decode("utf-8", errors="replace").rstrip(), flush=True)
        code = proc.wait()
        f.write(f"\nADVISOR_STACK_EXIT {code}\n".encode())
    data = log.read_bytes()
    print("ADVISOR_STACK_EXIT", label, code, flush=True)
    clean = re.sub(rb"\x1b\[[0-9;?]*[ -/]*[@-~]", b"", data)
    return {
        "label": label,
        "exit": code,
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
        "fixture_passed": FIXTURE_TEST.encode() + b" ... ok" in clean,
        "fixture_overflow": re.search(rb"thread '" + re.escape(FIXTURE_TEST.encode()) +
            rb"' \([0-9]+\) has overflowed its stack", clean) is not None and b"STATUS_STACK_OVERFLOW" in clean,
        "wire_fixture_passed": WIRE_FIXTURE_TEST.encode() + b" ... ok" in clean,
        "wire_fixture_overflow": re.search(rb"thread '" + re.escape(WIRE_FIXTURE_TEST.encode()) +
            rb"' \([0-9]+\) has overflowed its stack", clean) is not None and b"STATUS_STACK_OVERFLOW" in clean,
        "full_summary": [s.decode() for s in re.findall(rb"test result: (?:ok|FAILED)\.[^\r\n]*", clean)],
        "stack_trace_checkpoints": [s.decode() for s in re.findall(
            rb"ADVISOR_STACK_TRACE stage=[A-Za-z_]+ tid=[0-9]+ (?:span=[0-9]+ used=[0-9]+ remaining=[0-9]+|outside_system_stack=1)", clean)],
        "sizes": [s.decode() for s in re.findall(rb"ADVISOR_STACK_SIZE [A-Za-z_]+ [0-9]+", clean)],
        "checkpoints": [s.decode() for s in re.findall(rb"ADVISOR_STACK_CHECKPOINT [A-Za-z_]+", clean)],
    }


def has_size(result: dict, name: str) -> bool:
    return any(x.startswith("ADVISOR_STACK_SIZE " + name + " ") for x in result["sizes"])


def configure_console() -> None:
    # Windows Actions can redirect Python stdout/stderr using cp1252.
    # Cargo's ignored-test reasons and diagnostics are UTF-8. Keep raw
    # subprocess bytes as-is in the evidence log, but make console printing
    # Unicode-safe so capture itself cannot interrupt the actual native gate.
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")


def main() -> int:
    configure_console()
    ap = argparse.ArgumentParser()
    ap.add_argument("--arm", choices=["base", "current", "boxed"])
    ap.add_argument("--resolve-lock", action="store_true")
    ap.add_argument("--base-source", type=Path)
    ap.add_argument("--lock-dir", type=Path)
    ap.add_argument("--source", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args()
    source, out = a.source.resolve(), a.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    for key in ["NOVA_AUTOMATION_MCP_URL", "NOVA_AUTOMATION_MCP_TOKEN"]:
        env.pop(key, None)
    # Do not increase (or normalize) a preexisting process/thread stack setting.
    assert "RUST_MIN_STACK" not in env, "unexpected stack override; not the reported default"
    compiler = subprocess.check_output(["rustc", "--version"], env=env).decode().strip()
    assert compiler == "rustc 1.101.0 (4fe83d837 2026-12-22)", compiler
    if a.resolve_lock:
        assert a.base_source is not None and a.arm is None and a.lock_dir is None
        return resolve_shared_lock(a.base_source.resolve(), source, out, env, compiler)
    assert a.arm is not None and a.lock_dir is not None and a.base_source is None
    info = validate(source, a.arm)
    info["compiler"] = compiler
    infra = configure_runner_cargo(source)
    lock, lock_info = install_shared_lock(source, a.arm, a.lock_dir.resolve(), infra, compiler)
    info["infrastructure_override"] = infra
    info["shared_lock"] = lock_info
    expected_behavior_paths = [CARGO_CONFIG]
    if a.arm == "boxed":
        before = raw_blob(source, DELEGATE)
        after = boxed_delegate(before)
        (source / DELEGATE).write_bytes(after)
        expected_behavior_paths.append(DELEGATE)
        (out / "boxed-production-only.patch").write_bytes(git(source, "diff", "--binary", "--full-index", "HEAD", "--", DELEGATE))
        info["boxed_source_sha256"] = hashlib.sha256(after).hexdigest()
    assert git(source, "diff", "--name-only", "HEAD").decode().splitlines() == sorted(expected_behavior_paths)
    info["behavior_diff"] = sorted(expected_behavior_paths)
    assert (source / CARGO_LOCK).read_bytes() == lock

    results = []
    def run(label: str, *filters: str) -> dict:
        assert (source / CARGO_LOCK).read_bytes() == lock
        result = test(source, out, env, label, list(filters))
        assert (source / CARGO_LOCK).read_bytes() == lock, "resolved dependency lock changed"
        result["shared_lock_sha256"] = sha256(lock)
        results.append(result)
        (out / "results.json").write_text(json.dumps({**info, "results": results}, indent=2), encoding="utf-8")
        return result

    # These two runs precede ALL diagnostic source instrumentation.
    # The boxed arm changes production boundary only, while base/current retain
    # their exact unmodified production and test source.
    exact = run("exact_existing_fixture", FIXTURE_TEST, "--", "--exact", "--nocapture")
    wire = run("exact_existing_wire_rollout", WIRE_FIXTURE_TEST, "--", "--exact", "--nocapture")
    full = run("original_full_lyra", "lyra::")
    if a.arm == "boxed":
        bound = run("existing_bound_advisor", "orchestrator::delegate::bound_advisor_tests")
        planner = run("existing_advisor_gate", "lyra::turn::advisor_gate")
        ctf = run("existing_native_ctf_json_pointer", "native_ctf_json_pointer")
    else:
        bound = planner = ctf = None

    # Separate measurement build; its results must never validate either
    # uninstrumented ordinary fixture or stand in for its assertions. Add
    # only static stack checkpoints to temporary actual source, no production
    # change and no new boxed boundaries. The probe itself can perturb layout.
    originals = {p: raw_blob(source, p) for p in trace_sources.TRACE_PATHS}
    instrumented = trace_sources.instrument(originals)
    instrumented[TURN] += (PROBE_DIR / "turn-probe.rs").read_bytes()
    for p, bb in instrumented.items():
        (source / p).write_bytes(bb)
    if a.arm != "base":
        (source / GATE).write_bytes(raw_blob(source, GATE) + (PROBE_DIR / "gate-probe.rs").read_bytes())
    measurement_only = list(trace_sources.TRACE_PATHS) + ([GATE] if a.arm != "base" else [])
    info["trace_instrumented_sha256"] = {p: sha256(bb) for p,bb in instrumented.items()}
    info["measurement_diff"] = git(source, "diff", "--name-only", "HEAD").decode().splitlines()
    assert info["measurement_diff"] == sorted(expected_behavior_paths + measurement_only)
    info["measurement_only"] = sorted(measurement_only)
    turn = run("measure_turn_types", "stack_diagnostic_turn_sizes", "--", "--nocapture")
    gate = run("measure_advisor_types", "stack_diagnostic_advisor_sizes", "--", "--nocapture") if a.arm != "base" else None
    construct = run("measure_real_inner_constructor", "stack_diagnostic_inner_constructor", "--", "--nocapture")
    entry = run("measure_no_model_bound_adapter_entry", "stack_diagnostic_bound_adapter_entry", "--", "--nocapture") if a.arm != "base" else None
    # Both traces use the original fixture bodies with static checkpoint
    # statements inserted only in this disposable second build. Do not count
    # a traced pass as the corresponding uninstrumented native pass.
    trace_first = run("trace_existing_fixture", FIXTURE_TEST, "--", "--exact", "--nocapture")
    trace_wire = run("trace_existing_wire_rollout", WIRE_FIXTURE_TEST, "--", "--exact", "--nocapture")
    # A failed fixture may not reach the first checkpoint. Retain its real
    # output/exit and make missing stage evidence explicit.
    def valid_stack_rows(result: dict) -> bool:
        valid = 0
        for row in result["stack_trace_checkpoints"]:
            match = re.search(r" span=([0-9]+) used=([0-9]+) remaining=([0-9]+)$", row)
            if match is None:
                continue  # outside_system_stack is explicitly not a measurement
            span, used, remaining = map(int, match.groups())
            assert span > 0 and used + remaining == span, "invalid stack checkpoint arithmetic"
            valid += 1
        return valid > 0

    traces_present = valid_stack_rows(trace_first) and valid_stack_rows(trace_wire)

    # Constructor probe may itself hit the original stack fault. This is
    # diagnostic evidence, never an accepted production pass.
    sizes_ok = turn["exit"] == 0 and all(has_size(turn, k) for k in ("call_tool", "run_tools_with_speculative"))
    if gate is not None:
        sizes_ok = sizes_ok and gate["exit"] == 0 and all(has_size(gate,k) for k in ("execute_bound_advisor_return","perform","manual","auto"))
    if a.arm == "current":
        behavior_ok = (exact["fixture_overflow"] or full["fixture_overflow"])
        # If targeted happens to pass, it must really have passed the named old
        # fixture; do not conflate arbitrary failures with this reported crash.
        behavior_ok = behavior_ok and (exact["fixture_overflow"] or (exact["exit"] == 0 and exact["fixture_passed"]))
        behavior_ok = behavior_ok and (full["fixture_overflow"] or (full["exit"] == 0 and full["fixture_passed"]))
        behavior_ok = behavior_ok and (wire["wire_fixture_overflow"] or (wire["exit"] == 0 and wire["wire_fixture_passed"]))
        constructor_ok = (construct["exit"] == 0 and has_size(construct, "run_turn_inner_state")) or (
            construct["exit"] != 0 and "ADVISOR_STACK_CHECKPOINT before_run_turn_inner_constructor" in construct["checkpoints"]
            and b"STATUS_STACK_OVERFLOW" in (out / "measure_real_inner_constructor.log").read_bytes())
    else:
        behavior_ok = exact["exit"] == 0 and exact["fixture_passed"] and full["exit"] == 0 and full["fixture_passed"]
        behavior_ok = behavior_ok and wire["exit"] == 0 and wire["wire_fixture_passed"] and full["wire_fixture_passed"]
        behavior_ok = behavior_ok and any(re.search(r"test result: ok\. [7-9][0-9]{2} passed; 0 failed; 6 ignored", z) for z in full["full_summary"])
        behavior_ok = behavior_ok and all(x["exit"] == 0 and any(re.search(r"test result: ok\. [1-9][0-9]* passed", z) for z in x["full_summary"]) for x in (bound,planner,ctf) if x is not None)
        constructor_ok = construct["exit"] == 0 and has_size(construct, "run_turn_inner_state")
        if entry is not None:
            constructor_ok = constructor_ok and entry["exit"] == 0 and "ADVISOR_STACK_CHECKPOINT after_empty_bound_adapter" in entry["checkpoints"]
    verdict = bool(sizes_ok and behavior_ok and constructor_ok and traces_present)
    (out / "results.json").write_text(json.dumps({**info, "results": results, "diagnostic_arm_observed": verdict,
                    "behavior_expected": bool(behavior_ok), "type_probes_ok": bool(sizes_ok),
                    "constructor_probe_expected": bool(constructor_ok),
                    "both_traces_have_stage_evidence": traces_present,
                    "trace_only_not_production_acceptance": True}, indent=2), encoding="utf-8")
    print("ADVISOR_STACK_DIAGNOSTIC_ARM_OBSERVED", a.arm, verdict, flush=True)
    return 0 if verdict else 1


if __name__ == "__main__":
    sys.exit(main())
