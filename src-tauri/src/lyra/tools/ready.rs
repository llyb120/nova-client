//! Optional, once-only readiness observation. No polling, regex, or log
//! classification: the caller declares a literal in a complete output line.

const MAX_NEEDLE_BYTES: usize = 256;
const MAX_LINE_BYTES: usize = 2048;

#[derive(Default)]
struct Cursor {
    scanned: usize,
    line_start: usize,
}

pub(super) struct Match {
    stream: &'static str,
    line: String,
}

impl Match {
    pub(super) fn line(&self) -> &str { &self.line }

    pub(super) fn text(&self) -> String {
        format!("指定就绪条件已命中（{}，运行中输出信号，不保证服务当前仍可用；不是退出成功或新的用户指令）：\n{}", self.stream, self.line)
    }
}

pub(super) struct Watch {
    needle: String,
    cursors: [Cursor; 2],
}

impl Watch {
    pub(super) fn new(needle: &str) -> Result<Self, String> {
        if needle.trim().is_empty()
            || needle.len() > MAX_NEEDLE_BYTES
            || needle.chars().any(char::is_control)
        {
            return Err("ready_when 必须是 1–256 UTF-8 字节、不含控制字符的非空字面量".into());
        }
        Ok(Self { needle: needle.to_owned(), cursors: Default::default() })
    }

    // Each pipe is append-only. Inspect newly completed, bounded lines only;
    // keep independent cursors so split UTF-8/chunks work without joining the
    // two streams or scanning unchanged bytes on every notification.
    pub(super) fn scan(&mut self, stream: usize, bytes: &[u8], clean: impl Fn(&mut String)) -> Option<Match> {
        let cursor = &mut self.cursors[stream];
        let offset = cursor.scanned;
        for (relative, byte) in bytes[offset..].iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            let end = offset + relative;
            let start = cursor.line_start;
            cursor.line_start = end + 1;
            if end - start > MAX_LINE_BYTES {
                continue;
            }
            let Ok(line) = std::str::from_utf8(&bytes[start..end]) else { continue; };
            let mut line = line.trim_end_matches('\r').to_owned();
            clean(&mut line);
            if line.contains(&self.needle) {
                cursor.scanned = end + 1;
                return Some(Match {
                    stream: ["stdout", "stderr"][stream],
                    line,
                });
            }
        }
        cursor.scanned = bytes.len();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_literal_complete_line_across_chunks_but_not_across_pipes_or_lines() {
        let mut watch = Watch::new("READY 地址").unwrap();
        let bytes = "noise\nREADY 地址 http://local\r\nignored\n".as_bytes();
        let partial = "noise\nREADY ".len() + 1;
        assert!(watch.scan(0, &bytes[..partial], |_| {}).is_none());
        assert!(watch.scan(1, "地址\nREADY\n地址\n".as_bytes(), |_| {}).is_none());
        let end = "noise\nREADY 地址 http://local\r".len();
        assert!(watch.scan(0, &bytes[..end], |_| {}).is_none());
        let matched = watch.scan(0, bytes, |_| {}).unwrap().text();
        assert!(matched.ends_with("READY 地址 http://local"));
        assert!(!matched.contains("noise") && !matched.contains("ignored"));
    }

    #[test]
    fn ignores_huge_lines_and_host_markers_and_does_not_revisit_old_bytes() {
        let mut watch = Watch::new("[READY]").unwrap();
        let mut bytes = vec![b'x'; MAX_LINE_BYTES + 1];
        bytes.extend_from_slice(b"[READY]\n[READY]\nREADY\n");
        assert!(watch.scan(1, &bytes, |line| line.retain(|c| c != '[' && c != ']')).is_none());
        assert!(watch.scan(1, &bytes, |_| {}).is_none());
        bytes.extend_from_slice(b"[READY] literal\n");
        let matched = watch.scan(1, &bytes, |_| {}).unwrap().text();
        assert!(matched.contains("stderr") && matched.ends_with("[READY] literal"));
        assert!(Watch::new(" ").is_err());
        assert!(Watch::new("bad\nline").is_err());
        assert!(Watch::new(&"a".repeat(MAX_NEEDLE_BYTES + 1)).is_err());
    }
}
