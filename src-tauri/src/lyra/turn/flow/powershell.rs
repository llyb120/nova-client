//! Observe a small, literal subset of PowerShell at the process boundary.
//! Never split a command into processes or grant permission to execute it.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

tokio::task_local! {
    // Only a lone foreground command may use the short completion grace.
    pub(crate) static CAPTURE: Option<bool>;
}

#[derive(Copy, Clone, PartialEq, Debug)]
enum Kind {
    Search,
    Content,
    Native,
    Files,
    Cmdlet,
}

static CLEANUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:Pop-Location|Remove-Item +(?:(?:-Path|-LiteralPath) +)?(?:[a-z0-9_./\\-]+|\$[a-z_][a-z0-9_]*)(?: +-Force)?)$"
).unwrap()
});
static NATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"^[a-zA-Z][a-zA-Z0-9_.-]* +(?:[a-zA-Z0-9_.:/=\\,-]+|'[^'\r\n]*'|"[^"$\x60\r\n]*"|2>&1|\|)(?: +(?:[a-zA-Z0-9_.:/=\\,-]+|'[^'\r\n]*'|"[^"$\x60\r\n]*"|2>&1|\|))*$"#
).unwrap()
});

// A literal status report also resets $? to success. Only accept one
// simple native producer and an optional bounded display filter. Never
// infer success or failure by matching untrusted stdout.
static REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^[ \t]*(?:\$env:[a-z_][a-z0-9_]* *= *(?:'[a-z0-9_./:-]*'|"[a-z0-9_./:-]*"|[a-z0-9_./:-]+) *; *){0,4}[a-z][a-z0-9_.-]* +[a-z0-9_./:\\,=-]+(?: +[a-z0-9_./:\\,=-]+)*(?: +2>&1)?(?: *\| *select-object +-(?:first|last) +[1-9][0-9]{0,4})? *; *(?:(?:echo|write-output) +)?"exit *[:=] *\$lastexitcode" *;? *$"#).unwrap()
});

// CTF uses the same process status, never Flow's compound-command framing.
// Only a literal, terminal status report qualifies. Output can be forged.
pub(crate) fn preserve_report_status(command: &mut String) {
    if command.len() <= 16384 && REPORT.is_match(command) {
        // A missing executable leaves LASTEXITCODE unset in a fresh
        // process. The report itself must not turn that into success.
        command
            .push_str("\nif ($null -eq $LASTEXITCODE) { exit 1 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }");
    }
}

pub(in crate::lyra::turn::flow) fn reported_producer(cmd: &str) -> Option<&str> {
    if !REPORT.is_match(cmd) {
        return None;
    }
    let cmd = cmd.trim_end_matches([';', ' ']).rsplit_once(';')?.0;
    Some(cmd.rsplit(';').next()?.trim())
}

// After an external command, cleanup cmdlets overwrite $? but leave
// LASTEXITCODE intact. Keep the cleanup, including its own failure status.
// Do not insert statements into arbitrary user code or change its quoting.
fn cleanup_tail(cmd: &str) -> bool {
    let mut parts = cmd
        .trim_end_matches([';', ' ', '\r', '\n'])
        .rsplit([';', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let Some(last) = parts.next() else {
        return false;
    };
    if !CLEANUP.is_match(last) {
        return false;
    }
    let Some(previous) = parts.find(|p| !CLEANUP.is_match(p)) else {
        return false;
    };
    NATIVE.is_match(previous)
        && !previous.split_once(' ').unwrap().0.contains('-')
        && !cmd.contains(['\0', '`', '“', '”', '‘', '’', '\u{2028}', '\u{2029}'])
        && !cmd.contains("<#")
        && !cmd.contains("#>")
}

// Restrict pathspecs to literal paths or one trailing stem wildcard.
pub(super) fn inventory(segment: &str) -> Option<Vec<&str>> {
    let args = segment.strip_prefix("git ls-files ")?.trim_start();
    let specs: Vec<_> = args
        .strip_prefix("-- ")
        .unwrap_or(args)
        .split_whitespace()
        .collect();
    if specs.is_empty()
        || specs.len() > 8
        || specs.iter().any(|s| {
            let base = s.strip_suffix('*').unwrap_or(s);
            base.starts_with('-')
                || base.split('/').any(|p| p.is_empty() || p.starts_with('.'))
                || !base
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
                || (s.ends_with('*') && base.rsplit('/').next().unwrap_or("").len() < 4)
        })
    {
        return None;
    }
    Some(specs)
}

// A sibling inventory may share a command, but its unnumbered names
// never become read targets. Only the separately framed search can bind.
static LIST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^get-childitem +[a-z0-9_][a-z0-9_./-]* +-name +-file *\| *select-object +-first +[1-9][0-9]{0,3}$"
).unwrap()
});

fn kind(segment: &str) -> Option<Kind> {
    if search::scan(segment, true).is_some() {
        return Some(Kind::Search);
    }
    if search::CONTENT.is_match(segment) {
        return Some(Kind::Content);
    }
    if inventory(segment).is_some() {
        return Some(Kind::Files);
    }
    if search::GIT.is_match(segment) {
        return Some(Kind::Native);
    }
    if LIST.is_match(segment) || matches!(segment, "echo ---" | "Write-Output '---'") {
        return Some(Kind::Cmdlet);
    }
    None
}

fn segments(command: &str) -> Option<Vec<(&str, Kind)>> {
    if command.len() > 4096 || command.contains(['\r', '\n', '\0']) {
        return None;
    }
    let parts = command
        .split(';')
        .map(|s| Some((s.trim(), kind(s.trim())?)))
        .collect::<Option<Vec<_>>>()?;
    ((2..=12).contains(&parts.len())
        && parts
            .iter()
            .any(|(_, k)| *k == Kind::Search || *k == Kind::Content || *k == Kind::Files))
    .then_some(parts)
}

// The recognizer only observes a command that has already been authorized.
// In particular, recognizing a test must never make it a speculative read.
// Leave expressions, control flow, interpolation, unknown pipelines, and
// ambiguous quoting entirely to the original shell.
static ENV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^\$env:[a-z_][a-z0-9_]* *= *(?:'[a-z0-9_./:-]*'|"[a-z0-9_./:-]*"|[a-z0-9_./:-]+)$"#)
        .unwrap()
});
static CHECK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^(?:git (?:status|diff|show|log|rev-list|rev-parse|check-ignore|blame|grep)|go (?:test|build|vet|version)|rg (?:-n|--line-number)|cargo (?:test|check|clippy|build)|(?:dotnet|gradle) (?:build|test)|mvn (?:test|package)|(?:npm|pnpm) test|pytest|jest|vitest|mypy|ruff|eslint)(?: |$)"
).unwrap()
});
static LITERAL_ARGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"^(?:[a-zA-Z0-9_./:=,*\\-]+|(?:--[a-zA-Z-]+=)?(?:'[^'\r\n]*'|"[^"$\x60\r\n]*")|2>&1|2>\$null)(?: +|$)"#
).unwrap()
});
static DISPLAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)^(?:(?:select|select-object) +-(?:first|last) +[1-9][0-9]{0,4}|select-string +-pattern +(?:'[^'\r\n]*'|"[^"$\x60\r\n]*"))$"#
).unwrap()
});

// Recognize display filters only outside quoted arguments. Keep the original
// command byte-for-byte; this is a view used only by the observer.
fn producer(part: &str) -> Option<&str> {
    let mut quote = None;
    let mut pipes = Vec::new();
    for (i, c) in part.char_indices() {
        match quote {
            Some(q) if q == c => quote = None,
            None if matches!(c, '\'' | '"') => quote = Some(c),
            None if c == '|' => pipes.push(i),
            _ => {}
        }
    }
    if quote.is_some() || pipes.len() > 2 {
        return None;
    }
    let mut end = part.len();
    for i in pipes.into_iter().rev() {
        if !DISPLAY.is_match(part[i + 1..end].trim()) {
            return None;
        }
        end = i;
    }
    Some(part[..end].trim_end())
}

fn learn_kind(part: &str) -> Option<Kind> {
    if let Some(k) = kind(part) {
        return Some(k);
    }
    if ENV.is_match(part) {
        return Some(Kind::Cmdlet);
    }
    let producer = producer(part)?;
    if !CHECK.is_match(producer)
        || ["--output", "--pre", "--hostname-bin"]
            .iter()
            .any(|p| producer.contains(p))
    {
        return None;
    }
    let mut rest = producer;
    while !rest.is_empty() {
        rest = &rest[LITERAL_ARGS.find(rest)?.end()..];
    }
    if producer.starts_with("rg ") {
        // Keep the original conservative search grammar for quoted
        // separators. No compound Learn path is eligible for auto-reads.
        return (!producer.contains(';')).then_some(Kind::Search);
    }
    Some(Kind::Native)
}

fn learn_parts(command: &str) -> Option<Vec<(&str, Kind)>> {
    if command.len() > 4096 || command.contains(['\0', '`', '“', '”', '‘', '’', '\u{2028}', '\u{2029}'])
    {
        return None;
    }
    let mut start = 0;
    let mut quote = None;
    let mut parts = Vec::new();
    for (pos, c) in command
        .char_indices()
        .chain(std::iter::once((command.len(), ';')))
    {
        match quote {
            Some(q) if q == c => quote = None,
            Some(_) if matches!(c, '\r' | '\n') => return None,
            Some(_) => {}
            None if matches!(c, '\'' | '"') => quote = Some(c),
            None if matches!(c, ';' | '\n' | '\r') => {
                let part = command[start..pos].trim();
                start = pos + 1;
                if part.is_empty() {
                    if c == ';' && pos < command.len() {
                        return None;
                    }
                    continue;
                }
                if parts.len() >= 12 {
                    return None;
                }
                parts.push((part, learn_kind(part)?));
            }
            _ => {}
        }
    }
    (quote.is_none()
        && parts.len() >= 2
        && parts
            .iter()
            .any(|(_, k)| matches!(k, Kind::Native | Kind::Search)))
    .then_some(parts)
}

// The subprocess reports byte ranges in two independent pipes. Convert the
// offsets to the final (stdout, newline if needed, stderr) tool receipt.
// Never reuse a final process exit code as proof for any individual stage.
pub(in crate::lyra::turn::flow) fn observations<'a>(
    command: &'a str,
    result: &'a Value,
) -> Option<Vec<(&'a str, i64, String)>> {
    let rows = result["details"]["flowSections"].as_array()?;
    if result["details"].get("originalBytes").is_some() {
        return None;
    }
    let parts = learn_parts(command)?;
    if rows.len() != parts.len() {
        return None;
    }
    let body = result["content"][0]["text"].as_str()?;
    let mut from = 0;
    let mut output = Vec::new();
    for ((part, _), row) in parts.into_iter().zip(rows) {
        let end = usize::try_from(row[0].as_u64()?).ok()?;
        let mut text = body.get(from..end)?.to_owned();
        from = end;
        if row.as_array()?.len() == 4 {
            let a = usize::try_from(row[2].as_u64()?).ok()?;
            let b = usize::try_from(row[3].as_u64()?).ok()?;
            if a < b {
                text.push('\n');
                text.push_str(body.get(a..b)?);
            }
        } else if row.as_array()?.len() != 2 {
            return None;
        }
        output.push((producer(part).unwrap_or(part), row[1].as_i64()?, text));
    }
    Some(output)
}

pub(crate) struct Capture {
    separate_stderr: bool,
    tag: String,
    kinds: Vec<Kind>,
}

impl Capture {
    pub(crate) fn prepare(command: &mut String) -> Option<Self> {
        if CAPTURE.try_with(|v| *v).ok().flatten().is_none() || command.len() > 16384 {
            return None;
        }
        if REPORT.is_match(command) {
            preserve_report_status(command);
            return None;
        }
        if cleanup_tail(command) {
            command.push_str("\nif (-not $?) { exit 1 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }");
            return None;
        }
        if segments(command).is_some() {
            Self::instrument(command, false)
        } else {
            Self::instrument(command, true)
        }
    }

    pub(crate) fn prepare_ctf(command: &mut String) -> Option<Self> {
        if REPORT.is_match(command) {
            preserve_report_status(command);
            return None;
        }
        if CAPTURE.try_with(|scope| scope.is_none()).unwrap_or(false) {
            return None;
        }
        Self::instrument(command, true)
    }

    fn instrument(command: &mut String, separate_stderr: bool) -> Option<Self> {
        let parts = if separate_stderr {
            learn_parts(command)?
        } else {
            segments(command)?
        };
        let tag = format!("__flow_{}_", uuid::Uuid::new_v4().simple());
        let mut script = String::new();
        let mut kinds = Vec::new();
        for (i, (part, k)) in parts.into_iter().enumerate() {
            kinds.push(k);
            // No output, paths, variables or source material from another
            // stage are interpolated into code. Preserve an error even when a
            // subsequent statement succeeds. Status 1 for rg means no match.
            if separate_stderr && matches!(k, Kind::Native | Kind::Search | Kind::Files) {
                script.push_str("$LASTEXITCODE=$null; ");
            }
            script.push_str(part);
            script.push_str("; $novaStepOK=$?; $novaStepCode=0; ");
            if separate_stderr && matches!(k, Kind::Native | Kind::Search | Kind::Files) {
                script.push_str("if ($null -eq $LASTEXITCODE) { $novaStepCode=2 } elseif ($LASTEXITCODE) { $novaStepCode=$LASTEXITCODE } elseif (!$novaStepOK) { $novaStepCode=2 }; ");
            } else if matches!(k, Kind::Native | Kind::Search | Kind::Files) {
                script.push_str("if ($LASTEXITCODE) { $novaStepCode=$LASTEXITCODE } elseif (!$novaStepOK) { $novaStepCode=2 }; ");
            } else {
                script.push_str("if (!$novaStepOK) { $novaStepCode=1 }; ");
            }
            if separate_stderr {
                script.push_str(&format!(" [Console]::Error.Write('{tag}e{i}#'); "));
            }
            script.push_str(&format!(
                " [Console]::Out.Write(('{tag}{i}=' + $novaStepCode + '#')); "
            ));
        }
        script.push_str("exit $novaStepCode");
        *command = script;
        Some(Self {
            tag,
            kinds,
            separate_stderr,
        })
    }

    pub(crate) fn clean(&self, text: &mut String) {
        while let Some(start) = text.find(&self.tag) {
            let end = text[start..].find('#').map_or(text.len(), |n| start + n + 1);
            text.replace_range(start..end, "");
        }
    }

    pub(crate) fn finish_streams(
        &self,
        stdout: &mut String,
        stderr: &mut String,
        code: &mut i32,
    ) -> Option<Value> {
        let rows = self.finish(stdout, code);
        if !self.separate_stderr {
            return rows;
        }
        let mut clean = String::new();
        let mut ends = Vec::new();
        let mut rest = stderr.as_str();
        for i in 0..self.kinds.len() {
            let Some((body, tail)) = rest.split_once(&format!("{}e{i}#", self.tag)) else {
                break;
            };
            clean.push_str(body);
            ends.push(clean.len());
            rest = tail;
        }
        if ends.len() != self.kinds.len() || !rest.is_empty() {
            self.clean(stderr);
            return None;
        }
        *stderr = clean;
        let mut rows = rows?;
        let base =
            stdout.len() + usize::from(!stderr.is_empty() && !stdout.is_empty() && !stdout.ends_with('\n'));
        let mut last = base;
        for (row, end) in rows.as_array_mut()?.iter_mut().zip(ends) {
            row.as_array_mut()?.extend([json!(last), json!(base + end)]);
            last = base + end;
        }
        Some(rows)
    }

    // Keep byte boundaries in the receipt, not another copy of stdout.
    pub(crate) fn finish(&self, stdout: &mut String, code: &mut i32) -> Option<Value> {
        let mut clean = String::new();
        let mut rest = stdout.as_str();
        let mut rows = vec![];
        let mut failure = 0;
        for (index, k) in self.kinds.iter().enumerate() {
            let Some((text, suffix)) = rest.split_once(&format!("{}{index}=", self.tag)) else {
                break;
            };
            let Some((raw, next)) = suffix.split_once('#') else {
                break;
            };
            let Ok(status) = raw.parse::<i32>() else {
                break;
            };
            rest = next;
            clean.push_str(text);
            if failure == 0
                && status != 0
                && !(*k == Kind::Search && status == 1 && index + 1 < self.kinds.len())
            {
                failure = status;
            }
            rows.push(json!([clean.len(), status]));
        }
        if rows.len() != self.kinds.len() || !rest.is_empty() {
            self.clean(stdout);
            if *code == 0 {
                *code = 1;
            }
            return None;
        }
        *stdout = clean;
        if *code == 0 {
            *code = failure;
        }
        Some(Value::Array(rows))
    }
}

pub(super) fn sections<'a>(args: &'a Value, result: &'a Value) -> Option<Vec<(&'a str, &'a str)>> {
    if args.get("detach").is_some_and(|d| d != false) {
        return None;
    }
    let parts = segments(args["command"].as_str()?)?;
    let rows = result["details"]["flowSections"].as_array()?;
    if parts.len() != rows.len() || result["details"].get("originalBytes").is_some() {
        return None;
    }
    let body = result["content"][0]["text"].as_str()?;
    let mut pos = 0;
    let mut available = Vec::new();
    for ((segment, _), row) in parts.into_iter().zip(rows) {
        let end = usize::try_from(row[0].as_u64()?).ok()?;
        let text = body.get(pos..end)?;
        if row[1].as_i64()? == 0 {
            available.push((segment, text));
        }
        pos = end;
    }
    Some(available)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn compound_capture_is_opt_in_and_fails_closed() {
        let command = r#"$env:MODE='test'; go test ./pkg -run 'One;Two|Three' 2>&1 | Select-String -Pattern 'ok|FAIL' | Select-Object -First 20; git status --porcelain=v1"#;
        let mut off = command.to_owned();
        assert!(Capture::prepare(&mut off).is_none());
        assert_eq!(off, command);
        assert!(CAPTURE
            .sync_scope(None, || Capture::prepare_ctf(&mut off))
            .is_none());
        assert_eq!(off, command);
        let mut on = command.to_owned();
        let capture = Capture::prepare_ctf(&mut on).unwrap();
        assert_eq!(capture.kinds.len(), 3);
        let mut flow = command.to_owned();
        assert!(CAPTURE
            .scope(Some(false), async { Capture::prepare(&mut flow) })
            .await
            .is_some());
        let mut out = format!("{}0=0#ok{}1=0#{}2=0#", capture.tag, capture.tag, capture.tag);
        let mut err = format!("{}e0#{}e1#", capture.tag, capture.tag);
        let mut code = 0;
        assert!(capture.finish_streams(&mut out, &mut err, &mut code).is_none());
        assert_eq!(out, "ok");
        assert!(err.is_empty());
        for cmd in [
            "go test ./pkg; echo $LASTEXITCODE",
            "git status; go test $(Get-Location)",
            "go test ./pkg | runner; git status",
            "go test ./pkg; Set-Content x y",
            "git log; go test -run 'unclosed",
            "git status; go test ./pkg && echo next",
        ] {
            let mut actual = cmd.to_owned();
            assert!(Capture::prepare_ctf(&mut actual).is_none(), "{cmd}");
            assert_eq!(actual, cmd);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_real_compound_receipts_keep_failure_and_success_separate() {
        let shell = crate::lyra::prompt::detect_shell();
        if shell.kind != crate::lyra::prompt::ShellKind::PowerShell {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .current_dir(dir.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let raw = "git rev-parse --verify refs/heads/absent; git status --porcelain=v1";
        let mut cmd = raw.to_owned();
        let cap = Capture::prepare_ctf(&mut cmd).unwrap();
        let output = std::process::Command::new(shell.program)
            .current_dir(dir.path())
            .args(["-NoProfile", "-c", &cmd])
            .output()
            .unwrap();
        let mut code = output.status.code().unwrap();
        let mut out = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut err = String::from_utf8_lossy(&output.stderr).into_owned();
        let rows = cap.finish_streams(&mut out, &mut err, &mut code).unwrap();
        assert_ne!(rows[0][1], 0);
        assert_eq!(rows[1][1], 0);
        assert!(!out.contains(&cap.tag) && !err.contains(&cap.tag));
    }

    #[test]
    fn ctf_preserves_literal_exit_reports_without_parsing_stdout() {
        for mut cmd in [
            r#"$env:MODE='0'; tool build ./... 2>&1 | Select-Object -First 25; "exit=$LASTEXITCODE""#
                .to_owned(),
            r#"tool check; echo "EXIT: $LASTEXITCODE""#.to_owned(),
        ] {
            let raw = cmd.clone();
            preserve_report_status(&mut cmd);
            assert!(cmd.starts_with(&raw) && cmd.ends_with("exit $LASTEXITCODE }"));
        }
        for cmd in [
            r#"echo "exit=1""#,
            r#"tool verify; "exit=$LASTEXITCODE"; echo done"#,
            r#"tool check | other cmd; "exit=$LASTEXITCODE""#,
        ] {
            let mut actual = cmd.to_string();
            preserve_report_status(&mut actual);
            assert_eq!(actual, cmd);
        }
    }

    #[cfg(windows)]
    #[test]
    fn foreground_report_preserves_real_process_failure_on_windows() {
        let shell = crate::lyra::prompt::detect_shell();
        if shell.kind != crate::lyra::prompt::ShellKind::PowerShell {
            return;
        }
        for (tool, code) in [
            ("cmd.exe /c exit 7", 7),
            ("cmd.exe /c exit 0", 0),
            ("nova_nonexistent_binary verify", 1),
        ] {
            let mut command =
                format!(r#"$env:MODE='0'; {tool} 2>&1 | Select-Object -First 25; "exit=$LASTEXITCODE""#);
            preserve_report_status(&mut command);
            let out = std::process::Command::new(&shell.program)
                .args(["-NoProfile", "-c", &command])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(code), "{tool}");
        }
    }

    #[tokio::test]
    async fn missing_or_partial_frames_never_authorize_a_followup() {
        let mut cmd = "rg -n hello docs; Get-Content index.txt".to_string();
        let original = cmd.clone();
        assert!(Capture::prepare(&mut cmd).is_none());
        assert_eq!(cmd, original);
        let probe = CAPTURE
            .scope(Some(true), async { Capture::prepare(&mut cmd) })
            .await
            .unwrap();
        let tag = &probe.tag;
        let mut payload = format!("résultat\n{tag}0=2#ok\n{tag}1=0#");
        let mut code = 0;
        let rows = probe.finish(&mut payload, &mut code).unwrap();
        assert_eq!(payload, "résultat\nok\n");
        assert_eq!(code, 2);
        let args = json!({"command":original});
        let mut result = json!({"details":{"flowSections":rows},"content":[{"text":payload}]});
        assert_eq!(
            sections(&args, &result).unwrap(),
            vec![("Get-Content index.txt", "ok\n")]
        );
        result["details"]["originalBytes"] = json!(1000);
        assert!(sections(&args, &result).is_none());
        let mut partial = format!("partial{tag}0=0#");
        let mut code = 0;
        assert!(probe.finish(&mut partial, &mut code).is_none());
        assert_ne!(code, 0);
        assert_eq!(partial, "partial");
    }

    #[tokio::test]
    async fn status_reports_are_literal_and_scoped_to_flow() {
        for cmd in [
            r#"tool check ./... 2>&1 | Select-Object -First 20; echo "EXIT:$LASTEXITCODE""#,
            r#"tool verify 2>&1 | Select-Object -Last 15; Write-Output "Exit: $LASTEXITCODE""#,
        ] {
            let mut actual = cmd.to_owned();
            assert!(Capture::prepare(&mut actual).is_none());
            assert_eq!(actual, cmd);
            CAPTURE
                .scope(Some(false), async { Capture::prepare(&mut actual) })
                .await;
            assert!(actual.starts_with(cmd));
            assert!(actual.ends_with("exit $LASTEXITCODE }"));
        }
    }

    #[tokio::test]
    async fn unrecognized_programs_remain_unchanged() {
        for cmd in [
            r#"tool verify; echo "EXIT:1""#,
            r#"tool verify; echo "EXIT:$LASTEXITCODE"; echo other"#,
            r#"tool verify | other cmd; echo "EXIT:$LASTEXITCODE""#,
            "rg -n hit src; Set-Content copy.txt",
            "rg -n a; Get-Content $path",
            "Get-Content file.txt; rg -n x | Invoke-Expression",
            "rg --pre helper x; rg -n y .",
            "git status; git ls-files ../../docs secret*",
            "rg -n 'a;b' .; rg -n c src",
            "rg a; Set-Location ..; rg b",
            "rg -n name src; git diff --output=file",
        ] {
            let mut actual = cmd.to_owned();
            assert!(
                CAPTURE
                    .scope(Some(true), async { Capture::prepare(&mut actual) })
                    .await
                    .is_none(),
                "{cmd}"
            );
            assert_eq!(actual, cmd);
        }
    }
}
