//! User-selected media only. History carries a reference to a bounded snapshot, never an upload URL or base64.
use super::config::ResolvedModel;
use crate::threads::{file_uri_to_local_path, PromptImage};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{fs, io::Read, path::Path};

const FILE_BYTES: usize = 20 * 1024 * 1024;
pub(super) const REQUEST_BYTES: usize = 45 * 1024 * 1024;
const PREFIX: &str = "nova-lyra-media-";

fn media(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match Path::new(name).extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "pdf" => ("file", "application/pdf"),
        "docx" => ("file", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "xlsx" => ("file", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "pptx" => ("file", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "txt" | "log" => ("file", "text/plain"), "md" => ("file", "text/markdown"),
        "csv" => ("file", "text/csv"), "json" => ("file", "application/json"),
        "mp3" => ("audio", "audio/mpeg"), "wav" => ("audio", "audio/wav"),
        "flac" => ("audio", "audio/flac"), "ogg" => ("audio", "audio/ogg"), "m4a" => ("audio", "audio/mp4"),
        "mp4" => ("video", "video/mp4"), "mov" => ("video", "video/quicktime"), "webm" => ("video", "video/webm"),
        _ => return None,
    })
}

fn bounded_read(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit as u64 { return None; }
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty() && bytes.len() <= limit).then_some(bytes)
}

pub(super) fn capture(item: &PromptImage) -> Option<Value> {
    let name = item.name.rsplit(['/', '\\']).next()?;
    media(name)?;
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    let source = item.uri.as_deref().and_then(file_uri_to_local_path);
    let bytes = match &item.data {
        Some(data) if data.len() <= FILE_BYTES.div_ceil(3) * 4 => STANDARD.decode(data).ok()?,
        Some(_) => return None,
        None => bounded_read(Path::new(source.as_deref()?), FILE_BYTES)?,
    };
    if bytes.is_empty() || bytes.len() > FILE_BYTES { return None; }
    let mut builder = tempfile::Builder::new();
    builder.prefix(PREFIX).rand_bytes(16);
    #[cfg(unix)]
    { use std::os::unix::fs::PermissionsExt; builder.permissions(fs::Permissions::from_mode(0o700)); }
    let dir = builder.tempdir().ok()?;
    let path = dir.path().join(format!("input.{ext}"));
    fs::write(&path, bytes).ok()?;
    let key = dir.keep();
    let fallback = source.filter(|_| item.data.is_none()).unwrap_or_else(|| path.to_string_lossy().into_owned());
    Some(json!({"type":"attached_file", "text":format!("Attached file: {name} (local path; contents not sent): {fallback}"),
        "novaAttachment":{"key":key.file_name()?.to_str()?, "name":name}}))
}

// Never open a history-supplied pathname; derive it from the opaque snapshot key and a known extension.
fn payload(reference: &Value, budget: usize) -> Option<Vec<u8>> {
    let key = reference["key"].as_str()?;
    let suffix = key.strip_prefix(PREFIX)?;
    if suffix.len() != 16 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) { return None; }
    let name = reference["name"].as_str()?;
    media(name)?;
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    let dir = std::env::temp_dir().join(key);
    let path = dir.join(format!("input.{ext}"));
    if !fs::symlink_metadata(dir).ok()?.is_dir() || !fs::symlink_metadata(&path).ok()?.is_file() { return None; }
    bounded_read(&path, FILE_BYTES.min(budget))
}

/// Recover only captured user blocks from the bound same-session task.
pub(super) fn advisor_prompt_image(block:&Value,remaining:&mut usize)->Option<PromptImage>{
    if block["type"]=="image"{
        let mime=block["mimeType"].as_str()?.to_owned();
        if !mime.starts_with("image/"){return None;}
        let data=block["data"].as_str()?;
        if data.len()>remaining.div_ceil(3)*4{return None;}
        let bytes=STANDARD.decode(data).ok()?;
        if bytes.is_empty()||bytes.len()>*remaining{return None;}
        *remaining-=bytes.len();
        return Some(PromptImage{name:"reference-image".into(),mime_type:mime,uri:None,data:Some(data.to_owned()),size:Some(bytes.len() as u64)});
    }
    let reference=block.get("novaAttachment")?;
    let name=reference["name"].as_str()?;
    let (_,mime)=media(name)?;
    let bytes=payload(reference,*remaining)?;
    *remaining-=bytes.len();
    Some(PromptImage{name:name.to_owned(),mime_type:mime.into(),uri:None,data:Some(STANDARD.encode(&bytes)),size:Some(bytes.len() as u64)})
}

pub(super) fn text_or_native(block: &Value, model: &ResolvedModel, remaining: &mut usize, protocol: &str) -> Value {
    let mut native = || -> Option<Value> {
        let reference = block.get("novaAttachment")?;
        let name = reference["name"].as_str()?;
        let (kind, mime) = media(name)?;
        let pdf = mime == "application/pdf";
        if model.api != protocol || !model.input_modalities.iter().any(|m| m == kind || (pdf && m == "pdf")) { return None; }
        let mimo = kind == "audio" && reqwest::Url::parse(&model.base_url).ok()
            .is_some_and(|u| u.host_str() == Some("api.xiaomimimo.com"));
        let form = match (protocol, kind) {
            ("openai-completions", "file") if pdf => "file",
            ("openai-responses", "file") => "input_file",
            ("anthropic-messages", "file") if pdf => "document",
            ("openai-completions", "audio") if mimo || matches!(mime, "audio/wav" | "audio/mpeg") => "input_audio",
            ("openai-completions", "video") => "video_url", // Multimodal gateway extension, not a GPT video API.
            _ => return None,
        };
        let bytes = payload(reference, *remaining)?;
        *remaining -= bytes.len();
        let data = STANDARD.encode(bytes);
        let url = || format!("data:{mime};base64,{data}");
        Some(match form {
            "file" => json!({"type":form,"file":{"filename":name,"file_data":url()}}),
            "input_file" => json!({"type":form,"filename":name,"file_data":url()}),
            "document" => json!({"type":form,"source":{"type":"base64","media_type":mime,"data":data}}),
            "input_audio" if mimo => json!({"type":form,"input_audio":{"data":url()}}),
            "input_audio" => json!({"type":form,"input_audio":{"format":if mime == "audio/wav" {"wav"} else {"mp3"},"data":data}}),
            _ => json!({"type":form,"video_url":{"url":url()}}),
        })
    };
    native().unwrap_or_else(|| json!({"type":if protocol == "openai-responses" {"input_text"} else {"text"},
        "text":block["text"].as_str().unwrap_or_default()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::config::resolve_model;

    #[test]
    fn media_snapshots_follow_current_protocol_and_capabilities() {
        for (name, kind, protocol, expected) in [
            ("a.pdf","file","openai-completions","file"), ("a.pdf","pdf","anthropic-messages","document"),
            ("a.docx","file","openai-responses","input_file"), ("a.docx","file","openai-completions","text"),
            ("a.wav","audio","openai-completions","input_audio"), ("a.mp4","video","openai-completions","video_url"),
            ("a.mp4","video","openai-responses","input_text"), ("a.pdf","image","openai-responses","input_text"),
        ] {
            let fixture = PromptImage { name:name.into(), mime_type:"application/octet-stream".into(), data:Some("YWJj".into()), uri:None,size:None };
            let part = capture(&fixture).unwrap();
            let (_, blocks) = crate::lyra::bridge::prompt_input(&[part]);
            let model = resolve_model(&json!({"provider":{"p":{"api":protocol,"options":{"baseURL":"https://example.test/v1"},
                "models":{"m":{"modalities":{"input":["text",kind]}}}}}}),Some("p/m"),&Default::default()).unwrap().model;
            let mut budget = 3;
            let wire = text_or_native(&blocks[0], &model, &mut budget, protocol);
            assert_eq!(wire["type"],expected);
            assert_eq!(wire.to_string().contains("YWJj"), !expected.ends_with("text"));
            assert!(!text_or_native(&blocks[0], &model, &mut 0, protocol).to_string().contains("YWJj"));
            fs::remove_dir_all(std::env::temp_dir().join(blocks[0]["novaAttachment"]["key"].as_str().unwrap())).unwrap();
            assert!(text_or_native(&blocks[0], &model, &mut 3, protocol)["text"].is_string());
        }
        assert!(payload(&json!({"name":"x.pdf","key":"../../other"}),100).is_none());
    }
}
