//! One bounded, read-only observation on the authenticated target. No shell,
//! recursive scans, network tools, or opaque cancellation/replay.
use std::{fs, io::{self, Read}, path::{Component, Path, PathBuf}, time::Duration};
use serde::Serialize;

const ENTRY_CAP: usize = 96;
const BYTE_CAP: usize = 8192;
const DEADLINE: Duration = Duration::from_millis(1500);
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "text", rename_all = "camelCase")]
pub enum Probe { Answer(String), Delegate, Blocked(String) }

fn blocked(e: io::Error) -> Probe {
    Probe::Blocked(match e.kind() {
        io::ErrorKind::PermissionDenied => "目标机拒绝访问，未尝试其他权限。",
        io::ErrorKind::NotFound => "目标机上找不到这个路径。",
        _ => "目标机无法读取该路径。",
    }.into())
}

fn directory(path: &Path, only: &str) -> Probe {
    let entries = match fs::read_dir(path) { Ok(it) => it, Err(e) => return blocked(e) };
    let mut rows = Vec::new();
    let mut size = 0;
    for (i, entry) in entries.enumerate() {
        if i == ENTRY_CAP { return Probe::Delegate; }
        let entry = match entry { Ok(e) => e, Err(e) => return blocked(e) };
        let ty = match entry.file_type() { Ok(t) => t, Err(e) => return blocked(e) };
        if only == "dirs" && !ty.is_dir() || only == "files" && !ty.is_file() { continue; }
        let label = if ty.is_dir() { "目录" } else if ty.is_file() { "文件" } else { "其他" };
        let name: String = entry.file_name().to_string_lossy().chars().map(|c| if c.is_control() { '�' } else { c }).collect();
        let row = format!("[{label}] {name}");
        size += row.len() + 1;
        if size > BYTE_CAP { return Probe::Delegate; }
        rows.push(row);
    }
    rows.sort_unstable();
    Probe::Answer(if rows.is_empty() { "没有符合条件的项目。".into() } else { rows.join("\n") })
}

fn text_file(path: &Path) -> Probe {
    match fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= BYTE_CAP as u64 => (),
        Ok(m) if m.is_file() => return Probe::Delegate,
        Ok(_) => return Probe::Blocked("不是普通文件，未读取。".into()),
        Err(e) => return blocked(e),
    }
    let mut data = Vec::new();
    let file = match fs::File::open(path) { Ok(f) => f, Err(e) => return blocked(e) };
    if let Err(e) = file.take(BYTE_CAP as u64 + 1).read_to_end(&mut data) { return blocked(e); }
    if data.len() > BYTE_CAP || data.contains(&0) { return Probe::Delegate; }
    match String::from_utf8(data) { Ok(s) => Probe::Answer(s), Err(_) => Probe::Delegate }
}

async fn bounded(f: impl FnOnce() -> Probe + Send + 'static) -> Probe {
    bounded_with(&SLOTS, DEADLINE, f).await
}

async fn bounded_with(slots: &'static tokio::sync::Semaphore, budget: Duration, f: impl FnOnce() -> Probe + Send + 'static) -> Probe {
    let Ok(permit) = slots.try_acquire() else { return Probe::Delegate };
    // Blocking disk I/O may outlive a deadline. Hold the slot until the actual
    // read exits; late values cannot start another task or update the chat.
    let job = tokio::task::spawn_blocking(move || { let _permit = permit; f() });
    match tokio::time::timeout(budget, job).await {
        Ok(Ok(out)) => out, Ok(Err(_)) => Probe::Blocked("读取已中断。".into()), Err(_) => Probe::Delegate,
    }
}

// Validate user/model syntax before canonicalizing; in particular C:foo and
// alternate data streams are not regular current-workspace filenames on Windows.
fn ordinary_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\0') { return false; }
    let normalized = path.replace('\\', "/");
    if normalized.starts_with("//") || normalized.split('/').any(|part| part == "..") { return false; }
    if !cfg!(windows) { return true; }
    windows_path_syntax(&normalized)
}

fn windows_path_syntax(path: &str) -> bool {
    let b = path.as_bytes();
    let tail = if b.len() >= 2 && b[1] == b':' {
        if !b[0].is_ascii_alphabetic() || b.get(2) != Some(&b'/') { return false; }
        &path[3..]
    } else {
        if path.starts_with('/') { return false; }
        path
    };
    !tail.contains(':') && !tail.split('/').any(|part| {
        let base = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$")
            || base.strip_prefix("COM").or_else(|| base.strip_prefix("LPT"))
                .is_some_and(|n| matches!(n,"1"|"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9"|"¹"|"²"|"³"))
    })
}

#[cfg(windows)]
fn local_drive(drive: u8) -> bool {
    #[link(name="kernel32")]
    unsafe extern "system" { fn GetDriveTypeW(root: *const u16) -> u32; }
    let root = [drive.to_ascii_uppercase() as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a live NUL-terminated UTF-16 absolute volume root.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

pub async fn workspace(root: PathBuf, path: String, list: bool) -> Probe {
    bounded(move || {
        if !ordinary_path(&path) || Path::new(&path).components().any(|c| c == Component::ParentDir) {
            return Probe::Blocked("快查仅限当前工作目录中的本地路径。".into());
        }
        let root_input = root.as_path();
        if Path::new(&path).is_absolute() && !Path::new(&path).starts_with(&root_input) {
            return Probe::Blocked("该路径不在当前工作目录内，未读取。".into());
        }
        let root = match fs::canonicalize(root) { Ok(p) => p, Err(e) => return blocked(e) };
        let full = match fs::canonicalize(root.join(path)) { Ok(p) => p, Err(e) => return blocked(e) };
        if !full.starts_with(root) { return Probe::Blocked("该路径不在当前工作目录内，未读取。".into()); }
        if list { directory(&full, "all") } else { text_file(&full) }
    }).await
}

// No arbitrary path accepted here. The actual user's entire utterance must
// match an explicit drive-root listing at sendLocal, never a model argument.
pub async fn bot_drive_listing(drive: String, only: String) -> Result<Probe, String> {
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() || !matches!(only.as_str(), "all"|"dirs"|"files") {
        return Err("无效的盘符或列表类型。".into());
    }
    #[cfg(windows)]
    return Ok(bounded(move || {
        if !local_drive(drive.as_bytes()[0]) { return Probe::Blocked("不是可快查的本地盘符，未读取。".into()); }
        directory(&PathBuf::from(format!(r"{}:\", drive.to_ascii_uppercase())), &only)
    }).await);
    #[cfg(not(windows))]
    Ok(Probe::Blocked("当前目标机不是 Windows，没有这个盘符。".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_device_aliases_are_not_workspace_files() {
        for path in ["D:foo","//server/share","//?/D:/","file:stream","D:/d/NUL.txt","com1","d/LPT².txt","/absolute"] {
            assert!(!windows_path_syntax(path),"{path}");
        }
        assert!(windows_path_syntax("D:/work/normal.txt"));
    }
    #[tokio::test]
    async fn slow_io_yields_no_partial_answer_or_late_callback() {
        static TEST_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let result = bounded_with(&TEST_SLOTS, Duration::from_millis(15), || {
            std::thread::sleep(Duration::from_millis(100));
            Probe::Answer("late".into())
        }).await;
        assert!(matches!(result, Probe::Delegate));
        assert!(matches!(bounded_with(&TEST_SLOTS, DEADLINE, || panic!("saturated")).await, Probe::Delegate));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_target_outside_workspace_is_not_authorized() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), "never returned").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        assert!(matches!(workspace(root.path().into(),"link/secret".into(),false).await,Probe::Blocked(_)));
    }
    #[tokio::test] async fn bounded_host_reads_are_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "abc").unwrap();
        assert!(matches!(workspace(dir.path().into(),"a".into(),false).await, Probe::Answer(s) if s=="abc"));
        assert!(matches!(directory(dir.path(),"all"), Probe::Answer(s) if s.contains("[文件] a")));
        assert!(matches!(workspace(dir.path().into(),"../gone".into(),false).await, Probe::Blocked(_)));
        for i in 0..ENTRY_CAP {fs::write(dir.path().join(i.to_string()), "").unwrap();}
        assert!(matches!(directory(dir.path(),"all"),Probe::Delegate));
        assert!(matches!(bot_drive_listing("D:abc".into(),"all".into()).await,Err(_)));
    }
}
