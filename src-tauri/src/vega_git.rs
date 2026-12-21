//! Trust boundary for the two desktop actions. Never interpolate MCP fields into a shell.
use crate::gitwt;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};
type R<T> = Result<T, String>;
pub fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}
pub fn field<'a>(v: &'a Value, key: &str) -> R<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("缺少字段 {key}"))
}
fn check(ok: bool, msg: &str) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(msg.to_string())
    }
}
fn oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn run(cwd: &str, args: &[&str]) -> R<String> {
    gitwt::run(cwd, args)
        .map_err(|_| format!("Git {} 失败，请核对本地状态、仓库权限和远端分支", args[0]))
}
fn valid_ref(cwd: &str, r: &str) -> R<()> {
    check(
        r.starts_with("refs/heads/")
            && r.len() < 230
            && r.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b)),
        "需要明确的 refs/heads/… 分支",
    )?;
    run(cwd, &["check-ref-format", r]).map(|_| ())
}
fn origin(cwd: &str) -> R<String> {
    let url = run(cwd, &["remote", "get-url", "--all", "origin"])?;
    let push = run(cwd, &["remote", "get-url", "--push", "--all", "origin"])?;
    check(
        url == push
            && !url.contains(['\r', '\n', '?', '#'])
            && ((url.starts_with("https://") && !url.contains('@'))
                || url.starts_with("git@")
                || Path::new(&url).is_absolute()),
        "需要无内嵌凭据、拉取与推送地址一致的单一 origin",
    )?;
    Ok(url)
}
pub(super) fn repo_at(path: &str) -> R<(String,String)> {
    let cwd = gitwt::repo_root(path).map_err(|_|"请选择已有提交的本地 Git 仓库")?;
    let repo = origin(&cwd)?;
    Ok((cwd,repo))
}
fn clean_path(p: &str) -> bool {
    !p.is_empty()
        && !p.contains(['\\', ':'])
        && !p.chars().any(char::is_control)
        && p.split('/').all(|seg| {
            let low = seg.to_lowercase();
            !matches!(
                low.as_str(),
                "" | "."
                    | ".."
                    | ".git"
                    | ".gitmodules"
                    | ".ssh"
                    | ".npmrc"
                    | ".netrc"
                    | "id_rsa"
                    | "id_ed25519"
            ) && !low.starts_with(".env")
                && ![".pem", ".key", ".pfx", ".p12"]
                    .iter()
                    .any(|s| low.ends_with(s))
                && !["secret", "credential", "password", "token"]
                    .iter()
                    .any(|s| low.contains(s))
        })
}
pub fn safe_text(s: &str) -> bool {
    !regex::Regex::new(r#"(?i)(PRIVATE KEY|(?:gh[pousr]_|sk-|vmcp_)[\w-]{12,}|(?:token|password|api[_-]?key|secret)["']?\s*[:=]\s*["']?\S{6,}|Bearer\s+\S{10,}|https?://[^/\s]+@)"#).unwrap().is_match(s)
}
fn is_clean(cwd: &str) -> R<bool> {
    Ok(run(
        cwd,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty())
}
fn no_conflicts(cwd: &str) -> R<()> {
    check(run(cwd, &["ls-files", "-u"])?.is_empty(), "请先解决冲突")?;
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "BISECT_START",
    ] {
        let p = run(cwd, &["rev-parse", "--git-path", marker])?;
        check(!Path::new(cwd).join(p).exists(), "请先完成当前 Git 操作")?;
    }
    Ok(())
}
pub fn preview(path: &str) -> R<Value> {
    let cwd = gitwt::repo_root(path)?;
    let repo = origin(&cwd)?;
    no_conflicts(&cwd)?;
    let head = run(&cwd, &["rev-parse", "--verify", "HEAD"])?;
    check(oid(&head), "需要已有的基础提交")?;
    let raw = gitwt::run_bytes(
        &cwd,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )?;
    let lines = std::str::from_utf8(&raw).map_err(|_| "路径不是 UTF-8")?;
    let mut files = Vec::new();
    for line in lines.split('\0').filter(|s| !s.is_empty()) {
        let path = line.get(3..).ok_or("无效 Git 状态")?;
        let file = Path::new(&cwd).join(path);
        let mut digest = String::new();
        let mut allowed = clean_path(path);
        let mut diff = String::new();
        if allowed {
            match fs::symlink_metadata(&file) {
                Ok(st) if st.is_file() && st.len() <= 1024 * 1024 => {
                    if let Ok(body) = fs::read_to_string(&file) {
                        digest = hash(&body);
                        allowed = safe_text(&body) && !body.contains('\0');
                        if allowed && line.starts_with("??") {
                            diff = body;
                        }
                    } else {
                        allowed = false
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => digest = "deleted".into(),
                _ => allowed = false,
            };
            if allowed && diff.is_empty() {
                diff = run(
                    &cwd,
                    &[
                        "--literal-pathspecs",
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "HEAD",
                        "--",
                        path,
                    ],
                )?;
                allowed = safe_text(&diff) && !diff.contains("Binary files");
            }
        }
        let marked = run(&cwd, &["--literal-pathspecs", "ls-files", "-s", "--", path])?;
        allowed &= !marked.starts_with("160000") && !marked.starts_with("120000");
        let blob = if allowed && digest != "deleted" {
            run(&cwd, &["hash-object", "--", path])?
        } else {
            String::new()
        };
        files.push(json!({"path":path,"status":&line[..2],"digest":digest,"blob":blob,"allowed":allowed,"diff":if allowed {diff.chars().take(12000).collect::<String>()}else{"可能包含敏感信息、链接或大文件，不能选取".into()}}));
        check(files.len() <= 500, "改动文件过多，请先整理")?;
    }
    let branch = gitwt::current_branch(&cwd);
    Ok(json!({"cwd":cwd,"head":head,"repo":repo,"branch":branch,"files":files}))
}
pub fn remote_head(cwd: &str, r: &str, sha: &str) -> R<()> {
    check(
        run(cwd, &["ls-remote", "--refs", "origin", r])? == format!("{sha}\t{r}"),
        "远端 SHA 与候选不一致，尚未派单",
    )
}
pub fn publish(before: &Value, selected: &[String], message: &str, r: &str) -> R<Value> {
    let cwd = field(before, "cwd")?;
    valid_ref(cwd, r)?;
    check(&preview(cwd)? == before, "预览后工作区发生变化，请重新确认")?;
    let head = field(before, "head")?;
    if !selected.is_empty() {
        check(
            !message.trim().is_empty() && safe_text(message),
            "请填写不含敏感信息的提交说明",
        )?;
        let files = before["files"].as_array().ok_or("缺少预览")?;
        let mut new_files = vec!["--literal-pathspecs", "add", "-N", "--"];
        for p in selected {
            let f = files
                .iter()
                .find(|f| f["path"] == *p && f["allowed"] == true)
                .ok_or("存在未预览或敏感文件")?;
            if f["status"] == "??" {
                new_files.push(p);
            }
        }
        if new_files.len() > 4 {
            run(cwd, &new_files)?;
        }
        let mut args = vec![
            "--literal-pathspecs",
            "commit",
            "--only",
            "-m",
            message,
            "--",
        ];
        args.extend(selected.iter().map(String::as_str));
        run(cwd, &args)?;
    }
    let sha = run(cwd, &["rev-parse", "HEAD"])?;
    if !selected.is_empty() {
        check(
            run(cwd, &["rev-parse", "HEAD^"])? == head,
            "提交基线变化，未推送",
        )?;
        let paths = gitwt::run_bytes(
            cwd,
            &["diff", "--name-only", "--no-renames", "-z", head, &sha],
        )?;
        for path in paths.split(|b| *b == 0).filter(|p| !p.is_empty()) {
            let p = std::str::from_utf8(path).map_err(|_| "路径无效")?;
            check(
                selected.iter().any(|s| s == p),
                "实际提交夹带其他文件，未推送",
            )?;
            let f = before["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["path"] == p)
                .ok_or("提交范围变化")?;
            let spec = format!("{sha}:{p}");
            let content = run(cwd, &["rev-parse", "--verify", &spec]);
            check(
                match content {
                    Ok(oid) => f["blob"] == oid,
                    Err(_) => f["digest"] == "deleted",
                },
                "提交内容与预览不同，未推送",
            )?;
        }
    } else {
        check(sha == head, "版本变化，请刷新")?;
    }
    let tree = run(cwd, &["rev-parse", &format!("{sha}^{{tree}}")])?;
    check(
        origin(cwd)? == before["repo"] && oid(&sha) && oid(&tree),
        "仓库或版本变化",
    )?;
    if remote_head(cwd, r, &sha).is_err() {
        run(
            cwd,
            &[
                "-c",
                "remote.origin.mirror=false",
                "push",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "origin",
                &format!("{sha}:{r}"),
            ],
        )
        .map_err(|_| {
            format!("本地提交 {sha} 已保留，推送失败或结果未知，未派单。请刷新预览后重试")
        })?;
    }
    remote_head(cwd, r, &sha)?;
    Ok(json!({"sha":sha,"tree":tree,"ref":r,"repo":before["repo"]}))
}
pub fn current(cwd: &str, v: &Value) -> bool {
    run(cwd, &["rev-parse", "HEAD"]).is_ok_and(|s| v["sha"] == s) && is_clean(cwd).unwrap_or(false)
}
pub fn preflight(path: &str, v: &Value, new_tree: bool) -> R<String> {
    let cwd = gitwt::repo_root(path)?;
    check(
        origin(&cwd)? == field(v, "repo")?,
        "所选仓库的 origin 与 Vega 不符",
    )?;
    if !new_tree {
        no_conflicts(&cwd)?;
        check(
            is_clean(&cwd)?,
            "本地有改动，不能在当前目录接回。请自行处理或明确选择新 worktree",
        )?;
    }
    let sha = field(v, "sha")?;
    let r = field(v, "ref")?;
    valid_ref(&cwd, r)?;
    check(
        oid(sha) && oid(field(v, "tree")?) && oid(field(v, "resultTree")?),
        "交接版本无效",
    )?;
    remote_head(&cwd, r, sha)?;
    // No default fetch refspec, no updating a checked out branch.
    run(
        &cwd,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
            r,
        ],
    )?;
    check(
        run(&cwd, &["rev-parse", "FETCH_HEAD"])? == sha
            && run(&cwd, &["rev-parse", &format!("{sha}^{{tree}}")])? == field(v, "tree")?,
        "远端提交或树不匹配",
    )?;
    Ok(cwd)
}
fn index_tree(cwd: &str, sha: &str, patch: &Path) -> R<String> {
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut result = String::new();
    for args in [
        vec!["read-tree", sha],
        vec![
            "apply",
            "--cached",
            "--whitespace=nowarn",
            "--",
            patch.to_str().ok_or("临时路径无效")?,
        ],
        vec!["write-tree"],
    ] {
        let mut cmd = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let out = cmd
            .current_dir(cwd)
            .env("GIT_INDEX_FILE", temp.path().join("index"))
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
        check(out.status.success(), "补丁校验失败，未应用")?;
        result = String::from_utf8_lossy(&out.stdout).trim().into();
    }
    Ok(result)
}
pub fn resume_base(cwd: &str, v: &Value) -> R<String> {
    let sha = field(v, "sha")?;
    check(
        oid(sha)
            && gitwt::repo_root(cwd)? == cwd
            && origin(cwd)? == field(v, "repo")?
            && run(cwd, &["rev-parse", &format!("{sha}^{{tree}}")])? == field(v, "tree")?,
        "恢复时原始仓库或基线发生变化",
    )?;
    Ok(cwd.to_owned())
}
// A retry must never apply the same patch twice. Compare against a disposable
// index at the sealed tree, including new files and unstaged edits.
fn matches_tree(dir: &str, tree: &str) -> R<bool> {
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    for args in [
        vec!["read-tree", tree],
        vec!["diff", "--no-ext-diff", "--quiet", tree, "--"],
        vec!["ls-files", "--others", "--exclude-standard", "-z"],
    ] {
        let mut cmd = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let out = cmd
            .current_dir(dir)
            .env("GIT_INDEX_FILE", temp.path().join("index"))
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() || !out.stdout.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn restore_claim(cwd: &str, target: Option<&str>, v: &Value, resume: bool) -> R<String> {
    let sha = field(v, "sha")?;
    let data = STANDARD
        .decode(v["patch"].as_str().ok_or("缺少补丁")?)
        .map_err(|_| "补丁格式错误")?;
    check(
        data.len() <= 512 * 1024 && hash(&data) == v["digest"] && oid(sha),
        "补丁校验失败",
    )?;
    let dst = target.unwrap_or(cwd);
    let temp = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    let path = temp.path().to_str().ok_or("临时路径无效")?;
    if !data.is_empty() {
        let diff = std::str::from_utf8(&data).map_err(|_| "补丁不是文本")?;
        check(
            safe_text(diff)
                && !diff.lines().any(|l| {
                    l.contains("GIT binary patch")
                        || l.starts_with("new file mode 12")
                        || l.starts_with("new file mode 16")
                        || l.starts_with("new mode 12")
                        || l.starts_with("new mode 16")
                }),
            "拒绝敏感或非普通文件",
        )?;
        fs::write(path, &data).map_err(|e| e.to_string())?;
        check(
            index_tree(cwd, sha, temp.path())? == v["resultTree"],
            "补丁结果与预览不符",
        )?;
    } else {
        check(v["tree"] == v["resultTree"], "文件树不匹配")?;
    }
    let listing = gitwt::run_bytes(
        cwd,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            sha,
            field(v, "resultTree")?,
        ],
    )?;
    let paths: Vec<_> = std::str::from_utf8(&listing)
        .map_err(|_| "补丁路径编码无效")?
        .split_terminator('\0')
        .collect();
    check(
        paths.len() <= 200 && paths.iter().all(|p| clean_path(p)) && json!(paths) == v["files"],
        "补丁文件与预览不符或含敏感路径",
    )?;
    let existing = resume && Path::new(dst).exists();
    if existing {
        let common = |dir: &str| {
            run(
                dir,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
        };
        check(
            common(dst)? == common(cwd)? && origin(dst)? == field(v, "repo")?,
            "工作树归属发生变化",
        )?;
        no_conflicts(dst)?;
        if run(dst, &["rev-parse", "HEAD"])? == sha
            && run(dst, &["diff", "--cached", "--name-only"])?.is_empty()
            && matches_tree(dst, field(v, "resultTree")?)?
        {
            return Ok(dst.to_owned());
        }
    }
    if let Some(p) = target.filter(|_| !existing) {
        check(!Path::new(p).exists(), "工作树目标已存在，未覆盖")?;
        run(cwd, &["worktree", "add", "--detach", p, sha])?;
    } else if target.is_none() {
        no_conflicts(cwd)?;
        check(is_clean(cwd)?, "本地已有改动，已阻止覆盖")?;
        if run(cwd, &["rev-parse", "HEAD"])? != sha {
            run(cwd, &["checkout", "--no-overwrite-ignore", "--detach", sha])?;
        }
    }
    check(
        run(dst, &["rev-parse", "HEAD"])? == sha && is_clean(dst)?,
        "检出后工作区异常，未应用补丁",
    )?;
    if !data.is_empty() {
        run(dst, &["apply", "--whitespace=nowarn", "--", path])?;
    }
    check(
        matches_tree(dst, field(v, "resultTree")?)?,
        "文件与交接树不一致，已保留现场",
    )?;
    Ok(dst.to_owned())
}
