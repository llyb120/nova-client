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
    if matches!(segment, "echo ---" | "Write-Output '---'") {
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

pub(crate) struct Capture {
    tag: String,
    kinds: Vec<Kind>,
}

impl Capture {
    pub(crate) fn prepare(command: &mut String) -> Option<Self> {
        if CAPTURE.try_with(|v| *v).ok().flatten().is_none() || command.len() > 16384 {
            return None;
        }
        if cleanup_tail(command) {
            command
                .push_str("\nif (-not $?) { exit 1 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }");
            return None;
        }
        let parts = segments(command)?;
        let tag = format!("__flow_{}_", uuid::Uuid::new_v4().simple());
        let mut script = String::new();
        let mut kinds = Vec::new();
        for (i, (part, k)) in parts.into_iter().enumerate() {
            kinds.push(k);
            // No output, paths, variables or source material from another
            // stage are interpolated into code. Preserve an error even when a
            // subsequent statement succeeds. Status 1 for rg means no match.
            script.push_str(part);
            script.push_str("; $novaStepOK=$?; $novaStepCode=0; ");
            if matches!(k, Kind::Native | Kind::Search | Kind::Files) {
                script.push_str("if ($LASTEXITCODE) { $novaStepCode=$LASTEXITCODE } elseif (!$novaStepOK) { $novaStepCode=2 }; ");
            } else {
                script.push_str("if (!$novaStepOK) { $novaStepCode=1 }; ");
            }
            script.push_str(&format!(
                " [Console]::Out.Write(('{tag}{i}=' + $novaStepCode + '#')); "
            ));
        }
        script.push_str("exit $novaStepCode");
        *command = script;
        Some(Self { tag, kinds })
    }

    pub(crate) fn clean(&self, text: &mut String) {
        while let Some(start) = text.find(&self.tag) {
            let end = text[start..]
                .find('#')
                .map_or(text.len(), |n| start + n + 1);
            text.replace_range(start..end, "");
        }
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
    async fn unrecognized_programs_remain_unchanged() {
        for cmd in [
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
