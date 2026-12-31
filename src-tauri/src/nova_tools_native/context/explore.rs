//! Repo-aware parallel exploration and verified verbatim source assembly for Polaris.
//!
//! All source returned to the caller is read verbatim from disk under canonical `root` confinement.
//! Queries, paths, and model proposals are untrusted data, never unvalidated filesystem paths.

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod candidates;
mod calls;
mod compact;
mod shadow;
mod forge;

const PROJECT_FILE_CACHE_TTL_MS: u64 = 15_000;
const MAX_PROJECT_FILES: usize = 30_000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const FULL_TREE_FILE_THRESHOLD: usize = 800;
const IN_PROCESS_GREP_FILE_LIMIT: usize = 650;
const MAX_REPO_MAP_CHARS: usize = 12_000;
const MAX_LIST_PATTERNS: usize = 10;
const MAX_LIST_RESULTS: usize = 80;
const MAX_GREP_QUERIES: usize = 12;
const MAX_GREP_HITS_PER_QUERY: usize = 25;
const MAX_GREP_TOTAL_CHARS: usize = 14_000;
const MAX_OUTLINE_FILES: usize = 32;
const MAX_OUTLINE_TOTAL_CHARS: usize = 26_000;
const MAX_READ_SLICES: usize = 12;
const MAX_READ_LINES: usize = 150;
const MAX_READ_TOTAL_CHARS: usize = 16_000;
const MAX_GIT_QUERIES: usize = 4;
const MAX_GIT_LINES: usize = 120;
const MAX_FULL_SELECTION_LINES: usize = 350;
const OVERSIZED_FULL_PREVIEW_LINES: usize = 250;
const MAX_AUTO_DEP_LINES: usize = 80;
const MAX_AUTO_DEPS_PER_FILE: usize = 8;
const MAX_AUTO_DEPS_BYTES: usize = 32 * 1024;
// Additional local-import discovery shares the original source count cap
// and must also remain a small, bounded scan. Legacy candidates are unchanged.
const MAX_LOCAL_GO_IMPORT_READ_BYTES: u64 = 1024 * 1024;
const MAX_ASSEMBLED_BYTES: usize = 220 * 1024;
const COMPACT_MAX_INLINE_BLOCK_LINES: usize = 45;

pub(crate) struct CompactAssembleOptions<'a> {
    pub(crate) task: &'a str,
    pub(crate) max_total_bytes: usize,
    pub(crate) want_tests: bool,
}

#[derive(Clone)]
struct CachedFileList {
    created: Instant,
    files: Arc<Vec<String>>,
}

static PROJECT_FILES_CACHE: OnceLock<Mutex<HashMap<(PathBuf, Option<PathBuf>), CachedFileList>>> =
    OnceLock::new();

struct ScopedWorkspace {
    search: crate::lyra::read::PolarisSearchRoot,
    sizes: HashMap<String,u64>,
}
pub(crate) struct Workspace {
    pub(crate) root: PathBuf,
    scoped: Option<ScopedWorkspace>,
    pub(crate) nested: Option<(PathBuf, String)>,
    pub(crate) files: Arc<Vec<String>>,
    pub(crate) allowed: HashSet<String>,
    pub(crate) explicit: Vec<String>,
    pub(crate) notes: Vec<String>,
    sources: Mutex<HashMap<String, Arc<calls::Source>>>,
    file_cache: Mutex<HashMap<String, Option<Arc<Vec<String>>>>>,
}

struct Anchor {
    file: String,
    ln: usize,
    text: String,
    precise: bool,
}

#[derive(Default)]
pub(crate) struct Evidence {
    task: String,
    hits: Vec<Anchor>,
    want_tests: bool,
}

#[derive(Default)]
pub(crate) struct Briefing {
    pub(crate) evidence: Evidence,
    pub(crate) direct: Option<Selection>,
    pub(crate) candidates: Vec<Selection>,
    pub(crate) edit_links: Vec<forge::EditLink>,
    pub(crate) related: Vec<Selection>,
    pub(crate) text: String,
    pub(crate) preflight_selections: Vec<Selection>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GrepQuery {
    pub(crate) q: String,
    #[serde(default)]
    pub(crate) path: Option<String>,
    #[serde(default)]
    pub(crate) regex: bool,
    #[serde(default)]
    pub(crate) case_sensitive: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ReadSlice {
    pub(crate) file: String,
    #[serde(default)]
    pub(crate) start: Option<usize>,
    #[serde(default)]
    pub(crate) end: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GitQuery {
    pub(crate) rev: String,
    #[serde(default)]
    pub(crate) path: Option<String>,
    #[serde(default)]
    pub(crate) diff: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Selection {
    pub(crate) file: String,
    #[serde(default)]
    pub(crate) start: Option<usize>,
    #[serde(default)]
    pub(crate) end: Option<usize>,
    #[serde(default)]
    pub(crate) lines: Option<String>,
    #[serde(default)]
    pub(crate) symbols: Vec<String>,
    #[serde(default)]
    pub(crate) full: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct BatchRequest {
    pub(crate) list: Vec<String>,
    pub(crate) grep: Vec<GrepQuery>,
    pub(crate) outline: Vec<String>,
    pub(crate) read: Vec<ReadSlice>,
    pub(crate) git: Vec<GitQuery>,
}

impl BatchRequest {
    pub(crate) fn action_count(&self) -> usize {
        self.list.len() + self.grep.len() + self.outline.len() + self.read.len() + self.git.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.action_count() == 0
    }
}

pub(crate) struct Assembled {
    pub(crate) text: String,
    pub(crate) file_count: usize,
    pub(crate) block_count: usize,
}

pub(crate) fn is_project_text_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    for seg in lower.split('/') {
        if matches!(
            seg,
            "node_modules"
                | "dist"
                | "target"
                | "coverage"
                | ".git"
                | "__pycache__"
                | ".venv"
                | "venv"
                | ".next"
                | ".nuxt"
                | ".output"
                | ".turbo"
                | ".cache"
        ) {
            return false;
        }
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(
        name,
        "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "cargo.lock"
            | "go.sum"
            | "poetry.lock"
            | "composer.lock"
            | "gemfile.lock"
            | "bun.lockb"
            | "bun.lock"
            | ".ds_store"
            | "thumbs.db"
    ) {
        return false;
    }
    if lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".map")
        || lower.ends_with(".lock")
        || lower.ends_with(".bundle.js")
        || lower.contains(".generated.")
    {
        return false;
    }
    if matches!(
        name,
        "dockerfile"
            | "makefile"
            | "justfile"
            | "procfile"
            | "version"
            | "go.mod"
            | "cargo.toml"
            | ".env.example"
            | ".gitignore"
            | ".dockerignore"
    ) || name.starts_with("dockerfile.")
    {
        return true;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("");
    CODE_FILE_EXTENSIONS.contains(&ext)
        || matches!(
            ext,
            "json"
                | "jsonc"
                | "json5"
                | "toml"
                | "yaml"
                | "yml"
                | "html"
                | "htm"
                | "xml"
                | "plist"
                | "proto"
                | "graphql"
                | "gql"
                | "prisma"
                | "sh"
                | "bash"
                | "zsh"
                | "ps1"
                | "bat"
                | "cmd"
                | "txt"
                | "cfg"
                | "ini"
                | "conf"
                | "mod"
                | "gradle"
                | "cmake"
                | "nix"
                | "lua"
                | "rb"
                | "ex"
                | "exs"
                | "erl"
                | "r"
                | "jl"
                | "sol"
                | "move"
                | "wgsl"
                | "glsl"
                | "manifest"
                | "rc"
        )
}

fn git_project_files(repo: &Path) -> Option<Vec<String>> {
    let args = vec![
        "ls-files".into(),
        "-c".into(),
        "-o".into(),
        "--exclude-standard".into(),
        "-z".into(),
    ];
    let stdout = run_command_until_limited(
        repo,
        "git",
        &args,
        Some(Instant::now() + Duration::from_millis(1_500)),
        MAX_FILE_LIST_OUTPUT_BYTES,
    )?;
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for raw in stdout.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(s) = std::str::from_utf8(raw) else { continue };
        let rel = normalize_rel(s);
        if is_project_text_file(&rel) && seen.insert(rel.clone()) {
            files.push(rel);
            if files.len() >= MAX_PROJECT_FILES {
                break;
            }
        }
    }
    Some(files)
}

fn walk_project_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .ignore(true)
        .follow_links(false);
    for entry in builder.build().filter_map(Result::ok) {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else { continue };
        let rel = normalize_rel(&rel.to_string_lossy());
        if is_project_text_file(&rel) {
            files.push(rel);
            if files.len() >= MAX_PROJECT_FILES {
                break;
            }
        }
    }
    files
}

fn list_project_files(
    root: &Path,
    nested: Option<&(PathBuf, String)>,
    notes: &mut Vec<String>,
) -> Arc<Vec<String>> {
    let key = (
        root.to_path_buf(),
        nested.map(|(repo, _)| repo.to_path_buf()),
    );
    let cache = PROJECT_FILES_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(&key) {
            if entry.created.elapsed() < Duration::from_millis(PROJECT_FILE_CACHE_TTL_MS) {
                return entry.files.clone();
            }
        }
    }
    let mut files = git_project_files(root)
        .filter(|list| !list.is_empty())
        .unwrap_or_else(|| walk_project_files(root));
    if let Some((repo, prefix)) = nested {
        files.retain(|f| !f.starts_with(prefix));
        if let Some(inner) = git_project_files(repo) {
            files.extend(inner.into_iter().map(|f| format!("{prefix}{f}")));
        } else {
            notes.push("内层 Git 工作树文件清单不可用，未检索该嵌套目录。".into());
        }
    }
    files.sort();
    files.dedup();
    let files = Arc::new(files);
    if let Ok(mut guard) = cache.lock() {
        guard.retain(|_, v| {
            v.created.elapsed() < Duration::from_millis(PROJECT_FILE_CACHE_TTL_MS * 2)
        });
        guard.insert(
            key,
            CachedFileList {
                created: Instant::now(),
                files: files.clone(),
            },
        );
    }
    files
}

fn split_code_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if cur.len() >= 2 {
                out.push(cur.to_ascii_lowercase());
            }
            cur.clear();
            continue;
        }
        if !cur.is_empty()
            && c.is_ascii_uppercase()
            && chars
                .get(i.saturating_sub(1))
                .is_some_and(|prev| prev.is_ascii_lowercase() || prev.is_ascii_digit())
        {
            if cur.len() >= 2 {
                out.push(cur.to_ascii_lowercase());
            }
            cur.clear();
        }
        cur.push(c);
    }
    if cur.len() >= 2 {
        out.push(cur.to_ascii_lowercase());
    }
    out
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (m, n) = (p.len(), t.len());
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[0][0] = true;
    for i in 1..=m {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=m {
        let double_star = p[i - 1] == '*' && i >= 2 && p[i - 2] == '*';
        for j in 1..=n {
            if p[i - 1] == '*' {
                if double_star {
                    dp[i][j] = dp[i - 1][j] || dp[i][j - 1] || dp[i - 2][j];
                } else {
                    dp[i][j] = dp[i - 1][j] || (t[j - 1] != '/' && dp[i][j - 1]);
                }
            } else if p[i - 1] == '?' {
                dp[i][j] = t[j - 1] != '/' && dp[i - 1][j - 1];
            } else {
                dp[i][j] = p[i - 1] == t[j - 1] && dp[i - 1][j - 1];
            }
        }
    }
    dp[m][n]
}

fn read_bytes_confined(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
    if Path::new(rel)
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("路径越出检索目录：{rel}"));
    }
    let path = dunce::canonicalize(root.join(rel)).map_err(|e| format!("无法访问 {rel}：{e}"))?;
    if !path.starts_with(root) {
        return Err(format!("路径越出检索目录：{rel}"));
    }
    let meta = fs::metadata(&path).map_err(|e| format!("无法读取 {rel} 元信息：{e}"))?;
    if !meta.is_file() {
        return Err(format!("{rel} 不是文件"));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("{rel} 超过 2MiB，跳过整文件加载"));
    }
    let bytes = fs::read(&path).map_err(|e| format!("无法读取 {rel}：{e}"))?;
    if bytes.iter().take(4096).any(|&b| b == 0) {
        return Err(format!("{rel} 为二进制文件"));
    }
    Ok(bytes)
}

fn read_lines_confined(root: &Path, rel: &str) -> Result<Vec<String>, String> {
    let bytes = read_bytes_confined(root, rel)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Ok(lines)
}

fn clip_line(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim_end();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn parse_line_ranges(spec: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for part in spec.split([',', ';']) {
        let p = part.trim().trim_start_matches(['L', 'l', ':']);
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-').or_else(|| p.split_once("..")) {
            let a = a.trim().trim_start_matches(['L', 'l']);
            let b = b.trim().trim_start_matches(['L', 'l', '=']);
            if let (Ok(s), Ok(e)) = (a.parse::<usize>(), b.parse::<usize>()) {
                if s > 0 && e >= s {
                    ranges.push((s, e));
                }
            }
        } else if let Ok(ln) = p.parse::<usize>() {
            if ln > 0 {
                ranges.push((ln, ln));
            }
        }
    }
    ranges
}


struct LocalGoImportPlan {
    seed: usize,
    qualifier: String,
    names: Vec<String>,
    directory: PathBuf,
    files: Vec<String>,
    directory_modified: std::time::SystemTime,
    default_name: bool,
}

struct LocalGoPackage {
    files: Vec<String>,
    sizes: Vec<u64>,
    directory_modified: std::time::SystemTime,
}

fn safe_local_go_path(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(|part| {
        !part.is_empty() && !part.starts_with(['.', '_']) && !part.eq_ignore_ascii_case("vendor")
            && part.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    })
}

fn local_go_source(file: &str) -> bool {
    Path::new(file).file_name().and_then(|s| s.to_str()).is_some_and(|name|
        name.ends_with(".go") && !name.ends_with("_test.go") && !name.starts_with(['.', '_']))
}

/// Every occurrence of the local import qualifier in this selected function
/// must be an actual direct qualified call. A parameter, local declaration,
/// assignment or intermediate selector is not import-binding evidence.
fn local_go_direct_calls(qualifier: &str, code: &str, ident: &Regex) -> Option<Vec<String>> {
    if qualifier.is_empty() || !qualifier.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') { return None; }
    let mut names: Vec<String> = Vec::new();
    for token in ident.find_iter(code).filter(|m| m.as_str() == qualifier) {
        if code[..token.start()].trim_end().ends_with('.') { return None; }
        let after = code[token.end()..].trim_start().strip_prefix('.')?.trim_start();
        let name = ident.find(after)?;
        if name.start() != 0 || !after[name.end()..].trim_start().starts_with('(') ||
            !name.as_str().as_bytes().first().is_some_and(|b| b.is_ascii_uppercase()) { return None; }
        if name.as_str().len() >= 3 && !stop_word(&name.as_str().to_ascii_lowercase()) &&
            !names.iter().any(|n| n.as_str() == name.as_str()) {
            names.push(name.as_str().to_string());
        }
    }
    (!names.is_empty()).then_some(names)
}

impl Workspace {
    pub(crate) fn open(
        cwd: &Path,
        root_arg: Option<&str>,
        explicit_files: &[String],
    ) -> Result<Self, String> {
        let target = match root_arg {
            None => cwd.to_path_buf(),
            Some(path) if !path.trim().is_empty() => cwd.join(path.trim()),
            Some(_) => return Err("polaris.root 必须是非空目录路径".into()),
        };
        let root = dunce::canonicalize(&target)
            .map_err(|e| format!("无法访问检索目录 {}：{e}", target.display()))?;
        if !root.is_dir() {
            return Err("polaris.root 不是目录".into());
        }
        let mut explicit = Vec::new();
        for file in explicit_files {
            let trimmed = file.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resolved = dunce::canonicalize(root.join(trimmed))
                .map_err(|e| format!("无法访问检索文件 {trimmed}：{e}"))?;
            let relative = resolved.strip_prefix(&root).map_err(|_| {
                format!("检索文件不属于 {}，请明确指定正确的 root", root.display())
            })?;
            explicit.push(normalize_rel(&relative.to_string_lossy()));
        }
        explicit.sort();
        explicit.dedup();

        let cwd_canon = dunce::canonicalize(cwd).ok();
        let nested = cwd_canon
            .as_deref()
            .into_iter()
            .flat_map(Path::ancestors)
            .take_while(|p| p.starts_with(&root) && *p != root)
            .find(|p| p.join(".git").exists())
            .and_then(|repo| {
                let prefix = format!(
                    "{}/",
                    repo.strip_prefix(&root).ok()?.to_str()?.replace('\\', "/")
                );
                Some((repo.to_path_buf(), prefix))
            });

        let mut notes = Vec::new();
        let files = list_project_files(&root, nested.as_ref(), &mut notes);
        let mut allowed: HashSet<String> = files.iter().cloned().collect();
        for f in &explicit {
            allowed.insert(f.clone());
        }
        Ok(Self {
            root,
            scoped: None,
            nested,
            files,
            allowed,
            explicit,
            notes,
            sources: Mutex::new(HashMap::new()),
            file_cache: Mutex::new(HashMap::new()),
        })
    }

    // Protected sessions use the same authorized handle as native read.
    // No ordinary canonical-path open, shared repository cache, git or rg.
    pub(crate) fn open_scoped(
        cap: Arc<crate::lyra::read::AdvisorRoot>, root_arg: Option<&str>, explicit_files:&[String],
    )->Result<Self,String>{
        use crate::lyra::read::{advisor_polaris_relative,PolarisSearchRoot};
        let prefix=match root_arg {
            None=>String::new(),Some(path)=>advisor_polaris_relative(cap.path(),path,true)?,
        };
        let root=if prefix.is_empty(){cap.path().to_owned()}else{cap.path().join(&prefix)};
        let search=PolarisSearchRoot::select(cap,&prefix)?;
        let (listed,truncated)=search.files(MAX_PROJECT_FILES*4,is_project_text_file)?;
        let mut sizes:HashMap<String,u64>=listed.into_iter().take(MAX_PROJECT_FILES).collect();
        let mut explicit=Vec::new();
        for file in explicit_files {
            let rel=advisor_polaris_relative(&root,file,false)?;
            let bytes=search.read(&rel,MAX_FILE_BYTES)?;
            if bytes.iter().take(4096).any(|b|*b==0){return Err("Polaris 指定文件为二进制".into());}
            sizes.insert(rel.clone(),bytes.len() as u64);explicit.push(rel);
        }
        explicit.sort();explicit.dedup();
        let mut files:Vec<String>=sizes.keys().cloned().collect();
        files.sort();
        let allowed=files.iter().cloned().collect();
        let mut notes=Vec::new();
        if truncated||files.len()>=MAX_PROJECT_FILES{notes.push("授权目录清单达到有界搜索上限；可指定更精确的根内文件。".into());}
        search.check_current()?;
        Ok(Self{root,scoped:Some(ScopedWorkspace{search,sizes}),nested:None,
            files:Arc::new(files),allowed,explicit,notes,sources:Mutex::new(HashMap::new()),
            file_cache:Mutex::new(HashMap::new())})
    }

    pub(crate) fn check_scope(&self)->Result<(),String>{
        if let Some(scope)=&self.scoped{scope.search.check_current()?;}
        Ok(())
    }

    fn source_bytes(&self,rel:&str)->Result<Vec<u8>,String>{
        if let Some(scope)=&self.scoped{
            if !self.allowed.contains(rel){return Err("Polaris 文件未获当前授权清单确认".into());}
            let bytes=scope.search.read(rel,MAX_FILE_BYTES)?;
            if bytes.iter().take(4096).any(|b|*b==0){return Err("Polaris 文件为二进制".into());}
            Ok(bytes)
        }else{read_bytes_confined(&self.root,rel)}
    }
    fn cached_lines(&self, rel: &str) -> Result<Arc<Vec<String>>, String> {
        self.check_scope()?;
        if self.scoped.is_some(){
            // Do not reuse a scoped path's stale bytes after a replacement.
            return Ok(Arc::new(String::from_utf8_lossy(&self.source_bytes(rel)?).lines().map(str::to_owned).collect()));
        }
        if let Ok(guard) = self.file_cache.lock() {
            if let Some(entry) = guard.get(rel) {
                return entry
                    .clone()
                    .ok_or_else(|| format!("文件 {rel} 不可读或已跳过"));
            }
        }
        match read_lines_confined(&self.root, rel) {
            Ok(lines) => {
                let arc = Arc::new(lines);
                if let Ok(mut guard) = self.file_cache.lock() {
                    guard.insert(rel.to_string(), Some(arc.clone()));
                }
                Ok(arc)
            }
            Err(e) => {
                if let Ok(mut guard) = self.file_cache.lock() {
                    guard.insert(rel.to_string(), None);
                }
                Err(e)
            }
        }
    }

    pub(crate) fn normalize_input_path(&self, raw: &str) -> Result<String, String> {
        let trimmed = raw
            .trim()
            .trim_matches('`')
            .trim_matches('"')
            .trim_matches('\'');
        if trimmed.is_empty() {
            return Err("空路径".into());
        }
        if self.scoped.is_some(){return crate::lyra::read::advisor_polaris_relative(&self.root,trimmed,true);}
        let p = Path::new(trimmed);
        if p.is_absolute() {
            let canon = dunce::canonicalize(p).map_err(|e| format!("无法访问 {trimmed}：{e}"))?;
            let rel = canon
                .strip_prefix(&self.root)
                .map_err(|_| format!("路径越出检索目录：{trimmed}"))?;
            return Ok(normalize_rel(&rel.to_string_lossy()));
        }
        let rel = normalize_rel(trimmed);
        if Path::new(&rel)
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(format!("路径越出检索目录：{trimmed}"));
        }
        Ok(rel)
    }

    /// Step 0 local pre-flight: Repo Map + Git Commit introspection + Explicit/Route/Exact-Anchor hits.
    pub(crate) fn briefing(&self, task: &str, keywords: &[String]) -> Briefing {
        self.briefing_inner(task, keywords, false)
    }

    pub(crate) fn edit_briefing(&self, task: &str, keywords: &[String]) -> Briefing {
        self.briefing_inner(task, keywords, self.scoped.is_none())
    }

    fn briefing_inner(&self, task: &str, keywords: &[String], edit_context: bool) -> Briefing {
        if keywords.is_empty() && self.explicit.is_empty() {
            if let Some(direct) = self.exact_definition(task) {
                return Briefing { direct: Some(direct), ..Default::default() };
            }
        }
        let want_tests = retrieval_plan(task).tests;
        let (commits, path_matches) = std::thread::scope(|s| {
            let h_commits = s.spawn(|| self.inspect_task_commits(task));
            let h_paths = s.spawn(|| self.match_paths_for_task(task, keywords));
            (
                h_commits.join().unwrap_or_default(),
                h_paths.join().unwrap_or_default(),
            )
        });
        // Skip noisy repo-wide anchor grep if git commits already give the exact file inventory.
        let preflight_hits = if commits.is_empty() || !keywords.is_empty() {
            self.preflight_exact_anchors(task, keywords)
        } else {
            (String::new(), Vec::new())
        };

        let mut out = String::new();
        out.push_str(&format!("任务：{task}\n"));
        if !keywords.is_empty() {
            out.push_str(&format!("补充关键词：{}\n", keywords.join(", ")));
        }
        out.push_str(&format!("仓库规模：{} 个文本/代码文件\n", self.files.len()));
        if !self.notes.is_empty() {
            out.push_str(&format!("提示：{}\n", self.notes.join(" ")));
        }

        if !commits.is_empty() {
            out.push_str("\n## 任务提及的 Git 提交（已自动解析变更文件）\n");
            out.push_str(&commits);
        }

        out.push_str("\n## 仓库目录结构\n");
        out.push_str(&self.render_repo_map(task, keywords, &path_matches));

        let mut preflight_files: Vec<String> = self.explicit.clone();
        for f in self.files.iter() {
            if f.len() >= 5 && task.contains(f.as_str()) && !preflight_files.contains(f) {
                preflight_files.push(f.clone());
            }
        }
        let route_entries = self.route_entry_files(task);
        for f in &route_entries {
            if !preflight_files.contains(f) {
                preflight_files.push(f.clone());
            }
        }
        preflight_files.truncate(10);

        let mut preflight_selections = Vec::new();
        for f in &self.explicit {
            preflight_selections.push(Selection {
                file: f.clone(),
                full: true,
                ..Default::default()
            });
        }
        for f in &route_entries {
            preflight_selections.push(Selection {
                file: f.clone(),
                start: Some(1),
                end: Some(40),
                ..Default::default()
            });
        }

        if !preflight_files.is_empty() {
            out.push_str("\n## 已直接命中的入口/显式文件大纲\n");
            let outlines = self.outline_files(&preflight_files, 6_000, want_tests);
            out.push_str(&outlines);
        }

        if !preflight_hits.0.is_empty() {
            out.push_str("\n## 精确符号/路由预探测命中\n");
            out.push_str(&preflight_hits.0);
            preflight_selections.extend(preflight_hits.1.iter().map(|row| Selection {
                file: row.file.clone(),
                start: Some(row.ln.saturating_sub(5).max(1)),
                end: Some(row.ln + 10),
                ..Default::default()
            }));
        }

        let mut edit_links = Vec::new();
        let candidates = self.rank_candidates(
            task,
            &preflight_files,
            &preflight_hits.1,
            &path_matches,
            want_tests,
            &mut out,
            edit_context.then_some(&mut edit_links),
        );
        Briefing {
            edit_links,
            direct: None,
            related: candidates::related_selections(task, &candidates, &preflight_hits.1),
            evidence: Evidence { task: task.into(), hits: preflight_hits.1, want_tests },
            candidates,
            text: out,
            preflight_selections,
        }
    }

    fn render_repo_map(&self, task: &str, keywords: &[String], path_matches: &[String]) -> String {
        let want_tests = retrieval_plan(task).tests;
        let task_words: HashSet<String> = std::iter::once(task)
            .chain(keywords.iter().map(String::as_str))
            .flat_map(split_code_words)
            .filter(|w| w.len() >= 3 && !stop_word(w))
            .collect();
        let mut out = String::new();

        if self.files.len() <= FULL_TREE_FILE_THRESHOLD {
            let mut by_dir: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for f in self.files.iter() {
                let (dir, name) = match f.rsplit_once('/') {
                    Some((d, n)) => (d, n),
                    None => (".", f.as_str()),
                };
                by_dir.entry(dir).or_default().push(name);
            }
            for (dir, names) in by_dir {
                let is_noise_dir = !want_tests
                    && (dir == "tests"
                        || dir.starts_with("tests/")
                        || dir.ends_with("/__tests__")
                        || dir.ends_with("/tests")
                        || dir.starts_with("reference/grokbot-ui")
                        || dir.starts_with("bench"));
                let line = if is_noise_dir && names.len() > 8 {
                    let preview = names.iter().take(6).copied().collect::<Vec<_>>().join(", ");
                    format!("{dir}/ ({} files, 例: {preview}, ...)\n", names.len())
                } else {
                    format!("{dir}/: {}\n", names.join(", "))
                };
                if out.len() + line.len() > MAX_REPO_MAP_CHARS {
                    out.push_str("...（其余目录可用 list 查询）\n");
                    break;
                }
                out.push_str(&line);
            }
            return out;
        }

        // Large repo (> 800 files): expand directories matching task tokens in full, summarize others.
        let mut dir_groups: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for f in self.files.iter() {
            let parts: Vec<&str> = f.split('/').collect();
            let bucket = match parts.len() {
                1 => ".".to_string(),
                2 => parts[0].to_string(),
                3 => format!("{}/{}", parts[0], parts[1]),
                _ => format!("{}/{}/{}", parts[0], parts[1], parts[2]),
            };
            dir_groups.entry(bucket).or_default().push(f.as_str());
        }
        let dir_matches_task = |dir: &str| -> bool {
            split_code_words(dir)
                .iter()
                .any(|w| task_words.contains(w))
        };
        let mut entries: Vec<(String, Vec<&str>, bool)> = dir_groups
            .into_iter()
            .map(|(dir, files)| {
                let matched = dir_matches_task(&dir);
                (dir, files, matched)
            })
            .collect();
        entries.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| {
                    let prio = |d: &str| -> u8 {
                        if d.starts_with("src")
                            || d.starts_with("server")
                            || d.starts_with("local")
                            || d.starts_with("extensions")
                            || d.starts_with("shared")
                            || d.starts_with("packages")
                            || d.starts_with("apps")
                            || d.starts_with("pkg")
                            || d.starts_with("internal")
                            || d.starts_with("cmd")
                            || d.starts_with("lib")
                        {
                            0
                        } else if d.starts_with("scripts") || d.starts_with("docs") || d == "." {
                            1
                        } else {
                            2
                        }
                    };
                    prio(&a.0).cmp(&prio(&b.0))
                })
                .then_with(|| b.1.len().cmp(&a.1.len()))
                .then_with(|| a.0.cmp(&b.0))
        });

        let dir_budget = (MAX_REPO_MAP_CHARS * 2) / 3;
        for (dir, group, matched) in entries.into_iter().take(120) {
            let max_show = if matched { 40 } else { 6 };
            let sample: Vec<&str> = group
                .iter()
                .filter(|f| want_tests || !anchor_noise_path(f))
                .take(max_show)
                .map(|f| f.strip_prefix(&format!("{dir}/")).unwrap_or(f))
                .collect();
            let line = if sample.is_empty() {
                format!("{dir}/ ({} files)\n", group.len())
            } else if group.len() <= sample.len() {
                format!("{dir}/: {}\n", sample.join(", "))
            } else {
                format!(
                    "{dir}/ ({} files, 例: {}, ...)\n",
                    group.len(),
                    sample.join(", ")
                )
            };
            if out.len() + line.len() > dir_budget {
                out.push_str("...（其余目录可用 list 查询）\n");
                break;
            }
            out.push_str(&line);
        }

        if !path_matches.is_empty() {
            out.push_str("\n路径关键词初筛候选（大仓提示，非全集，可用 list/grep 扩查）：\n");
            for f in path_matches.iter().take(40) {
                out.push_str(&format!("- {f}\n"));
            }
        }
        out
    }

    fn inspect_task_commits(&self, task: &str) -> String {
        if self.scoped.is_some(){return String::new();}
        static SHA_RE: OnceLock<Regex> = OnceLock::new();
        let re = SHA_RE.get_or_init(|| Regex::new(r"\b([0-9a-fA-F]{7,40})\b").unwrap());
        let mut shas = Vec::new();
        for m in re.find_iter(task) {
            let s = m.as_str();
            let has_digit = s.bytes().any(|b| b.is_ascii_digit());
            let has_hex = s.bytes().any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'));
            if has_digit && has_hex && !shas.iter().any(|x: &String| x.eq_ignore_ascii_case(s)) {
                shas.push(s.to_string());
                if shas.len() >= 8 {
                    break;
                }
            }
        }
        if shas.is_empty() {
            return String::new();
        }
        let deadline = Instant::now() + Duration::from_millis(1_500);
        // Fast path: fetch all commits in parallel so 4 commits take 1 git RTT (~50ms) instead of 4x.
        let chunks: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = shas
                .iter()
                .map(|sha| {
                    s.spawn(|| {
                        let args = vec![
                            "show".into(),
                            "--stat=100".into(),
                            "--oneline".into(),
                            "--no-color".into(),
                            sha.clone(),
                        ];
                        let bytes = run_command_until_limited(
                            &self.root,
                            "git",
                            &args,
                            Some(deadline),
                            32 * 1024,
                        )?;
                        let text = String::from_utf8_lossy(&bytes);
                        let lines: Vec<&str> =
                            text.lines().filter(|l| !l.trim().is_empty()).collect();
                        if lines.is_empty() {
                            return None;
                        }
                        let mut part = format!("- {}\n", lines[0].trim());
                        for line in lines.iter().skip(1).take(40) {
                            part.push_str(&format!("  {}\n", line.trim()));
                        }
                        if lines.len() > 41 {
                            part.push_str(&format!("  ...(+{} 项)\n", lines.len() - 41));
                        }
                        Some(part)
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().ok().flatten())
                .collect()
        });
        chunks.concat()
    }

    fn match_paths_for_task(&self, task: &str, keywords: &[String]) -> Vec<String> {
        let mut tokens: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for src in std::iter::once(task).chain(keywords.iter().map(String::as_str)) {
            for w in split_code_words(src) {
                if w.len() >= 2 && (w == "polaris" || !stop_word(&w)) && seen.insert(w.clone()) {
                    tokens.push(w);
                }
            }
        }
        if tokens.is_empty() {
            return Vec::new();
        }
        let want_tests = retrieval_plan(task).tests;
        let mut df = vec![0usize; tokens.len()];
        let mut file_hits: Vec<(usize, Vec<usize>)> = Vec::new();
        for (idx, file) in self.files.iter().enumerate() {
            if !want_tests && (anchor_noise_path(file) || file.ends_with("_test.go")) {
                continue;
            }
            let segs = split_code_words(file);
            let mut matched = Vec::new();
            for (ti, tok) in tokens.iter().enumerate() {
                if segs.iter().any(|s| s == tok) {
                    matched.push(ti);
                    df[ti] += 1;
                }
            }
            if !matched.is_empty() {
                file_hits.push((idx, matched));
            }
        }
        let n = self.files.len().max(1) as f64;
        let mut scored: Vec<(f64, &str)> = file_hits
            .into_iter()
            .map(|(idx, matched)| {
                let score: f64 = matched
                    .into_iter()
                    .map(|ti| (1.0 + n / (df[ti].max(1) as f64)).ln())
                    .sum();
                (score, self.files[idx].as_str())
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(40)
            .map(|(_, f)| f.to_string())
            .collect()
    }

    fn route_entry_files(&self, task: &str) -> Vec<String> {
        static ROUTE_RE: OnceLock<Regex> = OnceLock::new();
        let re = ROUTE_RE
            .get_or_init(|| Regex::new(r"/[A-Za-z0-9_-]+(?:/[A-Za-z0-9_-]+)+").unwrap());
        let mut suffixes = Vec::new();
        for m in re.find_iter(task) {
            let route = m.as_str().to_ascii_lowercase();
            suffixes.push(route.clone());
            if let Some((parent, last)) = route.rsplit_once('/') {
                if let Some(prev) = parent.rsplit('/').next().filter(|p| !p.is_empty()) {
                    suffixes.push(format!("/{prev}/{last}"));
                }
            }
        }
        if suffixes.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for file in self.files.iter() {
            let path = Path::new(file);
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "tsx" | "jsx" | "ts" | "js" | "vue" | "svelte") {
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let target = if matches!(stem, "index" | "page") {
                path.parent().unwrap_or(path).to_path_buf()
            } else {
                path.with_extension("")
            };
            let normalized = format!(
                "/{}",
                target
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase()
            );
            if suffixes.iter().any(|suf| normalized.ends_with(suf)) {
                matches.push(file.clone());
                if matches.len() >= 4 {
                    break;
                }
            }
        }
        matches
    }

    fn preflight_exact_anchors(&self, task: &str, keywords: &[String]) -> (String, Vec<Anchor>) {
        static TOKEN_RE: OnceLock<Regex> = OnceLock::new();
        let re = TOKEN_RE.get_or_init(|| Regex::new(r"[A-Za-z_.$][A-Za-z0-9_./:-]{2,}").unwrap());
        let mut anchors = Vec::new();
        let mut seen = HashSet::new();
        for kw in keywords {
            let t = kw.trim();
            if t.len() >= 2 && seen.insert(t.to_ascii_lowercase()) {
                anchors.push(t.to_string());
            }
        }
        // Literal error text and identifier pairs are useful even without a path match.
        for quote in ['"', '`', '“'] {
            let close = if quote == '“' { '”' } else { quote };
            let mut rest = task;
            while let Some((literal, tail)) = rest.split_once(quote).and_then(|(_, s)| s.split_once(close)) {
                if (3..=100).contains(&literal.len()) && !literal.contains('\n')
                    && anchors.len() < 8 && seen.insert(literal.to_ascii_lowercase())
                {
                    anchors.push(literal.to_string());
                }
                rest = tail;
            }
        }
        let explicit_count = anchors.len();
        let broad = candidates::overview(task);
        let has_non_ascii = !task.is_ascii();
        for m in re.find_iter(task) {
            let raw = m
                .as_str()
                .trim_matches(|c: char| matches!(c, '.' | ':' | '/'));
            if raw.len() < 3 || raw.len() > 80 {
                continue;
            }
            if (7..=40).contains(&raw.len())
                && raw.bytes().all(|b| b.is_ascii_hexdigit())
                && raw.bytes().any(|b| b.is_ascii_digit())
            {
                continue;
            }
            if CODE_FILE_EXTENSIONS.contains(&raw.to_ascii_lowercase().as_str()) {
                continue;
            }
            if raw.contains('/') && raw.split('/').all(|w| {
                (w.contains('_') || w.chars().skip(1).any(|c| c.is_ascii_uppercase()))
                    && w.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            }) {
                for name in raw.split('/') {
                    if anchors.len() < 8 && seen.insert(name.to_ascii_lowercase()) {
                        anchors.push(name.to_string());
                    }
                }
            }
            let has_inner_upper = raw.chars().skip(1).any(|c| c.is_ascii_uppercase());
            let has_code_sep = raw.contains(['_', '-', '/', ':']) || m.as_str().starts_with('.');
            let needle = if m.as_str().starts_with('.') && !raw.contains('.') {
                format!(".{raw}")
            } else {
                raw.to_string()
            };
            let named_module = raw.len() >= 4 && has_non_ascii
                && raw.bytes().all(|c| c.is_ascii_alphabetic());
            if (has_inner_upper || has_code_sep || named_module)
                && !stop_word(&raw.to_ascii_lowercase())
                && seen.insert(needle.to_ascii_lowercase())
            {
                anchors.push(needle);
                if anchors.len() >= 8 {
                    break;
                }
            }
        }
        if anchors.is_empty() {
            anchors.extend(task_tokens(task).into_iter().filter(|t| !t.is_ascii()).take(6));
        }
        if anchors.is_empty() {
            return (String::new(), Vec::new());
        }
        let deadline = Instant::now() + Duration::from_millis(600);
        let queries: Vec<GrepQuery> = anchors
            .into_iter()
            .map(|q| GrepQuery {
                q,
                path: None,
                regex: false,
                case_sensitive: false,
            })
            .collect();
        let results = self.run_grep_batch(&queries, 10, deadline);
        let mut out = String::new();
        let mut hits = Vec::new();
        let want_tests = retrieval_plan(task).tests;
        for (idx, mut rows) in results.into_iter().enumerate() {
            rows.retain(|r| {
                want_tests || (!anchor_noise_path(&r.file) && !r.file.ends_with("_test.go"))
            });
            if rows.is_empty() {
                continue;
            }
            // Put likely declarations ahead of imports and repeated call sites.
            let needle = queries[idx].q.as_str();
            rows.sort_by_key(|row| {
                let prefix = row.text.split_once(needle).map(|(prefix, _)| prefix.trim_end());
                !prefix.is_some_and(|p| ["fn", "function", "func", "def", "struct", "class", "const", "type"]
                    .contains(&p.split_whitespace().next_back().unwrap_or_default()))
            });
            out.push_str(&format!("[{}]\n", needle));
            for row in rows.iter().take(8) {
                out.push_str(&format!(
                    "  {}:{}: {}\n",
                    row.file,
                    row.ln,
                    clip_line(&row.text, 120)
                ));
                // A frequent inferred module word in an overview is still a
                // useful site, but is weaker than a literal or a named symbol.
                if hits.len() < 24 {
                    hits.push(Anchor {
                        file: row.file.clone(),
                        ln: row.ln,
                        text: row.text.clone(),
                        precise: !broad || idx < explicit_count || rows.len() < 5
                            || !needle.bytes().all(|b| b.is_ascii_alphabetic())
                            || needle.chars().skip(1).any(|c| c.is_ascii_uppercase()),
                    });
                }
            }
            if out.len() > 4_000 {
                break;
            }
        }
        (out, hits)
    }

    pub(crate) fn execute_batch(&self, req: &BatchRequest, want_tests: bool) -> String {
        let (list_out, grep_out, outline_out, read_out, git_out) = std::thread::scope(|s| {
            let h_list = s.spawn(|| self.exec_list(&req.list));
            let h_grep = s.spawn(|| self.exec_grep(&req.grep, want_tests));
            let h_outline = s.spawn(|| self.exec_outline(&req.outline, want_tests));
            let h_read = s.spawn(|| self.exec_read(&req.read));
            let h_git = s.spawn(|| self.exec_git(&req.git));
            (
                h_list.join().unwrap_or_default(),
                h_grep.join().unwrap_or_default(),
                h_outline.join().unwrap_or_default(),
                h_read.join().unwrap_or_default(),
                h_git.join().unwrap_or_default(),
            )
        });
        let mut sections = Vec::new();
        if !list_out.is_empty() {
            sections.push(format!("## LIST 结果\n{list_out}"));
        }
        if !grep_out.is_empty() {
            sections.push(format!("## GREP 结果\n{grep_out}"));
        }
        if !outline_out.is_empty() {
            sections.push(format!("## OUTLINE 结果\n{outline_out}"));
        }
        if !read_out.is_empty() {
            sections.push(format!("## READ 结果\n{read_out}"));
        }
        if !git_out.is_empty() {
            sections.push(format!("## GIT 结果\n{git_out}"));
        }
        if sections.is_empty() {
            "本批探索无命中结果。".into()
        } else {
            sections.join("\n\n")
        }
    }

    fn exec_list(&self, patterns: &[String]) -> String {
        if patterns.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for pat in patterns.iter().take(MAX_LIST_PATTERNS) {
            let clean = normalize_rel(pat.trim()).trim_end_matches('/').to_string();
            if clean.is_empty() {
                continue;
            }
            let has_glob = clean.contains(['*', '?']);
            let mut matched: Vec<&String> = if has_glob {
                let with_sub = if clean.contains('/') {
                    clean.clone()
                } else {
                    format!("**/{clean}")
                };
                self.files
                    .iter()
                    .filter(|f| glob_match(&clean, f) || glob_match(&with_sub, f))
                    .collect()
            } else {
                let prefix = format!("{clean}/");
                let mut exact: Vec<&String> = self
                    .files
                    .iter()
                    .filter(|f| *f == &clean || f.starts_with(&prefix))
                    .collect();
                if exact.is_empty() {
                    let low = clean.to_ascii_lowercase();
                    exact = self
                        .files
                        .iter()
                        .filter(|f| f.to_ascii_lowercase().contains(&low))
                        .collect();
                }
                exact
            };
            out.push_str(&format!("[list: {pat}] ({} 项)\n", matched.len()));
            if matched.is_empty() {
                out.push_str("  (无匹配文件)\n");
                continue;
            }
            let total = matched.len();
            matched.truncate(MAX_LIST_RESULTS);
            for f in matched {
                let size = if let Some(scope)=&self.scoped{scope.sizes.get(f.as_str()).copied()}
                    else{fs::metadata(self.root.join(f)).ok().map(|m|m.len())};
                let size_hint=size.map(|n|if n<1024{format!("{n}B")}else{format!("{}KB",n/1024)}).unwrap_or_default();
                out.push_str(&format!("  {f} ({size_hint})\n"));
            }
            if total > MAX_LIST_RESULTS {
                out.push_str(&format!(
                    "  ...(+{} 个文件，请缩小目录或用更精确 glob)\n",
                    total - MAX_LIST_RESULTS
                ));
            }
        }
        out
    }

    fn scoped_files(&self, scope: Option<&str>) -> Vec<&String> {
        match scope {
            None => self.files.iter().collect(),
            Some(p) if p.contains(['*', '?']) => {
                let with_sub = if p.contains('/') {
                    p.to_string()
                } else {
                    format!("**/{p}")
                };
                self.files
                    .iter()
                    .filter(|f| glob_match(p, f) || glob_match(&with_sub, f))
                    .collect()
            }
            Some(p) => {
                let prefix = format!("{p}/");
                self.files
                    .iter()
                    .filter(|f| f.as_str() == p || f.starts_with(&prefix))
                    .collect()
            }
        }
    }

    /// Execute a batch of grep queries fast:
    /// - Groups same-scope literal queries together (1 single in-process AhoCorasick scan or 1 single `rg` call!)
    /// - Avoids spawning 12 separate `rg.exe` processes on Windows.
    fn run_grep_batch(
        &self,
        queries: &[GrepQuery],
        max_hits: usize,
        deadline: Instant,
    ) -> Vec<Vec<SearchRow>> {
        let mut results: Vec<Vec<SearchRow>> = vec![Vec::new(); queries.len()];
        if queries.is_empty() || Instant::now() >= deadline {
            return results;
        }

        // Partition into (scope, case_sensitive) literal groups vs regex queries.
        let mut literal_groups: BTreeMap<(Option<String>, bool), Vec<usize>> = BTreeMap::new();
        let mut regex_indices: Vec<usize> = Vec::new();
        for (i, gq) in queries.iter().enumerate() {
            if gq.q.trim().is_empty() || (self.scoped.is_some()&&gq.path.as_deref().is_some_and(|p|!p.trim().is_empty()&&self.normalize_input_path(p).is_err())) {
                continue;
            }
            if gq.regex {
                regex_indices.push(i);
            } else {
                let scope = gq
                    .path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|p| self.normalize_input_path(p).ok());
                literal_groups
                    .entry((scope, gq.case_sensitive))
                    .or_default()
                    .push(i);
            }
        }

        let group_list: Vec<((Option<String>, bool), Vec<usize>)> =
            literal_groups.into_iter().collect();

        let (group_outputs, regex_outputs): (
            Vec<Vec<(usize, Vec<SearchRow>)>>,
            Vec<(usize, Vec<SearchRow>)>,
        ) = std::thread::scope(|s| {
            let g_handles: Vec<_> = group_list
                .iter()
                .map(|((scope, case_sensitive), idxs)| {
                    s.spawn(|| {
                        self.run_literal_group(
                            scope.as_deref(),
                            *case_sensitive,
                            idxs,
                            queries,
                            max_hits,
                            deadline,
                        )
                    })
                })
                .collect();
            let r_handles: Vec<_> = regex_indices
                .iter()
                .map(|&idx| {
                    s.spawn(move || (idx, self.run_grep_one(&queries[idx], max_hits, deadline)))
                })
                .collect();
            (
                g_handles
                    .into_iter()
                    .filter_map(|h| h.join().ok())
                    .collect(),
                r_handles
                    .into_iter()
                    .filter_map(|h| h.join().ok())
                    .collect(),
            )
        });

        for batch in group_outputs {
            for (idx, rows) in batch {
                results[idx] = rows;
            }
        }
        for (idx, rows) in regex_outputs {
            results[idx] = rows;
        }
        results
    }

    fn run_literal_group(
        &self,
        scope: Option<&str>,
        case_sensitive: bool,
        idxs: &[usize],
        queries: &[GrepQuery],
        max_hits: usize,
        deadline: Instant,
    ) -> Vec<(usize, Vec<SearchRow>)> {
        let patterns: Vec<String> = idxs.iter().map(|&i| queries[i].q.trim().to_string()).collect();
        let lowered: Vec<String> = patterns.iter().map(|p| p.to_ascii_lowercase()).collect();
        let target_files = self.scoped_files(scope);

        // Fast path 1: In-process parallel AhoCorasick scan when file set is <= IN_PROCESS_GREP_FILE_LIMIT!
        // Avoids Windows process spawn + Defender overhead completely (~10-30ms for 12 queries!).
        if self.scoped.is_some() || target_files.len() <= IN_PROCESS_GREP_FILE_LIMIT || !rg_available(&self.root) {
            let ac = aho_corasick::AhoCorasick::builder()
                .ascii_case_insensitive(!case_sensitive)
                .build(&patterns)
                .ok();
            let mut per_q: Vec<Vec<SearchRow>> = vec![Vec::new(); idxs.len()];
            let workers = std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(4);
            let chunk_size = (target_files.len() / workers).max(16);
            let partials: Vec<Vec<Vec<SearchRow>>> = std::thread::scope(|s| {
                let handles: Vec<_> = target_files
                    .chunks(chunk_size)
                    .map(|chunk| {
                        let ac = &ac;
                        let patterns = &patterns;
                        let lowered = &lowered;
                        s.spawn(move || {
                            let mut local: Vec<Vec<SearchRow>> = vec![Vec::new(); patterns.len()];
                            for file in chunk {
                                if Instant::now() >= deadline {
                                    break;
                                }
                                let Ok(lines) = self.cached_lines(file) else { continue };
                                let mut counts = vec![0usize; patterns.len()];
                                for (li, line) in lines.iter().enumerate() {
                                    let quick_hit = if let Some(m) = ac {
                                        if !case_sensitive && !line.is_ascii() {
                                            m.is_match(line.to_lowercase().as_bytes())
                                        } else {
                                            m.is_match(line.as_bytes())
                                        }
                                    } else {
                                        true
                                    };
                                    if !quick_hit {
                                        continue;
                                    }
                                    let line_low = (!case_sensitive).then(|| line.to_lowercase());
                                    for qi in 0..patterns.len() {
                                        if counts[qi] >= 12 || local[qi].len() >= max_hits * 3 {
                                            continue;
                                        }
                                        let matched = if case_sensitive {
                                            line.contains(&patterns[qi])
                                        } else {
                                            line_low
                                                .as_deref()
                                                .unwrap_or("")
                                                .contains(&lowered[qi])
                                        };
                                        if matched {
                                            counts[qi] += 1;
                                            local[qi].push(SearchRow {
                                                file: (*file).clone(),
                                                ln: li + 1,
                                                text: line.clone(),
                                            });
                                        }
                                    }
                                }
                            }
                            local
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for part in partials {
                for (qi, rows) in part.into_iter().enumerate() {
                    per_q[qi].extend(rows);
                }
            }
            return idxs
                .iter()
                .copied()
                .zip(per_q.into_iter().map(|mut rows| {
                    rows.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.ln.cmp(&b.ln)));
                    rows.dedup_by(|a, b| a.file == b.file && a.ln == b.ln);
                    rows
                }))
                .collect();
        }

        // Fast path 2 (large repos > 650 files): ONE combined `rg` invocation for all queries in this group!
        let combined_rows = self.run_rg_multi(&patterns, scope, false, case_sensitive, deadline);
        let mut per_q: Vec<Vec<SearchRow>> = vec![Vec::new(); patterns.len()];
        for row in combined_rows {
            let line_low = (!case_sensitive).then(|| row.text.to_lowercase());
            for qi in 0..patterns.len() {
                if per_q[qi].len() >= max_hits * 4 {
                    continue;
                }
                let matched = if case_sensitive {
                    row.text.contains(&patterns[qi])
                } else {
                    line_low
                        .as_deref()
                        .unwrap_or("")
                        .contains(&lowered[qi])
                };
                if matched {
                    per_q[qi].push(row.clone());
                }
            }
        }
        idxs.iter()
            .copied()
            .zip(per_q.into_iter().map(|mut rows| {
                rows.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.ln.cmp(&b.ln)));
                rows.dedup_by(|a, b| a.file == b.file && a.ln == b.ln);
                rows
            }))
            .collect()
    }

    fn run_rg_multi(
        &self,
        patterns: &[String],
        scope: Option<&str>,
        regex: bool,
        case_sensitive: bool,
        deadline: Instant,
    ) -> Vec<SearchRow> {
        if self.scoped.is_some(){return Vec::new();}
        let run_in = |repo: &Path, path_arg: Option<&str>, prefix: &str| -> Vec<SearchRow> {
            let mut args = vec![
                "-n".into(),
                "--with-filename".into(),
                "--no-heading".into(),
                "--color".into(),
                "never".into(),
                "--max-count".into(),
                "25".into(),
                "--max-filesize".into(),
                "2M".into(),
                "--max-columns".into(),
                "240".into(),
            ];
            if !regex {
                args.push("-F".into());
            }
            if !case_sensitive {
                args.push("-i".into());
            }
            for glob in [
                "!**/node_modules/**",
                "!**/dist/**",
                "!**/target/**",
                "!**/coverage/**",
                "!**/package-lock.json",
                "!**/Cargo.lock",
                "!**/pnpm-lock.yaml",
                "!**/yarn.lock",
                "!**/go.sum",
                "!*.min.js",
                "!*.min.css",
                "!*.map",
                "!*.png",
                "!*.jpg",
                "!*.jpeg",
                "!*.gif",
                "!*.webp",
                "!*.ico",
                "!*.woff",
                "!*.woff2",
                "!*.ttf",
                "!*.bin",
                "!*.syso",
            ] {
                args.push("--glob".into());
                args.push(glob.into());
            }
            let mut target_path = ".".to_string();
            if let Some(p) = path_arg {
                if p.contains(['*', '?']) {
                    args.push("--glob".into());
                    args.push(p.to_string());
                } else if repo.join(p).exists() {
                    target_path = p.to_string();
                } else {
                    return Vec::new();
                }
            }
            for pat in patterns {
                args.push("-e".into());
                args.push(pat.clone());
            }
            args.push(target_path);
            let Some((stdout, _)) =
                run_command_partial(repo, "rg", &args, Some(deadline), 1024 * 1024)
            else {
                return Vec::new();
            };
            let mut parsed = parse_search_rows(stdout);
            if !prefix.is_empty() {
                for row in &mut parsed {
                    row.file.insert_str(0, prefix);
                }
            }
            parsed
        };

        let mut rows = Vec::new();
        if let Some((inner_repo, prefix)) = &self.nested {
            let inner_path = match scope {
                None => Some(None),
                Some(p) if p.starts_with(prefix) => {
                    Some(Some(p.strip_prefix(prefix).unwrap_or("")))
                }
                Some(p) if prefix.starts_with(&format!("{p}/")) => Some(None),
                Some(p) if p.contains(['*', '?']) => Some(Some(p)),
                Some(_) => None,
            };
            if let Some(sub) = inner_path {
                rows.extend(run_in(inner_repo, sub.filter(|s| !s.is_empty()), prefix));
            }
        }
        rows.extend(run_in(&self.root, scope, ""));
        rows.retain(|r| self.allowed.contains(&r.file) || is_project_text_file(&r.file));
        rows
    }

    fn run_grep_one(&self, q: &GrepQuery, max_hits: usize, deadline: Instant) -> Vec<SearchRow> {
        let pattern = q.q.trim();
        if pattern.is_empty() || Instant::now() >= deadline || (self.scoped.is_some()&&q.path.as_deref().is_some_and(|p|!p.trim().is_empty()&&self.normalize_input_path(p).is_err())) {
            return Vec::new();
        }
        let scope_rel = q
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|p| self.normalize_input_path(p).ok());
        let target_files = self.scoped_files(scope_rel.as_deref());
        let mut rows = if self.scoped.is_some() || target_files.len() <= IN_PROCESS_GREP_FILE_LIMIT || !rg_available(&self.root) {
            let flag = if q.case_sensitive { "" } else { "(?i)" };
            let Ok(re) = Regex::new(&format!("{flag}{pattern}")) else {
                return Vec::new();
            };
            let mut found = Vec::new();
            for file in target_files {
                if Instant::now() >= deadline || found.len() >= max_hits * 4 {
                    break;
                }
                let Ok(lines) = self.cached_lines(file) else { continue };
                let mut per_file = 0usize;
                for (i, line) in lines.iter().enumerate() {
                    if re.is_match(line) {
                        found.push(SearchRow {
                            file: (*file).clone(),
                            ln: i + 1,
                            text: line.clone(),
                        });
                        per_file += 1;
                        if per_file >= 12 {
                            break;
                        }
                    }
                }
            }
            found
        } else {
            self.run_rg_multi(
                &[pattern.to_string()],
                scope_rel.as_deref(),
                true,
                q.case_sensitive,
                deadline,
            )
        };
        rows.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.ln.cmp(&b.ln)));
        rows.dedup_by(|a, b| a.file == b.file && a.ln == b.ln);
        rows
    }

    fn exec_grep(&self, queries: &[GrepQuery], want_tests: bool) -> String {
        if queries.is_empty() {
            return String::new();
        }
        let deadline = Instant::now() + Duration::from_millis(2_500);
        let limited: Vec<GrepQuery> = queries.iter().take(MAX_GREP_QUERIES).cloned().collect();
        let results = self.run_grep_batch(&limited, MAX_GREP_HITS_PER_QUERY, deadline);

        let mut out = String::new();
        for (gq, mut rows) in limited.iter().zip(results.into_iter()) {
            if !want_tests {
                rows.sort_by(|a, b| {
                    let na = anchor_noise_path(&a.file) || a.file.ends_with("_test.go");
                    let nb = anchor_noise_path(&b.file) || b.file.ends_with("_test.go");
                    na.cmp(&nb)
                        .then_with(|| a.file.cmp(&b.file))
                        .then_with(|| a.ln.cmp(&b.ln))
                });
            }
            let scope_label = gq
                .path
                .as_deref()
                .map(|p| format!(" in {p}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "[grep: {:?}{scope_label}] ({} 命中)\n",
                gq.q,
                rows.len()
            ));
            if rows.is_empty() {
                out.push_str("  (无命中)\n");
                continue;
            }
            let shown = rows.len().min(MAX_GREP_HITS_PER_QUERY);
            for row in &rows[..shown] {
                let line = format!(
                    "  {}:{}: {}\n",
                    row.file,
                    row.ln,
                    clip_line(&row.text, 130)
                );
                if out.len() + line.len() > MAX_GREP_TOTAL_CHARS {
                    out.push_str("  ...（本批 grep 达到展示上限）\n");
                    return out;
                }
                out.push_str(&line);
            }
            if rows.len() > shown {
                out.push_str(&format!("  ...(+{} 条命中)\n", rows.len() - shown));
            }
        }
        out
    }

    fn exec_outline(&self, files: &[String], want_tests: bool) -> String {
        if files.is_empty() {
            return String::new();
        }
        let mut unique = Vec::new();
        for f in files {
            if let Ok(rel) = self.normalize_input_path(f) {
                if !unique.contains(&rel) {
                    unique.push(rel);
                    if unique.len() >= MAX_OUTLINE_FILES {
                        break;
                    }
                }
            }
        }
        self.outline_files(&unique, MAX_OUTLINE_TOTAL_CHARS, want_tests)
    }

    fn outline_files(&self, files: &[String], budget: usize, want_tests: bool) -> String {
        if files.is_empty() {
            return String::new();
        }
        let rendered: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = files
                .iter()
                .map(|f| s.spawn(|| self.outline_one(f, want_tests)))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let mut out = String::new();
        for chunk in rendered {
            if out.len() + chunk.len() > budget && !out.is_empty() {
                out.push_str("\n...（本批 outline 达到展示上限）\n");
                break;
            }
            out.push_str(&chunk);
            out.push('\n');
        }
        out
    }

    fn outline_one(&self, rel: &str, want_tests: bool) -> String {
        let lines = match self.cached_lines(rel) {
            Ok(lines) => lines,
            Err(e) => return format!("OUTLINE {rel}: 错误（{e}）\n"),
        };
        let total = lines.len();
        let mut out = format!("OUTLINE {rel} ({total}L):\n");
        if total == 0 {
            out.push_str("  (空文件)\n");
            return out;
        }
        if total <= 45 {
            for (i, line) in lines.iter().enumerate() {
                out.push_str(&format!("  {}| {}\n", i + 1, clip_line(line, 140)));
            }
            return out;
        }

        let lower = rel.to_ascii_lowercase();
        let ext = Path::new(&lower)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");

        if matches!(ext, "json" | "jsonc") {
            return self.outline_json(rel, &lines);
        }
        if ext == "md" {
            return self.outline_markdown(rel, &lines);
        }
        if matches!(ext, "css" | "scss" | "sass" | "less") {
            return self.outline_css(rel, &lines);
        }
        if matches!(ext, "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf") {
            return self.outline_config(rel, &lines);
        }

        let source = self.source(rel, &lines);
        let entry = &source.entry;

        let local_imports: Vec<String> = entry
            .imports
            .iter()
            .filter(|im| {
                im.from.starts_with('.')
                    || im.from.starts_with("crate::")
                    || im.from.starts_with("super::")
                    || im.from.contains('/')
            })
            .take(8)
            .map(|im| format!("{}<-{}", im.name, im.from))
            .collect();
        if !local_imports.is_empty() {
            out.push_str(&format!("  imports: {}\n", local_imports.join(", ")));
        }

        if entry.syms.is_empty() {
            for (i, line) in lines.iter().take(25).enumerate() {
                out.push_str(&format!("  {}| {}\n", i + 1, clip_line(line, 120)));
            }
            if total > 25 {
                out.push_str(&format!("  ...（共 {total} 行，可用 read 按行段查看）\n"));
            }
            return out;
        }

        let mut shown = 0usize;
        for (idx, sym) in entry.syms.iter().enumerate() {
            if sym.ln == 0 || sym.end < sym.ln || sym.end > total
                || (!want_tests && source.tests[idx])
            {
                continue;
            }
            let parents: Vec<&Symbol> = entry
                .syms
                .iter()
                .filter(|p| p.ln < sym.ln && p.end >= sym.end)
                .collect();
            if sym.kind == "prop"
                || parents
                    .iter()
                    .any(|p| matches!(p.kind.as_str(), "fn" | "method"))
            {
                continue;
            }
            let has_children = entry.syms.iter().any(|c| {
                c.ln > sym.ln
                    && c.end <= sym.end
                    && matches!(c.kind.as_str(), "fn" | "method")
            });
            let span = sym.end - sym.ln + 1;
            let is_container = matches!(sym.kind.as_str(), "class" | "impl" | "mod" | "trait")
                && (has_children || span > 60);
            let owner = parents
                .iter()
                .rev()
                .find(|p| matches!(p.kind.as_str(), "class" | "impl" | "trait" | "mod"))
                .map(|p| format!("{}::", p.name))
                .or_else(|| {
                    rel.ends_with(".go")
                        .then(|| go::receiver(&sym.sig).map(|(_, ty)| format!("{ty}::")))
                        .flatten()
                })
                .unwrap_or_default();
            let indent = if owner.is_empty() { "  " } else { "    " };
            let sig = clip_line(&sym.sig, 88);
            if is_container {
                out.push_str(&format!(
                    "{indent}L{}-{} {} {owner}{} ({span}L, 容器) | {sig}\n",
                    sym.ln, sym.end, sym.kind, sym.name
                ));
            } else {
                out.push_str(&format!(
                    "{indent}L{}-{} {} {owner}{} ({span}L) | {sig}\n",
                    sym.ln, sym.end, sym.kind, sym.name
                ));
            }
            shown += 1;
            if shown >= 90 {
                out.push_str(&format!(
                    "  ...（文件含更多符号；可用 grep/read 精确定位）\n"
                ));
                break;
            }
        }
        out
    }

    fn outline_json(&self, rel: &str, lines: &[String]) -> String {
        static KEY_RE: OnceLock<Regex> = OnceLock::new();
        let re =
            KEY_RE.get_or_init(|| Regex::new(r#"^(\s{0,4})"([^"]{1,60})"\s*:\s*(.*)$"#).unwrap());
        let mut out = format!("OUTLINE {rel} ({}L, JSON):\n", lines.len());
        let mut hits = 0usize;
        for (i, line) in lines.iter().enumerate() {
            if let Some(cap) = re.captures(line) {
                let indent = cap[1].len();
                let key = &cap[2];
                let val = clip_line(&cap[3], 60);
                if indent <= 2 || matches!(key, "name" | "id" | "title" | "command" | "operation") {
                    out.push_str(&format!("  L{} {}: {val}\n", i + 1, key));
                    hits += 1;
                    if hits >= 60 {
                        out.push_str("  ...（其余项可用 read/grep 查看）\n");
                        break;
                    }
                }
            }
        }
        if hits == 0 {
            for (i, line) in lines.iter().take(25).enumerate() {
                out.push_str(&format!("  {}| {}\n", i + 1, clip_line(line, 120)));
            }
        }
        out
    }

    fn outline_markdown(&self, rel: &str, lines: &[String]) -> String {
        let mut out = format!("OUTLINE {rel} ({}L, Markdown):\n", lines.len());
        let mut hits = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                out.push_str(&format!("  L{} {}\n", i + 1, clip_line(trimmed, 100)));
                hits += 1;
                if hits >= 50 {
                    break;
                }
            }
        }
        if hits == 0 {
            for (i, line) in lines.iter().take(20).enumerate() {
                out.push_str(&format!("  {}| {}\n", i + 1, clip_line(line, 120)));
            }
        }
        out
    }

    fn outline_css(&self, rel: &str, lines: &[String]) -> String {
        let mut out = format!("OUTLINE {rel} ({}L, Stylesheet):\n", lines.len());
        let mut hits = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let t = line.trim();
            if t.starts_with('@') || (t.ends_with('{') && !t.starts_with("/*")) {
                out.push_str(&format!("  L{} {}\n", i + 1, clip_line(t, 100)));
                hits += 1;
                if hits >= 60 {
                    out.push_str("  ...（可用 grep 查具体选择器）\n");
                    break;
                }
            }
        }
        out
    }

    fn outline_config(&self, rel: &str, lines: &[String]) -> String {
        let mut out = format!("OUTLINE {rel} ({}L, Config):\n", lines.len());
        let mut hits = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if !line.starts_with([' ', '\t']) || t.starts_with('[') {
                out.push_str(&format!("  L{} {}\n", i + 1, clip_line(t, 100)));
                hits += 1;
                if hits >= 60 {
                    break;
                }
            }
        }
        out
    }

    fn exec_read(&self, slices: &[ReadSlice]) -> String {
        if slices.is_empty() {
            return String::new();
        }
        let limited: Vec<&ReadSlice> = slices.iter().take(MAX_READ_SLICES).collect();
        let blocks: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = limited
                .iter()
                .map(|sl| s.spawn(|| self.read_one(sl)))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let mut out = String::new();
        for b in blocks {
            if out.len() + b.len() > MAX_READ_TOTAL_CHARS && !out.is_empty() {
                out.push_str("\n...（本批 read 达到展示上限）\n");
                break;
            }
            out.push_str(&b);
            out.push('\n');
        }
        out
    }

    fn read_one(&self, slice: &ReadSlice) -> String {
        let rel = match self.normalize_input_path(&slice.file) {
            Ok(r) => r,
            Err(e) => return format!("READ {}: 错误（{e}）\n", slice.file),
        };
        let lines = match self.cached_lines(&rel) {
            Ok(l) => l,
            Err(e) => return format!("READ {rel}: 错误（{e}）\n"),
        };
        if lines.is_empty() {
            return format!("READ {rel}: (空文件)\n");
        }
        let start = slice.start.unwrap_or(1).max(1).min(lines.len());
        let default_end = (start + 99).min(lines.len());
        let end = slice
            .end
            .unwrap_or(default_end)
            .max(start)
            .min((start + MAX_READ_LINES - 1).min(lines.len()));
        let mut out = format!("READ {rel}:{start}-{end} (共 {}L):\n", lines.len());
        for (idx, line) in lines[start - 1..end].iter().enumerate() {
            out.push_str(&format!("{}| {}\n", start + idx, clip_line(line, 240)));
        }
        out
    }

    fn exec_git(&self, queries: &[GitQuery]) -> String {
        if self.scoped.is_some(){return if queries.is_empty(){String::new()}else{"当前授权工作区不运行 Git 子进程，请使用原生 list/grep/read。".into()};}
        if queries.is_empty() {
            return String::new();
        }
        let deadline = Instant::now() + Duration::from_millis(2_000);
        let limited: Vec<&GitQuery> = queries.iter().take(MAX_GIT_QUERIES).collect();
        let blocks: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = limited
                .iter()
                .map(|gq| s.spawn(|| self.git_one(gq, deadline)))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        blocks.join("\n")
    }

    fn git_one(&self, gq: &GitQuery, deadline: Instant) -> String {
        if self.scoped.is_some(){return "当前授权工作区不运行 Git 子进程。".into();}
        let rev = gq.rev.trim();
        if rev.is_empty()
            || rev.starts_with('-')
            || rev.contains(char::is_whitespace)
            || rev.len() > 128
        {
            return format!("GIT {:?}: 无效引用\n", gq.rev);
        }
        let mut args = vec!["show".into(), "--no-color".into()];
        if gq.diff || gq.path.is_some() {
            args.push("-p".into());
            args.push("--unified=2".into());
            args.push("--stat=80".into());
        } else {
            args.push("--stat=100".into());
            args.push("--oneline".into());
        }
        args.push(rev.to_string());
        if let Some(path) = gq
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(rel) = self.normalize_input_path(path) {
                args.push("--".into());
                args.push(rel);
            }
        }
        let Some((bytes, _)) =
            run_command_partial(&self.root, "git", &args, Some(deadline), 128 * 1024)
        else {
            return format!("GIT {rev}: 查询失败或超时\n");
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            return format!("GIT {rev}: 无输出\n");
        }
        let mut out = format!("GIT {rev}:\n");
        for line in lines.iter().take(MAX_GIT_LINES) {
            out.push_str(&format!("  {}\n", clip_line(line, 160)));
        }
        if lines.len() > MAX_GIT_LINES {
            out.push_str(&format!("  ...(+{} 行已省略)\n", lines.len() - MAX_GIT_LINES));
        }
        out
    }

    fn find_go_module_for(&self, rel: &str) -> (PathBuf, String) {
        if self.scoped.is_some(){
            let mut dir=Path::new(rel).parent();
            while let Some(d)=dir{
                let module=normalize_rel(&d.join("go.mod").to_string_lossy());
                if let Ok(lines)=self.cached_lines(&module){
                    if let Some(name)=lines.iter().find_map(|line|line.trim().strip_prefix("module ").map(|n|n.trim().trim_matches('"').to_owned())){
                        return (d.to_path_buf(),name);
                    }
                }
                if d.as_os_str().is_empty(){break;}dir=d.parent();
            }
            return (PathBuf::new(),String::new());
        }
        let mut dir = Path::new(rel).parent();
        while let Some(d) = dir {
            let candidate = if d.as_os_str().is_empty() {
                self.root.join("go.mod")
            } else {
                self.root.join(d).join("go.mod")
            };
            if let Ok(canon) = dunce::canonicalize(&candidate) {
                if canon.starts_with(&self.root) {
                    if let Ok(text) = fs::read_to_string(&canon) {
                        if let Some(m) = text.lines().find_map(|l| {
                            l.trim()
                                .strip_prefix("module ")
                                .map(|m| m.trim().trim_matches('"').to_string())
                        }) {
                            return (d.to_path_buf(), m);
                        }
                    }
                }
            }
            if d.as_os_str().is_empty() {
                break;
            }
            dir = d.parent();
        }
        (PathBuf::new(), String::new())
    }

    pub(crate) fn assemble_focused(
        &self, selections: &[Selection], extra_notes: &[String], evidence: &Evidence,
    ) -> Result<Assembled, String> {
        if evidence.task.is_empty() {
            return self.assemble(selections, extra_notes, true);
        }
        self.assemble_inner(selections, extra_notes, true, Some(evidence), &[])
    }

    pub(crate) fn assemble_for_edit(
        &self,
        selections: &[Selection],
        extra_notes: &[String],
        evidence: &Evidence,
        edit_links: &[forge::EditLink],
    ) -> Result<Assembled, String> {
        self.assemble_inner(selections, extra_notes, true, Some(evidence), edit_links)
    }

    pub(crate) fn assemble(
        &self, selections: &[Selection], extra_notes: &[String], auto_deps: bool,
    ) -> Result<Assembled, String> {
        self.assemble_inner(selections, extra_notes, auto_deps, None, &[])
    }

    /// Preserve selector ranges separately from inferred bodies and large-file previews.
    fn assemble_inner(
        &self, selections: &[Selection], extra_notes: &[String], auto_deps: bool,
        evidence: Option<&Evidence>, edit_links: &[forge::EditLink],
    ) -> Result<Assembled, String> {
        if selections.is_empty() {
            return Err("Polaris 未确定目标源码范围".into());
        }

        let mut file_order: Vec<String> = Vec::new();
        let mut by_file: HashMap<String, Vec<&Selection>> = HashMap::new();
        let mut notes: Vec<String> = self.notes.clone();
        notes.extend(extra_notes.iter().cloned());

        for sel in selections {
            match self.normalize_input_path(&sel.file) {
                Ok(rel) => {
                    if !by_file.contains_key(&rel) {
                        file_order.push(rel.clone());
                    }
                    by_file.entry(rel).or_default().push(sel);
                }
                Err(e) => {
                    notes.push(format!("已忽略无效路径选择（{e}）。"));
                }
            }
        }
        if file_order.is_empty() {
            return Err("Polaris 所有候选路径均无效或越出检索目录".into());
        }

        let loaded_vec: Vec<(String, Result<Arc<Vec<String>>, String>)> = std::thread::scope(|s| {
            let handles: Vec<_> = file_order
                .iter()
                .map(|f| s.spawn(|| (f.clone(), self.cached_lines(f))))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let mut file_lines: HashMap<String, Arc<Vec<String>>> = HashMap::new();
        let mut file_entries: HashMap<String, Arc<FileEntry>> = HashMap::new();
        for (rel, res) in loaded_vec {
            match res {
                Ok(lines) => {
                    if !lines.is_empty() {
                        file_lines.insert(rel, lines);
                    }
                }
                Err(e) => notes.push(format!("跳过不可读文件 {rel}：{e}")),
            }
        }
        if file_lines.is_empty() {
            return Err(format!(
                "Polaris 未能读取任何有效源码文件。{}",
                notes.join(" ")
            ));
        }

        let mut primary_ranges: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut symbol_seeds: Vec<(String, Symbol)> = Vec::new();

        let mut previews = HashMap::new();
        let mut coarse = HashMap::new();
        let prefix = |sel: &Selection| sel.start == Some(1)
            && sel.end.is_some_and(|e| (150..=MAX_FULL_SELECTION_LINES).contains(&e))
            && sel.lines.is_none() && sel.symbols.is_empty();
        // A single explicit range is always authoritative.
        let bulk = by_file.iter().filter(|(f, sels)| {
            file_lines.get(*f).is_some_and(|l| l.len() > MAX_FULL_SELECTION_LINES)
                && sels.iter().any(|s| prefix(s))
        }).take(2).count() == 2;

        for rel in &file_order {
            let Some(lines) = file_lines.get(rel) else { continue };
            let total = lines.len();
            let Some(sels) = by_file.get(rel) else { continue };
            let needs_scan = sels.iter().any(|s| {
                !s.symbols.is_empty() || s.lines.is_some() || (s.start.is_some() && !(bulk && is_code_file(rel) && prefix(s)))
            });
            if needs_scan && !file_entries.contains_key(rel) {
                file_entries.insert(rel.clone(), self.source(rel, lines).entry.clone());
            }
            for sel in sels {
                if bulk && is_code_file(rel) && prefix(sel) {
                    let end = sel.end.unwrap().min(total);
                    if total > MAX_FULL_SELECTION_LINES { coarse.insert(rel.clone(), end); }
                    previews.entry(rel.clone()).and_modify(|n: &mut usize| *n = (*n).max(end)).or_insert(end);
                    continue;
                }
                let mut added_any = false;
                if let Some(start) = sel.start {
                    let s = start.max(1).min(total);
                    let e = sel.end.unwrap_or(s).max(s).min(total);
                    primary_ranges.entry(rel.clone()).or_default().push((s, e));
                    added_any = true;
                }
                if let Some(spec) = &sel.lines {
                    for (s, e) in parse_line_ranges(spec) {
                        let s = s.max(1).min(total);
                        let e = e.max(s).min(total);
                        primary_ranges.entry(rel.clone()).or_default().push((s, e));
                        added_any = true;
                    }
                }
                if !sel.symbols.is_empty() {
                    let entry = &file_entries[rel];
                    for sym_query in &sel.symbols {
                        let q = sym_query.trim();
                        if q.is_empty() {
                            continue;
                        }
                        let matched_syms = find_matching_symbols(entry, q);
                        if !matched_syms.is_empty() {
                            for sym in matched_syms {
                                let has_children = entry.syms.iter().any(|c| {
                                    c.ln > sym.ln
                                        && c.end <= sym.end
                                        && matches!(c.kind.as_str(), "fn" | "method")
                                });
                                let span = sym.end.saturating_sub(sym.ln) + 1;
                                let start = expand_leading_comments(lines, sym.ln);
                                if matches!(sym.kind.as_str(), "class" | "impl" | "mod")
                                    && has_children
                                    && span > 200
                                {
                                    let first_method = entry
                                        .syms
                                        .iter()
                                        .filter(|c| {
                                            c.ln > sym.ln
                                                && c.end <= sym.end
                                                && matches!(c.kind.as_str(), "fn" | "method")
                                        })
                                        .map(|c| c.ln)
                                        .min()
                                        .unwrap_or(sym.ln + 40);
                                    let header_end = first_method
                                        .saturating_sub(1)
                                        .max(sym.ln)
                                        .min(start + 59)
                                        .min(total);
                                    primary_ranges
                                        .entry(rel.clone())
                                        .or_default()
                                        .push((start, header_end));
                                    notes.push(format!(
                                        "{rel}:{} ({span}L 容器) 仅展开头部与字段定义，避免整类膨胀。",
                                        sym.name
                                    ));
                                } else {
                                    primary_ranges
                                        .entry(rel.clone())
                                        .or_default()
                                        .push((start, sym.end.min(total)));
                                    symbol_seeds.push((rel.clone(), sym.clone()));
                                }
                                added_any = true;
                            }
                        } else {
                            let mut windows = 0usize;
                            for (i, line) in lines.iter().enumerate() {
                                if line.contains(q) {
                                    let ln = i + 1;
                                    primary_ranges.entry(rel.clone()).or_default().push((
                                        ln.saturating_sub(4).max(1),
                                        (ln + 8).min(total),
                                    ));
                                    added_any = true;
                                    windows += 1;
                                    if windows >= 3 {
                                        break;
                                    }
                                }
                            }
                            if windows == 0 {
                                notes.push(format!("未在 {rel} 中找到符号 `{q}`。"));
                            }
                        }
                    }
                }
                if sel.full || !added_any {
                    if total <= MAX_FULL_SELECTION_LINES {
                        primary_ranges
                            .entry(rel.clone())
                            .or_default()
                            .push((1, total));
                    } else {
                        previews.entry(rel.clone()).or_insert(OVERSIZED_FULL_PREVIEW_LINES);
                        if is_code_file(rel) { coarse.insert(rel.clone(), 0); }
                        notes.push(format!("{rel} 共 {total} 行，整文件选择仅按预算展示文件头和已定位片段。"));
                    }
                }
            }
        }

        let callers = forge::requested_callers(edit_links, &primary_ranges);
        let (focused, focus_swap) = evidence.map(|ev| self.focus_sources(ev, &file_order, &coarse)).unwrap_or_default();
        if !focused.is_empty() {
            notes.push("大文件已根据预搜索命中和静态调用线索补选正文，优先保留明确选择，文件头按剩余预算展示。".into());
            for (file, _, _) in &focused {
                if coarse.get(file) == Some(&0) {
                    let lines = &file_lines[file];
                    let src = self.source(file, lines);
                    let head = src.entry.syms.iter().find(|s| matches!(s.kind.as_str(), "fn" | "method"))
                        .map_or(40, |s| s.ln.saturating_sub(1).min(40));
                    if head == 0 { previews.remove(file); } else { previews.insert(file.clone(), head); }
                }
            }
        }
        let mut implementations = Vec::new();
        if auto_deps {
            add_range_seeds(&file_order, &primary_ranges, &file_entries, &mut symbol_seeds);
        }
        let mut dep_ranges: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        if auto_deps && !symbol_seeds.is_empty() {
            self.collect_compact_deps(
                &symbol_seeds,
                &mut file_lines,
                &mut file_entries,
                &mut dep_ranges,
                &mut implementations,
                evidence.map(|ev| ev.task.as_str()),
                None,
            );
        }

        let mut dep_files: Vec<String> = dep_ranges
            .keys()
            .filter(|f| !file_order.contains(f))
            .cloned()
            .collect();
        dep_files.sort();

        let mut included_by_file: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        let mut omitted: Vec<(String, usize, usize)> = Vec::new();
        let mut used_bytes = 0usize;

        let mut primary = Vec::new();
        let mut headers = Vec::new();
        let mut helpers = Vec::new();
        for rel in file_order.iter().chain(&dep_files) {
            if let Some(ranges) = primary_ranges.remove(rel) {
                for (s,e) in merge_ranges(ranges) {
                    let lines = &file_lines[rel];
                    if block_size(rel, lines, s, e) <= MAX_ASSEMBLED_BYTES {
                        primary.push((rel.clone(),s,e));
                    } else {
                        // One oversized explicit symbol must not either exceed the whole
                        // budget or disappear. Keep the definition and relevant sites.
                        let task = evidence.map_or("", |ev| ev.task.as_str());
                        let focus = compact::Focus::new(task);
                        for (a,b,_) in focus.windows(lines, s, e, MAX_AUTO_DEPS_BYTES, &[]) {
                            primary.push((rel.clone(),a,b));
                        }
                        omitted.push((rel.clone(),s,e));
                    }
                }
            }
            if let Some(end) = previews.get(rel) {
                headers.push((rel.clone(), 1, *end));
            }
            if let Some(ranges) = dep_ranges.remove(rel) {
                helpers.extend(ranges.into_iter().map(|(s,e)| (rel.clone(),s,e)));
            }
        }
        helpers.sort_by_key(|(_,s,e)| e-s);
        // A generic coarse body must never pay for a named representative if
        // that same file was also requested explicitly or inferred as a
        // dependency. The old pack and its accepted direct evidence are the
        // authority; the optional swap comes strictly after its allocation.
        let focus_swap = focus_swap.filter(|swap| swap.preserves_headers(&headers)
            && !primary.iter().chain(&implementations).chain(&helpers)
                .any(|(file,_,_)| file == &swap.victim.0));
        let mut victim_admitted_as_focus = false;
        let mut dep_bytes_used = 0;
        for (stage, (blocks, dependency)) in [(primary,false), (implementations,false), (focused,false), (helpers,true), (headers,false)].into_iter().enumerate() {
            for (rel,s,e) in blocks {
                let Some(lines) = file_lines.get(&rel) else { continue };
                let included = included_by_file.entry(rel.clone()).or_default();
                if included.iter().any(|&(a,b)| a <= s && b >= e) { continue; }
                let bytes = block_size(&rel, lines, s, e);
                if dependency && dep_bytes_used + bytes > MAX_AUTO_DEPS_BYTES { continue; }
                if used_bytes + bytes > MAX_ASSEMBLED_BYTES {
                    if !dependency { omitted.push((rel,s,e)); }
                    continue;
                }
                if dependency { dep_bytes_used += bytes; }
                used_bytes += bytes;
                if stage == 2 && focus_swap.as_ref().is_some_and(|swap|
                    swap.victim.0 == rel && swap.victim.1 == s && swap.victim.2 == e)
                {
                    victim_admitted_as_focus = true;
                }
                included.push((s,e));
            }
        }
        if let Some(swap) = focus_swap {
            swap.apply(&mut included_by_file, &mut omitted, &mut used_bytes, &file_lines,
                victim_admitted_as_focus);
        }
        included_by_file.retain(|_, ranges| !ranges.is_empty());

        let mut final_files: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
        for rel in file_order.iter().chain(dep_files.iter()) {
            if let Some(ranges) = included_by_file.remove(rel) {
                let merged = if let Some(lines) = file_lines.get(rel) {
                    merge_ranges_bridging_blanks(ranges, lines)
                } else {
                    merge_ranges(ranges)
                };
                final_files.push((rel.clone(), merged));
            }
        }

        if final_files.is_empty() {
            return Err("Polaris 选定范围为空".into());
        }

        let mut text = format!(
            "检索根目录：{}\n## 相关源码（原文核验，覆盖未验证）\n返回已定位的文件原文、符号定义及紧凑一跳依赖；重叠行段已合并。仅保证所列行段原文，不保证全仓无遗漏，未运行测试。\n",
            self.root.display()
        );
        text.push_str(&format!("\n文件清单（{} 个文件）：\n", final_files.len()));
        for (rel, ranges) in &final_files {
            let spec = ranges
                .iter()
                .map(|(s, e)| format!("{s}-{e}"))
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!("- {rel}: {spec}\n"));
        }
        if !omitted.is_empty() {
            text.push_str("\n超出输出预算未展开（可直接按行段 read）：\n");
            for (rel, s, e) in &omitted {
                text.push_str(&format!("- {rel}:{s}-{e} ({}行)\n", e - s + 1));
            }
        }
        if !notes.is_empty() {
            notes.dedup();
            text.push('\n');
            for n in &notes {
                text.push_str(n);
                text.push('\n');
            }
        }

        let mut block_count = 0usize;
        for (rel, ranges) in &final_files {
            let Some(lines) = file_lines.get(rel) else { continue };
            let abs = self.root.join(rel);
            for &(s, e) in ranges {
                let body = lines[s - 1..e].join("\n");
                text.push_str(&format!("\n## {}:{s}-{e}\n{body}\n", abs.display()));
                block_count += 1;
            }
        }

        let mut result = Assembled { text, file_count: final_files.len(), block_count };
        if !callers.is_empty() {
            self.append_edit_context(&mut result, &final_files, &callers);
        }
        Ok(result)
    }

    /// Compact assembly for 10 KiB MCP delivery: filters test/fixture files unless requested,
    /// prioritizes core source files over docs/scripts, disables 1-hop auto-deps, and emits
    /// 1-based source line numbers within `opts.max_total_bytes`.
    pub(crate) fn assemble_compact(
        &self,
        selections: &[Selection],
        extra_notes: &[String],
        opts: CompactAssembleOptions<'_>,
    ) -> Result<Assembled, String> {
        if selections.is_empty() {
            return Err("Polaris 未确定目标源码范围".into());
        }

        let mut file_order: Vec<String> = Vec::new();
        let mut by_file: HashMap<String, Vec<&Selection>> = HashMap::new();
        let mut notes: Vec<String> = self.notes.clone();
        notes.extend(extra_notes.iter().cloned());

        for sel in selections {
            match self.normalize_input_path(&sel.file) {
                Ok(rel) => {
                    if !by_file.contains_key(&rel) {
                        file_order.push(rel.clone());
                    }
                    by_file.entry(rel).or_default().push(sel);
                }
                Err(e) => {
                    notes.push(format!("已忽略无效路径选择（{e}）。"));
                }
            }
        }
        if file_order.is_empty() {
            return Err("Polaris 所有候选路径均无效或越出检索目录".into());
        }

        if !opts.want_tests {
            let filtered: Vec<String> = file_order
                .iter()
                .filter(|rel| {
                    !is_test_or_fixture_path(rel) || self.explicit.iter().any(|e| e == *rel)
                })
                .cloned()
                .collect();
            if !filtered.is_empty() {
                file_order = filtered;
            }
        }
        file_order.sort_by_key(|rel| compact_file_priority(rel, &self.explicit));

        let loaded_vec: Vec<(String, Result<Arc<Vec<String>>, String>)> = std::thread::scope(|s| {
            let handles: Vec<_> = file_order
                .iter()
                .map(|f| s.spawn(|| (f.clone(), self.cached_lines(f))))
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let mut file_lines: HashMap<String, Arc<Vec<String>>> = HashMap::new();
        let mut file_entries: HashMap<String, Arc<FileEntry>> = HashMap::new();
        for (rel, res) in loaded_vec {
            match res {
                Ok(lines) => {
                    if !lines.is_empty() {
                        file_lines.insert(rel, lines);
                    }
                }
                Err(e) => notes.push(format!("跳过不可读文件 {rel}：{e}")),
            }
        }
        if file_lines.is_empty() {
            return Err(format!(
                "Polaris 未能读取任何有效源码文件。{}",
                notes.join(" ")
            ));
        }

        let mut primary_ranges: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut explicit_ranges: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for rel in &file_order {
            let Some(lines) = file_lines.get(rel) else { continue };
            let total = lines.len();
            let Some(sels) = by_file.get(rel) else { continue };
            let needs_scan = sels.iter().any(|s| !s.symbols.is_empty() || s.lines.is_some() || s.start.is_some());
            if needs_scan && !file_entries.contains_key(rel) {
                file_entries.insert(rel.clone(), self.source(rel, lines).entry.clone());
            }
            let preferred = explicit_ranges.entry(rel.clone()).or_default();
            for sel in sels {
                let mut added_any = false;
                if let Some(start) = sel.start {
                    let s = start.max(1).min(total);
                    let e = sel.end.unwrap_or(s).max(s).min(total);
                    preferred.push((s, e));
                    primary_ranges.entry(rel.clone()).or_default().push((s, e));
                    added_any = true;
                }
                if let Some(spec) = &sel.lines {
                    for (s, e) in parse_line_ranges(spec) {
                        let s = s.max(1).min(total);
                        let e = e.max(s).min(total);
                        preferred.push((s, e));
                        primary_ranges.entry(rel.clone()).or_default().push((s, e));
                        added_any = true;
                    }
                }
                if !sel.symbols.is_empty() {
                    let entry = &file_entries[rel];
                    for sym_query in &sel.symbols {
                        let q = sym_query.trim();
                        if q.is_empty() {
                            continue;
                        }
                        let matched_syms = find_matching_symbols(entry, q);
                        if !matched_syms.is_empty() {
                            for sym in matched_syms {
                                let has_children = entry.syms.iter().any(|c| {
                                    c.ln > sym.ln
                                        && c.end <= sym.end
                                        && matches!(c.kind.as_str(), "fn" | "method")
                                });
                                let span = sym.end.saturating_sub(sym.ln) + 1;
                                let start = expand_leading_comments(lines, sym.ln);
                                if matches!(sym.kind.as_str(), "class" | "impl" | "mod")
                                    && has_children
                                    && span > 200
                                {
                                    let first_method = entry
                                        .syms
                                        .iter()
                                        .filter(|c| {
                                            c.ln > sym.ln
                                                && c.end <= sym.end
                                                && matches!(c.kind.as_str(), "fn" | "method")
                                        })
                                        .map(|c| c.ln)
                                        .min()
                                        .unwrap_or(sym.ln + 40);
                                    let header_end = first_method
                                        .saturating_sub(1)
                                        .max(sym.ln)
                                        .min(start + 59)
                                        .min(total);
                                    primary_ranges
                                        .entry(rel.clone())
                                        .or_default()
                                        .push((start, header_end));
                                } else {
                                    primary_ranges
                                        .entry(rel.clone())
                                        .or_default()
                                        .push((start, sym.end.min(total)));
                                }
                                added_any = true;
                            }
                        } else {
                            let mut windows = 0usize;
                            for (i, line) in lines.iter().enumerate() {
                                if line.contains(q) {
                                    let ln = i + 1;
                                    primary_ranges.entry(rel.clone()).or_default().push((
                                        ln.saturating_sub(4).max(1),
                                        (ln + 8).min(total),
                                    ));
                                    added_any = true;
                                    windows += 1;
                                    if windows >= 3 {
                                        break;
                                    }
                                }
                            }
                            if windows == 0 {
                                notes.push(format!("未在 {rel} 中找到符号 `{q}`。"));
                            }
                        }
                    }
                }
                if sel.full || !added_any {
                    primary_ranges
                        .entry(rel.clone())
                        .or_default()
                        .push((1, total));
                }
            }
        }

        let mut seeds = Vec::new();
        add_range_seeds(&file_order, &primary_ranges, &file_entries, &mut seeds);
        let mut deps = HashMap::new();
        let mut completion_ranges = HashMap::new();
        if !seeds.is_empty() {
            self.collect_compact_deps(&seeds, &mut file_lines, &mut file_entries, &mut deps, &mut Vec::new(), Some(opts.task),
                Some(&mut completion_ranges));
        }
        let mut final_files: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
        for rel in &file_order {
            let Some(lines) = file_lines.get(rel) else { continue };
            let Some(ranges) = primary_ranges.remove(rel) else { continue };
            let merged = merge_ranges_bridging_blanks(ranges, lines);
            if !merged.is_empty() {
                final_files.push((rel.clone(), merged));
            }
        }
        if final_files.is_empty() {
            return Err("Polaris 选定范围为空".into());
        }

        // Disjoint helpers keep their original lower priority. A partially selected
        // proved dependency is not covered; if admitted by the existing helper cap,
        // complete its range in place rather than discard it or duplicate source.
        let primary_count = final_files.len();
        let mut helpers = Vec::new();
        for (file, ranges) in deps {
            if !opts.want_tests && is_test_or_fixture_path(&file) { continue; }
            let primary = final_files.iter().find(|(f, _)| *f == file).map(|(_, rs)| rs.as_slice()).unwrap_or(&[]);
            let proved = completion_ranges.remove(&file).unwrap_or_default();
            for (s, e) in compact_dependency_candidates(ranges, proved, primary) {
                helpers.push((file.clone(), s, e));
            }
        }
        helpers.sort_by(|a, b| (a.2 - a.1, &a.0, a.1).cmp(&(b.2 - b.1, &b.0, b.1)));
        for (file, s, e) in helpers.into_iter().take(4) {
            if let Some((_, ranges)) = final_files.iter_mut().find(|(f,_)| *f == file) {
                merge_compact_dependency(ranges, s, e);
            } else {
                final_files.push((file, vec![(s,e)]));
            }
        }
        const LIST_OMIT_RESERVE: usize = 48;
        const OMITTED_FOOTER: &str = "\n（仅内联部分核心片段；如需未展开代码，请按上方源码地图直接并行 read_file 原文件对应行段。）";

        let mut text = format!(
            "检索根目录：{}\n## 源码地图（原文已核验，未展开片段可按原路径与行段并行 read_file）\n",
            self.root.display()
        );
        if text.len() > opts.max_total_bytes {
            let mut end = opts.max_total_bytes;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            return Ok(Assembled {
                text,
                file_count: final_files.len(),
                block_count: 0,
            });
        }

        for (idx, (rel, ranges)) in final_files.iter().enumerate() {
            let spec = ranges
                .iter()
                .map(|(s, e)| format!("{s}-{e}"))
                .collect::<Vec<_>>()
                .join(", ");
            let line = format!("- {rel}: {spec}\n");
            if text.len() + line.len() + LIST_OMIT_RESERVE <= opts.max_total_bytes {
                text.push_str(&line);
            } else {
                let omit = format!("...（其余 {} 个文件已省略）\n", final_files.len() - idx);
                if text.len() + omit.len() <= opts.max_total_bytes {
                    text.push_str(&omit);
                }
                break;
            }
        }

        if !notes.is_empty() {
            notes.dedup();
            if text.len() + 1 <= opts.max_total_bytes {
                text.push('\n');
            }
            for n in &notes {
                if text.len() + n.len() + 1 <= opts.max_total_bytes {
                    text.push_str(n);
                    text.push('\n');
                }
            }
        }

        let inline_budget = opts.max_total_bytes.saturating_sub(OMITTED_FOOTER.len());
        let mut block_count = 0usize;
        let mut any_omitted = false;

        let focus = compact::Focus::new(opts.task);
        let mut blocks = final_files.iter().enumerate().flat_map(|(idx, (rel, ranges))| {
            ranges.iter().enumerate().map(move |(i, &(s,e))| (i + usize::from(idx >= primary_count), rel, s, e))
        }).collect::<Vec<_>>();
        // Show the first range of each selected file before consuming space on additional ranges.
        blocks.sort_by_key(|&(i, _, _, _)| i);
        let block_size = |rel: &String, s, e| compact::formatted_size(&file_lines[rel], s, e)
            + format!("\n## {rel}:{s}-{e}\n").len();
        let mut demand = blocks.iter().map(|&(_, rel, s, e)| block_size(rel, s, e)).sum::<usize>();
        let mut remaining = blocks.len();
        for (_, rel, s, e) in blocks {
            let lines = &file_lines[rel];
            let available = inline_budget.saturating_sub(text.len());
            let size = block_size(rel, s, e);
            let budget = if demand <= available { size } else { available / remaining.min(3) };
            demand -= size;
            remaining -= 1;
            let header_size = format!("\n## {rel}:{s}-{e}\n").len();
            let preferred = explicit_ranges.get(rel).map_or(&[][..], Vec::as_slice);
            let windows = focus.windows(lines, s, e, budget.saturating_sub(header_size), preferred);
            let mut left = windows.len();
            let mut spare = budget;
            let mut shown = 0;
            for window in windows {
                let before = text.len();
                let n = compact::write_window(&mut text, rel, lines, window, spare / left);
                if n > 0 { block_count += 1; }
                shown += n;
                spare -= text.len() - before;
                left -= 1;
            }
            any_omitted |= shown < e - s + 1;
        }

        if any_omitted && text.len() + OMITTED_FOOTER.len() <= opts.max_total_bytes {
            text.push_str(OMITTED_FOOTER);
        }

        Ok(Assembled {
            text,
            file_count: final_files.len(),
            block_count,
        })
    }


    // Narrow root-module import path. Do not interpret go.work, replacements,
    // vendored modules or a nearer/malformed/unreadable module declaration.
    fn local_go_module(&self) -> Option<String> {
        if self.scoped.is_some(){return None;}
        if !self.allowed.contains("go.mod") || self.files.len() >= MAX_PROJECT_FILES { return None; }
        match fs::symlink_metadata(self.root.join("go.work")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            _ => return None,
        }
        let path = self.root.join("go.mod");
        if !fs::symlink_metadata(&path).ok()?.is_file() || dunce::canonicalize(&path).ok()? != path { return None; }
        let lines = self.cached_lines("go.mod").ok()?;
        let mut module = None;
        for row in lines.iter() {
            let line = row.split_once("//").map_or(row.as_str(), |(head, _)| head).trim();
            if line.split(|c: char| c.is_whitespace() || c == '(').next() == Some("replace") { return None; }
            if let Some(rest) = line.strip_prefix("module").filter(|r| r.starts_with(char::is_whitespace)) {
                let raw = rest.trim();
                let name = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(raw);
                if module.is_some() || !safe_local_go_path(name) { return None; }
                module = Some(name.to_string());
            }
        }
        module
    }

    fn local_go_same_root(&self, dir: &Path) -> bool {
        if self.scoped.is_some(){return false;}
        let relative = normalize_rel(&dir.to_string_lossy());
        if !relative.is_empty() && !safe_local_go_path(&relative) { return false; }
        let path = self.root.join(dir);
        let Ok(real) = dunce::canonicalize(&path) else { return false; };
        if real != path || !real.starts_with(&self.root) || !real.is_dir() { return false; }
        for parent in dir.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
            for marker in ["go.mod", "go.work"] {
                match fs::symlink_metadata(self.root.join(parent).join(marker)) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                    _ => return false, // even an unreadable or malformed nested module/workspace
                }
            }
        }
        true
    }

    fn local_go_admitted_package(&self, dir: &Path) -> Option<LocalGoPackage> {
        if self.scoped.is_some(){return None;}
        if self.files.len() >= MAX_PROJECT_FILES { return None; }
        let prefix = if dir.as_os_str().is_empty() { String::new() }
            else { format!("{}/", normalize_rel(&dir.to_string_lossy())) };
        let first = self.files.partition_point(|f| f.as_str() < prefix.as_str());
        let mut files = self.files[first..].iter().take_while(|f| f.starts_with(&prefix))
            .chain(self.explicit.iter().filter(|f| f.starts_with(&prefix)))
            .filter(|f| Path::new(f.as_str()).parent() == Some(dir) && local_go_source(f.as_str()))
            .cloned().collect::<Vec<_>>();
        files.sort(); files.dedup();
        if files.is_empty() || files.len() > 16 { return None; }
        // First reject an incomplete/oversized directory using only its
        // admitted names and at most 32 real directory entries. Do not read
        // any of its new source bodies before the package is proved small.
        let path = self.root.join(dir);
        if !self.local_go_same_root(dir) { return None; }
        let directory_modified = fs::metadata(&path).ok()?.modified().ok()?;
        let mut sizes = vec![0u64; files.len()];
        let mut found = 0usize;
        for (i, entry) in fs::read_dir(&path).ok()?.enumerate() {
            if i >= 32 { return None; }
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_str()?;
            if !local_go_source(name) { continue; }
            let file = normalize_rel(&dir.join(name).to_string_lossy());
            let index = files.binary_search(&file).ok()?;
            if !self.allowed.contains(&file) || !entry.file_type().ok()?.is_file() { return None; }
            let size = entry.metadata().ok()?.len();
            if size > MAX_FILE_BYTES { return None; }
            sizes[index] = size;
            found += 1;
        }
        if found != files.len() || fs::metadata(&path).ok()?.modified().ok()? != directory_modified { return None; }
        Some(LocalGoPackage { files, sizes, directory_modified })
    }

    // Check the same directory identity/snapshot again after reads. Do not
    // enumerate another 32 names; a changed directory loses the new binding.
    fn local_go_package_unchanged(&self, dir: &Path, stamp: std::time::SystemTime) -> bool {
        if self.scoped.is_some(){return false;}
        self.local_go_same_root(dir) &&
            fs::metadata(self.root.join(dir)).ok().and_then(|m| m.modified().ok()) == Some(stamp)
    }


    fn collect_compact_deps(
        &self,
        seeds: &[(String, Symbol)],
        file_lines: &mut HashMap<String, Arc<Vec<String>>>,
        file_entries: &mut HashMap<String, Arc<FileEntry>>,
        dep_ranges: &mut HashMap<String, Vec<(usize, usize)>>,
        implementations: &mut Vec<(String, usize, usize)>,
        task: Option<&str>,
        mut completion_ranges: Option<&mut HashMap<String, Vec<(usize, usize)>>>,
    ) {
        let go_target = task.filter(|_| self.scoped.is_none()&&seeds.iter().any(|(rel, _)| rel.ends_with(".go"))).and_then(go::BuildTarget::from_task);
        static IDENT_RE: OnceLock<Regex> = OnceLock::new();
        let ident_re = IDENT_RE.get_or_init(|| Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]*\b").unwrap());

        // Pre-extract referenced identifiers from seed bodies so we only scan extra files that matter.
        let mut seed_codes: Vec<(String, Symbol, String)> = Vec::with_capacity(seeds.len());
        let mut wanted_idents: HashSet<String> = HashSet::new();
        for (rel, sym) in seeds {
            let Some(lines) = file_lines.get(rel) else { continue };
            if sym.ln == 0 || sym.end > lines.len() || sym.end < sym.ln {
                continue;
            }
            let src = self.source(rel, lines);
            let Some(body) = src.code.get(sym.ln - 1..sym.end) else { continue };
            let code = body.join("\n");
            for m in ident_re.find_iter(&code) {
                let name = m.as_str();
                if name != sym.name && name.len() >= 3 && !stop_word(&name.to_ascii_lowercase()) {
                    wanted_idents.insert(name.to_string());
                }
            }
            seed_codes.push((rel.clone(), sym.clone(), code));
        }
        if wanted_idents.is_empty() {
            return;
        }

        // Only load directly referenced imports and same-package Go candidates (16 total).
        let mut dep_candidate_files: Vec<String> = Vec::new();
        let mut seen_cand: HashSet<String> = file_entries.keys().cloned().collect();
        for (rel, _, _) in &seed_codes {
            if let Some(entry) = file_entries.get(rel) {
                for imp in &entry.imports {
                    if !wanted_idents.contains(&imp.name) { continue; }
                    if let Some(target) = calls::import_file(&imp.from, rel, &self.allowed) {
                        if seen_cand.insert(target.clone()) {
                            dep_candidate_files.push(target);
                        }
                    }
                }
            }
            if rel.ends_with(".go") {
                let stem_prefix = Path::new(rel)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.split('_').next())
                    .unwrap_or("");
                if let Some(parent) = Path::new(rel).parent() {
                    let prefix = if parent.as_os_str().is_empty() {
                        String::new()
                    } else {
                        format!("{}/", parent.to_string_lossy().replace('\\', "/"))
                    };
                    for f in self.files.iter() {
                        if f.ends_with(".go")
                            && !f.ends_with("_test.go")
                            && f.starts_with(&prefix)
                            && !f[prefix.len()..].contains('/')
                            && (stem_prefix.is_empty() || f[prefix.len()..].starts_with(stem_prefix))
                            && seen_cand.insert(f.clone())
                        {
                            dep_candidate_files.push(f.clone());
                        }
                    }
                }
            }
        }
        dep_candidate_files.truncate(16);

        // Keep the preexisting generic/same-stem candidate order and its
        // total 16-source budget. A new package is all-or-nothing in the
        // remaining slots; its bodies must never enter the old resolver.
        let mut local_only = HashSet::<String>::new();
        let mut local_import_plans = Vec::<LocalGoImportPlan>::new();
        let mut module = None;
        let mut module_checked = false;
        let mut local_scopes = HashMap::<PathBuf, bool>::new();
        let mut package_files = HashMap::<PathBuf, Option<LocalGoPackage>>::new();
        let mut local_read_bytes = 0u64;
        for (seed, (rel, sym, code)) in seed_codes.iter().enumerate() {
            if !rel.ends_with(".go") { continue; }
            let (Some(entry), Some(lines), Some(caller)) =
                (file_entries.get(rel), file_lines.get(rel), Path::new(rel).parent()) else { continue; };
            let imports = entry.imports.iter()
                .filter(|imp| entry.imports.iter().filter(|i| i.name == imp.name).count() == 1)
                .filter_map(|imp| local_go_direct_calls(&imp.name, code, ident_re).map(|names| (imp, names)))
                .collect::<Vec<_>>();
            if imports.is_empty() || go::ordinary_package(rel, lines, entry).is_none() { continue; }
            // A range seed may have clipped away a parameter or local
            // declaration. Verify binding in the unique real containing
            // function/method; discover dependency names only in the selected
            // range, never in a different branch or outside the selection.
            let mut containing = entry.syms.iter().filter(|original|
                matches!(original.kind.as_str(), "fn" | "method") && original.name == sym.name
                && original.sig == sym.sig && original.ln <= sym.ln && original.end >= sym.end);
            let Some(original) = containing.next() else { continue; };
            if containing.next().is_some() || original.ln == 0 { continue; }
            let full = if original.ln == sym.ln && original.end == sym.end {
                std::borrow::Cow::Borrowed(code.as_str())
            } else {
                let source = self.source(rel, lines);
                let Some(body) = source.code.get(original.ln - 1..original.end) else { continue; };
                std::borrow::Cow::Owned(body.join("\n"))
            };
            for (imp, names) in imports {
                if local_go_direct_calls(&imp.name, full.as_ref(), ident_re).is_none() { continue; }
                if !module_checked { module = self.local_go_module(); module_checked = true; }
                let Some(module) = module.as_deref() else { continue; };
                let Some(dir) = go::package_dir(module, &imp.from) else { continue; };
                if !dir.is_empty() && !safe_local_go_path(dir) { continue; }
                let directory = PathBuf::from(dir);
                if directory.as_path() == caller || !*local_scopes.entry(caller.to_path_buf()).or_insert_with(|| self.local_go_same_root(caller))
                    || !*local_scopes.entry(directory.clone()).or_insert_with(|| self.local_go_same_root(&directory)) { continue; }
                let Some(package) = package_files.entry(directory.clone()).or_insert_with(|| self.local_go_admitted_package(&directory)).as_ref() else { continue; };
                let missing = package.files.iter().zip(&package.sizes)
                    .filter(|(f, _)| !file_entries.contains_key(*f) && !dep_candidate_files.contains(*f))
                    .map(|(f, size)| (f.clone(), *size)).collect::<Vec<_>>();
                let bytes = missing.iter().map(|(_, size)| *size).sum::<u64>();
                if missing.len() > 16 - dep_candidate_files.len() ||
                    bytes > MAX_LOCAL_GO_IMPORT_READ_BYTES - local_read_bytes { continue; }
                local_read_bytes += bytes;
                for (file, _) in missing {
                    local_only.insert(file.clone()); dep_candidate_files.push(file);
                }
                // If the local name equals the path's basename, require the
                // real package declaration to match it. Distinct aliases
                // are explicit; never infer a mismatching default name.
                let default_name = imp.from.rsplit('/').next() == Some(imp.name.as_str());
                local_import_plans.push(LocalGoImportPlan {seed, qualifier:imp.name.clone(), names,
                    directory, files:package.files.clone(), directory_modified:package.directory_modified.clone(), default_name});
            }
        }


        if !dep_candidate_files.is_empty() {
            let scanned: Vec<(String, Arc<Vec<String>>, Arc<FileEntry>)> = std::thread::scope(|s| {
                let handles: Vec<_> = dep_candidate_files
                    .iter()
                    .map(|f| {
                        s.spawn(|| {
                            let lines = self.cached_lines(f).ok()?;
                            let entry = self.source(f, &lines).entry.clone();
                            Some((f.clone(), lines, entry))
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|h| h.join().ok().flatten())
                    .collect()
            });
            for (f, lines, entry) in scanned {
                file_lines.entry(f.clone()).or_insert(lines);
                file_entries.insert(f, entry);
            }
        }


        // The plan already proved the bounded current directory names,
        // now verify its snapshot and all loaded package declarations. Keep
        // added definitions scoped to the originating selected call.
        let mut local_defs = HashMap::<(usize, String, String), Definition>::new();
        let mut complete_packages = HashMap::<PathBuf, Option<String>>::new();
        let mut verified_callers = HashMap::<PathBuf, bool>::new();
        for plan in &local_import_plans {
            let (caller, _, _) = &seed_codes[plan.seed];
            if !Path::new(caller).parent().is_some_and(|p| *verified_callers.entry(p.to_path_buf()).or_insert_with(|| self.local_go_same_root(p))) { continue; }
            let package = complete_packages.entry(plan.directory.clone()).or_insert_with(|| {
                if !self.local_go_package_unchanged(&plan.directory, plan.directory_modified.clone()) { return None; }
                let mut package = None;
                for file in &plan.files {
                    let entry = file_entries.get(file)?;
                    let lines = file_lines.get(file)?;
                    let name = go::ordinary_package(file, lines, entry)?;
                    if name == "main" || package.as_ref().is_some_and(|p: &String| p.as_str() != name) { return None; }
                    if package.is_none() { package = Some(name.to_string()); }
                }
                package
            });
            let Some(package) = package.as_deref() else { continue; };
            if plan.default_name && package != plan.qualifier.as_str() { continue; }
            for name in &plan.names {
                let mut definition = None;
                let mut ambiguous = false;
                for file in &plan.files {
                    for sym in &file_entries[file].syms {
                        if sym.name != *name || sym.depth != 0 || sym.kind == "method" { continue; }
                        if definition.is_some() || sym.kind != "fn" || !sym.exp {
                            ambiguous = true; break;
                        }
                        definition = Some(Definition {file:file.clone(), symbol:sym.clone()});
                    }
                    if ambiguous { break; }
                }
                if !ambiguous {
                    if let Some(def) = definition {
                        local_defs.insert((plan.seed, plan.qualifier.clone(), name.clone()), def);
                    }
                }
            }
        }

        let mut index = IndexView::default();
        for (f, entry) in file_entries.iter() {
            if local_only.contains(f) { continue; }
            index.files.insert(f.clone(), entry.clone());
            for sym in &entry.syms {
                if sym.kind != "prop" {
                    index.defs.entry(sym.name.clone()).or_default().push(Definition {
                        file: f.clone(),
                        symbol: sym.clone(),
                    });
                }
            }
            let mut imp_map = HashMap::new();
            for imp in &entry.imports {
                if let Some(target) = calls::import_file(&imp.from, f, &self.allowed) {
                    imp_map.insert(imp.name.clone(), target);
                }
            }
            if !imp_map.is_empty() {
                index.imports.insert(f.clone(), imp_map);
            }
        }

        // The pre-existing same-stem loader deliberately has a 16-source
        // budget. A known platform cannot prove uniqueness when other
        // package files were omitted. Only inspect the existing admitted
        // names/loaded sources; never expand the file/body-read budget.
        let mut go_complete: HashMap<PathBuf, bool> = HashMap::new();
        if go_target.is_some() {
            for (rel, _, _) in &seed_codes {
                if rel.ends_with(".go") {
                    if let Some(dir) = Path::new(rel).parent() {
                        go_complete.insert(dir.to_path_buf(), self.files.len() < MAX_PROJECT_FILES);
                    }
                }
            }
            for f in &self.allowed {
                if f.ends_with(".go") && !f.ends_with("_test.go") {
                    if let Some(complete) = Path::new(f).parent().and_then(|dir| go_complete.get_mut(dir)) {
                        *complete &= !local_only.contains(f) && file_entries.contains_key(f) && file_lines.contains_key(f);
                    }
                }
            }
        }
        // A cached/ignore-filtered admitted file list is not itself a
        // proof of the package's real current names. Only before a *new*
        // same-package ambiguous choice, check one confined directory's
        // name metadata, at most 32 entries, once per package. Never read
        // an unadmitted source, follow a directory outside root, or expand
        // the existing 16-source body budget. Uncertainty keeps ambiguity.
        let mut go_dir_complete: HashMap<PathBuf, bool> = HashMap::new();
        let mut go_mod_cache: HashMap<String, String> = HashMap::new();
        for (seed, (rel, sym, code)) in seed_codes.iter().enumerate() {
            let go_module = if rel.ends_with(".go") {
                let dir = Path::new(rel)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                go_mod_cache
                    .entry(dir)
                    .or_insert_with(|| self.find_go_module_for(rel).1)
                    .clone()
            } else {
                String::new()
            };

            // Only compact interval enlargement needs a new negative
            // binding proof. The existing focused/disjoint dependency
            // lookup, explicit selection, and bounded source budget stay
            // unchanged. A narrow selection must not hide a declaration
            // earlier in its real containing function.
            let shadows = (|| {
                if completion_ranges.is_none() ||
                    !(rel.ends_with(".ts") || rel.ends_with(".js") || rel.ends_with(".rs")) {
                    return None;
                }
                let entry = file_entries.get(rel)?;
                // The source range and identity are already admitted; never
                // read a new file or infer a missing containing declaration.
                let mut containing = entry.syms.iter().filter(|original|
                    matches!(original.kind.as_str(), "fn" | "method") &&
                    original.name == sym.name && original.sig == sym.sig &&
                    original.ln <= sym.ln && original.end >= sym.end);
                let original = containing.next()?;
                if containing.next().is_some() || original.ln == 0 {return None;}
                let imports=index.imports.get(rel)?;
                if !imports.keys().any(|name|wanted_idents.contains(name)) {return None;}
                let lines=file_lines.get(rel)?;
                let raw=lines.get(original.ln-1..original.end)?;
                // Avoid a new pass over very large source bodies just to
                // refine a best-effort helper interval.
                if raw.iter().map(|l|l.len()+1).sum::<usize>()>64*1024 {return None;}
                let raw=raw.join("\n");
                let source=self.source(rel,lines);
                let full=source.code.get(original.ln-1..original.end)?;
                let prefix=full.get(..sym.ln-original.ln)?.iter().map(|l|l.len()+1).sum::<usize>();
                let full=full.join("\n");
                let mut bindings=shadow::analyze(&raw,&full,&original.name,rel.ends_with(".rs"));
                bindings.retain(|b|imports.contains_key(b.name()));
                Some((prefix,bindings))
            })();
            // The call-hint graph already resolves literal same-owner
            // receivers. For native proof assembly, accept only a bounded
            // ordinary TS class method with complete source scope.
            let this_targets = if rel.ends_with(".ts") && sym.kind == "method" && code.contains("this") {
                file_lines.get(rel).map(|lines| {
                    let source = self.source(rel, lines);
                    same_class_this_targets(rel, sym, code, lines, &source)
                }).unwrap_or_default()
            } else { HashMap::new() };
            let mut added_for_seed = 0usize;
            let mut seen_tokens = HashSet::new();
            for m in ident_re.find_iter(code) {
                let name = m.as_str();
                let call = code[m.end()..].trim_start().starts_with('(');
                let before = &code[..m.start()];
                let qualified = before.trim_end().ends_with('.') || before.trim_end().ends_with("::");
                let this_target = this_targets.get(&m.start());
                // Unproved qualified members still cannot consume a later
                // genuine unqualified import observation (#150). An exact
                // same-class call uses its own observation identity.
                if completion_ranges.is_some() && qualified && this_target.is_none() &&
                    (rel.ends_with(".ts") || rel.ends_with(".js") || rel.ends_with(".rs")) {
                    continue;
                }
                let definite_shadow = this_target.is_none() && shadows.as_ref().is_some_and(|(prefix,bindings)|
                    index.imports.get(rel).is_some_and(|imports|imports.contains_key(name)) &&
                    index.files.get(rel).is_some_and(|entry|entry.imports.iter().filter(|i|i.name==name).count()==1) &&
                    bindings.iter().any(|b|b.shadows(name,prefix+m.start())));
                if name == sym.name
                    || name.len() < 3
                    || stop_word(&name.to_ascii_lowercase())
                    // Keep distinct negative and later positive observations.
                    // Neither the declaration token nor an early nested
                    // reference can consume a later genuine import proof.
                    || !seen_tokens.insert((name, call, definite_shadow, this_target.is_some()))
                {
                    continue;
                }
                let mut completion_allowed = true;
                let resolved = if let Some(def) = this_target {
                    Some(def)
                } else if rel.ends_with(".go") {
                    let trimmed = before.trim_end();
                    let qualifier = trimmed.strip_suffix('.').and_then(|s| {
                        s.trim_end()
                            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .next()
                    });
                    if trimmed.ends_with('.') && qualifier.is_none() {
                        None
                    } else {
                        let existing = if let Some(target) = &go_target {
                            let own = Path::new(rel).parent();
                            let complete = own.and_then(|dir| go_complete.get(dir)).copied().unwrap_or(false);
                            let complete = if complete && qualifier.map_or(true, |q|
                                go::receiver(&sym.sig).is_some_and(|r| r.0 == q)) {
                                let dir = own.unwrap();
                                let ambiguous = index.defs.get(name).is_some_and(|defs| defs.iter()
                                    .filter(|d| d.file.ends_with(".go") && Path::new(&d.file).parent() == Some(dir))
                                    .take(2).count() == 2);
                                if ambiguous {
                                    *go_dir_complete.entry(dir.to_path_buf()).or_insert_with(|| {
                                        let Ok(path) = dunce::canonicalize(self.root.join(dir)) else { return false; };
                                        if !path.starts_with(&self.root) { return false; }
                                        let Ok(entries) = fs::read_dir(path) else { return false; };
                                        entries.enumerate().all(|(i, entry)| {
                                            if i >= 32 { return false; }
                                            let Ok(entry) = entry else { return false; };
                                            let name = entry.file_name();
                                            let Some(name) = name.to_str() else { return false; };
                                            if !name.ends_with(".go") || name.ends_with("_test.go") || name.starts_with(['.', '_']) {
                                                return true;
                                            }
                                            let file = normalize_rel(&dir.join(name).to_string_lossy());
                                            self.allowed.contains(&file) && !local_only.contains(&file) && file_entries.contains_key(&file) && file_lines.contains_key(&file)
                                        })
                                    })
                                } else { true }
                            } else { complete };
                            go::resolve_known_target(&index, name, rel, qualifier, &go_module, sym, target, file_lines, complete)
                        } else {
                            go::resolve(&index, name, rel, qualifier, &go_module, sym)
                        };
                        let need_import_proof = completion_ranges.is_some() &&
                            qualifier.is_some_and(|q| !go::receiver(&sym.sig).is_some_and(|r| r.0 == q));
                        let bound = if existing.is_none() || need_import_proof {
                            qualifier.filter(|_| call).and_then(|q|
                                local_defs.get(&(seed, q.to_string(), name.to_string())))
                        } else { None };
                        let chosen = existing.or(bound);
                        // A generic Go resolver can find a package-level name
                        // in an already-selected file even when a parameter or
                        // local declaration shadows the imported qualifier.
                        // Retain that legacy disjoint/focused resolution, but
                        // do not use it to enlarge a selected interval unless
                        // the existing bounded, full-containing-function
                        // import proof identifies this exact same definition.
                        if need_import_proof {
                            completion_allowed = chosen.zip(bound).is_some_and(|(a,b)|
                                a.file == b.file && a.symbol.name == b.symbol.name &&
                                a.symbol.ln == b.symbol.ln && a.symbol.end == b.symbol.end);
                        }
                        chosen
                    }
                } else if qualified {
                    None
                } else {
                    resolve_ref(&index, name, rel).or_else(|| {
                        let target = index.imports.get(rel)?.get(name)?;
                        let original = index.files.get(rel)?.imports.iter()
                            .find(|im| im.name == name)?.orig.as_ref()?;
                        index.defs.get(original)?.iter().find(|d| &d.file == target && d.symbol.depth == 0)
                    })
                };

                let Some(def) = resolved else { continue };
                // A value binding does not prove a TypeScript/Rust type
                // namespace shadow. Only this exact imported callable's
                // automatically inferred overlap loses the proof.
                if definite_shadow && matches!(def.symbol.kind.as_str(),"fn"|"method") &&
                    index.imports.get(rel).and_then(|im|im.get(name))==Some(&def.file) &&
                    index.files.get(rel).is_some_and(|entry|entry.imports.iter().any(|im|
                        im.name==name && im.orig.as_deref().unwrap_or(name)==def.symbol.name)) {
                    completion_allowed=false;
                }
                if def.file == *rel && def.symbol.ln == sym.ln {
                    continue;
                }
                let span = def.symbol.end.saturating_sub(def.symbol.ln) + 1;
                if matches!(def.symbol.kind.as_str(), "class" | "impl" | "mod") {
                    continue;
                }
                let Some(target_lines) = file_lines.get(&def.file) else { continue };
                if def.symbol.ln == 0 || def.symbol.end > target_lines.len() {
                    continue;
                }
                let start = expand_leading_comments(target_lines, def.symbol.ln);
                let direct = call && matches!(def.symbol.kind.as_str(), "fn" | "method");
                let size = block_size(&def.file, target_lines, start, def.symbol.end);
                if size > 16 * 1024 {
                    // A thin entry point delegating to its named implementation (e.g.
                    // submit -> submit_inner) belongs to the main selection, not the
                    // 32 KiB helper pool. Do not promote arbitrary large callees.
                    if direct && sym.end - sym.ln < MAX_AUTO_DEP_LINES && size <= 64 * 1024
                        && def.file == *rel && name.strip_prefix(&sym.name).is_some_and(|tail| tail.starts_with('_'))
                        && !implementations.iter().any(|(f,_,_)| f == rel)
                    {
                        implementations.push((def.file.clone(), start, def.symbol.end));
                    }
                    continue;
                }
                if span > MAX_AUTO_DEP_LINES && !direct { continue; }
                // A later independently bound call can prove the same
                // candidate even when an earlier generic reference found it.
                if completion_allowed {
                    if let Some(proved) = completion_ranges.as_deref_mut() {
                        let ranges = proved.entry(def.file.clone()).or_default();
                        if !ranges.contains(&(start, def.symbol.end)) {
                            ranges.push((start, def.symbol.end));
                        }
                    }
                }
                let ranges = dep_ranges.entry(def.file.clone()).or_default();
                if ranges.contains(&(start, def.symbol.end)) { continue; }
                ranges.push((start, def.symbol.end));
                added_for_seed += 1;
                if added_for_seed >= MAX_AUTO_DEPS_PER_FILE {
                    break;
                }
            }
        }
    }
}

// Return a local declared method, never a generic name fallback or a runtime
// dispatch claim. Physical class spans and direct-child depth make owners
// distinct even when another class has the same method spelling.
fn same_class_this_targets(
    rel: &str,
    seed: &Symbol,
    selected_code: &str,
    lines: &[String],
    source: &calls::Source,
) -> HashMap<usize, Definition> {
    let build = || -> Option<HashMap<usize, Definition>> {
        let mut methods = source.entry.syms.iter().filter(|s|
            s.kind == "method" && s.name == seed.name && s.sig == seed.sig &&
            s.ln <= seed.ln && s.end >= seed.end);
        let caller = methods.next()?;
        if methods.next().is_some() || caller.ln == 0 || caller.end > lines.len() {
            return None;
        }
        let mut owners = source.entry.syms.iter().filter(|s|
            s.kind == "class" && s.depth == 0 && s.ln < caller.ln &&
            s.end >= caller.end && caller.depth == s.depth + 1);
        let owner = owners.next()?;
        if owners.next().is_some() || owner.ln == 0 ||
            source.entry.syms.iter().filter(|s|s.kind=="class" && s.name==owner.name && s.depth==owner.depth).count()!=1 {
            return None;
        }
        // No inherited, decorated, anonymous or computed owner assumption.
        // Restrict to a literal ordinary class declaration on its own line.
        let header = source.code.get(owner.ln - 1)?.trim().strip_suffix('{')?.trim_end();
        let header = header.strip_prefix("export ").unwrap_or(header);
        let header = header.strip_prefix("default ").unwrap_or(header);
        if header != format!("class {}", owner.name) ||
            uncertain_ts_declaration_prefix(&source.code, owner.ln) || uncertain_ts_declaration_prefix(&source.code, caller.ln) {
            return None;
        }
        let raw = lines.get(caller.ln - 1..caller.end)?;
        if raw.iter().map(|l|l.len()+1).sum::<usize>() > 64 * 1024 {
            return None;
        }
        let full = source.code.get(caller.ln - 1..caller.end)?;
        let prefix = full.get(..seed.ln - caller.ln)?.iter().map(|l|l.len()+1).sum::<usize>();
        let code = full.join("\n");
        let calls = shadow::direct_this_calls(&raw.join("\n"), &code, &caller.name)?;
        let mut targets = HashMap::new();
        let mut verified: HashMap<String, Option<Definition>> = HashMap::new();
        for (offset, name) in calls {
            let Some(offset) = offset.checked_sub(prefix) else {continue};
            // Only an occurrence inside the explicitly selected symbol or
            // line slice is eligible, never another branch of the caller.
            if selected_code.get(offset..offset+name.len()) != Some(name.as_str()) {
                continue;
            }
            // No need to prove more than the original per-seed helper cap.
            // Bound failed name attempts too; repeated calls never rescan.
            if targets.len() >= MAX_AUTO_DEPS_PER_FILE {
                break;
            }
            if targets.values().any(|d: &Definition| d.symbol.name == name) {
                continue;
            }
            if !verified.contains_key(&name) && verified.len() >= MAX_AUTO_DEPS_PER_FILE * 2 {
                continue;
            }
            let def = verified.entry(name.clone()).or_insert_with(|| {
                let mut same = source.entry.syms.iter().filter(|d|
                    d.name == name && d.depth == owner.depth + 1 &&
                    d.ln > owner.ln && d.end <= owner.end);
                let target = same.next()?;
                if same.next().is_some() || target.kind != "method" ||
                    target.ln == caller.ln || uncertain_ts_declaration_prefix(&source.code, target.ln) {
                    return None;
                }
                let raw = lines.get(target.ln - 1..target.end)?;
                // Keep the ordinary helper budget, even for an owner call.
                if raw.iter().map(|l|l.len()+1).sum::<usize>() > 16 * 1024 {
                    return None;
                }
                let body = source.code.get(target.ln - 1..target.end)?;
                if !shadow::ordinary_ts_method(&raw.join("\n"), &body.join("\n"), &target.name) {
                    return None;
                }
                Some(Definition { file: rel.to_owned(), symbol: target.clone() })
            });
            if let Some(def) = def { targets.insert(offset, def.clone()); }
        }
        Some(targets)
    };
    build().unwrap_or_default()
}

// A decorator or unclear declaration prefix may change the receiver. Inspect
// the existing comment-scrubbed code (not raw line endings that can hide
// @replacement /* comment */ or a multiline decorator's ) // comment).
// Only a clear prior declaration/block boundary permits this new proof;
// ordinary but unknown prefix shapes retain the legacy assembly.
fn uncertain_ts_declaration_prefix(code: &[String], ln: usize) -> bool {
    code.get(..ln.saturating_sub(1)).and_then(|prefix|prefix.iter().rev().map(|l|l.trim())
        .find(|l| !l.is_empty()))
        .is_some_and(|l|l.starts_with('@') || !l.ends_with([';', '{', '}']))
}

fn block_size(file: &str, lines: &[String], start: usize, end: usize) -> usize {
    lines[start - 1..end].iter().map(|l| l.len() + 1).sum::<usize>() + file.len() + 32
}

// A line selection often points into a function. Resolve dependencies only from the selected
// body, so a narrow range in a huge function does not pull in helpers from unrelated branches.
fn add_range_seeds(order: &[String], ranges: &HashMap<String, Vec<(usize, usize)>>,
    entries: &HashMap<String, Arc<FileEntry>>, seeds: &mut Vec<(String, Symbol)>) {
    for file in order {
        let (Some(entry), Some(rs)) = (entries.get(file), ranges.get(file)) else { continue };
        for (s, e) in merge_ranges(rs.clone()) {
            if seeds.len() >= 16 { return; }
            if seeds.iter().any(|(f, sym)| f == file && sym.ln <= e && sym.end >= s) { continue; }
            if let Some(sym) = entry.syms.iter()
                .filter(|sym| sym.ln <= e && sym.end >= s && matches!(sym.kind.as_str(), "fn" | "method" | "const"))
                .max_by_key(|sym| sym.end.min(e) - sym.ln.max(s)) {
                let mut seed = sym.clone();
                seed.ln = seed.ln.max(s);
                seed.end = seed.end.min(e);
                seeds.push((file.clone(), seed));
            }
        }
    }
}

fn expand_leading_comments(lines: &[String], ln: usize) -> usize {
    let mut start = ln;
    let mut in_block_comment = false;
    while start > 1 && ln - start < 24 {
        let prev = lines[start - 2].trim();
        if in_block_comment {
            start -= 1;
            if prev.starts_with("/*") {
                in_block_comment = false;
            }
            continue;
        }
        if prev.ends_with("*/") {
            start -= 1;
            if !prev.starts_with("/*") {
                in_block_comment = true;
            }
            continue;
        }
        if prev.starts_with('#') || prev.starts_with("//") || prev.starts_with('@') {
            start -= 1;
        } else {
            break;
        }
    }
    start
}

/// Keep the historical disjoint helper candidates, but only a proved
/// dependency may add source to an overlapping primary selection. Merge
/// provenance separately: a neighbouring generic candidate must not inherit
/// proof merely because its interval was adjacent to a proved one.
fn compact_dependency_candidates(
    ranges: Vec<(usize, usize)>,
    proved: Vec<(usize, usize)>,
    primary: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let overlaps = |s, e| primary.iter().any(|&(a,b)| a <= e && b >= s);
    let covered = |s, e| primary.iter().any(|&(a,b)| a <= s && b >= e);
    let proved = merge_ranges(proved);
    let mut candidates = Vec::new();
    for (s, e) in merge_ranges(ranges) {
        if covered(s, e) { continue; }
        if !overlaps(s, e) {
            candidates.push((s,e));
        } else {
            candidates.extend(proved.iter().copied().filter(|&(a,b)|
                a >= s && b <= e && overlaps(a,b) && !covered(a,b)));
        }
    }
    candidates
}

/// Complete an already-resolved helper without promoting disjoint ranges.
/// Existing ranges are disjoint; the first overlap is their earliest priority.
/// Only the actual helper span and intersecting ranges are joined. Do not sort
/// by source line here: a disjoint helper above a selected function must stay
/// after the selector's ranges, and a gap outside the admitted union is not read.
fn merge_compact_dependency(ranges: &mut Vec<(usize, usize)>, s: usize, e: usize) {
    let (mut start, mut end) = (s, e);
    let mut first = None;
    let mut kept = 0usize;
    ranges.retain(|&(a, b)| {
        if a <= e && b >= s {
            start = start.min(a);
            end = end.max(b);
            if first.is_some() { return false; }
            first = Some(kept);
        }
        kept += 1;
        true
    });
    if let Some(index) = first {
        ranges[index] = (start, end);
    } else {
        ranges.push((s, e));
    }
}

/// Merge overlapping, adjacent, or blank-line-only-separated ranges (gap <= 2 blank lines)
/// to avoid emitting dozens of tiny fragmented headers for consecutive declarations.
fn merge_ranges_bridging_blanks(ranges: Vec<(usize, usize)>, lines: &[String]) -> Vec<(usize, usize)> {
    let base = merge_ranges(ranges);
    if base.len() <= 1 {
        return base;
    }
    let mut out = Vec::with_capacity(base.len());
    let (mut cur_s, mut cur_e) = base[0];
    for (ns, ne) in base.into_iter().skip(1) {
        let gap = ns.saturating_sub(cur_e + 1);
        let only_blanks = gap <= 2
            && (cur_e + 1..ns).all(|ln| {
                lines
                    .get(ln - 1)
                    .is_some_and(|l| l.trim().is_empty())
            });
        if only_blanks {
            cur_e = cur_e.max(ne);
        } else {
            out.push((cur_s, cur_e));
            cur_s = ns;
            cur_e = ne;
        }
    }
    out.push((cur_s, cur_e));
    out
}

fn find_matching_symbols<'a>(entry: &'a FileEntry, query: &str) -> Vec<&'a Symbol> {
    let (wanted_owner, wanted_name) = match query.rsplit_once("::") {
        Some((o, n)) => (Some(o.trim()), n.trim()),
        None => match query.rsplit_once('.') {
            Some((o, n)) => (Some(o.trim()), n.trim()),
            None => (None, query.trim()),
        },
    };
    let owner_of = |sym: &Symbol| -> Option<String> {
        entry
            .syms
            .iter()
            .filter(|p| {
                p.ln < sym.ln
                    && p.end >= sym.end
                    && matches!(p.kind.as_str(), "class" | "impl" | "trait" | "mod")
            })
            .max_by_key(|p| p.ln)
            .map(|p| p.name.clone())
            .or_else(|| go::receiver(&sym.sig).map(|(_, ty)| ty))
    };
    let exact: Vec<&Symbol> = entry
        .syms
        .iter()
        .filter(|s| {
            s.name == wanted_name
                && match wanted_owner {
                    Some(o) => owner_of(s).as_deref() == Some(o),
                    None => true,
                }
        })
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let ci: Vec<&Symbol> = entry
        .syms
        .iter()
        .filter(|s| {
            s.name.eq_ignore_ascii_case(wanted_name)
                && match wanted_owner {
                    Some(o) => owner_of(s).is_some_and(|ow| ow.eq_ignore_ascii_case(o)),
                    None => true,
                }
        })
        .collect();
    if !ci.is_empty() {
        return ci;
    }
    // If owner qualification didn't match (e.g. guessed class/struct wrapper), allow a unique unqualified symbol match.
    if wanted_owner.is_some() {
        let unqualified: Vec<&Symbol> = entry
            .syms
            .iter()
            .filter(|s| s.name.eq_ignore_ascii_case(wanted_name))
            .collect();
        if unqualified.len() == 1 {
            return unqualified;
        }
    }
    Vec::new()
}

fn is_test_or_fixture_path(file: &str) -> bool {
    static TEST_OR_FIXTURE: OnceLock<Regex> = OnceLock::new();
    TEST_OR_FIXTURE
        .get_or_init(|| {
            Regex::new(r"(?i)\.(?:test|spec|eval|bench)\.[^.]+$|_test\.(?:go|rs|py|ts|tsx|js|jsx)$|(?:^|/)test_[^/]+\.py$|(?:^|/)(?:__tests__|tests?|benches?|fixtures?)/").unwrap()
        })
        .is_match(file)
}

fn compact_file_priority(rel: &str, explicit: &[String]) -> u8 {
    if explicit.iter().any(|e| e == rel) {
        return 0;
    }
    if is_test_or_fixture_path(rel) {
        return 4;
    }
    if rel.ends_with(".md") || rel.starts_with("docs/") || rel.contains("/docs/") {
        return 2;
    }
    if rel.starts_with("scripts/")
        || rel.ends_with(".json")
        || rel.ends_with(".toml")
        || rel.ends_with(".yaml")
        || rel.ends_with(".yml")
    {
        return 3;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_and_word_splitting_cover_underscore_kebab_and_camel() {
        assert!(glob_match("local/appuse*.go", "local/appuse_elements.go"));
        assert!(glob_match("**/worker.js", "local/extension/vega-chrome/worker.js"));
        assert!(!glob_match("local/*.go", "local/sub/a.go"));
        assert!(glob_match("local/**/*.go", "local/sub/a.go"));
        let words = split_code_words("local/appuse_elements_windows.go");
        assert!(words.contains(&"appuse".into()) && words.contains(&"elements".into()));
        let camel = split_code_words("GetMetricTableSql");
        assert_eq!(camel, vec!["get", "metric", "table", "sql"]);
    }

    #[test]
    fn json_and_config_files_are_included_while_lockfiles_excluded() {
        assert!(is_project_text_file("local/extension/vega-chrome/manifest.json"));
        assert!(is_project_text_file("shared/chrome-tools.json"));
        assert!(is_project_text_file("local/extension/vega-chrome/popup.html"));
        assert!(is_project_text_file("local/go.mod"));
        assert!(is_project_text_file("Cargo.toml"));
        assert!(!is_project_text_file("package-lock.json"));
        assert!(!is_project_text_file("Cargo.lock"));
        assert!(!is_project_text_file("node_modules/pkg/index.js"));
        assert!(!is_project_text_file("web/dist/app.min.js"));
    }

    #[test]
    fn scoped_subroot_inherits_task_ignore_rules_without_reading_above_task(){
        use crate::lyra::read::AdvisorRoot;
        let temp=tempfile::tempdir().unwrap();let root=temp.path().join("task");
        fs::create_dir_all(root.join("src/nested")).unwrap();
        // Outer parent ignore rules must not participate at all.
        fs::write(temp.path().join(".gitignore"),"live.ts\n").unwrap();
        fs::write(root.join(".gitignore"),"ignored.ts\n*.private.ts\nignored-dir/\n").unwrap();
        fs::create_dir(root.join("src/ignored-dir")).unwrap();
        fs::write(root.join("src/ignored-dir/.gitignore"),"!hidden.ts\n").unwrap();
        fs::write(root.join("src/ignored-dir/hidden.ts"),"IGNORED_DIRECTORY_NONCE").unwrap();
        fs::write(root.join("src/.gitignore"),"!reinclude.private.ts\n").unwrap();
        for (name,data) in [("src/live.ts","export const live = 'LIVE_NONCE';"),("src/ignored.ts","export const hidden = 'IGNORE_NONCE';"),
            ("src/reinclude.private.ts","export const keep = 'REINCLUDE_NONCE';"),("src/nested/secret.private.ts","export const hidden = 'NESTED_IGNORE_NONCE';")]{
            fs::write(root.join(name),data).unwrap();
        }
        let cap=Arc::new(AdvisorRoot::select(&root).unwrap());
        for prefix in ["src",root.join("src").to_str().unwrap()]{
            let ws=Workspace::open_scoped(cap.clone(),Some(prefix),&[]).unwrap();
            assert!(ws.files.iter().any(|f|f=="live.ts"));
            assert!(ws.files.iter().any(|f|f=="reinclude.private.ts"));
            assert!(!ws.files.iter().any(|f|f=="ignored.ts"||f=="nested/secret.private.ts"));
            let req=BatchRequest{grep:vec![GrepQuery{q:"NONCE".into(),..Default::default()}],..Default::default()};
            let out=ws.execute_batch(&req,false);
            assert!(out.contains("LIVE_NONCE")&&out.contains("REINCLUDE_NONCE")&&!out.contains("IGNORE_NONCE"),"{out}");
        }
        let nested=Workspace::open_scoped(cap.clone(),Some("src/nested"),&[]).unwrap();
        assert!(!nested.files.iter().any(|f|f=="secret.private.ts"));
        let ignored=Workspace::open_scoped(cap,Some("src/ignored-dir"),&[]).unwrap();
        assert!(ignored.files.is_empty());
    }

    #[test]
    fn scoped_polaris_uses_authorized_handle_for_real_search_and_exact_sources() {
        use crate::lyra::read::AdvisorRoot;
        let temp=tempfile::tempdir().unwrap();let root=temp.path().join("selected");let other=temp.path().join("unapproved");
        fs::create_dir_all(root.join("nested")).unwrap();fs::create_dir(&other).unwrap();
        fs::write(root.join("nested/core.rs"),r#"pub fn scopedUniqueSymbol() -> &'static str { "AUTHORIZED_SOURCE_NONCE" }"#).unwrap();
        fs::write(other.join("other.rs"),r#"pub fn scopedUniqueSymbol() -> &'static str { "UNAPPROVED_SOURCE_NONCE" }"#).unwrap();
        fs::write(root.join(".gitignore"),"private.json\n").unwrap();
        fs::write(root.join("private.json"),r#""IGNORED_SOURCE_NONCE""#).unwrap();
        let cap=Arc::new(AdvisorRoot::select(&root).unwrap());
        let ws=Workspace::open_scoped(cap.clone(),None,&[]).unwrap();
        assert!(ws.files.iter().any(|p|p=="nested/core.rs"));
        assert!(!ws.files.iter().any(|p|p=="private.json"));
        let brief=ws.briefing("find definition of scopedUniqueSymbol",&[]);
        assert!(brief.direct.is_some(),"scoped exact lookup should not need a model round");
        let request=BatchRequest{list:vec!["*".into()],grep:vec![GrepQuery{q:"AUTHORIZED_SOURCE_NONCE".into(),..Default::default()}],
            read:vec![ReadSlice{file:root.join("nested/core.rs").to_string_lossy().into_owned(),start:Some(1),end:Some(1)}],
            outline:vec!["nested/core.rs".into()],git:vec![GitQuery{rev:"HEAD".into(),..Default::default()}]};
        let output=ws.execute_batch(&request,false);
        assert!(output.contains("AUTHORIZED_SOURCE_NONCE"),"{output}");
        assert!(!output.contains("UNAPPROVED_SOURCE_NONCE")&&!output.contains("IGNORED_SOURCE_NONCE"));
        let assembled=ws.assemble(&[Selection{file:"nested/core.rs".into(),full:true,..Default::default()}],&[],false).unwrap();
        assert!(assembled.text.contains("AUTHORIZED_SOURCE_NONCE"));
        for selected in [Some("nested"),Some(root.join("nested").to_str().unwrap())]{
            let inside=Workspace::open_scoped(cap.clone(),selected,&["core.rs".into()]).unwrap();
            assert_eq!(&*inside.cached_lines("core.rs").unwrap(),&[r#"pub fn scopedUniqueSymbol() -> &'static str { "AUTHORIZED_SOURCE_NONCE" }"#.to_owned()]);
        }
        for outside in [other.to_str().unwrap(),"../unapproved"] {
            assert!(Workspace::open_scoped(cap.clone(),Some(outside),&[]).is_err());
            assert!(ws.normalize_input_path(outside).is_err());
        }
        assert!(Workspace::open_scoped(cap.clone(),None,&["../unapproved/other.rs".into()]).is_err());
        #[cfg(unix)] {
            std::os::unix::fs::symlink(&other,root.join("alias")).unwrap();
            assert!(Workspace::open_scoped(cap.clone(),Some("alias"),&[]).is_err());
            assert!(Workspace::open_scoped(cap.clone(),None,&["alias/other.rs".into()]).is_err());
            std::os::unix::fs::symlink(other.join("other.rs"),root.join("alias.rs")).unwrap();
            assert!(Workspace::open_scoped(cap.clone(),None,&["alias.rs".into()]).is_err());
            fs::hard_link(other.join("other.rs"),root.join("hard.rs")).unwrap();
            assert!(Workspace::open_scoped(cap.clone(),None,&["hard.rs".into()]).is_err());
            fs::remove_file(root.join("hard.rs")).unwrap();
        }
        #[cfg(windows)] {
            // A directory junction is a real reparse point, not a string simulation.
            let alias=root.join("junction");
            let output=std::process::Command::new("cmd").args(["/C","mklink","/J"]).arg(&alias).arg(&other).output().unwrap();
            assert!(output.status.success(),"junction fixture creation: {}",String::from_utf8_lossy(&output.stderr));
            assert!(Workspace::open_scoped(cap.clone(),Some("junction"),&[]).is_err());
            assert!(Workspace::open_scoped(cap.clone(),None,&["junction/other.rs".into()]).is_err());
            fs::remove_dir(alias).unwrap();
        }
        // No task can borrow another selected root's cache.
        let separate=Workspace::open_scoped(Arc::new(AdvisorRoot::select(&other).unwrap()),None,&[]).unwrap();
        assert!(separate.cached_lines("other.rs").unwrap()[0].contains("UNAPPROVED_SOURCE_NONCE"));
        assert!(ws.cached_lines("other.rs").is_err());
        #[cfg(unix)] {
            let sub=Workspace::open_scoped(cap.clone(),Some("nested"),&[]).unwrap();
            fs::rename(root.join("nested"),root.join("old-nested")).unwrap();
            fs::create_dir(root.join("nested")).unwrap();
            assert!(sub.check_scope().is_err(),"replacing an authorized search subdirectory invalidates that search");
            fs::rename(&root,temp.path().join("old-selected")).unwrap();fs::create_dir(&root).unwrap();
            fs::write(root.join("replacement.rs"),"REPLACEMENT_ROOT_NONCE").unwrap();
            assert!(ws.check_scope().is_err());
            assert!(Workspace::open_scoped(cap,None,&[]).is_err());
        }
    }

    #[test]
    fn workspace_enforces_root_confinement_and_nested_git_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path();
        let child = outer.join("src/pages/intelligence");
        let page = child.join("pages/SourcesMetrics/Metrics");
        fs::create_dir_all(page.join("component/IntelligenceMetrics")).unwrap();
        for repo in [outer, child.as_path()] {
            assert!(Command::new("git")
                .args(["init", "-q"])
                .current_dir(repo)
                .status()
                .unwrap()
                .success());
        }
        fs::write(outer.join(".gitignore"), "src/pages/intelligence/\n").unwrap();
        fs::write(outer.join("layout.ts"), "export const locale = 'en';\n").unwrap();
        fs::write(child.join(".gitignore"), "private.ts\n").unwrap();
        fs::write(page.join("private.ts"), "export const leak = 'locale';\n").unwrap();
        fs::write(
            page.join("index.tsx"),
            "import IntelligenceMetrics from './component/IntelligenceMetrics';\nexport default () => <IntelligenceMetrics/>;\n",
        )
        .unwrap();
        fs::write(
            page.join("component/IntelligenceMetrics/index.tsx"),
            "export function IntelligenceMetrics() { getMetrics(locale); }\n",
        )
        .unwrap();

        let ws = Workspace::open(&page, Some(&outer.to_string_lossy()), &[]).unwrap();
        assert!(ws.files.iter().any(|f| f == "layout.ts"));
        assert!(ws.files.iter().any(|f| f.ends_with("/Metrics/index.tsx")));
        assert!(ws
            .files
            .iter()
            .any(|f| f.ends_with("/IntelligenceMetrics/index.tsx")));
        assert!(!ws.files.iter().any(|f| f.ends_with("private.ts")));

        let briefing = ws.briefing(
            "修复 /v2/intelligence/sourcesMetrics/metrics 切换语言重复请求",
            &[],
        );
        assert!(briefing.text.contains("Metrics/index.tsx"));
        assert!(!briefing.text.contains("private.ts"));

        let batch = ws.execute_batch(
            &BatchRequest {
                grep: vec![GrepQuery {
                    q: "locale".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            false,
        );
        assert!(batch.contains("layout.ts") && batch.contains("IntelligenceMetrics/index.tsx"));
        assert!(!batch.contains("private.ts"));

        let outside = tempfile::NamedTempFile::new().unwrap();
        assert!(Workspace::open(
            outer,
            None,
            &[outside.path().to_string_lossy().into_owned()]
        )
        .is_err());
    }

    #[test]
    fn outline_expands_class_methods_and_assemble_avoids_monolithic_class_dump() {
        let dir = tempfile::tempdir().unwrap();
        let mut big_class = String::from("export class Engine {\n  state = 1;\n");
        big_class.push_str("  alpha() {\n    return helper();\n  }\n");
        for i in 0..220 {
            big_class.push_str(&format!("  filler_{i}() {{ return {i}; }}\n"));
        }
        big_class.push_str("}\nfunction helper() { return 42; }\n");
        fs::write(dir.path().join("engine.ts"), &big_class).unwrap();

        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let out = ws.exec_outline(&["engine.ts".into()], false);
        assert!(out.contains("class Engine") && out.contains("容器"), "{out}");
        assert!(out.contains("Engine::alpha"), "{out}");

        let assembled = ws
            .assemble(
                &[Selection {
                    file: "engine.ts".into(),
                    symbols: vec!["Engine::alpha".into()],
                    ..Default::default()
                }],
                &[],
                true,
            )
            .unwrap();
        assert!(assembled.text.contains("alpha()"));
        assert!(assembled.text.contains("function helper()"));
        assert!(!assembled.text.contains("filler_100"));

        let cls = ws
            .assemble(
                &[Selection {
                    file: "engine.ts".into(),
                    symbols: vec!["Engine".into()],
                    ..Default::default()
                }],
                &[],
                false,
            )
            .unwrap();
        assert!(cls.text.contains("export class Engine"));
        assert!(!cls.text.contains("filler_100"));
    }

    #[test]
    fn go_receiver_methods_resolve_by_owner_and_blank_gaps_merge() {
        let dir = tempfile::tempdir().unwrap();
        let src = "\
package main

type browserBridge struct {
\tport int
}

func (b *browserBridge) execute(cmd string) error {
\treturn nil
}

func (b *browserBridge) status() string {
\treturn \"ok\"
}
";
        fs::write(dir.path().join("browser.go"), src).unwrap();
        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let assembled = ws
            .assemble(
                &[Selection {
                    file: "browser.go".into(),
                    symbols: vec!["browserBridge::execute".into(), "browserBridge::status".into()],
                    ..Default::default()
                }],
                &[],
                false,
            )
            .unwrap();
        assert!(assembled.text.contains("func (b *browserBridge) execute"));
        assert!(assembled.text.contains("func (b *browserBridge) status"));
        assert_eq!(assembled.block_count, 1, "single blank line gap should fuse into 1 block");
    }

    #[test]
    fn git_commit_inspection_surfaces_changed_files() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        fs::write(dir.path().join("alpha.ts"), "export const a = 1;\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "feat: add alpha"]);
        let sha = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "--short=7", "HEAD"])
                .current_dir(dir.path())
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let sha = sha.trim();

        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let briefing = ws.briefing(&format!("请参考提交 {sha} 的改动"), &[]);
        if sha.bytes().any(|b| b.is_ascii_digit())
            && sha.bytes().any(|b| matches!(b, b'a'..=b'f'))
        {
            assert!(briefing.text.contains("alpha.ts"), "{}", briefing.text);
        }
        let git_out = ws.exec_git(&[GitQuery {
            rev: sha.to_string(),
            path: None,
            diff: false,
        }]);
        assert!(
            git_out.contains("alpha.ts") && git_out.contains("feat: add alpha"),
            "{git_out}"
        );
    }

    #[test]
    fn compact_long_function_includes_late_branch_and_local_dependency() {
        let dir = tempfile::tempdir().unwrap();
        let src = format!("fn run_task() {{\n{}    recover_failed_call(); // 关键分支\n{}}}\nfn recover_failed_call() {{ repair(); }}\n",
            "    process();\n".repeat(120), "    process();\n".repeat(80));
        fs::write(dir.path().join("core.rs"), src).unwrap();
        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let sel = Selection { file: "core.rs".into(), symbols: vec!["run_task".into()], ..Default::default() };
        let output = ws.assemble_compact(&[sel], &[], CompactAssembleOptions {
            task: "分析 run_task 中 recover_failed_call 的处理", max_total_bytes: 2048, want_tests: false,
        }).unwrap();
        assert!(output.text.len() <= 2048);
        for part in ["core.rs: 1-203", "1|fn run_task()", "122|    recover_failed_call(); // 关键分支",
            "204|fn recover_failed_call() { repair(); }", "仅内联部分"] {
            assert!(output.text.contains(part), "missing {part}: {}", output.text);
        }
        let whole = ws.assemble_compact(&[Selection { file: "core.rs".into(), full: true, ..Default::default() }],
            &[], CompactAssembleOptions { task: "run_task", max_total_bytes: 9_000, want_tests: false }).unwrap();
        assert!(whole.text.contains("90|    process();") && whole.text.contains("204|fn recover_failed_call()"));
        assert!(!whole.text.contains("仅内联部分"));
        let narrow = Selection { file: "core.rs".into(), start: Some(122), end: Some(122), ..Default::default() };
        let merged = ws.assemble_compact(&[narrow.clone(), Selection {
            file: "core.rs".into(), symbols: vec!["run_task".into()], ..Default::default()
        }], &[], CompactAssembleOptions {
            task: "分析 run_task", max_total_bytes: 2048, want_tests: false,
        }).unwrap();
        assert!(merged.text.contains("122|    recover_failed_call();"), "{}", merged.text);
        assert!(merged.text.len() <= 2048);
        let lyra = ws.assemble(&[narrow], &[], true).unwrap();
        assert!(lyra.text.contains("fn recover_failed_call()"), "{}", lyra.text);
        assert!(!lyra.text.contains("process();"));
    }

    #[test]
    fn compact_proved_dependency_joins_disjoint_selected_slices_without_reordering() {
        let dir = tempfile::tempdir().unwrap();
        let lines = [
            "fn early_dependency() -> i32 {", "    11", "}", "",
            "fn entry_point() -> i32 {", "    early_dependency() + late_dependency()", "}", "",
            "fn late_dependency() -> i32 {", "    let base = 17;", "    let multiplier = 3;",
            "    let result = base * multiplier;", "    result", "}", "",
            "fn unrelated_noise() -> i32 { 999 }",
        ];
        fs::write(dir.path().join("core.rs"), lines.join("\n")).unwrap();
        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let selection = [
            Selection { file: "core.rs".into(), symbols: vec!["entry_point".into()], ..Default::default() },
            Selection { file: "core.rs".into(), start: Some(10), end: Some(10), ..Default::default() },
            Selection { file: "core.rs".into(), start: Some(13), end: Some(13), ..Default::default() },
        ];
        let output = ws.assemble_compact(&selection, &[], CompactAssembleOptions {
            task: "entry_point early_dependency late_dependency", max_total_bytes: 4096, want_tests: false,
        }).unwrap();
        assert_eq!(output.file_count, 1);
        assert_eq!(output.block_count, 3, "{}", output.text);
        assert!(output.text.len() <= 4096);
        assert!(output.text.contains("- core.rs: 5-7, 9-14, 1-3"), "{}", output.text);
        let entry = output.text.find("\n## core.rs:5-7\n").unwrap();
        let complete = output.text.find("\n## core.rs:9-14\n").unwrap();
        let early = output.text.find("\n## core.rs:1-3\n").unwrap();
        assert!(entry < complete && complete < early);
        for (offset, line) in lines[8..14].iter().enumerate() {
            assert_eq!(output.text.matches(format!("{}|{}\n", offset + 9, line).as_str()).count(), 1, "{}", output.text);
        }
        assert!(!output.text.contains("unrelated_noise"));
    }

    #[test]
    fn compact_partial_long_dependency_preserves_precise_selection_and_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut lines = vec![
            "fn caller() -> i32 {".to_string(), "    long_helper()".to_string(), "}".to_string(), String::new(),
            "fn long_helper() -> i32 {".to_string(), "    let mut value = 0i32;".to_string(),
        ];
        for i in 0..96 {
            lines.push(format!("    value = value.wrapping_add({i}); // original source line"));
        }
        let selected = lines.len() + 1;
        lines.push("    let decisive_marker = 1729;".to_string());
        lines.push("    value + decisive_marker".to_string());
        lines.push("}".to_string());
        fs::write(dir.path().join("core.rs"), lines.join("\n")).unwrap();
        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let selection = [
            Selection { file: "core.rs".into(), symbols: vec!["caller".into()], ..Default::default() },
            Selection { file: "core.rs".into(), start: Some(selected), end: Some(selected), ..Default::default() },
        ];
        let budget = 1200;
        let output = ws.assemble_compact(&selection, &[], CompactAssembleOptions {
            task: "caller long_helper", max_total_bytes: budget, want_tests: false,
        }).unwrap();
        assert!(output.text.len() <= budget);
        assert!(output.text.contains("1|fn caller() -> i32 {"), "{}", output.text);
        assert!(output.text.contains(format!("- core.rs: 1-3, 5-{}", lines.len()).as_str()), "{}", output.text);
        assert_eq!(output.text.matches(format!("{selected}|    let decisive_marker = 1729;").as_str()).count(), 1, "{}", output.text);
        assert!(output.text.contains("仅内联部分核心片段"), "{}", output.text);
    }

    #[test]
    fn compact_dependency_proof_does_not_spread_to_adjacent_generic_ranges() {
        // Proven helper 8-11 shares the primary line 9 with an adjacent
        // unproved generic range 12-15. Their merged candidate is 8-15;
        // completing the selected helper must not admit the generic suffix.
        assert_eq!(compact_dependency_candidates(vec![(8,11),(12,15),(21,23)],
            vec![(8,11)], &[(9,9)]), vec![(8,11),(21,23)]);
        assert_eq!(compact_dependency_candidates(vec![(8,11)], vec![], &[(9,9)]), vec![]);
        assert_eq!(compact_dependency_candidates(vec![(8,11)], vec![(8,11)], &[(8,11)]), vec![]);
        assert_eq!(compact_dependency_candidates(vec![(8,11)], vec![], &[(20,20)]), vec![(8,11)]);
    }

    #[test]
    fn compact_dependency_union_keeps_first_priority_and_real_gaps() {
        let mut ranges = vec![(20, 22), (30, 31), (34, 35), (1, 4)];
        merge_compact_dependency(&mut ranges, 29, 36);
        assert_eq!(ranges, vec![(20, 22), (29, 36), (1, 4)]);
        merge_compact_dependency(&mut ranges, 10, 12);
        assert_eq!(ranges, vec![(20, 22), (29, 36), (1, 4), (10, 12)]);
        merge_compact_dependency(&mut ranges, 30, 32);
        assert_eq!(ranges, vec![(20, 22), (29, 36), (1, 4), (10, 12)]);
    }

    #[test]
    fn assemble_compact_filters_tests_prioritizes_core_files_and_fits_budget() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("scripts")).unwrap();
        fs::create_dir_all(dir.path().join("docs")).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("scripts/foo.test.ts"),
            "test('foo', () => { expect(1).toBe(1); });\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("scripts/build.js"),
            "console.log('build');\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("docs/arch.md"),
            "# Architecture\nCore entry details.\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/core.rs"),
            "pub fn run_core() {\n    let step = 1;\n    println!(\"{step}\");\n}\n",
        )
        .unwrap();

        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        let selections = vec![
            Selection {
                file: "scripts/foo.test.ts".into(),
                full: true,
                ..Default::default()
            },
            Selection {
                file: "scripts/build.js".into(),
                full: true,
                ..Default::default()
            },
            Selection {
                file: "docs/arch.md".into(),
                full: true,
                ..Default::default()
            },
            Selection {
                file: "src/core.rs".into(),
                symbols: vec!["run_core".into()],
                ..Default::default()
            },
        ];

        let no_tests = ws
            .assemble_compact(
                &selections,
                &[],
                CompactAssembleOptions {
                    task: "",
                    max_total_bytes: 2048,
                    want_tests: false,
                },
            )
            .unwrap();
        assert!(no_tests.text.len() <= 2048);
        assert!(!no_tests.text.contains("scripts/foo.test.ts"), "{}", no_tests.text);
        assert!(no_tests.text.contains("1|pub fn run_core()"), "{}", no_tests.text);
        let core_pos = no_tests.text.find("- src/core.rs:").unwrap();
        let docs_pos = no_tests.text.find("- docs/arch.md:").unwrap();
        let script_pos = no_tests.text.find("- scripts/build.js:").unwrap();
        assert!(core_pos < docs_pos && docs_pos < script_pos, "{}", no_tests.text);

        let with_tests = ws
            .assemble_compact(
                &selections,
                &[],
                CompactAssembleOptions {
                    task: "",
                    max_total_bytes: 2048,
                    want_tests: true,
                },
            )
            .unwrap();
        assert!(with_tests.text.contains("scripts/foo.test.ts"));
        assert!(with_tests.text.len() <= 2048);
    }
}
