//! Learn only from paired, completed receipts. Neither arbitrary CLI output
//! nor text from a repository is a source of instructions.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub(super) enum Fact {
    Vet,
    Glob,
    OptionSyntax,
    Generated,
    PairedTests,
}

impl Fact {
    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Vet => "本项目曾遇到 vet 阻断。若同一诊断仍在，可用 go test -vet=off <目标包> 隔离测试，同时保留正常 vet 检查并单列结果。",
            Self::Glob => "此环境曾拒绝通配符路径。可用 rg -n -g '*.扩展名' <模式> <目录> 过滤文件。",
            Self::OptionSyntax => "本环境曾有命令行选项不兼容，使用前核对当前版本支持的参数。",
            Self::Generated => "遇到生成文件时，先核对模板和生成规则，再分别检查源码构建与产物测试。",
            Self::PairedTests => "本项目实现与测试曾按同名文件配对，可一并定位。",
        }
    }
}

#[derive(Default)]
pub(super) struct Observations {
    vet: BTreeSet<String>,
    glob: Option<String>,
    unsupported: Option<(String, String)>,
    files: BTreeMap<String, u8>,
}

fn packages(cmd: &str) -> BTreeSet<String> {
    cmd.split_whitespace()
        .filter_map(|w| {
            let path = w.strip_prefix("./")?.trim_end_matches('/');
            (!path.is_empty()
                && path.split('/').all(|p| {
                    !p.is_empty()
                        && !p.starts_with('.')
                        && p.chars().all(|c| c.is_alphanumeric() || "_-.".contains(c))
                }))
            .then(|| hash(path))
        })
        .take(12)
        .collect()
}

// Only corresponding basenames count, never an arbitrary temporal neighbor.
impl Observations {
    pub(super) fn opened(&mut self, lesson: &mut Lesson, path: &str) {
        let Some((base, _)) = path.rsplit('/').next().unwrap_or(path).rsplit_once('.') else {
            return;
        };
        let (stem, kind) = [
            ("_test", 2),
            (".test", 2),
            (".spec", 2),
            ("Test", 2),
            ("_gen", 4),
            (".generated", 4),
            (".gox", 8),
            (".template", 8),
            (".proto", 8),
        ]
        .into_iter()
        .find_map(|(end, kind)| base.strip_suffix(end).map(|s| (s, kind)))
        .unwrap_or((base, 1));
        if stem.len() < 3 || self.files.len() >= 64 {
            return;
        }
        let flag = self.files.entry(hash(stem)).or_default();
        *flag |= kind;
        if *flag & 3 == 3 {
            lesson.facts.insert((Fact::PairedTests, String::new()));
        }
        if *flag & 12 == 12 {
            lesson.facts.insert((Fact::Generated, String::new()));
        }
    }

    pub(super) fn shell(&mut self, lesson: &mut Lesson, command: &str, ok: bool, content: &Value) {
        let mut cmd = command.trim();
        // Ignore a simple environment assignment when identifying a tool.
        if let Some((env, tail)) = cmd.split_once(';') {
            if env.starts_with("$env:") && env.contains('=') && !env.contains(['|', '&', '\n']) {
                cmd = tail.trim();
            }
        }
        // A literal check-ignore target must also appear in a real rule
        // receipt. This only classifies a previously opened sibling.
        for segment in cmd.split(';').take(12) {
            if let Some(target) = segment.trim().strip_prefix("git check-ignore -v ") {
                if target.len() <= 240
                    && !sensitive(target)
                    && target
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._/-".contains(c))
                    && text_content(content).lines().any(|row| {
                        row.starts_with(".gitignore:")
                            && row.split_once('\t').is_some_and(|v| v.1 == target)
                    })
                {
                    self.opened(lesson, target);
                }
            }
        }
        // Unframed success cannot be attributed to any particular prefix.
        if cmd.contains([';', '\n', '\r', '`']) || cmd.replace("2>&1", "").contains('&') {
            return;
        }
        self.framed(lesson, cmd, ok, content);
    }

    pub(super) fn framed(&mut self, lesson: &mut Lesson, command: &str, ok: bool, content: &Value) {
        let mut cmd = command.trim();
        if let Some((producer, filter)) = cmd.rsplit_once('|') {
            if filter.trim().starts_with("Select-Object ") {
                cmd = producer.trim();
            }
            let mut quote = None;
            for ch in cmd.chars() {
                match quote {
                    Some(q) if ch == q => quote = None,
                    None if matches!(ch, '\'' | '"') => quote = Some(ch),
                    None if ch == '|' => return,
                    _ => {}
                }
            }
            if quote.is_some() {
                return;
            }
        }
        let Some(exe) = cmd.split_whitespace().next() else {
            return;
        };
        if ok {
            if let Some(step) = Stage::shell(cmd) {
                lesson.record(step);
            }
        }
        if cmd.starts_with("go test ") {
            let dirs = packages(cmd);
            let reduced = cmd.split_whitespace().any(|w| w == "-vet=off");
            if ok && reduced && !self.vet.is_disjoint(&dirs) {
                for key in self.vet.intersection(&dirs) {
                    lesson.facts.insert((Fact::Vet, key.clone()));
                }
                self.vet.clear();
            } else if !reduced && ok {
                for key in &dirs {
                    lesson.facts.remove(&(Fact::Vet, key.clone()));
                    lesson.cleared.insert((Fact::Vet, key.clone()));
                    self.vet.remove(key);
                }
                if dirs.len() == 1 && lesson.packages.len() < 16 {
                    lesson.packages.extend(dirs);
                }
            } else if !ok && !reduced {
                let output = text_content(content);
                if output.contains("possible Printf formatting directive")
                    || output.contains("go vet:")
                    || output.contains("vet: ")
                {
                    self.vet = dirs;
                }
            }
        }
        if exe == "rg" {
            let filtered = cmd.split_whitespace().any(|w| matches!(w, "-g" | "--glob"));
            if let Some(pattern) = cmd.split_whitespace().find(|x| x.contains('*')) {
                let pattern = hash(pattern.trim_matches(['\'', '"']));
                if ok && filtered && self.glob.as_ref() == Some(&pattern) {
                    lesson.facts.insert((Fact::Glob, String::new()));
                    self.glob = None;
                } else if !filtered && ok {
                    lesson.facts.remove(&(Fact::Glob, String::new()));
                    lesson.cleared.insert((Fact::Glob, String::new()));
                    self.glob = None;
                } else if !filtered && !ok {
                    let output = text_content(content);
                    if output.contains("os error 123")
                        || output.contains("No such file or directory")
                    {
                        self.glob = Some(pattern);
                    }
                }
            }
        }
        let family = hash(exe);
        if ok {
            for flag in cmd
                .split_whitespace()
                .filter(|w| w.starts_with("--") && w.len() > 2)
                .take(6)
            {
                let key = (Fact::OptionSyntax, hash(&format!("{family}{}", hash(flag))));
                lesson.facts.remove(&key);
                lesson.cleared.insert(key);
            }
        }
        if !ok {
            let output = text_content(content);
            if let Some(flag) = cmd
                .split_whitespace()
                .find(|w| w.starts_with("--") && w.len() > 2 && output.contains(*w))
            {
                if [
                    "unknown option",
                    "unrecognized option",
                    "unexpected argument",
                    "unknown flag",
                ]
                .iter()
                .any(|p| output.contains(p))
                {
                    self.unsupported = Some((family, hash(flag)));
                }
            }
        } else if self.unsupported.as_ref().is_some_and(|(tool, flag)| {
            *tool == family && !cmd.split_whitespace().any(|w| hash(w) == *flag)
        }) {
            if let Some((exe, flag)) = self.unsupported.take() {
                lesson
                    .facts
                    .insert((Fact::OptionSyntax, hash(&format!("{exe}{flag}"))));
            }
        }
    }
}
