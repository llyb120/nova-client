"""Optional real Golang oracle for the same synthetic source fixture.
Exit 77 means no actual Go compiler; it is not a successful verification.
No network access or user configuration is needed.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

# Disable user Go environment/workspaces and automatic toolchain downloads
# before even probing the executable.
isolation = {**os.environ, "GOENV": "off", "GOWORK": "off", "GOTOOLCHAIN": "local",
             "GOPROXY": "off", "GOSUMDB": "off", "GOFLAGS": ""}
try:
    version = subprocess.run(["go", "version"], env=isolation, capture_output=True, text=True, timeout=10)
except (FileNotFoundError, subprocess.TimeoutExpired):
    print("Go compiler unavailable; oracle not executed.", file=sys.stderr)
    sys.exit(77)
if version.returncode or not version.stdout.startswith("go version go"):
    print("No verified Golang compiler; oracle not executed.", file=sys.stderr)
    sys.exit(77)

fixture = json.loads((Path(__file__).parent / "fixtures/polaris-go-platform.json").read_text(encoding="utf-8"))
with tempfile.TemporaryDirectory(prefix="polaris-go-platform-") as td:
    root = Path(td)
    for relative, source in fixture.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source, encoding="utf-8")
    env = {**isolation, "CGO_ENABLED": "0", "GOARCH": "amd64", "GOCACHE": str(root / "go-cache"), "GOMODCACHE": str(root / "go-mod-cache")}
    for target, excluded in [("windows", "linux"), ("linux", "windows")]:
        raw = subprocess.check_output(["go", "list", "-mod=readonly", "-json", "./svc"],
                                      cwd=root, env={**env, "GOOS": target}, text=True, timeout=30)
        data = json.loads(raw)
        assert sorted(data["GoFiles"]) == ["entry.go", f"entry_{target}.go"], data
        assert f"entry_{excluded}.go" in data.get("IgnoredGoFiles", []), data
        print(f"GOOS={target}: active={data['GoFiles']} ignored={data['IgnoredGoFiles']}")

    # The compiler's OS/arch filename convention stops at the *first*
    # dot: these two filenames deliberately reverse a last-dot-stem guess.
    (root / "svc/entry_windows.go").rename(root / "svc/entry.extra_linux.go")
    (root / "svc/entry_linux.go").unlink()
    (root / "svc/entry_linux.extra.go").write_text(
        'package svc\n\nfunc selectNativeLabel() string {\n    return "LINUX_ONLY_962"\n}\n',
        encoding="utf-8")
    names = {"windows": "entry.extra_linux.go", "linux": "entry_linux.extra.go"}
    for target, excluded in [("windows", "linux"), ("linux", "windows")]:
        raw = subprocess.check_output(["go", "list", "-mod=readonly", "-json", "./svc"],
                                      cwd=root, env={**env, "GOOS": target}, text=True, timeout=30)
        data = json.loads(raw)
        assert sorted(data["GoFiles"]) == sorted(["entry.go", names[target]]), data
        assert names[excluded] in data.get("IgnoredGoFiles", []), data
        print(f"first-dot GOOS={target}: active={data['GoFiles']} ignored={data['IgnoredGoFiles']}")
