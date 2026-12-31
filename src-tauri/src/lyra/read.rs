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
    plan_identity:Option<(u64,u64)>,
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
    // Pin the actual no-follow target before starting an overlapping
    // observation. Never resolve a file-derived path through an ambient alias.
    pub(super) fn bind_plan_identity(&mut self)->Option<(u64,u64)>{
        use cap_fs_ext::MetadataExt;
        let meta=open_scoped_from(&self.root,&self.target).ok()?.metadata().ok()?;
        self.plan_identity=Some((meta.dev(),meta.ino()));
        self.plan_identity
    }
    pub(super) fn read_target(&self,cwd:&Path,path:&str)->Result<Vec<Value>,String> {
        use std::io::Read as _;
        if self.cwd.as_path()!=cwd || self.target!=path || image_mime(Path::new(path)).is_some() {
            return Err("CTF JSON 依赖读取无法证明工作区或文本目标".into());
        }
        let file=open_scoped_from(&self.root,path)?;
        let err=|_|"CTF JSON 依赖读取未完成".to_string();
        let meta=file.metadata().map_err(err)?;
        if let Some(identity)=self.plan_identity{
            use cap_fs_ext::MetadataExt;
            if (meta.dev(),meta.ino())!=identity{return Err("跟读目标已变化，未读取。".into());}
        }
        if meta.len()>BOUNDED_WORKSPACE_MAX_BYTES {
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
    static PLAN_FOLLOW: String;
}

pub(crate) async fn capture_ctf_json<T>(enabled:bool,work:impl std::future::Future<Output=T>)->(T,Option<CtfJsonReadProof>) {
    if !enabled { return (work.await,None); }
    CTF_JSON_CAPTURE.scope(std::sync::Mutex::new(None),async {
        let result=work.await;
        let proof=CTF_JSON_CAPTURE.with(|slot|slot.lock().ok().and_then(|mut value|value.take()));
        (result,proof)
    }).await
}
// Read only the dispatcher-issued selector, never tool-supplied metadata.
pub(super) fn plan_selector()->Option<String>{PLAN_FOLLOW.try_with(Clone::clone).ok()}
pub(super) async fn capture_pointer<T>(native:bool,follow:Option<String>,work:impl std::future::Future<Output=T>)->(T,Option<CtfJsonReadProof>){
    match follow {
        Some(field)=>PLAN_FOLLOW.scope(field,capture_ctf_json(true,work)).await,
        None=>capture_ctf_json(native,work).await,
    }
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

mod plan_follow;

pub(super) fn read_ctf_json_source(root:&Path,path:&str)->Result<(Vec<Value>,Option<CtfJsonReadProof>),String> {
    read_ctf_pointer_source(root,path,None)
}

pub(super) fn read_ctf_pointer_source(root:&Path,path:&str,follow:Option<&str>)->Result<(Vec<Value>,Option<CtfJsonReadProof>),String> {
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
        .and_then(|text|match follow {
            Some(field)=>plan_follow::target(path,text,field),
            None=>serde_json::from_slice::<UniqueJson>(&bytes).ok()
                .and_then(|value|value.0.get("path").and_then(Value::as_str).filter(|target|ctf_json_plain_path(target)).map(str::to_owned))
        });
    let content=decode(Path::new(path),bytes,true,None,None,None)?;
    let proof=parsed.and_then(|target|{
        let text=content.first()?.get("text")?.as_str()?;
        if content.len()!=1 || text.len()>crate::lyra::prompt::TOOL_OUTPUT_CONTEXT_MAX_BYTES{return None;}
        Some(CtfJsonReadProof{cwd:root.to_owned(),root:Arc::new(dir),source:path.to_owned(),target,plan_identity:None,rendered_sha256:Sha256::digest(text.as_bytes()).into()})
    });
    Ok((content,proof))
}

// Advisor version/read-only contracts: only actual known relative paths
// within the selected root. No shell evaluation or Git/config execution.
fn advisor_path_allowed(input:&str)->bool{
    !input.is_empty()&&input==input.trim()&&!input.contains(['\\',':','\0'])
        &&!input.split('/').any(|p|{
            let stem=p.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
            p.is_empty()||p=="."||p==".."||p.eq_ignore_ascii_case(".git")
                ||p.ends_with(['.',' '])||p.chars().any(char::is_control)
                ||matches!(stem.as_str(),"CON"|"PRN"|"AUX"|"NUL"|"CONIN$"|"CONOUT$")
                ||stem.strip_prefix("COM").or_else(||stem.strip_prefix("LPT"))
                    .is_some_and(|n|matches!(n,"1"|"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9"|"¹"|"²"|"³"))
        })
}
// A held root is selected once from the actual host cwd, never from a model
// supplied canonical path. Rechecks open only that exact directory entry
// with OS no-follow semantics, and never use the fresh handle to read data.
#[derive(Clone,Copy,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
pub(crate) struct AdvisorRootIdentity{device:u64,inode:u64}
pub(crate) struct AdvisorRoot{
    path:PathBuf,dir:cap_std::fs::Dir,identity:AdvisorRootIdentity,
    invalid:std::sync::atomic::AtomicBool,
}
fn advisor_open_root_nofollow(path:&Path)->Result<cap_std::fs::Dir,String>{
    if !path.is_absolute(){return Err("工作区根必须是宿主明确选择的绝对目录".into());}
    let mut opts=std::fs::OpenOptions::new();opts.read(true);
    #[cfg(unix)]{
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_DIRECTORY|libc::O_NOFOLLOW|libc::O_CLOEXEC);
    }
    #[cfg(windows)]{
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT.
        // Open the directory entry itself, then reject every reparse point.
        opts.custom_flags(0x02000000|0x00200000);
    }
    #[cfg(not(any(unix,windows)))]
    return Err("当前平台无法提供工作区根无跟随身份校验".into());
    let file=opts.open(path).map_err(|_|"无法无跟随打开明确选择的工作区根")?;
    let m=file.metadata().map_err(|_|"无法核实已打开的工作区根")?;
    if !m.is_dir()||m.file_type().is_symlink(){return Err("工作区根不是普通目录，拒绝别名".into());}
    #[cfg(windows)]{
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT, including directory junctions,
        // mount points and symlinks; do not follow target or inspect parents.
        if m.file_attributes()&0x400!=0{return Err("工作区根为重解析点，拒绝别名".into());}
    }
    Ok(cap_std::fs::Dir::from_std_file(file))
}
fn advisor_dir_identity(dir:&cap_std::fs::Dir)->Result<AdvisorRootIdentity,String>{
    use cap_fs_ext::MetadataExt;
    let m=dir.dir_metadata().map_err(|_|"无法核实工作区根目录身份")?;
    if !m.is_dir(){return Err("工作区根不是目录".into());}
    let id=AdvisorRootIdentity{device:m.dev(),inode:m.ino()};
    if id.inode==0{return Err("当前文件系统没有可确认的工作区目录身份".into());}
    Ok(id)
}
impl AdvisorRoot{
    pub(crate) fn select(path:&Path)->Result<Self,String>{
        let dir=advisor_open_root_nofollow(path)?;
        let identity=advisor_dir_identity(&dir)?;
        let root=Self{path:path.to_path_buf(),dir,identity,invalid:std::sync::atomic::AtomicBool::new(false)};
        root.check_current()?;Ok(root)
    }
    pub(crate) fn path(&self)->&Path{&self.path}
    pub(crate) fn identity(&self)->AdvisorRootIdentity{self.identity}
    pub(crate) fn check_current(&self)->Result<(),String>{
        use std::sync::atomic::Ordering;
        if self.invalid.load(Ordering::Acquire){return Err("原工作区根已失效，请重新明确选择工作区".into());}
        let checked=advisor_dir_identity(&self.dir).and_then(|held|{
            if held!=self.identity{return Err("原工作区根目录身份已变更".into());}
            let current=advisor_open_root_nofollow(&self.path)?;
            if advisor_dir_identity(&current)?!=self.identity{return Err("当前路径已替换原工作区根目录".into());}
            Ok(())
        });
        if checked.is_err(){self.invalid.store(true,Ordering::Release);}
        checked
    }
    fn checked_dir(&self)->Result<cap_std::fs::Dir,String>{
        self.check_current()?;
        self.dir.try_clone().map_err(|_|"无法复制已持有工作区目录能力".into())
    }
}

fn advisor_stamp(m:&cap_std::fs::Metadata)->Result<(u64,u64,u64,std::time::SystemTime),String>{
    use cap_fs_ext::MetadataExt;
    Ok((m.dev(),m.ino(),m.len(),m.modified().map_err(|_|"无法取得真实文件版本时间")?.into_std()))
}
fn advisor_parent(root:&AdvisorRoot,input:&str)->Result<(cap_std::fs::Dir,String,u64),String>{
    use cap_fs_ext::{DirExt,MetadataExt};
    if !advisor_path_allowed(input){return Err("只读工作区能力不允许该路径。".into());}
    let deny=|_|"无法安全打开明确工作区路径".to_string();
    let mut dir=root.checked_dir()?;
    let device=dir.dir_metadata().map_err(deny)?.dev();
    let mut segments=input.rsplitn(2,'/');
    let name=segments.next().unwrap().to_owned();
    if let Some(parents)=segments.next(){
        for parent in parents.split('/'){
            dir=dir.open_dir_nofollow(parent).map_err(deny)?;
            if dir.dir_metadata().map_err(deny)?.dev()!=device{return Err("不跟随跨设备挂载".into());}
        }
    }
    Ok((dir,name,device))
}
fn advisor_regular(m:&cap_std::fs::Metadata,device:u64)->bool{
    use cap_fs_ext::MetadataExt;
    m.is_file()&&!m.file_type().is_symlink()&&m.nlink()==1&&m.dev()==device
}
pub(crate) fn advisor_effect_path(root:&AdvisorRoot,input:&str,allow_missing:bool)->Result<(),String>{
    let (dir,name,device)=advisor_parent(root,input)?;
    match dir.symlink_metadata(name){
        Ok(m) if advisor_regular(&m,device)=>Ok(()),
        Err(e) if allow_missing&&e.kind()==std::io::ErrorKind::NotFound=>Ok(()),
        _=>Err("修改目标不是当前可核实工作区内普通文件，或其已存在父目录未获验证。".into())
    }
}
// Read the exact directory entry through its already-open capability. Check
// both opened file and directory entry after reading for rename/replacement.
fn advisor_read_at(dir:&cap_std::fs::Dir,name:&str,device:u64,max:u64)->Result<Vec<u8>,String>{
    advisor_read_at_with_scope(dir,name,device,max,None)
}
fn advisor_read_at_with_scope(dir:&cap_std::fs::Dir,name:&str,device:u64,max:u64,scope:Option<&str>)->Result<Vec<u8>,String>{
    #[cfg(unix)] use cap_fs_ext::OpenOptionsSyncExt as _;
    use cap_fs_ext::{FollowSymlinks,MetadataExt,OpenOptionsFollowExt};
    use std::io::Read;
    let initial=dir.symlink_metadata(name).map_err(|_|"无法核实已登记文件身份")?;
    if !advisor_regular(&initial,device){return Err("拒绝非普通文件、硬链接或跨设备路径".into());}
    if initial.len()>max{return Err("实际文件超过有界读取范围".into());}
    let stamp=advisor_stamp(&initial)?;
    let mut opts=cap_std::fs::OpenOptions::new();
    opts.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)] opts.nonblock(true);
    let file=dir.open_with(name,&opts).map_err(|_|"无法安全读取已登记文件")?;
    if let Some(scope)=scope{
        if polaris_handle_scope(&file)?!=scope{return Err("Polaris 拒绝跨挂载或重解析文件".into());}
    }
    let before=file.metadata().map_err(|_|"无法读取文件身份")?;
    if !advisor_regular(&before,device)||advisor_stamp(&before)?!=stamp{return Err("打开期间文件身份已变更".into());}
    let mut bytes=Vec::new();
    (&file).take(max.saturating_add(1)).read_to_end(&mut bytes).map_err(|_|"实际文件读取失败")?;
    let after=file.metadata().map_err(|_|"无法复核文件版本")?;
    let entry=dir.symlink_metadata(name).map_err(|_|"读取后文件路径已改变")?;
    if bytes.len() as u64!=before.len()||!advisor_regular(&after,device)||!advisor_regular(&entry,device)
        ||advisor_stamp(&after)?!=stamp||advisor_stamp(&entry)?!=stamp{
        return Err("读取期间实际文件或路径已变更".into());
    }
    Ok(bytes)
}
pub(crate) fn advisor_read_bytes(root:&AdvisorRoot,input:&str,max:u64)->Result<Vec<u8>,String>{
    let (dir,name,device)=advisor_parent(root,input)?;
    let data=advisor_read_at(&dir,&name,device,max)?;
    root.check_current()?;Ok(data)
}
// Polaris uses the same held AdvisorRoot as ordinary protected reads. In
// addition to device/no-follow checks, a mounted alias of the same device
// must not turn a directory search into access to another mounted tree.
#[cfg(target_os="linux")]
fn polaris_handle_scope<T:std::os::fd::AsRawFd>(h:&T)->Result<String,String>{
    let mut out:libc::statx=unsafe{std::mem::zeroed()};
    let rc=unsafe{libc::statx(h.as_raw_fd(),c"".as_ptr(),libc::AT_EMPTY_PATH|libc::AT_SYMLINK_NOFOLLOW,libc::STATX_MNT_ID,&mut out)};
    if rc!=0||out.stx_mask&libc::STATX_MNT_ID==0{return Err("无法核实 Polaris 工作区挂载身份".into());}
    Ok(out.stx_mnt_id.to_string())
}
#[cfg(target_os="macos")]
fn polaris_handle_scope<T:std::os::fd::AsRawFd>(h:&T)->Result<String,String>{
    let mut out:libc::statfs=unsafe{std::mem::zeroed()};
    if unsafe{libc::fstatfs(h.as_raw_fd(),&mut out)}!=0{return Err("无法核实 Polaris 工作区挂载身份".into());}
    let name:Vec<u8>=out.f_mntonname.iter().take_while(|c|**c!=0).map(|c|*c as u8).collect();
    String::from_utf8(name).map_err(|_|"无法核实 Polaris 工作区挂载名称".into())
}
#[cfg(windows)]
fn polaris_handle_scope<T:std::os::windows::io::AsRawHandle>(h:&T)->Result<String,String>{
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle,BY_HANDLE_FILE_INFORMATION};
    let mut info:BY_HANDLE_FILE_INFORMATION=unsafe{std::mem::zeroed()};
    if unsafe{GetFileInformationByHandle(h.as_raw_handle() as _,&mut info)}==0||info.dwFileAttributes&0x400!=0{
        return Err("Polaris 拒绝不可核实的目录/文件重解析点".into());
    }
    Ok(info.dwVolumeSerialNumber.to_string())
}
#[cfg(not(any(target_os="linux",target_os="macos",windows)))]
fn polaris_handle_scope<T>(_:&T)->Result<String,String>{Err("当前平台不能核实 Polaris 挂载身份".into())}

pub(crate) fn advisor_polaris_relative(root:&Path,input:&str,allow_root:bool)->Result<String,String>{
    // Make Windows separators lexical; do not canonicalize or inspect a
    // model-supplied absolute path, including a path outside the root.
    let path=Path::new(input);
    let relative=if path.is_absolute(){path.strip_prefix(root).map_err(|_|"Polaris 路径不属于当前授权根")?}else{path};
    let mut parts=Vec::new();
    for part in relative.components(){
        match part{
            std::path::Component::CurDir=>{},
            std::path::Component::Normal(name)=>parts.push(name.to_str().ok_or("Polaris 路径无法核实")?),
            _=>return Err("Polaris 不允许越出当前授权根".into()),
        }
    }
    let out=parts.join("/");
    if out.is_empty()&&allow_root{return Ok(out);}
    if !advisor_path_allowed(&out){return Err("Polaris 路径不是可核实的根内普通路径".into());}
    Ok(out)
}

pub(crate) fn advisor_polaris_check_root(root:&AdvisorRoot)->Result<String,String>{
    root.check_current()?;
    let held=polaris_handle_scope(&root.dir)?;
    let fresh=advisor_open_root_nofollow(&root.path)?;
    if held!=polaris_handle_scope(&fresh)?||advisor_dir_identity(&fresh)?!=root.identity{
        root.invalid.store(true,std::sync::atomic::Ordering::Release);
        return Err("Polaris 工作区挂载或根身份已改变".into());
    }
    Ok(held)
}

fn polaris_child_dir(dir:&cap_std::fs::Dir,name:&str,scope:&str,device:u64)->Result<cap_std::fs::Dir,String>{
    use cap_fs_ext::{DirExt,MetadataExt};
    let before=dir.symlink_metadata(name).map_err(|_|"无法核实 Polaris 子目录")?;
    if !before.is_dir()||before.file_type().is_symlink()||before.dev()!=device{return Err("Polaris 拒绝目录别名或跨设备挂载".into());}
    let child=dir.open_dir_nofollow(name).map_err(|_|"无法无跟随打开 Polaris 子目录")?;
    let actual=child.dir_metadata().map_err(|_|"无法核实 Polaris 子目录句柄")?;
    if polaris_handle_scope(&child)?!=scope||(actual.dev(),actual.ino())!=(before.dev(),before.ino()){
        return Err("Polaris 拒绝跨挂载、重解析或变化的子目录".into());
    }
    Ok(child)
}
fn polaris_open_from_held(root:&cap_std::fs::Dir,relative:&str,scope:&str)->Result<cap_std::fs::Dir,String>{
    use cap_fs_ext::MetadataExt;
    let mut dir=root.try_clone().map_err(|_|"无法复制已持有 Polaris 目录")?;
    let device=dir.dir_metadata().map_err(|_|"无法核实 Polaris 根")?.dev();
    if polaris_handle_scope(&dir)?!=scope{return Err("Polaris 工作区根挂载已变化".into());}
    if relative.is_empty(){return Ok(dir);}
    if !advisor_path_allowed(relative){return Err("Polaris 子目录路径无法核实".into());}
    for name in relative.split('/'){dir=polaris_child_dir(&dir,name,scope,device)?;}
    Ok(dir)
}
fn polaris_open_dir(root:&AdvisorRoot,relative:&str,scope:&str)->Result<cap_std::fs::Dir,String>{
    polaris_open_from_held(&root.checked_dir()?,relative,scope)
}

type PolarisIgnore=std::sync::Arc<ignore::gitignore::Gitignore>;
fn polaris_ignore_rules(dir:&cap_std::fs::Dir,device:u64,scope:&str)->Result<Option<PolarisIgnore>,String>{
    match dir.symlink_metadata(".gitignore"){
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(_)=>return Err("无法核实 Polaris 目录的忽略规则".into()),
        // Git does not follow symlink .gitignore files. Do not follow them here either.
        Ok(m) if m.file_type().is_symlink()=>return Ok(None),
        Ok(_)=>{},
    }
    let data=advisor_read_at_with_scope(dir,".gitignore",device,64*1024,Some(scope))?;
    let text=String::from_utf8(data).map_err(|_|"Polaris 忽略规则无法核实为文本")?;
    let mut builder=ignore::gitignore::GitignoreBuilder::new("");
    for line in text.lines(){let _=builder.add_line(None,line);}
    builder.build().map(|rule|Some(std::sync::Arc::new(rule))).map_err(|_|"Polaris 无法解析目录忽略规则".into())
}

fn polaris_is_ignored(full:&str,is_dir:bool,filters:&[(String,PolarisIgnore)])->Result<bool,String>{
    let mut ignored=false;
    for (relative_root,filter) in filters{
        let local=if relative_root.is_empty(){full}else{full.strip_prefix(relative_root).and_then(|v|v.strip_prefix('/')).ok_or("Polaris 忽略规则路径不在授权目录")?};
        let matched=filter.matched_path_or_any_parents(local,is_dir);
        if matched.is_ignore(){ignored=true;}else if matched.is_whitelist(){ignored=false;}
    }
    Ok(ignored)
}

/// A selected Polaris search directory is an actual held capability, not
/// merely a saved pathname or inode. Every subsequent I/O is relative to
/// this very handle. A freshly resolved path is used only to verify that
/// the host-authorized root still contains the originally selected directory.
pub(crate) struct PolarisSearchRoot {
    task:std::sync::Arc<AdvisorRoot>,
    prefix:String,
    dir:cap_std::fs::Dir,
    mount:String,
    inherited:Vec<(String,PolarisIgnore)>,
    ancestry:Vec<AdvisorRootIdentity>,
    ignored_ancestor:bool,
    invalid:std::sync::atomic::AtomicBool,
}
impl PolarisSearchRoot {
    pub(crate) fn select(task:std::sync::Arc<AdvisorRoot>,prefix:&str)->Result<Self,String>{
        use cap_fs_ext::MetadataExt;
        if !prefix.is_empty()&&!advisor_path_allowed(prefix){return Err("Polaris 搜索目录不在授权路径内".into());}
        let mount=advisor_polaris_check_root(&task)?;
        let mut dir=task.checked_dir()?;
        let device=dir.dir_metadata().map_err(|_|"无法核实 Polaris 根")?.dev();
        let mut inherited=Vec::new();let mut base=String::new();
        let mut ancestry=Vec::new();let mut ignored_ancestor=false;
        if !prefix.is_empty(){
            // Walk only inside the authorized task root. Reuse the exact
            // ancestor handles that selected the child; never ask Git or
            // inspect the task root's own parent for ignore configuration.
            for name in prefix.split('/'){
                if let Some(rules)=polaris_ignore_rules(&dir,device,&mount)?{inherited.push((base.clone(),rules));}
                dir=polaris_child_dir(&dir,name,&mount,device)?;
                if !base.is_empty(){base.push('/');}base.push_str(name);
                ancestry.push(advisor_dir_identity(&dir)?);
                // Git does not reinclude descendants of a directory already
                // excluded by an ancestor; explicit reads remain possible.
                ignored_ancestor|=polaris_is_ignored(&base,true,&inherited)?;
            }
        }
        let selected=Self{task,prefix:prefix.to_owned(),dir,mount,inherited,ancestry,ignored_ancestor,
            invalid:std::sync::atomic::AtomicBool::new(false)};
        selected.check_current()?;Ok(selected)
    }
    pub(crate) fn check_current(&self)->Result<(),String>{
        use std::sync::atomic::Ordering;
        if self.invalid.load(Ordering::Acquire){return Err("Polaris 原搜索目录已失效".into());}
        let verified=(||{
            if advisor_polaris_check_root(&self.task)?!=self.mount||polaris_handle_scope(&self.dir)?!=self.mount{
                return Err("Polaris 搜索目录挂载已变化".into());
            }
            use cap_fs_ext::MetadataExt;
            let mut current=self.task.checked_dir()?;
            let device=current.dir_metadata().map_err(|_|"无法核实 Polaris 祖先目录")?.dev();
            if !self.prefix.is_empty(){
                for (i,name) in self.prefix.split('/').enumerate(){
                    current=polaris_child_dir(&current,name,&self.mount,device)?;
                    if self.ancestry.get(i)!=Some(&advisor_dir_identity(&current)?){
                        return Err("Polaris 搜索祖先目录已替换".into());
                    }
                }
            }
            if !advisor_same_dir(&self.dir,&current)?{return Err("Polaris 搜索范围的实际目录已替换".into());}
            Ok(())
        })();
        if verified.is_err(){self.invalid.store(true,Ordering::Release);}
        verified
    }
    pub(crate) fn read(&self,relative:&str,max:u64)->Result<Vec<u8>,String>{
        use cap_fs_ext::MetadataExt;
        if !advisor_path_allowed(relative){return Err("Polaris 只允许已授权根内普通文件".into());}
        self.check_current()?;
        let (parents,name)=relative.rsplit_once('/').unwrap_or(("",relative));
        // I/O is bound to the held search root even if its original pathname
        // is replaced between this check and opening/reading the file.
        let dir=polaris_open_from_held(&self.dir,parents,&self.mount)?;
        let device=dir.dir_metadata().map_err(|_|"无法核实 Polaris 文件目录")?.dev();
        let data=advisor_read_at_with_scope(&dir,name,device,max,Some(&self.mount))?;
        let current=polaris_open_from_held(&self.dir,parents,&self.mount)?;
        if !advisor_same_dir(&dir,&current)?{return Err("Polaris 文件目录读取期间已替换".into());}
        self.check_current()?;Ok(data)
    }
    pub(crate) fn files(&self,max_entries:usize,eligible:impl Fn(&str)->bool)->Result<(Vec<(String,u64)>,bool),String>{
    use cap_fs_ext::{MetadataExt,OpenOptionsFollowExt,FollowSymlinks};
    use std::time::{Instant,Duration};
    struct Budget{remaining:usize,start:Instant,truncated:bool}
    fn visit(dir:&cap_std::fs::Dir,scope:&str,device:u64,prefix:&str,base:&str,depth:usize,budget:&mut Budget,
        files:&mut Vec<(String,u64)>,eligible:&dyn Fn(&str)->bool,
        filters:&mut Vec<(String,PolarisIgnore)>)->Result<(),String>{
        if depth>=32{budget.truncated=true;return Ok(());}
        let initial=advisor_dir_identity(dir)?;
        let pushed=if let Some(rules)=polaris_ignore_rules(dir,device,scope)?{
            filters.push((base.to_owned(),rules));true
        }else{false};
        let mut names=Vec::new();
        for entry in dir.entries().map_err(|_|"无法枚举 Polaris 授权目录")?{
            if budget.remaining==0||budget.start.elapsed()>Duration::from_secs(5){budget.truncated=true;break;}
            budget.remaining-=1;
            let Some(name)=entry.ok().and_then(|e|e.file_name().into_string().ok())else{continue;};
            if advisor_path_allowed(&name){names.push(name);}
        }
        names.sort();
        for name in names{
            if budget.start.elapsed()>Duration::from_secs(5){budget.truncated=true;break;}
            let full=if base.is_empty(){name.clone()}else{format!("{base}/{name}")};
            let relative=if prefix.is_empty(){full.as_str()}else{full.strip_prefix(prefix).and_then(|v|v.strip_prefix('/')).ok_or("Polaris 文件路径不在选择的子根")?};
            let Ok(meta)=dir.symlink_metadata(&name)else{continue;};
            if meta.file_type().is_symlink()||meta.dev()!=device{continue;}
            if polaris_is_ignored(&full,meta.is_dir(),filters)?{continue;}
            if meta.is_dir(){
                // Do not recursively inspect private control trees or generated dependencies.
                let leaf=name.to_ascii_lowercase();
                if matches!(leaf.as_str(),".git"|".ssh"|".gnupg"|".aws"|".azure"|".cache"|".nova"|".codex"|".venv"|"node_modules"|"target"|"dist"|"build"|"vendor"|"coverage"){continue;}
                let Ok(child)=polaris_child_dir(dir,&name,scope,device)else{continue;};
                let first=files.len();
                visit(&child,scope,device,prefix,&full,depth+1,budget,files,eligible,filters)?;
                let same=polaris_child_dir(dir,&name,scope,device).ok()
                    .is_some_and(|current|advisor_same_dir(&child,&current).unwrap_or(false));
                if !same{files.truncate(first);return Err("Polaris 搜索目录枚举期间已替换".into());}
            }else if advisor_regular(&meta,device)&&eligible(relative){
                // Open only the actual entry to reject file-level bind mounts/
                // Windows reparse files before admitting this candidate.
                if meta.len()>2*1024*1024{continue;}
                let mut opts=cap_std::fs::OpenOptions::new();opts.read(true).follow(FollowSymlinks::No);
                #[cfg(unix)] {use cap_fs_ext::OpenOptionsSyncExt as _;opts.nonblock(true);}
                let Ok(file)=dir.open_with(&name,&opts)else{continue;};
                if polaris_handle_scope(&file).ok().as_deref()!=Some(scope){continue;}
                let Ok(actual)=file.metadata()else{continue;};
                if advisor_stamp(&actual).ok()!=advisor_stamp(&meta).ok()||!advisor_regular(&actual,device){continue;}
                files.push((relative.to_owned(),actual.len()));
            }
        }
        if pushed{filters.pop();}
        if advisor_dir_identity(dir)?!=initial{return Err("Polaris 授权目录枚举期间已变化".into());}
        Ok(())
    }
        self.check_current()?;
        if self.ignored_ancestor{return Ok((Vec::new(),false));}
        let device=self.dir.dir_metadata().map_err(|_|"无法核实 Polaris 搜索根")?.dev();
        let mut files=Vec::new();let mut budget=Budget{remaining:max_entries,start:Instant::now(),truncated:false};
        let mut rules=self.inherited.clone();
        // Initial base is task-relative, but file results are search-root-relative.
        visit(&self.dir,&self.mount,device,&self.prefix,&self.prefix,0,&mut budget,&mut files,&eligible,&mut rules)?;
        self.check_current()?;
        files.sort_by(|a,b|a.0.cmp(&b.0));Ok((files,budget.truncated))
    }
}

// Fixture convenience for testing the whole task root; production Polaris
// retains one selected search handle for its complete request lifecycle.
#[cfg(test)]
pub(crate) fn advisor_polaris_read(root:&std::sync::Arc<AdvisorRoot>,relative:&str,max:u64)->Result<Vec<u8>,String>{
    PolarisSearchRoot::select(root.clone(),"")?.read(relative,max)
}

#[cfg(all(test,unix))]
#[test]
fn polaris_search_directory_remains_the_held_object_after_natural_replacement(){
    use cap_fs_ext::MetadataExt;
    let temp=tempfile::tempdir().unwrap();let task=temp.path().join("task");
    std::fs::create_dir_all(task.join("src")).unwrap();
    std::fs::write(task.join("src/file.rs"),b"ORIGINAL_AUTHORIZED").unwrap();
    let cap=std::sync::Arc::new(AdvisorRoot::select(&task).unwrap());
    let search=PolarisSearchRoot::select(cap.clone(),"src").unwrap();
    assert_eq!(search.read("file.rs",128).unwrap(),b"ORIGINAL_AUTHORIZED");
    std::fs::rename(task.join("src"),task.join("old-src")).unwrap();
    std::fs::create_dir(task.join("src")).unwrap();
    std::fs::write(task.join("src/file.rs"),b"REPLACEMENT_NOT_SELECTED").unwrap();
    let device=search.dir.dir_metadata().unwrap().dev();
    // Inspect the already held synthetic handle, not the replacement path.
    assert_eq!(advisor_read_at_with_scope(&search.dir,"file.rs",device,128,Some(&search.mount)).unwrap(),b"ORIGINAL_AUTHORIZED");
    assert!(search.read("file.rs",128).is_err());
    assert!(search.files(32, |_|true).is_err());
    let explicitly_reselected=PolarisSearchRoot::select(cap,"src").unwrap();
    assert_eq!(explicitly_reselected.read("file.rs",128).unwrap(),b"REPLACEMENT_NOT_SELECTED");
}

#[cfg(test)]
#[test]
fn polaris_scope_checks_actual_directory_and_file_handles_before_io(){
    use cap_fs_ext::MetadataExt;
    let temp=tempfile::tempdir().unwrap();
    let root=temp.path().join("root");std::fs::create_dir_all(root.join("nested")).unwrap();
    std::fs::write(root.join("nested/sample.rs"),b"authorized").unwrap();
    let cap=std::sync::Arc::new(AdvisorRoot::select(&root).unwrap());
    let scope=advisor_polaris_check_root(&cap).unwrap();
    let nested=polaris_open_dir(&cap,"nested",&scope).unwrap();
    assert_eq!(advisor_polaris_read(&cap,"nested/sample.rs",1024).unwrap(),b"authorized");
    let device=nested.dir_metadata().unwrap().dev();
    let wrong=format!("{scope}/different-mount");
    assert!(polaris_open_dir(&cap,"nested",&wrong).is_err());
    assert!(advisor_read_at_with_scope(&nested,"sample.rs",device,1024,Some(&wrong)).is_err());
    // Rechecking opened handles rejects a stale mount identity even on the
    // same authorized path. Physical bind/junction tests are platform-specific.
}

pub(crate) fn advisor_file_digest(root:&AdvisorRoot,input:&str,max:u64)->Option<(u64,[u8;32])>{
    use sha2::{Digest,Sha256};
    let bytes=advisor_read_bytes(root,input,max).ok()?;
    Some((bytes.len() as u64,Sha256::digest(bytes).into()))
}
pub(crate) fn advisor_path_missing(root:&AdvisorRoot,input:&str)->bool{
    let Ok((dir,name,_))=advisor_parent(root,input)else{return false;};
    matches!(dir.symlink_metadata(name),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}

// Only for actual opaque local workspace effects. No Git invocation, index,
// ignore rules, content filters, subprocess, or source disclosure. Includes
// ignored/untracked files, empty folders and their exact names. Excludes only
// root Git control metadata (not a source-content witness). Unknown type,
// alias, unreadable/unstable entry, depth/count/bytes/time fail the entire proof.
pub(crate) fn advisor_workspace_digest(root:&AdvisorRoot,entries:usize,max_bytes:u64)->Result<[u8;32],String>{
    use cap_fs_ext::{DirExt,MetadataExt};
    use cap_std::fs::Dir;
    use sha2::{Digest,Sha256};
    use std::time::{Duration,Instant};
    const MAX_DEPTH:usize=32;
    const MAX_NAME_BYTES:usize=65536;
    struct Budget{entries:usize,bytes:u64,names:usize,start:Instant}
    fn check(b:&Budget)->Result<(),String>{
        if b.start.elapsed()>Duration::from_secs(3){return Err("有界工作区版本见证超时。".into());}
        Ok(())
    }
    fn part(hash:&mut Sha256,tag:u8,name:&str){
        hash.update([tag]);hash.update((name.len() as u64).to_le_bytes());hash.update(name.as_bytes());
    }
    fn visit(dir:&Dir,device:u64,depth:usize,b:&mut Budget,hash:&mut Sha256)->Result<(),String>{
        check(b)?;
        if depth>MAX_DEPTH{return Err("实际工作区目录深度超过版本见证上限。".into());}
        let initial=dir.dir_metadata().map_err(|_|"无法核实实际目录")?;
        if initial.dev()!=device{return Err("拒绝跨设备工作区版本见证".into());}
        let dir_stamp=advisor_stamp(&initial)?;
        let mut names=Vec::new();
        for entry in dir.entries().map_err(|_|"无法枚举实际工作区目录")?{
            check(b)?;
            b.entries=b.entries.checked_sub(1).ok_or("实际工作区条目超过版本见证上限")?;
            let name=entry.map_err(|_|"实际目录条目不可读取")?.file_name().into_string().map_err(|_|"工作区存在无法核实的非 UTF-8 路径")?;
            b.names=b.names.checked_sub(name.len()).ok_or("实际工作区路径超过版本见证上限")?;
            names.push(name);
        }
        names.sort();
        for name in names{
            check(b)?;
            let meta=dir.symlink_metadata(&name).map_err(|_|"实际工作区条目版本不确定")?;
            if meta.file_type().is_symlink()||meta.dev()!=device{return Err("工作区含符号链接或跨设备目录，不能完整见证任意命令效果。".into());}
            if depth==0&&name==".git"{
                if !meta.is_dir()&&!meta.is_file(){return Err("Git 控制标记类型不确定。".into());}
                part(hash,if meta.is_dir(){b'G'}else{b'g'},&name);
                continue;
            }
            if !advisor_path_allowed(&name){return Err("工作区存在不支持的目录名称或嵌套 Git 控制目录。".into());}
            if meta.is_dir(){
                let child=dir.open_dir_nofollow(&name).map_err(|_|"无法安全打开实际子目录")?;
                let opened=child.dir_metadata().map_err(|_|"无法核实子目录身份")?;
                let before=advisor_stamp(&meta)?;
                if !opened.is_dir()||advisor_stamp(&opened)?!=before{return Err("实际子目录身份已变更".into());}
                part(hash,b'D',&name);visit(&child,device,depth+1,b,hash)?;
                let current=dir.symlink_metadata(&name).map_err(|_|"实际子目录已改变")?;
                if current.file_type().is_symlink()||advisor_stamp(&current)?!=before{return Err("实际子目录路径已变更".into());}
                hash.update([b'E']);
            }else if meta.is_file(){
                if meta.len()>b.bytes{return Err("实际工作区内容超过版本见证字节上限。".into());}
                let data=advisor_read_at(dir,&name,device,b.bytes)?;
                b.bytes=b.bytes.checked_sub(data.len() as u64).ok_or("实际工作区内容超过版本见证字节上限")?;
                part(hash,b'F',&name);hash.update((data.len() as u64).to_le_bytes());hash.update(Sha256::digest(&data));
            }else{return Err("实际工作区含无法核实的文件类型。".into());}
        }
        if advisor_stamp(&dir.dir_metadata().map_err(|_|"无法复核实际目录")?)?!=dir_stamp{return Err("工作区目录在读取期间已改变。".into());}
        check(b)
    }
    let dir=root.checked_dir()?;
    let stamp=advisor_stamp(&dir.dir_metadata().map_err(|_|"无法核实工作区根目录")?)?;
    let mut b=Budget{entries,bytes:max_bytes,names:MAX_NAME_BYTES,start:Instant::now()};
    let mut hash=Sha256::new();hash.update(b"nova-advisor-source-content-v1");
    visit(&dir,stamp.0,0,&mut b,&mut hash)?;
    root.check_current()?;let current=root.checked_dir()?;
    if advisor_stamp(&current.dir_metadata().map_err(|_|"无法复核工作区根目录")?)?!=stamp{
        return Err("明确选择的工作区根目录已改变。".into());
    }
    Ok(hash.finalize().into())
}
// Guarded coding mutation uses the same actual no-follow directory/file
// capabilities as the witness. Never truncate on open: validate the exact
// opened inode before writing, and recheck the selected path before and after.
const ADVISOR_MUTATION_BYTES:u64=8*1024*1024;
fn advisor_same_dir(a:&cap_std::fs::Dir,b:&cap_std::fs::Dir)->Result<bool,String>{
    use cap_fs_ext::MetadataExt;
    let a=a.dir_metadata().map_err(|_|"无法复核原父目录")?;
    let b=b.dir_metadata().map_err(|_|"无法复核当前父目录")?;
    Ok((a.dev(),a.ino())==(b.dev(),b.ino()))
}
fn advisor_path_still_open(root:&AdvisorRoot,input:&str,dir:&cap_std::fs::Dir,name:&str,device:u64,expected:&cap_std::fs::Metadata)->Result<(),String>{
    let (current,current_name,current_device)=advisor_parent(root,input)?;
    if !advisor_same_dir(dir,&current)?||current_name!=name||device!=current_device{return Err("实际目标父目录身份已改变".into());}
    let actual=current.symlink_metadata(name).map_err(|_|"实际目标路径已改变")?;
    if !advisor_regular(&actual,device)||advisor_stamp(&actual)?!=advisor_stamp(expected)?{
        return Err("实际目标文件身份或版本已改变".into());
    }
    Ok(())
}
pub(crate) fn advisor_transform_existing<T>(
    root:&AdvisorRoot,input:&str,transform:impl FnOnce(&[u8])->Result<(Vec<u8>,T),String>,
)->Result<T,String>{
    #[cfg(unix)] use cap_fs_ext::OpenOptionsSyncExt as _;
    use cap_fs_ext::{FollowSymlinks,OpenOptionsFollowExt};
    use std::io::{Read,Seek,SeekFrom,Write};
    let (dir,name,device)=advisor_parent(root,input)?;
    let initial=dir.symlink_metadata(&name).map_err(|_|"无法核实修改目标文件")?;
    if !advisor_regular(&initial,device)||initial.len()>ADVISOR_MUTATION_BYTES{return Err("修改目标不是可核实的有界普通文件".into());}
    let original_stamp=advisor_stamp(&initial)?;
    let mut opts=cap_std::fs::OpenOptions::new();
    opts.read(true).write(true).follow(FollowSymlinks::No);
    #[cfg(unix)] opts.nonblock(true);
    let mut file=dir.open_with(&name,&opts).map_err(|_|"无法安全打开修改目标")?;
    let opened=file.metadata().map_err(|_|"无法核实打开的文件身份")?;
    if !advisor_regular(&opened,device)||advisor_stamp(&opened)?!=original_stamp{return Err("打开期间修改目标已改变".into());}
    let mut before=Vec::new();
    (&file).take(ADVISOR_MUTATION_BYTES+1).read_to_end(&mut before).map_err(|_|"真实修改目标读取失败")?;
    if before.len() as u64!=initial.len()||advisor_stamp(&file.metadata().map_err(|_|"无法复核修改目标")?)?!=original_stamp{return Err("读取修改目标期间文件已改变".into());}
    advisor_path_still_open(root,input,&dir,&name,device,&initial)?;
    let (after,result)=transform(&before)?;
    if after.len() as u64>ADVISOR_MUTATION_BYTES{return Err("真实修改结果超出可核实字节范围".into());}
    let current=file.metadata().map_err(|_|"无法复核即将写入的实际文件")?;
    if !advisor_regular(&current,device)||advisor_stamp(&current)?!=original_stamp{return Err("写入前实际目标已改变".into());}
    advisor_path_still_open(root,input,&dir,&name,device,&initial)?;
    file.seek(SeekFrom::Start(0)).map_err(|_|"修改目标定位失败")?;
    file.write_all(&after).map_err(|_|"真实写入未完成")?;
    file.set_len(after.len() as u64).map_err(|_|"真实修改文件长度未完成")?;
    file.flush().map_err(|_|"真实写入未完成")?;
    let updated=file.metadata().map_err(|_|"修改后文件身份不可核实")?;
    if !advisor_regular(&updated,device)||updated.len()!=after.len() as u64{return Err("实际修改结果身份或长度不匹配".into());}
    advisor_path_still_open(root,input,&dir,&name,device,&updated)?;
    if advisor_read_at(&dir,&name,device,ADVISOR_MUTATION_BYTES)?!=after{return Err("真实写入后的字节读回不同".into());}
    root.check_current()?;Ok(result)
}
pub(crate) fn advisor_write_bytes(root:&AdvisorRoot,input:&str,content:&[u8],allow_create:bool)->Result<(),String>{
    use cap_fs_ext::{FollowSymlinks,OpenOptionsFollowExt};
    use std::io::Write;
    if content.len() as u64>ADVISOR_MUTATION_BYTES{return Err("真实写入内容超出可核实字节范围".into());}
    let (dir,name,device)=advisor_parent(root,input)?;
    match dir.symlink_metadata(&name){
        Ok(_)=>advisor_transform_existing(root,input,|_|Ok((content.to_vec(),()))),
        Err(e) if allow_create&&e.kind()==std::io::ErrorKind::NotFound=>{
            let (current,current_name,current_dev)=advisor_parent(root,input)?;
            if !advisor_same_dir(&dir,&current)?||current_name!=name||current_dev!=device{return Err("新文件父目录身份已改变".into());}
            let mut opts=cap_std::fs::OpenOptions::new();
            opts.write(true).create_new(true).follow(FollowSymlinks::No);
            let mut file=dir.open_with(&name,&opts).map_err(|_|"无法安全排他创建实际文件")?;
            let identity=file.metadata().map_err(|_|"无法核实新建文件身份")?;
            if !advisor_regular(&identity,device)||identity.len()!=0{return Err("新建文件身份不确定".into());}
            advisor_path_still_open(root,input,&dir,&name,device,&identity)?;
            file.write_all(content).map_err(|_|"真实新文件写入未完成")?;
            file.flush().map_err(|_|"真实新文件写入未完成")?;
            let written=file.metadata().map_err(|_|"无法核实新文件写入")?;
            if !advisor_regular(&written,device)||written.len()!=content.len() as u64{return Err("新文件真实长度不匹配".into());}
            advisor_path_still_open(root,input,&dir,&name,device,&written)?;
            if advisor_read_at(&dir,&name,device,ADVISOR_MUTATION_BYTES)?.as_slice()!=content{return Err("新文件实际读回字节不匹配".into());}
            root.check_current()
        }
        _=>Err("文件不存在或没有可核实的普通文件权限。".into())
    }
}
pub(crate) fn advisor_literal_text(root:&AdvisorRoot,input:&str)->Result<String,String>{
    let raw=advisor_read_bytes(root,input,1024*1024)?;
    String::from_utf8(raw).map_err(|_|"实际文件不是可完整读取的 UTF-8 文本".into())
}
pub(crate) fn advisor_read_tool(root:&AdvisorRoot,input:&str,offset:Option<usize>,limit:Option<usize>,ranges:Option<&[(usize,usize)]>)->Result<Vec<Value>,String>{
    let data=advisor_read_bytes(root,input,8*1024*1024)?;
    let result=decode(Path::new(input),data,true,offset,limit,ranges)?;
    root.check_current()?;Ok(result)
}

pub(crate) fn advisor_root_listing(root:&AdvisorRoot)->Result<String,String>{
    let dir=root.checked_dir()?;
    let mut names=Vec::new();let mut bytes=0usize;
    for entry in dir.entries().map_err(|_|"无法读取当前目录条目")?{
        let name=entry.map_err(|_|"无法读取实际目录条目")?.file_name().to_string_lossy().into_owned();
        bytes=bytes.saturating_add(name.len()+1);
        if names.len()>=2000||bytes>128*1024{return Err("当前目录条目超过只读列表上限，请使用明确路径检索。".into());}
        names.push(name);
    }
    names.sort();root.check_current()?;Ok(names.join("\n"))
}
pub(crate) fn advisor_create_artifact(root:&AdvisorRoot,input:&str,text:&str)->Result<(),String>{
    use cap_fs_ext::{FollowSymlinks,OpenOptionsFollowExt};
    use std::io::Write;
    if text.len()>1024*1024{return Err("明确产物超过有界创建上限".into());}
    let (dir,name,device)=advisor_parent(root,input)?;
    let mut opts=cap_std::fs::OpenOptions::new();
    opts.write(true).create_new(true).follow(FollowSymlinks::No);
    root.check_current()?;
    let mut file=dir.open_with(&name,&opts).map_err(|_|"无法排他新建明确产物；不会覆盖已有文件或跟随链接")?;
    let initial=file.metadata().map_err(|_|"无法确认新产物身份")?;
    if !advisor_regular(&initial,device){return Err("新产物身份不可核实".into());}
    advisor_path_still_open(root,input,&dir,&name,device,&initial)?;
    file.write_all(text.as_bytes()).map_err(|_|"产物写入未完成")?;
    file.flush().map_err(|_|"产物写入未完成")?;
    let written=file.metadata().map_err(|_|"无法确认新产物写入")?;
    advisor_path_still_open(root,input,&dir,&name,device,&written)?;
    if advisor_read_at(&dir,&name,device,1024*1024)?.as_slice()!=text.as_bytes(){return Err("产物实际读回不同".into());}
    root.check_current()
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

pub(crate) fn decode_captured_text(name:&str,bytes:Vec<u8>,offset:Option<usize>,limit:Option<usize>,ranges:Option<&[(usize,usize)]>)->Result<Vec<Value>,String>{
    decode(Path::new(name),bytes,true,offset,limit,ranges)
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
