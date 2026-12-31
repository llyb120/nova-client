//! Bounded native read output. Only the scheduler can carry this proof
//! between calls. Text in a tool payload never creates a file capability.
use super::*;
use std::io::Read as _;

const MAX_SOURCE: u64 = 8 * 1024;

#[derive(Clone)]
pub(crate) struct ReadProof {
    cwd: PathBuf,
    root: Arc<cap_std::fs::Dir>,
    source: String,
    raw: Arc<str>,
    rendered_sha256: [u8; 32],
}

#[derive(Clone)]
pub(crate) struct ReadTarget {
    cwd: PathBuf,
    root: Arc<cap_std::fs::Dir>,
    path: String,
}

fn plain_path(path: &str) -> bool {
    !path.starts_with(['@', '~', '$'])
        && bounded_workspace_path_allowed(path)
        && image_mime(Path::new(path)).is_none()
}

pub(crate) fn source_candidate(args: &Value) -> bool {
    args.as_object().is_some_and(|fields| fields.len() == 1)
        && args["path"].as_str().is_some_and(plain_path)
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
    let path = match selector {
        "readJson.path" if ext == "json" => "path", // original contract
        "readValue" => "",
        _ if selector.starts_with("readValue[") => selector.strip_prefix("readValue")?,
        _ => selector
            .strip_prefix("readValue.")
            .filter(|s| !s.is_empty())?,
    };
    let parts: Vec<_> = if path.is_empty() {
        Vec::new()
    } else {
        path.split('.').collect()
    };
    if parts.len() > 32 || parts.iter().any(|s| s.is_empty()) {
        return None;
    }
    let value = match ext.as_str() {
        "json" => parse_complete_ctf_json(text).ok()?,
        "toml" => serde_json::to_value(text.parse::<toml::Table>().ok()?).ok()?,
        "ini" | "properties" | "env" | "conf" | "cfg" => return assignment(text, &parts),
        // An undeclared source starting with '[' may be a JSON array or
        // a sectioned assignment document. A complete array wins, even
        // when its selector misses. Otherwise require the full assignment
        // grammar. Declared formats above never fall back.
        _ if text.trim_start().starts_with('[') => match parse_complete_ctf_json(text) {
            Ok(array) => array,
            Err(_) => return assignment(text, &parts),
        },
        _ if text.trim_start().starts_with(['{', '"']) => parse_complete_ctf_json(text).ok()?,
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
        } else if depth != 0 || !selector.starts_with("readValue[") {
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

impl ReadProof {
    pub(crate) fn confirms(&self, cwd: &Path, source: &str, content: &[Value]) -> bool {
        self.cwd.as_path() == cwd
            && self.source == source
            && content.len() == 1
            && content[0]["type"] == "text"
            && content[0]["text"].as_str().is_some_and(|text| {
                let digest: [u8; 32] = Sha256::digest(text.as_bytes()).into();
                digest == self.rendered_sha256
            })
    }

    // Show original content in a multi-target receipt only when it is
    // exactly the content the native reader rendered, including any
    // literal "1|" at the start of a line. Never strip prefixes from text.
    pub(crate) fn verified_body(
        &self,
        cwd: &Path,
        source: &str,
        content: &[Value],
    ) -> Option<&str> {
        if !self.confirms(cwd, source, content) {
            return None;
        }
        let lines: Vec<_> = self.raw.split('\n').collect();
        (content[0]["text"].as_str()? == super::numbered(&lines, 1)).then_some(self.raw.as_ref())
    }

    pub(crate) fn bind(&self, selector: &str) -> Option<ReadTarget> {
        let path = select(&self.source, &self.raw, selector).filter(|path| plain_path(path))?;
        Some(ReadTarget {
            cwd: self.cwd.clone(),
            root: self.root.clone(),
            path,
        })
    }
}

type Captured = (Vec<Value>, Option<ReadProof>);

fn decode_capture(
    cwd: &Path,
    root: Arc<cap_std::fs::Dir>,
    path: &str,
    bytes: Vec<u8>,
) -> Result<Captured, String> {
    let raw = (bytes.len() as u64 <= MAX_SOURCE)
        .then(|| std::str::from_utf8(&bytes).ok())
        .flatten()
        .filter(|t| !t.contains(['\0', '\u{fffd}']) && t.split('\n').count() <= DEFAULT_MAX_LINES)
        .map(Arc::<str>::from);
    let content = decode(Path::new(path), bytes, true, None, None, None)?;
    let proof = raw.and_then(|raw| {
        let text = content.first()?.get("text")?.as_str()?;
        if content.len() != 1 || text.len() > crate::lyra::prompt::TOOL_OUTPUT_CONTEXT_MAX_BYTES {
            return None;
        }
        Some(ReadProof {
            cwd: cwd.to_owned(),
            root,
            source: path.to_owned(),
            raw,
            rendered_sha256: Sha256::digest(text.as_bytes()).into(),
        })
    });
    Ok((content, proof))
}

impl ReadTarget {
    pub(crate) fn target(&self) -> &str {
        &self.path
    }
    pub(crate) fn read_target(&self, cwd: &Path, path: &str) -> Result<Captured, String> {
        if self.cwd.as_path() != cwd || self.path != path || !plain_path(path) {
            return Err("CTF 依赖读取无法证明工作区或文本目标".into());
        }
        let file = open_scoped_from(&self.root, path)?;
        let err = |_| "CTF 依赖读取未完成".to_string();
        if file.metadata().map_err(err)?.len() > BOUNDED_WORKSPACE_MAX_BYTES {
            return Err("CTF 依赖读取超过受限文件大小".into());
        }
        let mut bytes = Vec::new();
        file.take(BOUNDED_WORKSPACE_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(err)?;
        if bytes.len() as u64 > BOUNDED_WORKSPACE_MAX_BYTES {
            return Err("CTF 依赖读取超过受限文件大小".into());
        }
        // Forward only receipts from this same directory handle. Never
        // reopen a computed path with the ordinary ambient reader.
        decode_capture(cwd, self.root.clone(), path, bytes)
    }
}

pub(crate) fn read_source(root: &Path, path: &str) -> Result<Captured, String> {
    let ordinary = || read(root, path, None, None, true).map(|content| (content, None));
    let Ok(dir) = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()) else {
        return ordinary();
    };
    let Ok(file) = open_scoped_from(&dir, path) else {
        return ordinary();
    };
    if file
        .metadata()
        .ok()
        .is_none_or(|meta| meta.len() > MAX_SOURCE)
    {
        return ordinary();
    }
    let mut bytes = Vec::new();
    if file.take(MAX_SOURCE + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_SOURCE
    {
        return ordinary();
    }
    decode_capture(root, Arc::new(dir), path, bytes)
}

tokio::task_local! {
    static CAPTURE: std::sync::Mutex<Option<ReadProof>>;
    static TARGET: ReadTarget;
}

pub(crate) async fn capture<T>(
    enabled: bool,
    work: impl std::future::Future<Output = T>,
) -> (T, Option<ReadProof>) {
    if !enabled {
        return (work.await, None);
    }
    CAPTURE
        .scope(std::sync::Mutex::new(None), async {
            let result = work.await;
            let proof = CAPTURE.with(|slot| slot.lock().ok().and_then(|mut value| value.take()));
            (result, proof)
        })
        .await
}
pub(crate) fn active() -> bool {
    CAPTURE.try_with(|_| ()).is_ok()
}
pub(crate) fn record(proof: ReadProof) {
    let _ = CAPTURE.try_with(|slot| {
        if let Ok(mut value) = slot.lock() {
            *value = Some(proof);
        }
    });
}
pub(crate) async fn with_target<T>(
    target: ReadTarget,
    work: impl std::future::Future<Output = T>,
) -> (T, Option<ReadProof>) {
    TARGET.scope(target, capture(true, work)).await
}
pub(crate) fn target() -> Option<ReadTarget> {
    TARGET.try_with(|proof| proof.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn array_offsets_accept_dotted_or_bracketed_indices_only() {
        let raw = r#"{"outputs":[{"report":"a"},{"report":"b"}]}"#;
        for path in ["readValue.outputs.1.report", "readValue.outputs[1].report"] {
            assert_eq!(select("doc.json", raw, path).as_deref(), Some("b"));
        }
        assert_eq!(
            select("list.json", r#"[["ok"]]"#, "readValue[0][0]").as_deref(),
            Some("ok")
        );
        assert_eq!(
            select("list.toml", "rows = ['a','b']", "readValue.rows[1]").as_deref(),
            Some("b")
        );
        for bad in [
            "[2]",
            "[-1]",
            "[+1]",
            "[foo]",
            "[]",
            "[0:1]",
            "[*]",
            "[1",
            "[1]x",
            ".[1]",
            "[0+1]",
            "[9999999999999999999999]",
        ] {
            assert_eq!(
                select("doc.json", raw, &format!("readValue.outputs{bad}.report")),
                None
            );
        }
        assert_eq!(
            select("doc.json", r#"{"o":{"0":"bad"}}"#, "readValue.o[0]"),
            None
        );
    }

    #[test]
    fn untyped_brackets_preserve_arrays_and_require_complete_sections() {
        let section = "  [工具]\r\ncurrent=out.txt\r\n";
        let field = "readValue.工具.current";
        for name in ["index", "metadata.txt", "index.data"] {
            assert_eq!(select(name, section, field).as_deref(), Some("out.txt"));
            assert_eq!(
                select(name, r#"[{"file":"b"}]"#, "readValue.0.file").as_deref(),
                Some("b")
            );
            assert_eq!(
                select(name, r#"["a","b"]"#, "readValue[1]").as_deref(),
                Some("b")
            );
            for invalid in [
                "[工具]\ncurrent=a\ncurrent=b",
                "[工具]\ncurrent=a\n[工具]\nnext=b",
                "[工具]\ncurrent=a\nincomplete",
                "[工具]\ncurrent=$other",
                "[工具\ncurrent=a",
                "[\"工具\"]\ncurrent=a",
            ] {
                assert_eq!(select(name, invalid, field), None);
            }
            assert_eq!(select(name, section, "readValue"), None);
        }
        for declared in ["index.JSON", "index.toml"] {
            assert_eq!(select(declared, section, field), None);
        }
    }

    #[test]
    fn scalar_and_field_bindings_are_exact_and_unambiguous() {
        for (src, raw, selector) in [
            ("data.txt", "dest.txt\r\n", "readValue"),
            ("config.env", "RESULT=dest.txt\n", "readValue.RESULT"),
            (
                "map.ini",
                "[a]\nfile=wrong\n[b]\nfile=dest.txt",
                "readValue.b.file",
            ),
            (
                "map.toml",
                "[a]\nfiles = [\"wrong\",\"dest.txt\"]",
                "readValue.a.files.1",
            ),
            (
                "map.json",
                r#"{"nested":{"target":"dest.txt"}}"#,
                "readValue.nested.target",
            ),
            ("map.json", r#"{"path":"dest.txt"}"#, "readJson.path"),
        ] {
            assert_eq!(select(src, raw, selector).as_deref(), Some("dest.txt"));
        }
        for (src, raw, selector) in [
            ("text", "a.txt\nb.txt", "readValue"),
            ("config.env", "A=one\nA=two", "readValue.A"),
            ("config.ini", "[s]\nA=one\n[s]\nB=two", "readValue.s.A"),
            ("config.ini", "[s]\nA=$HOME/a", "readValue.s.A"),
            ("config.ini", "A=a\nother", "readValue.A"),
            ("text", "A=a", "readValue"),
            ("doc.json", "dest.txt", "readValue"),
            ("doc.json", r#"{"x":"one","x":"two"}"#, "readValue.x"),
            ("doc.json", r#"{"x":null}"#, "readValue.x"),
            ("doc.json", r#"{"x":true}"#, "readValue.x"),
            ("doc.json", r#"{"x":"ok"}"#, "readValue..x"),
            ("doc.toml", "x=a", "readValue.x"),
            ("doc.json", "[]", "readValue.0"),
        ] {
            assert_eq!(select(src, raw, selector), None, "{src} {selector}");
        }
        for path in [
            "../a",
            "/a",
            "@a",
            "~a",
            "./a",
            "dir/.hidden",
            "$1.readValue",
            "a:b",
        ] {
            assert!(!plain_path(path));
        }
    }
}
