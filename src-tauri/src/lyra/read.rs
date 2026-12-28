//! Lyra 单文件 read：语义对齐 PI coding-agent，并为行区间 edit 增加稳定行号坐标。

use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DEFAULT_MAX_LINES: usize = 2000;
const DEFAULT_MAX_BYTES: usize = 50 * 1024;
const MAX_RANGES_PER_READ: usize = 16;
const BOUNDED_WORKSPACE_MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn bounded_workspace_path_allowed(input: &str) -> bool {
    // Use exact ordinary relative paths; no home expansion, link following,
    // Windows alternate streams/devices or fallback filename substitutions.
    !input.is_empty()
        && input == input.trim()
        && !input.contains(['\\', ':', '\0'])
        && input.split('/').all(|segment| {
            if segment.is_empty()
                || segment.starts_with('.')
                || segment.ends_with(['.', ' '])
                || segment.chars().any(char::is_control)
            {
                return false;
            }
            let stem = segment
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            !matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| {
                    matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
        })
}

#[cfg(test)]
fn open_scoped(root: &Path, input: &str) -> Result<cap_std::fs::File, String> {
    let dir=cap_std::fs::Dir::open_ambient_dir(root,cap_std::ambient_authority())
        .map_err(|_| "受限工作区读取无法打开工作区".to_string())?;
    open_scoped_from(&dir,input)
}

fn open_scoped_from(root: &cap_std::fs::Dir, input: &str) -> Result<cap_std::fs::File, String> {
    #[cfg(unix)]
    use cap_fs_ext::OpenOptionsSyncExt as _;
    use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
    use cap_std::fs::OpenOptions;

    if !bounded_workspace_path_allowed(input) {
        return Err("受限工作区读取仅限普通工作区相对路径。".into());
    }
    let deny = |_| "受限工作区读取无法打开受限工作区文件。".to_string();
    let mut dir = root.try_clone().map_err(deny)?;
    let device = dir.dir_metadata().map_err(deny)?.dev();
    let mut segments = input.rsplitn(2, '/');
    let name = segments.next().unwrap();
    if let Some(parents) = segments.next() {
        for parent in parents.split('/') {
            dir = dir.open_dir_nofollow(parent).map_err(deny)?;
        }
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.nonblock(true); // Never block opening a FIFO swapped into this path.
    let file = dir.open_with(name, &options).map_err(deny)?;
    let metadata = file.metadata().map_err(deny)?;
    if !metadata.is_file() {
        return Err("受限工作区读取只允许普通文件。".into());
    }
    if metadata.nlink() != 1 || metadata.dev() != device {
        return Err("受限工作区读取不跟随硬链接或跨设备挂载。".into());
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) fn read_bounded_workspace(
    root: &Path,
    input: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    ranges: Option<&[(usize, usize)]>,
) -> Result<Vec<Value>, String> {
    use std::io::Read as _;
    let deny = |_| "受限工作区读取无法打开受限工作区文件。".to_string();
    let file = open_scoped(root, input)?;
    let metadata = file.metadata().map_err(deny)?;
    let too_big = || "受限工作区读取上限为 4 MiB；请缩小输入或使用正常工具调用。".to_string();
    if metadata.len() > BOUNDED_WORKSPACE_MAX_BYTES {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    file.take(BOUNDED_WORKSPACE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(deny)?;
    if bytes.len() as u64 > BOUNDED_WORKSPACE_MAX_BYTES {
        return Err(too_big());
    }
    if image_mime(Path::new(input)).is_some() {
        if let Ok(reader) =
            image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()
        {
            if let Ok((w, h)) = reader.into_dimensions() {
                if u64::from(w) * u64::from(h) > 16_000_000 {
                    return Err("受限工作区读取的图像超过 1600 万像素；请用正常工具调用。".into());
                }
            }
        }
    }
    decode(Path::new(input), bytes, true, offset, limit, ranges)
}

// P1 is a typed feedback only for a small complete JSON source and a
// subsequent explicit native read; it is not a new model-frame protocol.
const CTF_JSON_MAX_BYTES: u64 = 8 * 1024;

#[derive(Clone)]
pub(crate) struct CtfJsonReadProof {
    cwd: PathBuf,
    root: Arc<cap_std::fs::Dir>,
    source: String,
    target: String,
    rendered_sha256: [u8;32],
}
impl CtfJsonReadProof {
    pub(crate) fn target(&self) -> &str { &self.target }
    pub(crate) fn confirms(&self,cwd:&Path,source:&str,content:&[Value])->bool {
        self.cwd.as_path()==cwd && self.source==source && content.len()==1
            && content[0]["type"]=="text"
            && content[0]["text"].as_str().is_some_and(|text| {
                let digest:[u8;32]=Sha256::digest(text.as_bytes()).into();
                digest==self.rendered_sha256
            })
    }
    pub(super) fn read_target(&self,cwd:&Path,path:&str)->Result<Vec<Value>,String> {
        use std::io::Read as _;
        if self.cwd.as_path()!=cwd || self.target!=path || image_mime(Path::new(path)).is_some() {
            return Err("CTF JSON 依赖读取无法证明工作区或文本目标".into());
        }
        let file=open_scoped_from(&self.root,path)?;
        let err=|_|"CTF JSON 依赖读取未完成".to_string();
        if file.metadata().map_err(err)?.len()>BOUNDED_WORKSPACE_MAX_BYTES {
            return Err("CTF JSON 依赖读取超过受限文件大小".into());
        }
        let mut bytes=Vec::new();
        file.take(BOUNDED_WORKSPACE_MAX_BYTES+1).read_to_end(&mut bytes).map_err(err)?;
        if bytes.len() as u64>BOUNDED_WORKSPACE_MAX_BYTES {
            return Err("CTF JSON 依赖读取超过受限文件大小".into());
        }
        decode(Path::new(path),bytes,true,None,None,None)
    }
}

tokio::task_local! {
    static CTF_JSON_CAPTURE: std::sync::Mutex<Option<CtfJsonReadProof>>;
    static CTF_JSON_TARGET: CtfJsonReadProof;
}

pub(crate) async fn capture_ctf_json<T>(enabled:bool,work:impl std::future::Future<Output=T>)->(T,Option<CtfJsonReadProof>) {
    if !enabled { return (work.await,None); }
    CTF_JSON_CAPTURE.scope(std::sync::Mutex::new(None),async {
        let result=work.await;
        let proof=CTF_JSON_CAPTURE.with(|slot|slot.lock().ok().and_then(|mut value|value.take()));
        (result,proof)
    }).await
}
pub(super) fn ctf_json_capture_active()->bool { CTF_JSON_CAPTURE.try_with(|_|()).is_ok() }
pub(super) fn record_ctf_json(proof:CtfJsonReadProof) {
    let _=CTF_JSON_CAPTURE.try_with(|slot| { if let Ok(mut value)=slot.lock(){*value=Some(proof);} });
}
pub(crate) async fn with_ctf_json_target<T>(proof:CtfJsonReadProof,work:impl std::future::Future<Output=T>)->T {
    CTF_JSON_TARGET.scope(proof,work).await
}
pub(super) fn ctf_json_target()->Option<CtfJsonReadProof> {
    CTF_JSON_TARGET.try_with(|proof|proof.clone()).ok()
}

fn ctf_json_plain_path(path: &str) -> bool {
    // Ordinary read supports @alias and home expansion. A typed capability
    // must never silently reinterpret either as a different literal filename.
    !path.starts_with(['@', '~']) && bounded_workspace_path_allowed(path)
}
pub(crate) fn ctf_json_source_candidate(args:&Value)->bool {
    args.as_object().is_some_and(|fields| fields.len()==1)
        && args["path"].as_str().is_some_and(|path| ctf_json_plain_path(path)
            && Path::new(path).extension().and_then(|v|v.to_str()).is_some_and(|extension|extension.eq_ignore_ascii_case("json")))
}

// Strict JSON parser: a duplicate key anywhere, invalid UTF-8 or trailing
// input never mints a typed path. Only the top-level path string is retained.
struct UniqueJson(Value);
impl<'de> serde::Deserialize<'de> for UniqueJson {
    fn deserialize<D:serde::Deserializer<'de>>(d:D)->Result<Self,D::Error> {
        use serde::de::{Error,MapAccess,SeqAccess,Visitor};
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value=UniqueJson;
            fn expecting(&self,f:&mut std::fmt::Formatter)->std::fmt::Result {f.write_str("JSON value with unique keys")}
            fn visit_bool<E:Error>(self,v:bool)->Result<UniqueJson,E>{Ok(UniqueJson(Value::Bool(v)))}
            fn visit_i64<E:Error>(self,v:i64)->Result<UniqueJson,E>{Ok(UniqueJson(json!(v)))}
            fn visit_u64<E:Error>(self,v:u64)->Result<UniqueJson,E>{Ok(UniqueJson(json!(v)))}
            fn visit_f64<E:Error>(self,v:f64)->Result<UniqueJson,E>{
                serde_json::Number::from_f64(v).map(|n|UniqueJson(Value::Number(n))).ok_or_else(||E::custom("non-finite number"))
            }
            fn visit_str<E:Error>(self,v:&str)->Result<UniqueJson,E>{Ok(UniqueJson(Value::String(v.to_owned())))}
            fn visit_string<E:Error>(self,v:String)->Result<UniqueJson,E>{Ok(UniqueJson(Value::String(v)))}
            fn visit_none<E:Error>(self)->Result<UniqueJson,E>{Ok(UniqueJson(Value::Null))}
            fn visit_unit<E:Error>(self)->Result<UniqueJson,E>{Ok(UniqueJson(Value::Null))}
            fn visit_seq<A:SeqAccess<'de>>(self,mut seq:A)->Result<UniqueJson,A::Error>{
                let mut values=Vec::new(); while let Some(value)=seq.next_element::<UniqueJson>()?{values.push(value.0);}
                Ok(UniqueJson(Value::Array(values)))
            }
            fn visit_map<A:MapAccess<'de>>(self,mut map:A)->Result<UniqueJson,A::Error>{
                let mut out=serde_json::Map::new();
                while let Some(key)=map.next_key::<String>()?{
                    if out.contains_key(&key){return Err(A::Error::custom("duplicate JSON key"));}
                    out.insert(key,map.next_value::<UniqueJson>()?.0);
                }
                Ok(UniqueJson(Value::Object(out)))
            }
        }
        d.deserialize_any(Unique)
    }
}

pub(super) fn read_ctf_json_source(root:&Path,path:&str)->Result<(Vec<Value>,Option<CtfJsonReadProof>),String> {
    use std::io::Read as _;
    // Fall back to the existing ordinary read ONLY for the source if strict
    // proof is unavailable. This never grants a dependent target read.
    let ordinary=||read(root,path,None,None,true).map(|content|(content,None));
    let Ok(dir)=cap_std::fs::Dir::open_ambient_dir(root,cap_std::ambient_authority()) else{return ordinary();};
    let Ok(file)=open_scoped_from(&dir,path) else{return ordinary();};
    if file.metadata().ok().is_none_or(|meta|meta.len()>CTF_JSON_MAX_BYTES){return ordinary();}
    let mut bytes=Vec::new();
    if file.take(CTF_JSON_MAX_BYTES+1).read_to_end(&mut bytes).is_err() || bytes.len() as u64>CTF_JSON_MAX_BYTES {return ordinary();}
    let parsed=std::str::from_utf8(&bytes).ok().filter(|text|text.split('\n').count()<=DEFAULT_MAX_LINES)
        .and_then(|_|serde_json::from_slice::<UniqueJson>(&bytes).ok())
        .and_then(|value|value.0.get("path").and_then(Value::as_str).filter(|target|ctf_json_plain_path(target)).map(str::to_owned));
    let content=decode(Path::new(path),bytes,true,None,None,None)?;
    let proof=parsed.and_then(|target|{
        let text=content.first()?.get("text")?.as_str()?;
        if content.len()!=1 || text.len()>crate::lyra::prompt::TOOL_OUTPUT_CONTEXT_MAX_BYTES{return None;}
        Some(CtfJsonReadProof{cwd:root.to_owned(),root:Arc::new(dir),source:path.to_owned(),target,rendered_sha256:Sha256::digest(text.as_bytes()).into()})
    });
    Ok((content,proof))
}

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
        return Err(format!("read ranges 最多支持 {MAX_RANGES_PER_READ} 段区间"));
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
    decode(&path, bytes, line_numbers, offset, limit, None)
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
    decode(&path, bytes, line_numbers, None, None, Some(ranges))
}

fn decode(
    path: &Path,
    bytes: Vec<u8>,
    line_numbers: bool,
    offset: Option<usize>,
    limit: Option<usize>,
    ranges: Option<&[(usize, usize)]>,
) -> Result<Vec<Value>, String> {
    if image_mime(path).is_some() {
        return Ok(read_image_if_applicable(path, bytes).expect("image extension already checked"));
    }
    let result = if let Some(ranges) = ranges.filter(|r| !r.is_empty()) {
        text_read_ranges(&bytes, ranges, line_numbers)?
    } else {
        text_read(&bytes, offset, limit, line_numbers)?
    };
    Ok(vec![json!({ "type": "text", "text": result["content"] })])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_workspace_read_preserves_existing_text_ranges_offsets_and_images() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/fixture.txt"),
            "first\nsecond\nthird\nfourth\n",
        )
        .unwrap();
        let root = dir.path();
        let path = "src/fixture.txt";
        assert_eq!(
            read_bounded_workspace(root, path, Some(2), Some(2), None).unwrap(),
            read(root, path, Some(2), Some(2), true).unwrap()
        );
        let ranges = [(1, 1), (3, 3)];
        assert_eq!(
            read_bounded_workspace(root, path, None, None, Some(&ranges)).unwrap(),
            read_ranges(root, path, &ranges, true).unwrap()
        );
        image::RgbImage::new(2, 2)
            .save(root.join("pixel.png"))
            .unwrap();
        assert_eq!(
            read_bounded_workspace(root, "pixel.png", None, None, None).unwrap(),
            read(root, "pixel.png", None, None, true).unwrap()
        );
    }

    #[test]
    fn bounded_workspace_read_rejects_non_plain_paths_and_over_length() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [
            "",
            "/etc/passwd",
            " ../fixture",
            "src/../fixture",
            "src/./fixture",
            "src//fixture",
            "src/.fixture",
            ".env",
            "a:b",
            "a\\b",
            "NUL.txt",
            "COM¹.log",
            "LPT9.txt",
            "bin /a",
        ] {
            assert!(!bounded_workspace_path_allowed(path), "{path:?}");
            assert!(read_bounded_workspace(root, path, None, None, None).is_err());
        }
        let big = fs::File::create(root.join("big.txt")).unwrap();
        big.set_len(BOUNDED_WORKSPACE_MAX_BYTES + 1).unwrap();
        assert!(read_bounded_workspace(root, "big.txt", None, None, None)
            .unwrap_err()
            .contains("4 MiB"));
        assert!(read_bounded_workspace(root, "directory", None, None, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn bounded_workspace_read_never_follows_replaced_files_or_directories_outside() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("fixture.txt"), "outside sentinel").unwrap();
        fs::write(root.join("fixture.txt"), "inside sentinel").unwrap();
        assert!(read_bounded_workspace(&root, "fixture.txt", None, None, None).is_ok());

        // Same authorized lexical input, but the object was replaced after approval.
        fs::remove_file(root.join("fixture.txt")).unwrap();
        symlink(outside.join("fixture.txt"), root.join("fixture.txt")).unwrap();
        symlink(&outside, root.join("linkdir")).unwrap();
        fs::hard_link(outside.join("fixture.txt"), root.join("hard.txt")).unwrap();
        for path in ["fixture.txt", "linkdir/fixture.txt", "hard.txt"] {
            assert!(bounded_workspace_path_allowed(path));
            assert!(
                read_bounded_workspace(&root, path, None, None, None).is_err(),
                "{path}"
            );
        }
    }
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
        assert!(
            text.contains("2|line-2\n3|line-3\n4|line-4\n5|line-5\n6|line-6\n7|line-7\n8|line-8")
        );
        assert!(text.contains("... [lines 9-19 omitted] ..."));
        assert!(text.contains("20|line-20\n21|line-21\n22|line-22"));
        assert!(text.contains("[Showing lines 2-8, 20-22 of 30 total.]"));

        assert!(read_ranges(dir.path(), "multi.go", &[(9, 4)], true).is_err());
        assert!(read_ranges(dir.path(), "multi.go", &[(50, 60)], true)
            .unwrap_err()
            .contains("beyond end"));
    }
}
