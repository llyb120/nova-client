//! Request-local source and conservative call hints. No workspace-wide name fallback.
use super::*;

pub(super) struct Source {
    pub(super) entry: Arc<FileEntry>,
    pub(super) code: Vec<String>,
    pub(super) tests: Vec<bool>,
    calls: OnceLock<Vec<Vec<String>>>,
}

impl Workspace {
    pub(super) fn source(&self, file: &str, lines: &[String]) -> Arc<Source> {
        if self.scoped.is_none(){
            if let Some(src) = self.sources.lock().unwrap().get(file) { return src.clone(); }
        }
        let mut code = Vec::new();
        let mut entry = scan_source_inner(&lines.join("\n"), file, Some(&mut code));
        if file.ends_with(".rs") && entry.imports.iter().any(|im| im.from.contains('{')) {
            // Only nested use trees need expanding. Ignore strings and comments.
            entry.imports = rust_imports(&code);
        } else if file.ends_with(".py") || file.ends_with(".pyi") {
            entry.imports = python_imports(&code);
        }
        let tests = test_flags(file, &entry, &code);
        let source = Arc::new(Source {
            entry: Arc::new(entry),
            code,
            tests,
            calls: OnceLock::new(),
        });
        if self.scoped.is_none(){self.sources.lock().unwrap().insert(file.to_owned(),source.clone());}
        source
    }
}

// Declarations are in source order. A test module covers all its descendants.
// Walk through attached attributes only, never past a previous declaration.
fn test_flags(file: &str, entry: &FileEntry, code: &[String]) -> Vec<bool> {
    if !file.ends_with(".rs") {
        return vec![false; entry.syms.len()];
    }
    let mut until = 0;
    entry
        .syms
        .iter()
        .map(|s| {
            if s.ln <= until {
                return true;
            }
            let marked = code[..s.ln - 1]
                .iter()
                .rev()
                .map(|l| l.trim())
                .take_while(|l| l.is_empty() || l.starts_with("#["))
                .any(|l| {
                    matches!(l, "#[test]" | "#[cfg(test)]") || l.ends_with("::test]") || l.contains("::test(")
                });
            if marked
                || (s.kind == "mod"
                    && (matches!(s.name.as_str(), "test" | "tests") || s.name.ends_with("_tests")))
            {
                until = s.end;
                return true;
            }
            false
        })
        .collect()
}

fn rust_imports(code: &[String]) -> Vec<ImportRef> {
    static USE: OnceLock<Regex> = OnceLock::new();
    let re = USE.get_or_init(|| Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);").unwrap());
    let mut imports = Vec::new();
    for cap in re.captures_iter(&code.join("\n")) {
        let mut prefix = String::new();
        let mut levels = Vec::new();
        for item in cap[1].split_inclusive(['{', '}', ',']) {
            if let Some(base) = item.strip_suffix('{') {
                levels.push(prefix.len());
                prefix.push_str(base.trim());
                continue;
            }
            let mut parts = item.trim_end_matches(['}', ',']).split_whitespace();
            if let Some(part) = parts.next() {
                let full = format!("{prefix}{part}");
                let name = full.rsplit("::").next().unwrap();
                let alias = parts.next().filter(|p| *p == "as").and_then(|_| parts.next());
                if !matches!(name, "self" | "*" | "") {
                    imports.push(ImportRef {
                        name: alias.unwrap_or(name).into(),
                        orig: alias.map(|_| name.into()),
                        from: full,
                    });
                }
            }
            if item.ends_with('}') {
                prefix.truncate(levels.pop().unwrap_or(0));
            }
        }
    }
    imports
}

fn python_imports(code: &[String]) -> Vec<ImportRef> {
    let mut out = Vec::new();
    for line in code {
        let Some((module, names)) = line.strip_prefix("from ").and_then(|l| l.split_once(" import ")) else {
            continue;
        };
        let path = module.trim_start_matches('.');
        let dots = module.len() - path.len();
        let base = if dots == 0 {
            String::new()
        } else {
            format!("./{}", "../".repeat(dots - 1))
        };
        for item in names.trim_matches(['(', ')']).split(',') {
            let mut words = item.split_whitespace();
            let Some(orig) = words.next().filter(|n| *n != "*") else {
                continue;
            };
            let alias = words.next().filter(|w| *w == "as").and_then(|_| words.next());
            out.push(ImportRef {
                name: alias.unwrap_or(orig).into(),
                orig: alias.map(|_| orig.into()),
                from: format!("{base}{}.py", path.replace('.', "/")),
            });
        }
    }
    out
}

// Scope @/ to the project's src directory. Only a known repository path can bind.
pub(super) fn import_file(spec: &str, file: &str, files: &HashSet<String>) -> Option<String> {
    if file.ends_with(".py") || file.ends_with(".pyi") {
        if !spec.starts_with('.') {
            return files.get(spec).cloned();
        }
    }
    if let Some(rest) = spec.strip_prefix("@/") {
        let dirs = file.split('/').collect::<Vec<_>>();
        let src = dirs.iter().rposition(|p| *p == "src")?;
        let prefix = "../".repeat(dirs.len() - src - 2);
        return resolve_specifier(&format!("./{prefix}{rest}"), file, files);
    }
    resolve_specifier(spec, file, files)
}

impl Source {
    pub(super) fn calls(&self, file: &str) -> &[Vec<String>] {
        self.calls.get_or_init(|| {
            static CALL: OnceLock<Regex> = OnceLock::new();
            let re = CALL.get_or_init(|| {
                Regex::new(concat!(
                    r"(?-u)\b([A-Za-z_$][\w$]*(?:(?:::|\.)[A-Za-z_$][\w$]*)*)\s*\(",
                    r"|<([A-Z][A-Za-z0-9_$]*)[\s/>]"
                ))
                .unwrap()
            });
            let jsx = file.ends_with(".tsx") || file.ends_with(".jsx");
            let go = file.ends_with(".go");
            self.entry
                .syms
                .iter()
                .map(|s| {
                    let mut calls = Vec::new();
                    if !matches!(s.kind.as_str(), "fn" | "method" | "const")
                        || (s.kind == "const" && s.depth != 0)
                    {
                        return calls;
                    }
                    let Some(lines) = self.code.get(s.ln - 1..s.end) else {
                        return calls;
                    };
                    for line in lines {
                        if !line.contains('(') && !(jsx && line.contains('<')) {
                            continue;
                        }
                        for cap in re.captures_iter(line) {
                            let Some(m) = cap.get(1).or_else(|| cap.get(2).filter(|_| jsx)) else {
                                continue;
                            };
                            let name = m.as_str();
                            if name.contains('.')
                                && !go
                                && !name.starts_with("self.")
                                && !name.starts_with("this.")
                            {
                                continue;
                            }
                            let before = line[..m.start()].trim_end();
                            if name == s.name
                                || stop_word(name)
                                || before.ends_with('.')
                                || before.ends_with("::")
                                || calls.iter().any(|c| c == name)
                            {
                                continue;
                            }
                            calls.push(name.into());
                            if calls.len() >= 64 {
                                return calls;
                            }
                        }
                    }
                    calls
                })
                .collect()
        })
    }
}

// Resolve only a single declaration in the given lexical owner. Repeated names
// in other classes cannot turn an arbitrary obj.foo() into a local call.
type Key<'a> = (&'a str, &'a str, &'a str);
#[derive(Default)]
pub(super) struct Bindings<'a> {
    defs: HashMap<Key<'a>, Option<usize>>,
    packages: HashMap<(&'a Path, &'a str), Option<usize>>,
}

impl<'a> Bindings<'a> {
    pub(super) fn add(&mut self, file: &'a str, owner: &'a str, sym: &'a Symbol, i: usize) {
        if !matches!(sym.kind.as_str(), "fn" | "method" | "const") {
            return;
        }
        self.defs
            .entry((file, owner, &sym.name))
            .and_modify(|n| *n = None)
            .or_insert(Some(i));
        if file.ends_with(".go") && sym.kind == "fn" {
            if let Some(parent) = Path::new(file).parent() {
                self.packages
                    .entry((parent, &sym.name))
                    .and_modify(|n| *n = None)
                    .or_insert(Some(i));
            }
        }
    }

    pub(super) fn resolve(
        &self,
        file: &str,
        owner: &str,
        name: &str,
        imports: &HashMap<&str, usize>,
        packages: &HashMap<&str, PathBuf>,
        files: &HashSet<String>,
    ) -> Option<usize> {
        let get = |f: &str, o: &str, n: &str| self.defs.get(&(f, o, n)).copied().flatten();
        if let Some((q, n)) = name.rsplit_once('.') {
            if matches!(q, "self" | "this") && !owner.is_empty() {
                return get(file, owner, n);
            }
            return self
                .packages
                .get(&(packages.get(q)?.as_path(), n))
                .copied()
                .flatten();
        }
        if let Some((q, n)) = name.rsplit_once("::") {
            if !file.ends_with(".rs") {
                return None;
            }
            if q == "Self" && !owner.is_empty() {
                return get(file, owner, n);
            }
            if q == "self" {
                return get(file, "", n);
            }
            if let Some(i) = get(file, q, n) {
                return Some(i);
            }
            let target = resolve_specifier(name, file, files)?;
            return get(&target, "", n);
        }
        get(file, "", name).or_else(|| imports.get(name).copied())
    }

    pub(super) fn imports<'b>(
        &self,
        ws: &Workspace,
        file: &str,
        src: &'b Source,
    ) -> (HashMap<&'b str, usize>, HashMap<&'b str, PathBuf>) {
        let mut imports = HashMap::new();
        let mut packages = HashMap::new();
        if file.ends_with(".go") {
            let (root, module) = ws.find_go_module_for(file);
            for im in &src.entry.imports {
                if let Some(dir) = go::package_dir(&module, &im.from) {
                    packages.insert(im.name.as_str(), root.join(dir));
                }
            }
        } else {
            for im in &src.entry.imports {
                if let Some(target) = import_file(&im.from, file, &ws.allowed) {
                    let orig = im.orig.as_ref().unwrap_or(&im.name);
                    if let Some(&Some(i)) = self.defs.get(&(&target, "", orig)) {
                        imports.insert(im.name.as_str(), i);
                    }
                }
            }
        }
        (imports, packages)
    }
}
