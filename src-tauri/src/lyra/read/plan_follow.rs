//! Experimental scalar subset of the CTF follow selector grammar. No
//! expression evaluation, filename inference, chain, fork or automatic answer.
use super::*;

pub(super) fn target(source: &str, text: &str, selector: &str) -> Option<String> {
    let allowed = |p: &str| {
        ctf_json_plain_path(p) && !p.starts_with('$') && image_mime(Path::new(p)).is_none()
    };
    if !allowed(source) || !(1..=256).contains(&selector.chars().count()) {
        return None;
    }
    select(source, text, selector).filter(|p| allowed(p))
}

fn key(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}

// A strict subset, not a general INI or shell interpreter. Reject competing
// definitions, continuations, interpolation and partial matches.
fn assignment(text: &str, parts: &[&str]) -> Option<String> {
    let (section, field) = match parts {
        [k] => ("", *k),
        [s, k] => (*s, *k),
        _ => return None,
    };
    let mut seen = std::collections::HashSet::new();
    let mut current = "";
    let mut result = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if !key(s) || !seen.insert((s, "")) {
                return None;
            }
            current = s;
            continue;
        }
        let (k, v) = line.split_once('=')?;
        let (k, v) = (k.trim(), v.trim());
        if !key(k) || !seen.insert((current, k)) || v.ends_with('\\') {
            return None;
        }
        if (current, k) == (section, field) {
            let val = if v.starts_with(['"', '\'']) {
                v.get(1..)?.strip_suffix(v.chars().next()?)?
            } else {
                v
            };
            if val.contains(['$', '%', '"', '\'', ';', '#', '=', '\\']) {
                return None;
            }
            result = Some(val.to_owned());
        }
    }
    result
}

// One selector for fields/indices, or an entire scalar. A declared format
// that fails to parse cannot downgrade into a different interpretation.
fn select(source: &str, text: &str, selector: &str) -> Option<String> {
    let ext = Path::new(source)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let path = if selector == "." { "" } else { selector };
    let parts: Vec<_> = if path.is_empty() {
        Vec::new()
    } else {
        path.split('.').collect()
    };
    if parts.len() > 32 || parts.iter().any(|s| s.is_empty()) {
        return None;
    }
    let value = match ext.as_str() {
        "json" => serde_json::from_str::<UniqueJson>(text)
            .map(|json| json.0)
            .ok()?,
        "toml" => serde_json::to_value(text.parse::<toml::Table>().ok()?).ok()?,
        "ini" | "properties" | "env" | "conf" | "cfg" => return assignment(text, &parts),
        // An undeclared source starting with '[' may be a JSON array or
        // a sectioned assignment document. A complete array wins, even
        // when its selector misses. Otherwise require the full assignment
        // grammar. Declared formats above never fall back.
        _ if text.trim_start().starts_with('[') => {
            match serde_json::from_str::<UniqueJson>(text).map(|json| json.0) {
                Ok(array) => array,
                Err(_) => return assignment(text, &parts),
            }
        }
        _ if text.trim_start().starts_with(['{', '"']) => serde_json::from_str::<UniqueJson>(text)
            .map(|json| json.0)
            .ok()?,
        _ if !parts.is_empty() => return assignment(text, &parts),
        _ => {
            let mut lines = text.lines();
            let first = lines.next()?;
            return (lines.next().is_none() && !first.contains(['=', '\r', '\0']))
                .then(|| first.to_owned());
        }
    };
    let mut cursor = &value;
    let mut depth = 0;
    for part in parts {
        let mut tokens = part.split('[');
        let name = tokens.next()?;
        if !name.is_empty() {
            if !key(name) {
                return None;
            }
            cursor = match cursor {
                Value::Array(items) => items.get(name.parse::<usize>().ok()?)?,
                Value::Object(map) => map.get(name)?,
                _ => return None,
            };
            depth += 1;
        } else if depth != 0 || !selector.starts_with('[') {
            return None;
        }
        // Brackets denote only array offsets. Never evaluate expressions,
        // project a wildcard or reinterpret an index as an object key.
        for token in tokens {
            let index = token.strip_suffix(']')?;
            if !index.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            cursor = cursor.as_array()?.get(index.parse::<usize>().ok()?)?;
            depth += 1;
        }
        if depth > 32 {
            return None;
        }
    }
    cursor.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_one_hop_uses_one_complete_unambiguous_scalar() {
        for (path, text, selector) in [
            ("p.txt", "t.rs\n", "."),
            ("p.json", r#"{"a":[{"b":"t.rs"}]}"#, "a[0].b"),
            ("p.ini", "[a]\nb=t.rs\n", "a.b"),
            ("p.toml", "[a]\nb=\"t.rs\"\n", "a.b"),
        ] {
            assert_eq!(target(path, text, selector).as_deref(), Some("t.rs"));
        }
        for (path, text, selector) in [
            ("p.txt", "t.rs\nu.rs", "."),
            ("p.json", r#"{"b":"u.rs","b":"t.rs"}"#, "b"),
            ("p.json", "t.rs", "."),
            ("p.ini", "b=t.rs\nb=t.rs", "b"),
            ("p.txt", "@t.rs", "."),
            ("p.txt", "../t.rs", "."),
            ("p.txt", "/t.rs", "."),
            ("p.txt", "$1.text", "."),
            ("p.txt", "t.png", "."),
            ("p.txt", "t.rs", ""),
        ] {
            assert_eq!(target(path, text, selector), None, "{text}");
        }
    }

    #[test]
    fn swapped_target_and_mismatched_receipt_are_not_bound() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("p.txt"), "t.rs").unwrap();
        std::fs::write(root.join("t.rs"), "old").unwrap();
        let (mut content, proof) = read_ctf_pointer_source(root, "p.txt", Some(".")).unwrap();
        let mut proof = proof.unwrap();
        assert!(proof.confirms(root, "p.txt", &content));
        content[0]["text"] = json!("changed");
        assert!(!proof.confirms(root, "p.txt", &content));
        proof.bind_plan_identity().unwrap();
        std::fs::rename(root.join("t.rs"), root.join("old.rs")).unwrap();
        std::fs::write(root.join("t.rs"), "new").unwrap();
        assert!(proof.read_target(root, "t.rs").is_err());
    }
}
