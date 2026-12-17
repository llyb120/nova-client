//! Classify only searches already submitted in the SAME model batch. This
//! predicate never grants a tool, creates a command or changes its arguments.
use super::*;
use std::sync::LazyLock;
use regex::Regex;

// A deliberately small intersection of shell syntaxes. Require complete
// tokens, no interpolation, expansion, attached quotes, redirection, script
// blocks or control operators. Reject every unknown flag (notably rg --pre,
// --hostname-bin and compressed search). Anything else stays serialized.
static ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r#"^(?:"[^"'$\x60;&<>\\]*(?:\\[^"'$\x60;&<>\\][^"'$\x60;&<>\\]*)*"|'[^'"$\x60;&<>]*'|[\p{L}\p{N}_.:/-]+)(?:[ \t]+|$)"#
).unwrap());
static FILTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)^(?:select-object|select)[ \t]+-first[ \t]+[1-9][0-9]{0,4}$"
).unwrap());

fn flag(s: &str) -> bool {
    matches!(s, "--files"|"--files-with-matches"|"--line-number"|"--glob"|"--type"|"--fixed-strings"
        |"--no-heading"|"--ignore-case"|"--context"|"--max-count"|"--count"|"--column"|"--hidden"
        |"--no-ignore"|"--smart-case"|"--with-filename"|"--after-context"|"--before-context")
        || s.strip_prefix('-').is_some_and(|v| !v.is_empty()
            && v.chars().all(|c|"inlwFSsgtABCHmeor0123456789".contains(c)))
}

pub(super) fn independent(args: &Value, powershell: bool) -> bool {
    let Some(command) = args["command"].as_str() else { return false };
    if !args.as_object().is_some_and(|o| o.keys().all(|k|matches!(k.as_str(),"command"|"timeout")))
        || command.len()>4096 || command.contains(['\r','\n','\0','“','”','‘','’','\u{2028}','\u{2029}']) {
        return false;
    }
    let Some(mut rest) = command.trim().strip_prefix("rg ") else { return false };
    rest = rest.trim_start();
    let mut any = false;
    while !rest.is_empty() {
        if let Some(pipe) = rest.strip_prefix('|') {
            if !any || !powershell { return false; }
            let filter = pipe.trim();
            if FILTER.is_match(filter) { return true; }
            let Some(pattern) = filter.strip_prefix("Select-String -Pattern ") else { return false };
            return !pattern.starts_with('-') && ARG.find(pattern).is_some_and(|m| m.end()==pattern.len());
        }
        let Some(token) = ARG.find(rest) else { return false };
        let raw = token.as_str().trim_end();
        let word = raw.trim_matches(['"', '\'']);
        if word.starts_with('-') && !flag(word) { return false; }
        any = true;
        rest = &rest[token.end()..];
    }
    any
}


// Only a numbered search with explicit, local roots can produce an automatic
// context read. Match the whole command, not a substring in an arbitrary shell.
pub(super) fn numbered_roots(args:&Value, powershell:bool) -> Option<Vec<String>> {
    if !independent(args,powershell) { return None; }
    let mut rest=args["command"].as_str()?.trim().strip_prefix("rg ")?.trim_start();
    let (mut numbered,mut pattern,mut skip)=(false,false,false);
    let mut roots=Vec::new();
    while !rest.is_empty() && !rest.starts_with('|') {
        let m=ARG.find(rest)?;
        let word=m.as_str().trim().trim_matches(['"','\'']);
        rest=&rest[m.end()..];
        if skip { skip=false; continue; }
        match word {
            "-n" | "--line-number" => numbered=true,
            "-g" | "--glob" | "-t" | "--type" => skip=true,
            "-F" | "-i" | "-S" | "-w" | "--no-heading" | "--with-filename" => (),
            _ if word.starts_with('-') => return None,
            _ if !pattern => pattern=true,
            _ => {
                let root=word.trim_end_matches('/').replace('\\',"/");
                if root=="." { roots.push(String::new()); continue; }
                if root.split('/').any(|p|p.is_empty() || p.starts_with('.') || p.contains(':')) { return None; }
                roots.push(root);
            }
        }
    }
    (numbered && pattern && !skip && !roots.is_empty()).then_some(roots)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn searches_only_no_general_shell_or_detach() {
        for command in [
            r#"rg -n "a|b" src/a.go | Select-String -Pattern "hit|miss""#,
            r#"rg -n -A 14 "func Name" service.go"#,
            "rg --files -g '*.go' | Select-Object -First 10",
        ] { assert!(independent(&json!({"command":command}),true),"{command}"); }
        for command in [
            "rg -n abc; touch x", "rg x && echo y", "rg x | bash", "rg x >file", "rg $(echo hi)",
            "rg --pre script foo", "rg '--pre' echo", "rg -z foo", "rg --hostname-bin exe x",
            "rg x\nrm x", "rg x | Select-Object -First 2; echo bad", "rg x | Select-String -Pattern x -OutVariable y",
            "rg x | select -first 20 > x", "rg \"a\"b", "rg x | Select-String -Pattern \"$(echo y)\"",
            "git diff", "python check.py", "rg x | rg y",
        ] { assert!(!independent(&json!({"command":command}),true),"{command}"); }
        assert!(!independent(&json!({"command":"rg x","detach":true}),false));
        assert!(!independent(&json!({"command":"rg x | select -first 2"}),false));
    }
}
