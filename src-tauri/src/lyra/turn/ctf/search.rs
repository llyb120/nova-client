//! Classify only searches already submitted in the SAME model batch. This
//! predicate never grants a tool, creates a command or changes its arguments.
use super::{sensitive, source};
use regex::Regex;
use serde_json::Value;
use std::{path::Path, sync::LazyLock};

// A deliberately small intersection of shell syntaxes. Require complete
// tokens, no interpolation, expansion, attached quotes, redirection, script
// blocks or control operators. Reject every unknown flag (notably rg --pre,
// --hostname-bin and compressed search). Unknown syntax never triggers extra reads.
static ARG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"^(?:"[^"'$\x60;&<>\\]*(?:\\[^"'$\x60;&<>\\][^"'$\x60;&<>\\]*)*"|'[^'"$\x60;&<>]*'|[\p{L}\p{N}_.:/-]+)(?:[ \t]+|$)"#
).unwrap()
});
static FILTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:select-object|select)[ \t]+(?:-skip[ \t]+[0-9]{1,6}[ \t]+)?-first[ \t]+[1-9][0-9]{0,4}$"
).unwrap()
});

fn flag(s: &str) -> bool {
    matches!(
        s,
        "--files"
            | "--files-with-matches"
            | "--line-number"
            | "--glob"
            | "--type"
            | "--fixed-strings"
            | "--no-heading"
            | "--ignore-case"
            | "--context"
            | "--max-count"
            | "--count"
            | "--column"
            | "--hidden"
            | "--no-ignore"
            | "--smart-case"
            | "--with-filename"
            | "--after-context"
            | "--before-context"
    ) || s.strip_prefix('-').is_some_and(|v| {
        !v.is_empty()
            && v.chars()
                .all(|c| "icnlwFSsgtABCHmeor0123456789".contains(c))
    })
}

fn valid_args(mut rest: &str, powershell: bool) -> bool {
    let mut any = false;
    while !rest.is_empty() {
        if let Some(pipe) = rest.strip_prefix('|') {
            if !any || !powershell {
                return false;
            }
            let filter = pipe.trim();
            if FILTER.is_match(filter) {
                return true;
            }
            let Some(pattern) = filter.strip_prefix("Select-String -Pattern ") else {
                return false;
            };
            let Some(arg) = ARG.find(pattern) else {
                return false;
            };
            let next = pattern[arg.end()..].trim();
            return !pattern.starts_with('-')
                && (next.is_empty()
                    || next
                        .strip_prefix('|')
                        .is_some_and(|s| FILTER.is_match(s.trim())));
        }
        let Some(token) = ARG.find(rest) else {
            return false;
        };
        let raw = token.as_str().trim_end();
        let word = raw.trim_matches(['"', '\'']);
        if word.starts_with('-') && !flag(word) {
            return false;
        }
        any = true;
        rest = &rest[token.end()..];
    }
    any
}

pub(super) static GIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^git (?:status|log|show|diff|ls-files|check-ignore|rev-parse)(?: +(?:--|--(?:short|oneline|stat|name-only|no-patch|no-color|decorate|graph|summary|branch|porcelain|cached|ignored)|-[0-9]+|-[vps]|[a-zA-Z0-9_./][a-zA-Z0-9_./-]*))*$"
).unwrap()
});
pub(super) static CONTENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^get-content +(?:-literalpath +)?[a-z0-9_./][a-z0-9_./-]*(?: +-totalcount +[0-9]+)?(?: *\| *select-object(?: +-skip +[0-9]+)? +-first +[0-9]+)?$"
).unwrap()
});

fn in_project(segment: &str, cwd: &Path) -> bool {
    let Some(raw) = segment
        .strip_prefix("cd ")
        .or_else(|| segment.strip_prefix("Set-Location "))
    else {
        return false;
    };
    let raw = raw.trim();
    let path = raw
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(raw);
    if path == "." {
        return true;
    }
    if path.is_empty()
        || (raw == path && path.contains(' '))
        || !path
            .chars()
            .all(|c| c.is_alphanumeric() || "_-./\\: ".contains(c))
    {
        return false;
    }
    let actual = cwd.to_string_lossy().replace('\\', "/");
    let target = path.replace('\\', "/");
    target == actual || (cfg!(windows) && actual.eq_ignore_ascii_case(&target))
}

// Some shells prefix every command with a literal cd to the session root.
// Strip it for analysis only. Do not simulate cd to a different directory.
fn query<'a>(args: &'a Value, ps: bool, cwd: &Path) -> Option<&'a str> {
    let cmd = args["command"].as_str()?;
    if !args
        .as_object()?
        .keys()
        .all(|k| matches!(k.as_str(), "command" | "timeout"))
        || cmd.len() > 4096
        || cmd.contains(['\n', '\r', '\0'])
    {
        return None;
    }
    let cmd = cmd.trim();
    if let Some((first, rest)) = cmd.split_once(';') {
        if (ps || first.starts_with("cd ")) && in_project(first.trim(), cwd) {
            return Some(rest.trim());
        }
    }
    Some(cmd)
}

pub(super) fn scan(cmd: &str, ps: bool) -> Option<&str> {
    let (name, rest) = cmd.split_once(' ')?;
    if !(name == "rg" || (!ps && name == "grep")) {
        return None;
    }
    // grep has a different flag alphabet. Only the small, common subset
    // accepted by roots() is eligible for grep.
    if name == "grep" {
        roots(rest.trim_start(), true)?;
    }
    if cmd.contains(['“', '”', '‘', '’', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let rest = rest.trim_start();
    valid_args(rest, ps).then_some(rest)
}

pub(super) fn observation(args: &Value, ps: bool, cwd: &Path) -> bool {
    let Some(cmd) = query(args, ps, cwd) else {
        return false;
    };
    let mut count = 0;
    for segment in cmd.split(';').map(str::trim) {
        if matches!(segment, "echo ---" | "Write-Output '---'") && count > 0 {
            continue;
        }
        if !(GIT.is_match(segment)
            || (ps && CONTENT.is_match(segment))
            || scan(segment, ps).is_some())
        {
            return false;
        }
        count += 1;
    }
    count > 0
}

fn roots(rest: &str, grep: bool) -> Option<Vec<String>> {
    parse_roots(rest, grep, false)
}

fn parse_roots(mut rest: &str, grep: bool, context: bool) -> Option<Vec<String>> {
    let (mut numbered, mut pattern, mut skip) = (false, false, false);
    let mut roots = Vec::new();
    while !rest.is_empty() && !rest.starts_with('|') {
        let m = ARG.find(rest)?;
        let word = m.as_str().trim().trim_matches(['"', '\'']);
        rest = &rest[m.end()..];
        if skip {
            skip = false;
            continue;
        }
        match word {
            "-n" | "--line-number" => numbered = true,
            "-A" | "-B" | "-C" | "--context" | "--after-context" | "--before-context"
                if context && !grep =>
            {
                let amount = ARG.find(rest)?;
                if amount.as_str().trim().parse::<u16>().ok()? > 500 {
                    return None;
                }
                rest = &rest[amount.end()..];
            }
            "-m" | "--max-count" if !grep => {
                let limit = ARG.find(rest)?;
                let n = limit.as_str().trim().parse::<usize>().ok()?;
                if !(1..=10000).contains(&n) {
                    return None;
                }
                rest = &rest[limit.end()..];
            }
            "-rn" | "-nr" | "-nH" | "-Hn" | "-rnH" if grep => numbered = true,
            "-r" if grep => (),
            "-g" | "--glob" | "-t" | "--type" if !grep => skip = true,
            "-F" | "-i" | "-w" | "-H" | "--with-filename" => (),
            "-S" | "--no-heading" if !grep => (),
            _ if word.starts_with('-') => return None,
            _ if !pattern => pattern = true,
            _ => {
                let root = word.trim_end_matches('/').replace('\\', "/");
                let root = root.strip_prefix("./").unwrap_or(&root);
                if root == "." {
                    roots.push(String::new());
                    continue;
                }
                if root
                    .split('/')
                    .any(|p| p.is_empty() || p.starts_with('.') || p.contains(':'))
                {
                    return None;
                }
                roots.push(root.to_owned());
            }
        }
    }
    if !numbered || !pattern || skip {
        return None;
    }
    // Without a root rg searches the current directory. Only a result
    // carrying an explicit relative filename can bind in this case.
    if roots.is_empty() {
        if grep {
            return None;
        }
        roots.push(String::new());
    }
    Some(roots)
}

// Receipt analysis only, never used for granting execution. All segments
// must be literal numbered searches. A compound receipt cannot bind a bare
// line number to a filename, even if its operands happen to be identical.
pub(super) fn receipt_roots(args: &Value, ps: bool, cwd: &Path) -> Option<(Vec<String>, bool)> {
    let cmd = query(args, ps, cwd)?;
    let compound = cmd.contains(';');
    let mut paths = Vec::new();
    for segment in cmd.split(';').map(str::trim) {
        let rest = scan(segment, ps)?;
        paths.extend(parse_roots(rest, segment.starts_with("grep "), true)?);
        if paths.len() > 32 {
            return None;
        }
    }
    Some((paths, compound))
}

// Only bind a line that can be checked verbatim against a native read.
// rg omits the filename when the sole operand is a single file.
pub(super) fn hit(
    cwd: &Path,
    roots: &[String],
    row: &str,
    highlighted: bool,
) -> Option<(String, usize, String)> {
    let (head, rest) = row.split_once(':')?;
    let (raw, n, body) = if let Ok(n) = head.parse::<usize>() {
        let [file] = roots else {
            return None;
        };
        (file.as_str(), n, rest)
    } else {
        let (number, body) = rest.split_once(':')?;
        let path = head
            .strip_prefix("./")
            .or_else(|| head.strip_prefix(".\\"))
            .unwrap_or(head);
        (path, number.parse().ok()?, body)
    };
    let path = source::relative(cwd, raw)?;
    // Select-String decorates matches in its display stream. Match only
    // paired reverse-video markers in the body, never rewrite the path,
    // search receipt or source. Other escapes still require exact proof.
    static MARK: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[7m([^\x1b]*)\x1b\[0m").unwrap());
    let plain;
    let body = if highlighted && body.contains('\x1b') {
        plain = MARK.replace_all(body, "$1");
        plain.as_ref()
    } else {
        body
    };
    if !(1..=1_000_000).contains(&n)
        || body.len() > 400
        || body.trim().is_empty()
        || sensitive(body)
        || !roots
            .iter()
            .any(|r| r.is_empty() || Path::new(&path).starts_with(r))
    {
        return None;
    }
    Some((path, n, body.to_owned()))
}

#[cfg(test)]
mod queries {
    use super::*;
    use serde_json::json;

    #[test]
    fn literal_project_cd_and_known_sinks_only() {
        let cwd = Path::new("D:/work");
        for cmd in [
            r#"cd D:/work; rg -n "func Render|type Document" lib/format -g '*.go'"#,
            r#"Set-Location "D:\work"; rg -n "item" lib/format | Select-Object -First 30"#,
        ] {
            let args = json!({"command":cmd});
            assert_eq!(
                receipt_roots(&args, true, cwd),
                Some((vec!["lib/format".to_owned()], false))
            );
            assert!(observation(&args, true, cwd));
        }
        assert_eq!(
            receipt_roots(&json!({"command":"rg -n name -g '*.md'"}), true, cwd),
            Some((vec![String::new()], false))
        );
        assert!(receipt_roots(&json!({"command":"grep -rn name docs"}), false, cwd).is_some());
        let bounded = json!({"command":"rg --max-count 3 -n key docs"});
        assert_eq!(
            receipt_roots(&bounded, true, cwd),
            Some((vec!["docs".to_owned()], false))
        );
        assert_eq!(
            receipt_roots(
                &json!({"command":"rg -n key docs; rg -n key src"}),
                true,
                cwd
            ),
            Some((vec!["docs".to_owned(), "src".to_owned()], true))
        );
        assert!(receipt_roots(
            &json!({"command":"rg -n --max-count x name docs"}),
            true,
            cwd
        )
        .is_none());
        for cmd in [
            "cd D:/other; rg -n a src",
            "cd ..; rg -n a src",
            "cd $root; rg -n x src",
            "rg -n key src; echo ---; git status --short",
            "git status --short",
            "rg -n key ../private",
            "rg -n key src | bash",
            "rg -n key src; rm x",
        ] {
            assert_eq!(
                receipt_roots(&json!({"command":cmd}), true, cwd),
                None,
                "{cmd}"
            );
        }
    }

    #[test]
    fn only_known_queries_can_preserve_read_evidence() {
        let cwd = Path::new("D:/work");
        for cmd in [
            "git log --oneline -3 -- services/report.go; echo ---; git status --short",
            "Get-Content docs/notes.txt | Select-Object -Skip 10 -First 42",
            "git diff HEAD --stat",
            "git show abc",
            "cd D:/work; git status --short",
        ] {
            assert!(observation(&json!({"command":cmd}), true, cwd), "{cmd}");
            assert!(!observation(
                &json!({"command":cmd,"detach":true}),
                true,
                cwd
            ));
        }
        for cmd in [
            "git log --output=file",
            "git diff --ext-diff",
            "git log; git reset --hard",
            "git status > out",
            "git show $(echo x)",
            "git status && echo x",
            "git -c alias.x=!test x",
            "rg -n key src; write-output bad",
            "Get-Content doc | Set-Content copy",
            "git log --oneline; echo ---; git status --short; exit 1",
        ] {
            assert!(!observation(&json!({"command":cmd}), true, cwd), "{cmd}");
        }
    }
}
