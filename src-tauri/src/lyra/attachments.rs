//! User-selected media only. History carries a reference to a bounded snapshot, never an upload URL or base64.
use super::config::ResolvedModel;
use crate::threads::{file_uri_to_local_path, PromptImage};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest,Sha256};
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
        "html" | "htm" => ("file", "text/html"),
        "temp" if name.to_ascii_lowercase().ends_with(".html.temp") || name.to_ascii_lowercase().ends_with(".htm.temp") => ("file", "text/html"),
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
    let digest=format!("{:x}",Sha256::digest(&bytes));
    fs::write(&path, bytes).ok()?;
    let key = dir.keep();
    let fallback = source.filter(|_| item.data.is_none()).unwrap_or_else(|| path.to_string_lossy().into_owned());
    Some(json!({"type":"attached_file", "text":format!("Attached file: {name} (local path; contents not sent): {fallback}"),
        "novaAttachment":{"key":key.file_name()?.to_str()?, "name":name, "readPath":fallback,"sha256":digest}}))
}

/// Match only the displayed path of a trusted, source-bound attachment.
pub(super) fn capture_read_path(block: &Value) -> Option<&str> {
    let reference=block.get("novaAttachment")?;
    if let Some(path)=reference["readPath"].as_str(){return Some(path);}
    let name=reference["name"].as_str()?;
    let prefix=format!("Attached file: {name} (local path; contents not sent): ");
    block["text"].as_str()?.strip_prefix(&prefix)
}
pub(super) fn same_attachment_path(a:&str,b:&str)->bool{
    if a==b{return true;}
    // Windows drive paths may use either separator as displayed by the frontend.
    let drive=|s:&str|s.as_bytes().get(1)==Some(&b':')&&s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    drive(a)&&drive(b)&&a.replace('\\',"/").eq_ignore_ascii_case(&b.replace('\\',"/"))
}
/// Never reopen the selected external source or a caller-supplied path.
/// A conflicting duplicate path is not an authority to choose unknown bytes.
pub(super) fn captured_text(blocks:&[&Value],path:&str)->Option<Result<(String,Vec<u8>),String>>{
    let mut found:Option<&Value>=None;
    for block in blocks{
        if !capture_read_path(block).is_some_and(|p|same_attachment_path(p,path)){continue;}
        if let Some(previous)=found{
            if previous["novaAttachment"]!=block["novaAttachment"]{return Some(Err("同一路径关联多份附件快照，请明确选择当前资料".into()));}
        }
        found=Some(block);
    }
    let reference=found?.get("novaAttachment")?;
    let result=(||{
        // Legacy media remains available through the old provider path, but
        // a new "original snapshot" read needs an exact host-selected path and
        // capture-time fingerprint. A prose path is not such a receipt.
        if !reference["readPath"].as_str().is_some_and(|p|same_attachment_path(p,path))
            ||!reference["sha256"].as_str().is_some_and(|h|h.len()==64&&h.bytes().all(|b|b.is_ascii_hexdigit())){
            return Err("此旧附件缺少原件快照指纹或路径凭据，请重新附上完整当前资料".into());
        }
        let name=reference["name"].as_str().ok_or("无法核实原附件名称")?;
        let (_,mime)=media(name).ok_or("附件类型未获支持")?;
        if !mime.starts_with("text/")&&mime!="application/json"{return Err("此附件不是可通过 read 读取的文本；请使用附件本身或相应工具".into());}
        let bytes=payload(reference,FILE_BYTES).ok_or("已授权附件快照缺失或超出读取上限，请重新附上该文件")?;
        Ok((name.to_owned(),bytes))
    })();
    Some(result)
}

// Never open a history-supplied pathname; derive it from the opaque snapshot key and a known extension.
fn payload(reference: &Value, budget: usize) -> Option<Vec<u8>> {
    let key = reference["key"].as_str()?;
    let suffix = key.strip_prefix(PREFIX)?;
    if suffix.len() != 16 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) { return None; }
    let name = reference["name"].as_str()?;
    media(name)?;
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    // Never follow replacement symlinks/reparse points between inspecting
    // the snapshot and opening it. The original source is not read here.
    use cap_fs_ext::{DirExt,FollowSymlinks,OpenOptionsFollowExt,MetadataExt};
    #[cfg(unix)] use cap_fs_ext::OpenOptionsSyncExt as _;
    let base=cap_std::fs::Dir::open_ambient_dir(std::env::temp_dir(),cap_std::ambient_authority()).ok()?;
    let dir=base.open_dir_nofollow(key).ok()?;
    let mut opts=cap_std::fs::OpenOptions::new();opts.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)] opts.nonblock(true);
    let file=dir.open_with(format!("input.{ext}"),&opts).ok()?;
    let meta=file.metadata().ok()?;
    let max=FILE_BYTES.min(budget);
    if !meta.is_file()||meta.nlink()!=1||meta.dev()!=dir.dir_metadata().ok()?.dev()||meta.len()>max as u64{return None;}
    let mut bytes=Vec::new();file.take(max as u64+1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty()||bytes.len()>max{return None;}
    if let Some(digest)=reference["sha256"].as_str(){if digest!=format!("{:x}",Sha256::digest(&bytes)){return None;}}
    Some(bytes)
}

/// The ACP binary resource is exactly the user's captured PDF, not a
/// read of the displayed original pathname. Never synthesize a resource
/// from an arbitrary tool result, a legacy missing digest or a local link.
pub(super) fn acp_pdf_resource(block:&Value)->Result<Option<Value>,String>{
    let Some(reference)=block.get("novaAttachment") else{return Ok(None)};
    let Some(name)=reference["name"].as_str() else{return Ok(None)};
    if !media(name).is_some_and(|(_,mime)|mime=="application/pdf"){return Ok(None);}
    let fingerprint=reference["sha256"].as_str().filter(|h|h.len()==64&&h.bytes().all(|b|b.is_ascii_hexdigit()))
        .ok_or("PDF 附件缺少原件快照指纹，请重新附上该文件。")?;
    if !reference["readPath"].as_str().is_some_and(|p|!p.is_empty()){
        return Err("PDF 附件缺少原件快照路径凭据，请重新附上该文件。".into());
    }
    let bytes=payload(reference,FILE_BYTES).ok_or("PDF 原件快照已缺失、变化或超出附件上限，请重新附上完整文件。")?;
    Ok(Some(json!({"type":"resource","resource":{
        "uri":format!("nova-attachment://sha256/{fingerprint}"),
        "mimeType":"application/pdf","blob":STANDARD.encode(bytes)}})))
}
pub(super) fn is_pdf_attachment(block:&Value)->bool{
    block["novaAttachment"]["name"].as_str().and_then(media).is_some_and(|(_,mime)|mime=="application/pdf")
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
    fn exact_snapshot_text_requires_capture_time_digest_and_path_but_legacy_media_still_works(){
        let item=PromptImage{name:"example.html.temp".into(),mime_type:"text/html".into(),data:Some("YWJj".into()),uri:None,size:None};
        let part=capture(&item).unwrap();
        let path=part["novaAttachment"]["readPath"].as_str().unwrap();
        let key=part["novaAttachment"]["key"].as_str().unwrap();
        let snap=std::env::temp_dir().join(key);
        assert_eq!(captured_text(&[&part],path).unwrap().unwrap().1,b"abc");
        let mut no_hash=part.clone();
        no_hash["novaAttachment"].as_object_mut().unwrap().remove("sha256");
        assert!(captured_text(&[&no_hash],path).unwrap().is_err());
        let mut no_path=part.clone();
        no_path["novaAttachment"].as_object_mut().unwrap().remove("readPath");
        assert!(captured_text(&[&no_path],path).unwrap().is_err());
        let mut legacy=no_hash;
        legacy["novaAttachment"].as_object_mut().unwrap().remove("readPath");
        assert!(captured_text(&[&legacy],path).unwrap().is_err());
        // Existing media compatibility is deliberate; only the new verified
        // text-read surface refuses to call this old reference an exact original.
        assert_eq!(advisor_prompt_image(&legacy,&mut 3).unwrap().data.as_deref(),Some("YWJj"));
        fs::write(snap.join("input.temp"),b"changed").unwrap();
        assert!(captured_text(&[&part],path).unwrap().is_err());
        assert!(captured_text(&[&legacy],path).unwrap().is_err());
        fs::remove_dir_all(snap).unwrap();
    }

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
