//! Go declarations use package scope, not JS method/property heuristics.
use super::*;

/// Keep line numbers and balanced placeholders for literals, including multiline raw SQL.
pub(super) fn code(text: &str) -> Vec<String> {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut quote = None;
    let mut block = false;
    let mut comment = false;
    while let Some(c) = chars.next() {
        if c == '\n' { out.push(c); comment = false; continue; }
        if comment { out.push(' '); continue; }
        if block {
            if c == '*' && chars.peek() == Some(&'/') { chars.next(); block = false; }
            out.push(' '); continue;
        }
        if let Some(q) = quote {
            if c == q { quote = None; out.push(')'); }
            else if c == '\\' && q != '`' { chars.next(); out.push(' '); }
            else { out.push(' '); }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') { chars.next(); comment = true; out.push(' '); }
        else if c == '/' && chars.peek() == Some(&'*') { chars.next(); block = true; out.push(' '); }
        else if matches!(c, '"' | '\'' | '`') { quote = Some(c); out.push('('); }
        else { out.push(c); }
    }
    out.lines().map(str::to_owned).collect()
}

pub(super) fn end(code: &[String], start: usize) -> usize {
    let mut balance = 0isize;
    for (i, line) in code.iter().enumerate().skip(start) {
        for ch in line.chars() {
            match ch { '(' | '[' | '{' => balance += 1, ')' | ']' | '}' => balance -= 1, _ => {} }
        }
        if balance <= 0 && !line.trim_end().ends_with(['=', ',', '+', '-', '*', '/', '|', '&']) { return i; }
    }
    code.len().saturating_sub(1)
}

pub(super) fn receiver(sig: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let cap = RE.get_or_init(|| Regex::new(r"^func\s*\(\s*(\w+)\s+\*?(\w+)(?:\[[^]]*\])?\s*\)").unwrap()).captures(sig)?;
    Some((cap[1].into(), cap[2].into()))
}

pub(super) fn scan(text: &str, retain: Option<&mut Vec<String>>) -> FileEntry {
    static FUNCTION: OnceLock<Regex> = OnceLock::new();
    static DECL: OnceLock<Regex> = OnceLock::new();
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    let function = FUNCTION.get_or_init(|| Regex::new(r"^func\s+(?:\([^)]*\)\s*)?([\p{L}_][\p{L}\p{N}_]*)\s*(?:\[|\()").unwrap());
    let decl = DECL.get_or_init(|| Regex::new(r"^([\p{L}_][\p{L}\p{N}_]*(?:\s*,\s*[\p{L}_][\p{L}\p{N}_]*)*)\b").unwrap());
    let import = IMPORT.get_or_init(|| Regex::new(r#"^(?:(\w+|\.)\s+)?["`]([^"`]+)["`]"#).unwrap());
    let lines: Vec<_> = text.lines().collect();
    let code = code(text);
    let mut syms = Vec::new();
    let mut imports = Vec::new();
    let mut group: Option<(&str, usize, usize)> = None;
    let mut i = 0;
    while i < code.len() {
        let line = code[i].trim();
        if line.is_empty() { i += 1; continue; }
        if group.is_some() && line == ")" { group = None; i += 1; continue; }
        let mut value = line;
        let mut kind = group.map(|g| g.0);
        if kind.is_none() {
            for word in ["var", "const", "type", "import"] {
                if let Some(rest) = line.strip_prefix(word).filter(|rest| rest.starts_with(char::is_whitespace)) {
                    kind = Some(word); value = rest.trim(); break;
                }
            }
            if kind.is_some() && value == "(" {
                group = Some((kind.unwrap(), i, end(&code, i))); i += 1; continue;
            }
        }
        let finish = end(&code, i);
        if kind == Some("import") {
            let raw = lines[i].trim().strip_prefix("import").unwrap_or(lines[i].trim()).trim();
            if let Some(cap) = import.captures(raw) {
                let name = cap.get(1).map(|m| m.as_str()).unwrap_or_else(|| cap[2].rsplit('/').next().unwrap());
                if name != "_" { imports.push(ImportRef { name:name.into(), from:cap[2].into(), orig:None }); }
            }
        } else {
            let callable = function.captures(line);
            let names = callable.as_ref().map(|c| c[1].to_string())
                .or_else(|| kind.and_then(|_| decl.captures(value)).map(|c| c[1].to_string()));
            if let Some(names) = names {
                let (start, last) = group.filter(|g| g.0 == "const").map(|g| (g.1, g.2)).unwrap_or((i, finish));
                for name in names.split(',').map(str::trim).filter(|n| *n != "_") {
                    syms.push(Symbol { name:name.into(), ln:start + 1, end:last + 1, depth:0,
                        kind:if callable.is_some() { if receiver(line).is_some() { "method" } else { "fn" } }
                            else if kind == Some("type") { "type" } else { "const" }.into(),
                        sig:signature(lines[i]), exp:name.chars().next().is_some_and(char::is_uppercase) });
                }
            }
        }
        i = finish + 1;
    }
    if let Some(out) = retain { *out = code; }
    FileEntry { size:text.len() as u64, modified_ns:0, total:lines.len(), syms, imports }
}

/// Local module paths only: never guess an external package from its basename.
pub(super) fn package_dir<'a>(module: &str, import: &'a str) -> Option<&'a str> {
    if module.is_empty() { return None; }
    if import == module { Some("") } else { import.strip_prefix(module)?.strip_prefix('/') }
}

pub(super) fn resolve<'a>(index: &'a IndexView, name: &str, file: &str, qualifier: Option<&str>, module: &str, caller: &Symbol) -> Option<&'a Definition> {
    let definitions = index.defs.get(name)?;
    let entry = index.files.get(file)?;
    let own = Path::new(file).parent()?;
    let recv = receiver(&caller.sig);
    let (dir, owner) = match qualifier {
        Some(q) if recv.as_ref().is_some_and(|r| r.0 == q) => (own, recv.as_ref().map(|r| r.1.as_str())),
        Some(q) => (Path::new(package_dir(module, &entry.imports.iter().find(|i| i.name == q)?.from)?), None),
        None => (own, None),
    };
    let mut found = definitions.iter().filter(|d| d.file.ends_with(".go")
        && Path::new(&d.file).parent() == Some(dir)
        && match owner { Some(t) => receiver(&d.symbol.sig).is_some_and(|r| r.1 == t), None => d.symbol.kind != "method" });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}


// Narrow explicit target support for Windows/Linux assembly. No host defaults,
// environment lookup, filename guess about the task, or compiler invocation.
#[derive(Debug)]
pub(super) struct BuildTarget {
    os: String,
    arch: Option<String>,
    cgo: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Applicability { Active, Inactive, Unknown }

use self::Applicability::*;

impl Applicability {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Inactive, _) | (_, Inactive) => Inactive,
            (Active, Active) => Active,
            _ => Unknown,
        }
    }
    fn negate(self) -> Self {
        match self { Active => Inactive, Inactive => Active, Unknown => Unknown }
    }
}

fn known_os(s: &str) -> bool {
    matches!(s, "aix" | "android" | "darwin" | "dragonfly" | "freebsd" | "hurd" |
        "illumos" | "ios" | "js" | "linux" | "nacl" | "netbsd" | "openbsd" |
        "plan9" | "solaris" | "wasip1" | "windows" | "zos")
}

fn known_arch(s: &str) -> bool {
    matches!(s, "386" | "amd64" | "amd64p32" | "arm" | "arm64" | "loong64" |
        "mips" | "mipsle" | "mips64" | "mips64le" | "mips64p32" | "mips64p32le" |
        "ppc64" | "ppc64le" | "riscv64" | "s390x" | "sparc64" | "wasm" |
        // Go's internal/syslist.KnownArch includes retired filename tags
        // as well as currently buildable targets.
        "armbe" | "arm64be" | "ppc" | "riscv" | "s390" | "sparc")
}

fn matches_flag(value: Option<&str>, tag: &str) -> Applicability {
    match value { Some(v) if v == tag => Active, Some(_) => Inactive, None => Unknown }
}

impl BuildTarget {
    pub(super) fn from_task(task: &str) -> Option<Self> {
        // Additional build tags can even change the OS/arch tag set. This
        // narrow resolver does not infer that configuration from prose.
        if task.contains("-tags") || task.contains("GOFLAGS") { return None; }
        static ASSIGN: OnceLock<Regex> = OnceLock::new();
        // Find every assignment, including malformed/dynamic values. Only an
        // entire literal token can establish a target; never accept a prefix
        // of a token or silently drop a later unsupported assignment.
        let re = ASSIGN.get_or_init(|| Regex::new(r"\b(GOOS|GOARCH|CGO_ENABLED)\s*=").unwrap());
        let mut values = HashMap::<String, String>::new();
        for cap in re.captures_iter(task) {
            let rest = task[cap.get(0)?.end()..].trim_start();
            let value = rest.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '，' | '；' | '。' | '、' | ')' | '）')).next()?;
            if value.is_empty() || !value.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') { return None; }
            if values.get(&cap[1]).is_some_and(|v| v.as_str() != value) { return None; }
            values.insert(cap[1].into(), value.into());
        }
        let os = values.remove("GOOS")?;
        if !matches!(os.as_str(), "windows" | "linux") { return None; }
        let arch = values.remove("GOARCH");
        if arch.as_deref().is_some_and(|arch| !known_arch(arch) ||
            matches!(arch, "armbe" | "arm64be" | "ppc" | "riscv" | "s390" | "sparc")) { return None; }
        let cgo = match values.remove("CGO_ENABLED").as_deref() {
            Some("0") => Some(false), Some("1") => Some(true), Some(_) => return None, None => None,
        };
        Some(Self { os, arch, cgo })
    }

    fn tag(&self, tag: &str) -> Applicability {
        if known_os(tag) {
            matches_flag(Some(self.os.as_str()), tag)
        } else if known_arch(tag) {
            matches_flag(self.arch.as_deref(), tag)
        } else if tag == "unix" {
            if self.os == "linux" { Active } else { Inactive }
        } else if tag == "cgo" {
            match self.cgo { Some(true) => Active, Some(false) => Inactive, None => Unknown }
        } else {
            // Custom tags/toolchain/Go version/compiler/architecture features
            // are not implied by an OS. No optimistic assumption.
            Unknown
        }
    }

    fn simple_constraint(&self, expr: &str) -> Applicability {
        // Bare atoms and simple conjunctions only; no OR, parentheses or
        // compound negation approximation.
        if expr.contains(['(', ')', '|']) || expr.trim().is_empty() { return Unknown; }
        let mut result = Active;
        for raw in expr.split("&&") {
            let atom = raw.trim();
            let (negate, name) = atom.strip_prefix('!').map_or((false, atom), |s| (true, s.trim()));
            if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.') {
                return Unknown;
            }
            let part = self.tag(name);
            result = result.and(if negate { part.negate() } else { part });
        }
        result
    }

    fn file_name(&self, file: &str) -> Applicability {
        let Some(name) = Path::new(file).file_name().and_then(|s| s.to_str()) else { return Unknown; };
        if name.starts_with(['.', '_']) { return Inactive; }
        if name.ends_with("_test.go") { return Unknown; }
        // Go's build.goodOSArchFile uses the basename before the first dot,
        // not the final-extension stem. An intervening dot can alter suffix
        // applicability, so this must match the compiler's convention.
        let Some(stem) = name.split('.').next() else { return Unknown; };
        if stem.ends_with("_test") { return Unknown; }
        let Some((prefix, suffix)) = stem.rsplit_once('_') else { return Active; };
        let mut result = Active;
        if known_arch(suffix) {
            result = result.and(self.tag(suffix));
            if let Some((_, os)) = prefix.rsplit_once('_').filter(|(_, os)| known_os(os)) {
                result = result.and(self.tag(os));
            }
        } else if known_os(suffix) {
            result = result.and(self.tag(suffix));
        }
        result
    }

    fn file<'l>(&self, file: &str, lines: &'l [String], entry: &FileEntry) -> (Applicability, Option<&'l str>) {
        self.file_with_constraint_policy(file, lines, entry, false)
    }

    fn file_with_constraint_policy<'l>(
        &self, file: &str, lines: &'l [String], entry: &FileEntry, reject_constraints: bool,
    ) -> (Applicability, Option<&'l str>) {
        let filename = self.file_name(file);
        // Go implicitly excludes C-importing files when cgo is disabled;
        // its actual parsed import, not a textual occurrence of "C", matters.
        let uses_cgo = entry.imports.iter().any(|i| i.from == "C");
        let cgo = if uses_cgo { self.tag("cgo") } else { Active };
        let eligible = filename.and(cgo);
        if eligible == Inactive { return (Inactive, None); }
        // Only actual leading Go comments may supply constraints. A marker
        // inside a block comment or after package cannot become a build tag.
        let mut expr = None;
        let mut legacy = false;
        let mut in_block = false;
        let mut separated = false;
        let mut package = None;
        for line in lines {
            let line = line.trim().trim_start_matches('\u{feff}');
            if in_block {
                if let Some((_, rest)) = line.split_once("*/") {
                    if !rest.trim().is_empty() { return (Unknown, None); }
                    in_block = false;
                }
                continue;
            }
            if let Some(content) = line.strip_prefix("/*") {
                if let Some((_, rest)) = content.split_once("*/") {
                    if !rest.trim().is_empty() { return (Unknown, None); }
                } else { in_block = true; }
                continue;
            }
            if let Some(raw) = line.strip_prefix("package").filter(|r| r.starts_with(char::is_whitespace)) {
                package = raw.split_whitespace().next().map(|v| v.trim_end_matches(';'));
                break;
            }
            if let Some(raw) = line.strip_prefix("//go:build") {
                if expr.is_some() || !raw.starts_with(char::is_whitespace) { return (Unknown, None); }
                expr = Some(raw.trim());
            } else if line.starts_with("// +build") || line.starts_with("//+build") {
                legacy = true;
            } else if line.is_empty() {
                separated |= expr.is_some();
            } else if !line.starts_with("//") { return (Unknown, None); }
        }
        // No speculative interpretation of legacy-only/dual directives or
        // malformed/unseparated source. Filename constraints still exclude
        // known others. Check actual package identity on selected definitions.
        if package.is_none() || legacy || (expr.is_some() && (!separated || reject_constraints)) { return (Unknown, None); }
        (eligible.and(expr.map_or(Active, |e| self.simple_constraint(e))), package)
    }

}


/// An additional local-import body is deliberately target-independent.
/// Reuse the existing Go filename/cgo/header checks without inventing host
/// GOOS/GOARCH/CGO or interpreting custom build expressions.
pub(super) fn ordinary_package<'l>(file: &str, lines: &'l [String], entry: &FileEntry) -> Option<&'l str> {
    // Reject target expressions through the same leading-header parser
    // that locates the real package declaration (including block comments).
    // Linux/Windows agreement alone cannot prove target independence.
    // The lightweight scanner may skip a compound inline import. An
    // apparent C import or an escaped literal in the import/header region
    // is not evidence of a target-independent package.
    let head_end = entry.syms.iter().map(|s| s.ln.saturating_sub(1)).min().unwrap_or(lines.len());
    if lines.get(..head_end)?.iter().any(|line|
        line.contains("\"C\"") || line.contains("`C`") ||
        line.contains('\\') && (line.contains('"') || line.contains('`'))) { return None; }
    let (a, pa) = BuildTarget { os: "linux".into(), arch: None, cgo: None }.file_with_constraint_policy(file, lines, entry, true);
    let (b, pb) = BuildTarget { os: "windows".into(), arch: None, cgo: None }.file_with_constraint_policy(file, lines, entry, true);
    (a == Active && b == Active && pa == pb).then_some(pa).flatten()
}

/// Only the existing same-package/receiver lookup may use a known target.
/// Imports keep their original exact module binding; unknown constraints
/// cannot turn ambiguous definitions into a path-ordered guess.
pub(super) fn resolve_known_target<'a>(
    index: &'a IndexView, name: &str, file: &str, qualifier: Option<&str>, module: &str,
    caller: &Symbol, target: &BuildTarget, lines: &HashMap<String, Arc<Vec<String>>>,
    package_complete: bool,
) -> Option<&'a Definition> {
    let recv = receiver(&caller.sig);
    if qualifier.is_some_and(|q| !recv.as_ref().is_some_and(|r| r.0 == q)) {
        return resolve(index, name, file, qualifier, module, caller);
    }
    // Do not make a platform-dependent choice in a partial package,
    // even if the source budget happened to load only one variant. The
    // original unique ordinary (target-independent) definitions can still
    // be assembled without pretending to resolve a platform ambiguity.
    if !package_complete {
        let def = resolve(index, name, file, qualifier, module, caller)?;
        let source = lines.get(&def.file)?;
        let entry = index.files.get(&def.file)?;
        let ordinary = ["windows", "linux"].into_iter().all(|os| {
            BuildTarget { os: os.into(), arch: None, cgo: None }.file(&def.file, source, entry).0 == Active
        });
        return ordinary.then_some(def);
    }
    let (caller_active, package) = target.file(file, lines.get(file)?, index.files.get(file)?);
    if caller_active != Active { return None; }
    let package = package?;
    let own = Path::new(file).parent()?;
    let owner = qualifier.and_then(|_| recv.as_ref().map(|r| r.1.as_str()));
    let definitions = index.defs.get(name)?;
    let defs = definitions.iter().filter(|d| d.file.ends_with(".go")
        && Path::new(&d.file).parent() == Some(own)
        && match owner {
            Some(t) => receiver(&d.symbol.sig).is_some_and(|r| r.1 == t),
            None => d.symbol.kind != "method",
        });
    let mut active = None;
    for def in defs {
        match target.file(&def.file, lines.get(&def.file)?, index.files.get(&def.file)?) {
            (Inactive, _) => {},
            (Active, Some(p)) if active.is_none() && p == package => active = Some(def),
            _ => return None,
        }
    }
    active
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> serde_json::Map<String, Value> {
        serde_json::from_str::<Value>(include_str!("../../../../scripts/fixtures/polaris-go.json")).unwrap().as_object().unwrap().clone()
    }
    #[test]
    fn go_scanner_keeps_functions_receivers_maps_and_raw_sql() {
        let files = fixture();
        let entry = scan(files["services/entry.go"].as_str().unwrap(), None);
        assert_eq!(entry.syms.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Table", "Select", "Helper", "GetMetricTableSqlFieldStringBySouce"]);
        assert_eq!((entry.syms[1].ln, entry.syms[1].end), (6, 12));
        assert_eq!((entry.imports[0].name.as_str(), entry.imports[0].from.as_str()), ("sqlstore", "example.test/shop/dao"));
        let entry = scan(files["dao/metrics.go"].as_str().unwrap(), None);
        assert_eq!(entry.syms.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["First", "Second", "metricTableAlineaPconsoleSelectField", "rawSQL", "unused", "Select", "Generic"]);
        assert_eq!((entry.syms[0].ln, entry.syms[0].end), (2,5));
        assert_eq!((entry.syms[2].ln, entry.syms[2].end), (7,10));
        assert_eq!((entry.syms[3].ln, entry.syms[3].end), (11,13));
        assert_eq!(package_dir("example.test/shop", "example.test/shopper/dao"), None);
        assert_eq!(package_dir("example.test/shop", "example.test/shop/dao"), Some("dao"));
    }
    #[test]
    #[ignore = "read-only regression against the repository and tasks supplied through NOVA_POLARIS_GO_CASES"]
    fn go_repository_recall() {
        let value: Value = serde_json::from_str(&fs::read_to_string(std::env::var("NOVA_POLARIS_GO_CASES").unwrap()).unwrap()).unwrap();
        let root = Path::new(value["root"].as_str().unwrap());
        for (n, task) in value["tasks"].as_array().unwrap().iter().enumerate() {
            let start = Instant::now();
            let bundle: Value = serde_json::from_str(&polaris(root, serde_json::json!({"task":task,"_catalog":true})).unwrap()).unwrap();
            let retrieval_ms = start.elapsed().as_millis();
            let snippets = bundle["snippets"].as_array().unwrap();
            for needle in ["func GetMetricTableSqlFieldStringBySouce(", "func getSqlFieldStringBySouce(", "metricTableAlineaPconsoleSelectField = map"] {
                assert!(snippets.iter().any(|s| s["body"].as_str().unwrap().contains(needle)), "case {n}: missing {needle}");
            }
            assert!(snippets.iter().any(|s| !s["deps"].as_array().unwrap().is_empty()));
            for s in snippets {
                let source = fs::read_to_string(root.join(s["file"].as_str().unwrap())).unwrap();
                let begin = s["start"].as_u64().unwrap() as usize;
                let count = s["end"].as_u64().unwrap() as usize - begin + 1;
                assert_eq!(s["body"].as_str().unwrap(), source.lines().skip(begin - 1).take(count).collect::<Vec<_>>().join("\n"));
            }
            println!("GO_RECALL case={n} ms={retrieval_ms} verificationMs={} snippets={} required={} catalogBytes={}", start.elapsed().as_millis() - retrieval_ms, snippets.len(), bundle["required"].as_array().unwrap().len(), bundle["text"].as_str().unwrap().len());
        }
    }
    #[test]
    fn go_catalog_recalls_late_named_definitions_and_resolves_package_aliases() {
        let d = tempfile::tempdir().unwrap();
        let files = fixture();
        for (path, text) in &files {
            let path = d.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text.as_str().unwrap()).unwrap();
        }
        let task = "these ordinary words before named identifiers must not hide required definitions: GetMetricTableSqlFieldStringBySouce getSqlFieldStringBySouce metricTableAlineaPconsoleSelectField";
        let raw = polaris(d.path(), serde_json::json!({"task":task,"_catalog":true})).unwrap();
        let bundle: Value = serde_json::from_str(&raw).unwrap();
        assert!(!bundle["text"].as_str().unwrap().lines().any(|l| l.contains(" Generic [")), "unrelated definitions must not enter the model menu");
        let snippets = bundle["snippets"].as_array().unwrap();
        let find = |needle: &str| snippets.iter().find(|s| s["body"].as_str().unwrap().contains(needle)).unwrap();
        let deps = |s: &Value| s["deps"].as_array().unwrap().iter().map(|id| snippets[id.as_u64().unwrap() as usize - 1]["body"].as_str().unwrap()).collect::<Vec<_>>().join("\n");
        let method = find("func (t *Table) Select");
        let references = deps(method);
        assert!(references.contains("func Select") && references.contains("func getSqlFieldStringBySouce") && references.contains("func (t *Table) Helper"), "{references}");
        assert!(!references.contains("wrong package"));
        assert!(deps(find("func Select(metric")).contains("metricTableAlineaPconsoleSelectField = map"));
        for needle in ["func GetMetricTableSqlFieldStringBySouce", "func getSqlFieldStringBySouce", "metricTableAlineaPconsoleSelectField = map"] {
            assert!(bundle["required"].as_array().unwrap().iter().any(|id| snippets[id.as_u64().unwrap() as usize - 1]["body"].as_str().unwrap().contains(needle)), "{needle}");
        }
        let suffix: Value = serde_json::from_str(&polaris(d.path(), serde_json::json!({"task":"查询 basegame_revenue 的 SQL 映射", "_catalog":true})).unwrap()).unwrap();
        assert!(suffix["text"].as_str().unwrap().contains("const metricTableAlineaPconsoleSelectField"), "source-qualified field names must reach the model menu");
        for s in snippets {
            assert!(!s["file"].as_str().unwrap().ends_with("_test.go"));
            let source = files[s["file"].as_str().unwrap()].as_str().unwrap();
            let start = s["start"].as_u64().unwrap() as usize;
            let len = s["end"].as_u64().unwrap() as usize - start + 1;
            assert_eq!(s["body"].as_str().unwrap(), source.lines().skip(start - 1).take(len).collect::<Vec<_>>().join("\n"));
        }
    }
}

