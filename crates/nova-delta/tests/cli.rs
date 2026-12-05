use std::fs;
use std::process::Command;

use nova_delta::{ApplySummary, PatchSummary, ALGORITHM_BSDIFF40};
use tempfile::tempdir;

fn nova_delta_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nova-delta")
}

#[test]
fn cli_diff_apply_and_sha256_smoke_roundtrip() {
    let dir = tempdir().unwrap();
    let old_path = dir.path().join("old.exe");
    let new_path = dir.path().join("new.exe");
    let patch_path = dir.path().join("delta.patch");
    let out_path = dir.path().join("patched.exe");

    let mut old_data = Vec::with_capacity(128 * 1024);
    for i in 0..(128 * 1024) {
        old_data.push(((i * 31) ^ (i >> 5)) as u8);
    }
    let mut new_data = Vec::with_capacity(old_data.len() + 2048);
    new_data.extend_from_slice(&old_data[..4096]);
    new_data.extend_from_slice(&[0xCCu8; 512]);
    new_data.extend_from_slice(&old_data[4096..96 * 1024]);
    new_data.extend_from_slice(&old_data[97 * 1024..]);
    new_data.extend_from_slice(b"CLI_SMOKE_TAIL_V2");

    fs::write(&old_path, &old_data).unwrap();
    fs::write(&new_path, &new_data).unwrap();

    // 1. nova-delta sha256
    let sha_out = Command::new(nova_delta_bin())
        .arg("sha256")
        .arg(&new_path)
        .output()
        .unwrap();
    assert!(
        sha_out.status.success(),
        "sha256 failed: {}",
        String::from_utf8_lossy(&sha_out.stderr)
    );
    let sha_stdout = String::from_utf8(sha_out.stdout).unwrap();
    assert!(sha_stdout.ends_with('\n'));
    let new_sha = sha_stdout.trim().to_string();
    assert_eq!(new_sha.len(), 64);

    // 2. nova-delta diff --json
    let diff_out = Command::new(nova_delta_bin())
        .args(["diff", "--old"])
        .arg(&old_path)
        .arg("--new")
        .arg(&new_path)
        .arg("--out")
        .arg(&patch_path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        diff_out.status.success(),
        "diff failed: {}",
        String::from_utf8_lossy(&diff_out.stderr)
    );
    let diff_json = String::from_utf8(diff_out.stdout).unwrap();
    let diff_val: serde_json::Value = serde_json::from_str(diff_json.trim()).unwrap();
    assert_eq!(diff_val["algorithm"], ALGORITHM_BSDIFF40);
    assert_eq!(diff_val["toSha256"], new_sha);
    let summary: PatchSummary = serde_json::from_value(diff_val).unwrap();
    assert_eq!(summary.to_size, new_data.len() as u64);

    // 3. nova-delta apply --json with all verification flags
    let apply_out = Command::new(nova_delta_bin())
        .args(["apply", "--old"])
        .arg(&old_path)
        .arg("--patch")
        .arg(&patch_path)
        .arg("--out")
        .arg(&out_path)
        .arg("--patch-sha256")
        .arg(&summary.patch_sha256)
        .arg("--to-sha256")
        .arg(&summary.to_sha256)
        .arg("--to-size")
        .arg(summary.to_size.to_string())
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        apply_out.status.success(),
        "apply failed: {}",
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let apply_summary: ApplySummary =
        serde_json::from_str(String::from_utf8(apply_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(apply_summary.to_sha256, new_sha);
    assert_eq!(apply_summary.to_size, new_data.len() as u64);
    assert_eq!(fs::read(&out_path).unwrap(), new_data);

    // 4. Reject bad --to-sha256 with non-zero exit code
    let bad_out = dir.path().join("should_not_exist.exe");
    let bad_apply = Command::new(nova_delta_bin())
        .args(["apply", "--old"])
        .arg(&old_path)
        .arg("--patch")
        .arg(&patch_path)
        .arg("--out")
        .arg(&bad_out)
        .args([
            "--to-sha256",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ])
        .output()
        .unwrap();
    assert!(!bad_apply.status.success());
    assert!(!bad_out.exists());
    let stderr = String::from_utf8_lossy(&bad_apply.stderr);
    assert!(stderr.contains("SHA-256 mismatch"), "unexpected stderr: {stderr}");

    // 5. Human-readable mode + --flag=value syntax
    let patch2 = dir.path().join("delta2.patch");
    let out2 = dir.path().join("patched2.exe");
    let diff_plain = Command::new(nova_delta_bin())
        .arg("diff")
        .arg(format!("--old={}", old_path.display()))
        .arg(format!("--new={}", new_path.display()))
        .arg(format!("--out={}", patch2.display()))
        .output()
        .unwrap();
    assert!(diff_plain.status.success());
    assert!(String::from_utf8_lossy(&diff_plain.stdout).contains("algorithm=bsdiff40"));

    let apply_plain = Command::new(nova_delta_bin())
        .arg("apply")
        .arg(format!("--old={}", old_path.display()))
        .arg(format!("--patch={}", patch2.display()))
        .arg(format!("--out={}", out2.display()))
        .arg(format!("--to-sha256={new_sha}"))
        .arg(format!("--to-size={}", new_data.len()))
        .output()
        .unwrap();
    assert!(apply_plain.status.success());
    assert_eq!(fs::read(&out2).unwrap(), new_data);
}

#[test]
fn cli_rejects_missing_or_invalid_arguments() {
    let no_args = Command::new(nova_delta_bin()).output().unwrap();
    assert!(!no_args.status.success());

    let bad_cmd = Command::new(nova_delta_bin()).arg("bogus").output().unwrap();
    assert!(!bad_cmd.status.success());

    let help = Command::new(nova_delta_bin()).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("nova-delta diff"));
}
