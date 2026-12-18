//! Lyra 单文件 read：语义对齐 PI coding-agent，并为行区间 edit 增加稳定行号坐标。

use base64::Engine as _;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_MAX_LINES: usize = 2000;
const DEFAULT_MAX_BYTES: usize = 50 * 1024;
const MAX_RANGES_PER_READ: usize = 16;

fn expand_home(input: &str) -> PathBuf {
    let trimmed = input.trim_matches(|c: char| c.is_whitespace() || c == '\u{00a0}');
    let trimmed = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            let suffix = trimmed.get(2..).unwrap_or_default();
            return PathBuf::from(home).join(suffix);
        }
    }
    PathBuf::from(trimmed)
}

fn path_candidates(root: &Path, input: &str) -> Vec<PathBuf> {
    let path = expand_home(input);
    let primary = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    let mut candidates = vec![primary.clone()];
    let Some(name) = primary.file_name().and_then(|s| s.to_str()) else {
        return candidates;
    };
    let variants = [
        name.replace('’', "'").replace('‘', "'"),
        name.replace(" AM", " AM").replace(" PM", " PM"),
        name.replace(" AM", "\u{202f}AM")
            .replace(" PM", "\u{202f}PM"),
    ];
    for variant in variants {
        let candidate = primary.with_file_name(variant);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

pub(crate) fn resolve_read_path(root: &Path, input: &str) -> Result<PathBuf, String> {
    if input.trim().is_empty() {
        return Err("file path is empty".into());
    }
    let candidates = path_candidates(root, input);
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| format!("File not found: {input}"))
}

fn image_mime(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn format_size(bytes: usize) -> String {
    if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

fn numbered(lines: &[&str], start_line: usize) -> String {
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}|{}", start_line + i, line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn text_read(
    bytes: &[u8],
    offset: Option<usize>,
    limit: Option<usize>,
    line_numbers: bool,
) -> Result<Value, String> {
    let text = String::from_utf8_lossy(bytes);
    let all_lines: Vec<&str> = text.split('\n').collect();
    let total = all_lines.len();
    let start = offset.unwrap_or(1).max(1) - 1;
    if start >= total {
        return Err(format!(
            "Offset {} is beyond end of file ({total} lines total)",
            offset.unwrap_or(1)
        ));
    }

    let requested_end = limit
        .map(|n| start.saturating_add(n))
        .unwrap_or(total)
        .min(total);
    let max_end = requested_end.min(start + DEFAULT_MAX_LINES);
    let mut end = start;
    let mut content_bytes = 0usize;
    while end < max_end {
        let next = all_lines[end].as_bytes().len() + usize::from(end > start);
        if content_bytes + next > DEFAULT_MAX_BYTES {
            break;
        }
        content_bytes += next;
        end += 1;
    }

    if end == start {
        let size = all_lines[start].len();
        return Ok(json!({
            "content": format!("[Line {} is {}, exceeds {} limit. Use bash to inspect it.]", start + 1, format_size(size), format_size(DEFAULT_MAX_BYTES)),
            "truncated": true,
            "firstLineExceedsLimit": true
        }));
    }

    let selected = &all_lines[start..end];
    let mut output = if line_numbers {
        numbered(selected, start + 1)
    } else {
        selected.join("\n")
    };
    if end < total {
        let byte_limited = end < max_end;
        if limit.is_some()
            && end == requested_end
            && !byte_limited
            && requested_end <= start + DEFAULT_MAX_LINES
        {
            output.push_str(&format!(
                "\n\n[{} more lines in file. Use offset={} to continue.]",
                total - end,
                end + 1
            ));
        } else {
            let byte_note = if byte_limited {
                format!(" ({} limit)", format_size(DEFAULT_MAX_BYTES))
            } else {
                String::new()
            };
            output.push_str(&format!(
                "\n\n[Showing lines {}-{} of {}{}. Use offset={} to continue.]",
                start + 1,
                end,
                total,
                byte_note,
                end + 1
            ));
        }
    }
    Ok(json!({ "content": output }))
}

fn merge_line_ranges(ranges: &[(usize, usize)]) -> Result<Vec<(usize, usize)>, String> {
    if ranges.len() > MAX_RANGES_PER_READ {
        return Err(format!(
            "read ranges 最多支持 {MAX_RANGES_PER_READ} 段区间"
        ));
    }
    let mut sorted = Vec::with_capacity(ranges.len());
    for &(start, end) in ranges {
        if start == 0 || end == 0 {
            return Err("read ranges 行号必须从 1 开始".into());
        }
        if start > end {
            return Err(format!(
                "read ranges 区间无效：起始行 {start} 大于结束行 {end}"
            ));
        }
        sorted.push((start, end));
    }
    sorted.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
    for (s, e) in sorted {
        if let Some(last) = merged.last_mut() {
            if s <= last.1.saturating_add(1) {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    Ok(merged)
}

fn text_read_ranges(
    bytes: &[u8],
    ranges: &[(usize, usize)],
    line_numbers: bool,
) -> Result<Value, String> {
    let merged = merge_line_ranges(ranges)?;
    let text = String::from_utf8_lossy(bytes);
    let all_lines: Vec<&str> = text.split('\n').collect();
    let total = all_lines.len();
    if merged[0].0 > total {
        return Err(format!(
            "Offset {} is beyond end of file ({total} lines total)",
            merged[0].0
        ));
    }

    let mut output = String::new();
    let mut rendered: Vec<(usize, usize)> = Vec::with_capacity(merged.len());
    let mut prev_end: Option<usize> = None;
    let mut emitted_lines = 0usize;
    let mut content_bytes = 0usize;
    let mut hit_line_limit = false;
    let mut hit_byte_limit = false;

    for (r_start, r_end) in merged {
        if r_start > total {
            break;
        }
        let s_idx = r_start - 1;
        let target_end = r_end.min(total);
        let gap = prev_end
            .map(|pe| format!("\n\n... [lines {}-{} omitted] ...\n\n", pe + 1, r_start - 1))
            .unwrap_or_default();

        let mut e_idx = s_idx;
        while e_idx < target_end {
            if emitted_lines >= DEFAULT_MAX_LINES {
                hit_line_limit = true;
                break;
            }
            let gap_cost = if e_idx == s_idx { gap.len() } else { 0 };
            let line_cost = all_lines[e_idx].as_bytes().len() + usize::from(e_idx > s_idx);
            if content_bytes + gap_cost + line_cost > DEFAULT_MAX_BYTES {
                if emitted_lines == 0 && e_idx == s_idx {
                    let size = all_lines[s_idx].len();
                    return Ok(json!({
                        "content": format!(
                            "[Line {} is {}, exceeds {} limit. Use bash to inspect it.]",
                            s_idx + 1,
                            format_size(size),
                            format_size(DEFAULT_MAX_BYTES)
                        ),
                        "truncated": true,
                        "firstLineExceedsLimit": true
                    }));
                }
                hit_byte_limit = true;
                break;
            }
            content_bytes += gap_cost + line_cost;
            emitted_lines += 1;
            e_idx += 1;
        }

        if e_idx > s_idx {
            output.push_str(&gap);
            let selected = &all_lines[s_idx..e_idx];
            if line_numbers {
                output.push_str(&numbered(selected, s_idx + 1));
            } else {
                output.push_str(&selected.join("\n"));
            }
            rendered.push((s_idx + 1, e_idx));
            prev_end = Some(e_idx);
        }

        if hit_line_limit || hit_byte_limit {
            break;
        }
    }

    let slices_desc = rendered
        .iter()
        .map(|(a, b)| format!("{a}-{b}"))
        .collect::<Vec<_>>()
        .join(", ");
    if hit_byte_limit {
        output.push_str(&format!(
            "\n\n[Showing lines {slices_desc} of {total} ({} limit).]",
            format_size(DEFAULT_MAX_BYTES)
        ));
    } else if hit_line_limit {
        output.push_str(&format!(
            "\n\n[Showing lines {slices_desc} of {total} ({DEFAULT_MAX_LINES} lines limit).]"
        ));
    } else if rendered.len() > 1 || rendered.first().copied() != Some((1, total)) {
        output.push_str(&format!(
            "\n\n[Showing lines {slices_desc} of {total} total.]"
        ));
    }
    Ok(json!({ "content": output }))
}

fn read_image_if_applicable(path: &Path, bytes: Vec<u8>) -> Option<Vec<Value>> {
    let mime_type = image_mime(path)?;
    let (bytes, mime_type) = crate::lyra::bridge::fit_image(&bytes).unwrap_or((bytes, mime_type));
    Some(vec![
        json!({ "type": "text", "text": format!("Read image file [{mime_type}]") }),
        json!({ "type": "image", "data": base64::engine::general_purpose::STANDARD.encode(bytes), "mimeType": mime_type }),
    ])
}

pub fn read(
    root: &Path,
    path_arg: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    line_numbers: bool,
) -> Result<Vec<Value>, String> {
    let path = resolve_read_path(root, path_arg)?;
    let bytes = fs::read(&path).map_err(|e| format!("Failed to read {path_arg}: {e}"))?;
    if let Some(image_blocks) = read_image_if_applicable(&path, bytes.clone()) {
        return Ok(image_blocks);
    }
    let result = text_read(&bytes, offset, limit, line_numbers)?;
    Ok(vec![json!({ "type": "text", "text": result["content"] })])
}

pub fn read_ranges(
    root: &Path,
    path_arg: &str,
    ranges: &[(usize, usize)],
    line_numbers: bool,
) -> Result<Vec<Value>, String> {
    if ranges.is_empty() {
        return read(root, path_arg, None, None, line_numbers);
    }
    let path = resolve_read_path(root, path_arg)?;
    let bytes = fs::read(&path).map_err(|e| format!("Failed to read {path_arg}: {e}"))?;
    if let Some(image_blocks) = read_image_if_applicable(&path, bytes.clone()) {
        return Ok(image_blocks);
    }
    let result = text_read_ranges(&bytes, ranges, line_numbers)?;
    Ok(vec![json!({ "type": "text", "text": result["content"] })])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn numbers_lines_preserves_cr_and_reports_continuation() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"a\r\nb\r\nc\r\n").unwrap();
        let out = read(dir.path(), "a.txt", Some(2), Some(1), true).unwrap();
        assert_eq!(
            out[0]["text"],
            "2|b\r\n\n[2 more lines in file. Use offset=3 to continue.]"
        );
    }

    #[test]
    fn rejects_offset_beyond_eof() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        assert!(read(dir.path(), "a.txt", Some(3), None, true)
            .unwrap_err()
            .contains("beyond end"));
    }

    #[test]
    fn read_ranges_merges_overlapping_and_adjacent_slices_with_explicit_gap_markers() {
        let dir = tempdir().unwrap();
        let body = (1..=30)
            .map(|i| format!("line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.path().join("multi.go"), body).unwrap();

        let out = read_ranges(
            dir.path(),
            "multi.go",
            &[(20, 22), (2, 4), (4, 6), (7, 8)],
            true,
        )
        .unwrap();
        let text = out[0]["text"].as_str().unwrap();
        assert!(text.contains("2|line-2\n3|line-3\n4|line-4\n5|line-5\n6|line-6\n7|line-7\n8|line-8"));
        assert!(text.contains("... [lines 9-19 omitted] ..."));
        assert!(text.contains("20|line-20\n21|line-21\n22|line-22"));
        assert!(text.contains("[Showing lines 2-8, 20-22 of 30 total.]"));

        assert!(read_ranges(dir.path(), "multi.go", &[(9, 4)], true).is_err());
        assert!(read_ranges(dir.path(), "multi.go", &[(50, 60)], true)
            .unwrap_err()
            .contains("beyond end"));
    }
}
