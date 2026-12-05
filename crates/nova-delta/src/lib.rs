//! Shared BSDIFF40 binary delta library for Nova incremental updates.
//!
//! Provides manifest types (`UpdateManifest`, `PlatformUpdate`, `FullAsset`, `DeltaAsset`),
//! streaming SHA-256 helpers, platform & delta selection, and atomic BSDIFF40 patch
//! generation/application backed by `qbsdiff` (pure-Rust `bzip2`/`libbz2-rs-sys`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use qbsdiff::{Bsdiff, Bspatch};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Current `update-manifest.json` schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Supported delta patch algorithm identifier.
pub const ALGORITHM_BSDIFF40: &str = "bsdiff40";

/// Standard release asset filename for the update manifest.
pub const MANIFEST_ASSET_NAME: &str = "update-manifest.json";

/// Standard 8-byte BSDIFF 4.x magic header.
pub const BSDIFF40_MAGIC: &[u8; 8] = b"BSDIFF40";

/// Standard BSDIFF 4.x header length in bytes.
const BSDIFF40_HEADER_LEN: usize = 32;

/// Streaming I/O chunk size for SHA-256 hashing (64 KiB).
const HASH_CHUNK_SIZE: usize = 64 * 1024;

/// Maximum permitted patch file size (1 GiB).
pub const MAX_PATCH_SIZE: u64 = 1024 * 1024 * 1024;

/// Maximum permitted source/target binary size (1 GiB).
pub const MAX_TARGET_SIZE: u64 = 1024 * 1024 * 1024;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Top-level release manifest (`update-manifest.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateManifest {
    pub schema_version: u32,
    pub version: String,
    pub channel: String,
    pub algorithm: String,
    pub platforms: BTreeMap<String, PlatformUpdate>,
}

/// Platform-specific full asset and incremental delta list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformUpdate {
    pub asset_prefix: String,
    pub exe_name: String,
    pub full: FullAsset,
    #[serde(default)]
    pub deltas: Vec<DeltaAsset>,
}

/// Full `.zip` update package metadata and extracted executable hash.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FullAsset {
    pub asset: String,
    pub size: u64,
    pub sha256: String,
    pub exe_size: u64,
    pub exe_sha256: String,
}

/// Incremental BSDIFF40 patch metadata targeting a specific prior executable hash.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeltaAsset {
    pub from_version: String,
    pub from_sha256: String,
    pub to_sha256: String,
    pub to_size: u64,
    pub asset: String,
    pub size: u64,
    pub sha256: String,
}

/// Summary produced by [`create_patch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PatchSummary {
    pub from_sha256: String,
    pub from_size: u64,
    pub to_sha256: String,
    pub to_size: u64,
    pub patch_sha256: String,
    pub patch_size: u64,
    pub algorithm: String,
}

/// Summary produced by [`apply_patch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApplySummary {
    pub patch_sha256: String,
    pub to_sha256: String,
    pub to_size: u64,
}

/// Error type returned by `nova_delta` operations.
#[derive(Debug)]
pub enum DeltaError {
    Io {
        context: String,
        source: io::Error,
    },
    InvalidPatchHeader {
        reason: String,
    },
    SizeLimitExceeded {
        kind: &'static str,
        actual: u64,
        limit: u64,
    },
    HashMismatch {
        kind: &'static str,
        expected: String,
        actual: String,
    },
    SizeMismatch {
        kind: &'static str,
        expected: u64,
        actual: u64,
    },
    PatchCreate(String),
    PatchApply(String),
}

impl DeltaError {
    fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

impl fmt::Display for DeltaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::InvalidPatchHeader { reason } => write!(f, "invalid BSDIFF40 patch header: {reason}"),
            Self::SizeLimitExceeded {
                kind,
                actual,
                limit,
            } => write!(
                f,
                "{kind} size {actual} bytes exceeds safety limit of {limit} bytes"
            ),
            Self::HashMismatch {
                kind,
                expected,
                actual,
            } => write!(
                f,
                "{kind} SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            Self::SizeMismatch {
                kind,
                expected,
                actual,
            } => write!(
                f,
                "{kind} size mismatch: expected {expected} bytes, got {actual} bytes"
            ),
            Self::PatchCreate(msg) => write!(f, "failed to create BSDIFF40 patch: {msg}"),
            Self::PatchApply(msg) => write!(f, "failed to apply BSDIFF40 patch: {msg}"),
        }
    }
}

impl std::error::Error for DeltaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Computes the lowercase 64-character hexadecimal SHA-256 digest of a file using 64 KiB streaming chunks.
pub fn sha256_file(path: &Path) -> Result<String, DeltaError> {
    let file = File::open(path)
        .map_err(|err| DeltaError::io(format!("failed to open '{}' for hashing", path.display()), err))?;
    let mut reader = BufReader::with_capacity(HASH_CHUNK_SIZE, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; HASH_CHUNK_SIZE];
    loop {
        let read = reader
            .read(&mut buf)
            .map_err(|err| DeltaError::io(format!("failed to read '{}' for hashing", path.display()), err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

/// Computes the lowercase 64-character hexadecimal SHA-256 digest of an in-memory byte slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    encode_hex_lower(&digest)
}

/// Compares two hex hashes with leading/trailing whitespace trimmed and ASCII case-insensitivity.
///
/// Returns `false` if either trimmed hash is empty.
pub fn hashes_equal(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

/// Returns the canonical platform key for the compiled target (`std::env::consts::{OS, ARCH}`).
pub fn current_platform_key() -> &'static str {
    platform_key_for(std::env::consts::OS, std::env::consts::ARCH).unwrap_or("unknown")
}

/// Maps `(os, arch)` to one of Nova's canonical platform keys.
pub fn platform_key_for(os: &str, arch: &str) -> Option<&'static str> {
    let os_norm = os.trim().to_ascii_lowercase();
    let arch_norm = arch.trim().to_ascii_lowercase();
    let canonical_os = match os_norm.as_str() {
        "windows" => "windows",
        "macos" | "darwin" => "macos",
        "linux" => "linux",
        _ => return None,
    };
    let canonical_arch = match arch_norm.as_str() {
        "x86_64" | "amd64" | "x64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => return None,
    };
    match (canonical_os, canonical_arch) {
        ("windows", "x86_64") => Some("windows-x86_64"),
        ("windows", "aarch64") => Some("windows-aarch64"),
        ("macos", "aarch64") => Some("macos-aarch64"),
        ("macos", "x86_64") => Some("macos-x86_64"),
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-aarch64"),
        _ => None,
    }
}

/// Selects a [`PlatformUpdate`] from `manifest` after validating `schema_version == SCHEMA_VERSION`.
///
/// Looks up `platform_key` first, then falls back to matching `asset_prefix` if provided.
pub fn select_platform<'a>(
    manifest: &'a UpdateManifest,
    platform_key: &str,
    asset_prefix: Option<&str>,
) -> Option<&'a PlatformUpdate> {
    if manifest.schema_version != SCHEMA_VERSION {
        return None;
    }
    if let Some(platform) = manifest.platforms.get(platform_key) {
        return Some(platform);
    }
    let prefix = asset_prefix?.trim();
    if prefix.is_empty() {
        return None;
    }
    manifest
        .platforms
        .values()
        .find(|platform| platform.asset_prefix == prefix)
}

/// Selects a matching BSDIFF40 [`DeltaAsset`] for `local_exe_sha256`.
///
/// Validates `schema_version == SCHEMA_VERSION`, `algorithm == ALGORITHM_BSDIFF40`,
/// matching `from_sha256`, non-empty `asset`/`sha256`/`to_sha256`, and `size > 0`.
pub fn select_delta<'a>(
    manifest: &'a UpdateManifest,
    platform_key: &str,
    asset_prefix: Option<&str>,
    local_exe_sha256: &str,
) -> Option<&'a DeltaAsset> {
    if manifest.schema_version != SCHEMA_VERSION {
        return None;
    }
    if manifest.algorithm != ALGORITHM_BSDIFF40 {
        return None;
    }
    if local_exe_sha256.trim().is_empty() {
        return None;
    }
    let platform = select_platform(manifest, platform_key, asset_prefix)?;
    platform.deltas.iter().find(|delta| {
        hashes_equal(&delta.from_sha256, local_exe_sha256)
            && !delta.asset.trim().is_empty()
            && !delta.sha256.trim().is_empty()
            && !delta.to_sha256.trim().is_empty()
            && delta.size > 0
    })
}

/// Generates a standard `BSDIFF40` patch from `old_path` to `new_path` and atomically writes it to `patch_path`.
pub fn create_patch(
    old_path: &Path,
    new_path: &Path,
    patch_path: &Path,
) -> Result<PatchSummary, DeltaError> {
    let old_bytes = read_bounded_file(old_path, "source", MAX_TARGET_SIZE)?;
    let new_bytes = read_bounded_file(new_path, "target", MAX_TARGET_SIZE)?;

    let from_size = old_bytes.len() as u64;
    let to_size = new_bytes.len() as u64;
    let from_sha256 = sha256_bytes(&old_bytes);
    let to_sha256 = sha256_bytes(&new_bytes);

    let (temp_guard, temp_file) = create_temp_file_near(patch_path)?;
    let (patch_size, patch_sha256, header_prefix) = {
        let mut writer = HashingWriter::new(
            BufWriter::with_capacity(HASH_CHUNK_SIZE, temp_file),
            MAX_PATCH_SIZE,
            "patch",
        );

        let written = Bsdiff::new(&old_bytes, &new_bytes)
            .compare(&mut writer)
            .map_err(|err| DeltaError::PatchCreate(err.to_string()))?;

        writer
            .flush()
            .map_err(|err| DeltaError::io("failed to flush temporary patch file", err))?;

        let (inner, total_written, sha256, prefix) = writer.finish();
        if total_written != written {
            return Err(DeltaError::SizeMismatch {
                kind: "patch",
                expected: written,
                actual: total_written,
            });
        }
        let file = inner
            .into_inner()
            .map_err(|err| DeltaError::io("failed to flush buffered temporary patch file", err.into_error()))?;
        drop(file);
        (total_written, sha256, prefix)
    };

    if header_prefix.len() < BSDIFF40_MAGIC.len()
        || &header_prefix[..BSDIFF40_MAGIC.len()] != BSDIFF40_MAGIC
    {
        return Err(DeltaError::InvalidPatchHeader {
            reason: "generated patch does not start with BSDIFF40 magic".to_string(),
        });
    }

    temp_guard.persist(patch_path)?;

    Ok(PatchSummary {
        from_sha256,
        from_size,
        to_sha256,
        to_size,
        patch_sha256,
        patch_size,
        algorithm: ALGORITHM_BSDIFF40.to_string(),
    })
}

/// Applies a `BSDIFF40` patch from `patch_path` onto `old_path` and atomically writes the result to `out_path`.
///
/// Verifies `expected_patch_sha256` before patching, enforces `MAX_PATCH_SIZE` / `MAX_TARGET_SIZE`
/// safety bounds (including the header-declared target size), writes through a same-directory temp
/// file, and validates `expected_to_size` and `expected_to_sha256` before moving the result into place.
pub fn apply_patch(
    old_path: &Path,
    patch_path: &Path,
    out_path: &Path,
    expected_patch_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    expected_to_size: Option<u64>,
) -> Result<ApplySummary, DeltaError> {
    if let Some(exp_size) = expected_to_size {
        if exp_size > MAX_TARGET_SIZE {
            return Err(DeltaError::SizeLimitExceeded {
                kind: "expected target",
                actual: exp_size,
                limit: MAX_TARGET_SIZE,
            });
        }
    }

    let patch_bytes = read_bounded_file(patch_path, "patch", MAX_PATCH_SIZE)?;
    let patch_sha256 = sha256_bytes(&patch_bytes);

    if let Some(expected_patch) = expected_patch_sha256 {
        if !hashes_equal(&patch_sha256, expected_patch) {
            return Err(DeltaError::HashMismatch {
                kind: "patch",
                expected: expected_patch.trim().to_ascii_lowercase(),
                actual: patch_sha256,
            });
        }
    }

    let declared_target_size = validate_bsdiff40_header(&patch_bytes)?;
    if declared_target_size > MAX_TARGET_SIZE {
        return Err(DeltaError::SizeLimitExceeded {
            kind: "declared target",
            actual: declared_target_size,
            limit: MAX_TARGET_SIZE,
        });
    }
    if let Some(exp_size) = expected_to_size {
        if declared_target_size != exp_size {
            return Err(DeltaError::SizeMismatch {
                kind: "target",
                expected: exp_size,
                actual: declared_target_size,
            });
        }
    }

    let patcher = Bspatch::new(&patch_bytes)
        .map_err(|err| DeltaError::InvalidPatchHeader {
            reason: err.to_string(),
        })?;
    let hint_size = patcher.hint_target_size();
    if hint_size != declared_target_size {
        return Err(DeltaError::InvalidPatchHeader {
            reason: format!(
                "inconsistent target size in patch header ({hint_size} vs {declared_target_size})"
            ),
        });
    }

    let old_bytes = read_bounded_file(old_path, "source", MAX_TARGET_SIZE)?;

    let (temp_guard, temp_file) = create_temp_file_near(out_path)?;
    let (to_size, to_sha256) = {
        let mut writer = HashingWriter::new(
            BufWriter::with_capacity(HASH_CHUNK_SIZE, temp_file),
            declared_target_size,
            "target",
        );

        let written = patcher
            .apply(&old_bytes, &mut writer)
            .map_err(|err| DeltaError::PatchApply(err.to_string()))?;

        writer
            .flush()
            .map_err(|err| DeltaError::io("failed to flush temporary patched output", err))?;

        let (inner, total_written, sha256, _) = writer.finish();
        let file = inner
            .into_inner()
            .map_err(|err| DeltaError::io("failed to flush buffered temporary patched output", err.into_error()))?;
        drop(file);

        if total_written != written {
            return Err(DeltaError::SizeMismatch {
                kind: "target",
                expected: written,
                actual: total_written,
            });
        }
        (total_written, sha256)
    };

    if to_size != declared_target_size {
        return Err(DeltaError::SizeMismatch {
            kind: "target",
            expected: declared_target_size,
            actual: to_size,
        });
    }
    if let Some(exp_size) = expected_to_size {
        if to_size != exp_size {
            return Err(DeltaError::SizeMismatch {
                kind: "target",
                expected: exp_size,
                actual: to_size,
            });
        }
    }
    if let Some(expected_to) = expected_to_sha256 {
        if !hashes_equal(&to_sha256, expected_to) {
            return Err(DeltaError::HashMismatch {
                kind: "target",
                expected: expected_to.trim().to_ascii_lowercase(),
                actual: to_sha256,
            });
        }
    }

    temp_guard.persist(out_path)?;

    Ok(ApplySummary {
        patch_sha256,
        to_sha256,
        to_size,
    })
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_bsdiff_int(bytes: &[u8]) -> i64 {
    let raw = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    if (raw & (1u64 << 63)) == 0 {
        raw as i64
    } else if raw == (1u64 << 63) {
        i64::MIN
    } else {
        ((raw & ((1u64 << 63) - 1)) as i64).wrapping_neg()
    }
}

fn validate_bsdiff40_header(patch: &[u8]) -> Result<u64, DeltaError> {
    if patch.len() < BSDIFF40_HEADER_LEN {
        return Err(DeltaError::InvalidPatchHeader {
            reason: format!(
                "patch too short ({} bytes, expected at least {BSDIFF40_HEADER_LEN})",
                patch.len()
            ),
        });
    }
    if &patch[..BSDIFF40_MAGIC.len()] != BSDIFF40_MAGIC {
        return Err(DeltaError::InvalidPatchHeader {
            reason: "missing BSDIFF40 magic".to_string(),
        });
    }

    let csize = decode_bsdiff_int(&patch[8..16]);
    let dsize = decode_bsdiff_int(&patch[16..24]);
    let tsize = decode_bsdiff_int(&patch[24..32]);

    if csize < 0 || dsize < 0 || tsize < 0 {
        return Err(DeltaError::InvalidPatchHeader {
            reason: format!("negative length field in header (ctrl={csize}, diff={dsize}, target={tsize})"),
        });
    }

    let csize_u64 = csize as u64;
    let dsize_u64 = dsize as u64;
    let tsize_u64 = tsize as u64;

    let min_patch_len = (BSDIFF40_HEADER_LEN as u64)
        .checked_add(csize_u64)
        .and_then(|v| v.checked_add(dsize_u64));
    match min_patch_len {
        Some(len) if len <= patch.len() as u64 => Ok(tsize_u64),
        _ => Err(DeltaError::InvalidPatchHeader {
            reason: format!(
                "header section lengths (ctrl={csize_u64}, diff={dsize_u64}) exceed patch size {}",
                patch.len()
            ),
        }),
    }
}

fn read_bounded_file(path: &Path, kind: &'static str, limit: u64) -> Result<Vec<u8>, DeltaError> {
    let meta = fs::metadata(path).map_err(|err| {
        DeltaError::io(format!("failed to stat {kind} file '{}'", path.display()), err)
    })?;
    let declared_len = meta.len();
    if declared_len > limit {
        return Err(DeltaError::SizeLimitExceeded {
            kind,
            actual: declared_len,
            limit,
        });
    }

    let file = File::open(path).map_err(|err| {
        DeltaError::io(format!("failed to open {kind} file '{}'", path.display()), err)
    })?;
    let mut reader = BufReader::with_capacity(HASH_CHUNK_SIZE, file);
    let mut data = Vec::with_capacity(usize::try_from(declared_len).unwrap_or(0));
    let mut chunk = [0u8; HASH_CHUNK_SIZE];
    loop {
        let n = reader.read(&mut chunk).map_err(|err| {
            DeltaError::io(format!("failed to read {kind} file '{}'", path.display()), err)
        })?;
        if n == 0 {
            break;
        }
        let next_len = (data.len() as u64).saturating_add(n as u64);
        if next_len > limit {
            return Err(DeltaError::SizeLimitExceeded {
                kind,
                actual: next_len,
                limit,
            });
        }
        data.extend_from_slice(&chunk[..n]);
    }
    Ok(data)
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn persist(mut self, dest: &Path) -> Result<(), DeltaError> {
        fs::rename(&self.path, dest).map_err(|err| {
            DeltaError::io(
                format!(
                    "failed to move temporary file '{}' to '{}'",
                    self.path.display(),
                    dest.display()
                ),
                err,
            )
        })?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_temp_file_near(dest: &Path) -> Result<(TempFileGuard, File), DeltaError> {
    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => {
            fs::create_dir_all(p).map_err(|err| {
                DeltaError::io(
                    format!("failed to create parent directory '{}'", p.display()),
                    err,
                )
            })?;
            p
        }
        _ => Path::new("."),
    };
    let stem = dest
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("output");
    let pid = std::process::id();

    for _ in 0..1024 {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".{stem}.nova-delta-tmp-{pid}-{seq}");
        let temp_path = parent.join(temp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => {
                return Ok((
                    TempFileGuard {
                        path: temp_path,
                        armed: true,
                    },
                    file,
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(DeltaError::io(
                    format!("failed to create temporary file '{}'", temp_path.display()),
                    err,
                ));
            }
        }
    }

    Err(DeltaError::io(
        format!(
            "failed to allocate unique temporary file in '{}'",
            parent.display()
        ),
        io::Error::new(io::ErrorKind::AlreadyExists, "exhausted temporary filenames"),
    ))
}

struct HashingWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    written: u64,
    limit: u64,
    kind: &'static str,
    prefix: Vec<u8>,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W, limit: u64, kind: &'static str) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            written: 0,
            limit,
            kind,
            prefix: Vec::with_capacity(BSDIFF40_MAGIC.len()),
        }
    }

    fn finish(self) -> (W, u64, String, Vec<u8>) {
        let hash = encode_hex_lower(&self.hasher.finalize());
        (self.inner, self.written, hash, self.prefix)
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let next = self.written.saturating_add(buf.len() as u64);
        if next > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} output exceeded limit of {} bytes",
                    self.kind, self.limit
                ),
            ));
        }
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        if self.prefix.len() < BSDIFF40_MAGIC.len() {
            let take = (BSDIFF40_MAGIC.len() - self.prefix.len()).min(n);
            self.prefix.extend_from_slice(&buf[..take]);
        }
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_synthetic_binary(size: usize, seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(size);
        let mut state = seed;
        for i in 0..size {
            // Mix structured repeating code-like blocks with pseudo-random payload.
            if (i % 4096) < 256 {
                out.push(((i / 4096) ^ (i % 256)) as u8);
            } else {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                out.push((state >> 32) as u8);
            }
        }
        out
    }

    fn mutate_realistic_binary(old: &[u8]) -> Vec<u8> {
        // Simulate an LTO executable update:
        // - shifted blocks due to inserted bytes near the front
        // - small in-place instruction/offset tweaks across the binary
        // - deleted block in the middle
        // - appended new data near the end
        let mut new = Vec::with_capacity(old.len() + 4096);
        new.extend_from_slice(&old[..8192]);
        new.extend_from_slice(&vec![0x90u8; 1537]); // insertion shifts everything after
        new.extend_from_slice(&old[8192..old.len() / 2]);
        // Delete 777 bytes in the middle
        new.extend_from_slice(&old[(old.len() / 2 + 777)..]);
        // Simulate shifted relative call displacements every ~16 KiB
        for idx in (4096..new.len().saturating_sub(4)).step_by(16384) {
            new[idx] = new[idx].wrapping_add(0x06);
            new[idx + 1] = new[idx + 1].wrapping_add(0x01);
        }
        // Append new resource/asset trailer
        new.extend_from_slice(b"NOVA_EMBEDDED_RESOURCE_V2_PAYLOAD");
        new
    }

    fn sample_manifest() -> UpdateManifest {
        let mut platforms = BTreeMap::new();
        platforms.insert(
            "windows-x86_64".to_string(),
            PlatformUpdate {
                asset_prefix: "nova".to_string(),
                exe_name: "Nova.exe".to_string(),
                full: FullAsset {
                    asset: "nova-1.2.3.zip".to_string(),
                    size: 40_000_000,
                    sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        .to_string(),
                    exe_size: 95_000_000,
                    exe_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                        .to_string(),
                },
                deltas: vec![
                    DeltaAsset {
                        from_version: "1.2.2".to_string(),
                        from_sha256:
                            "1111111111111111111111111111111111111111111111111111111111111111"
                                .to_string(),
                        to_sha256:
                            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                                .to_string(),
                        to_size: 95_000_000,
                        asset: "nova-delta-1.2.2-to-1.2.3.patch".to_string(),
                        size: 2_500_000,
                        sha256:
                            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                                .to_string(),
                    },
                    DeltaAsset {
                        from_version: "1.2.1".to_string(),
                        from_sha256:
                            "2222222222222222222222222222222222222222222222222222222222222222"
                                .to_string(),
                        to_sha256:
                            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                                .to_string(),
                        to_size: 95_000_000,
                        asset: "nova-delta-1.2.1-to-1.2.3.patch".to_string(),
                        size: 3_100_000,
                        sha256:
                            "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
                                .to_string(),
                    },
                ],
            },
        );
        platforms.insert(
            "macos-aarch64".to_string(),
            PlatformUpdate {
                asset_prefix: "nova-macos-aarch64".to_string(),
                exe_name: "Nova".to_string(),
                full: FullAsset {
                    asset: "nova-macos-aarch64-1.2.3.zip".to_string(),
                    size: 38_000_000,
                    sha256: "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
                        .to_string(),
                    exe_size: 90_000_000,
                    exe_sha256: "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
                        .to_string(),
                },
                deltas: Vec::new(),
            },
        );

        UpdateManifest {
            schema_version: SCHEMA_VERSION,
            version: "1.2.3".to_string(),
            channel: "release".to_string(),
            algorithm: ALGORITHM_BSDIFF40.to_string(),
            platforms,
        }
    }

    fn count_temp_files(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".nova-delta-tmp-")
            })
            .count()
    }

    #[test]
    fn sha256_bytes_and_file_match_known_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let dir = tempdir().unwrap();
        let file = dir.path().join("streaming.bin");
        // Larger than 64 KiB chunk size to exercise multi-chunk streaming.
        let payload = make_synthetic_binary(200_000, 42);
        fs::write(&file, &payload).unwrap();

        let from_file = sha256_file(&file).unwrap();
        let from_bytes = sha256_bytes(&payload);
        assert_eq!(from_file.len(), 64);
        assert_eq!(from_file, from_bytes);
        assert_eq!(from_file, from_file.to_ascii_lowercase());
    }

    #[test]
    fn hashes_equal_trims_and_ignores_ascii_case() {
        assert!(hashes_equal(
            "  BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD\n",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        ));
        assert!(!hashes_equal("", ""));
        assert!(!hashes_equal("   ", "   "));
        assert!(!hashes_equal("aaaa", "aaab"));
    }

    #[test]
    fn platform_keys_cover_all_supported_targets() {
        assert_eq!(platform_key_for("windows", "x86_64"), Some("windows-x86_64"));
        assert_eq!(platform_key_for("windows", "aarch64"), Some("windows-aarch64"));
        assert_eq!(platform_key_for("macos", "aarch64"), Some("macos-aarch64"));
        assert_eq!(platform_key_for("macos", "x86_64"), Some("macos-x86_64"));
        assert_eq!(platform_key_for("linux", "x86_64"), Some("linux-x86_64"));
        assert_eq!(platform_key_for("linux", "aarch64"), Some("linux-aarch64"));
        assert_eq!(platform_key_for("darwin", "arm64"), Some("macos-aarch64"));
        assert_eq!(platform_key_for("linux", "amd64"), Some("linux-x86_64"));
        assert_eq!(platform_key_for("freebsd", "x86_64"), None);
        assert_eq!(platform_key_for("windows", "x86"), None);
        assert!(!current_platform_key().is_empty());
    }

    #[test]
    fn manifest_serde_roundtrip_uses_exact_camelcase_keys() {
        let manifest = sample_manifest();
        let json = serde_json::to_string_pretty(&manifest).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["version"], "1.2.3");
        assert_eq!(value["channel"], "release");
        assert_eq!(value["algorithm"], "bsdiff40");
        assert_eq!(value["platforms"]["windows-x86_64"]["assetPrefix"], "nova");
        assert_eq!(value["platforms"]["windows-x86_64"]["exeName"], "Nova.exe");
        assert_eq!(
            value["platforms"]["windows-x86_64"]["full"]["exeSize"],
            95_000_000
        );
        assert_eq!(
            value["platforms"]["windows-x86_64"]["full"]["exeSha256"],
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert_eq!(
            value["platforms"]["windows-x86_64"]["deltas"][0]["fromVersion"],
            "1.2.2"
        );
        assert_eq!(
            value["platforms"]["windows-x86_64"]["deltas"][0]["fromSha256"],
            "1111111111111111111111111111111111111111111111111111111111111111"
        );
        assert_eq!(
            value["platforms"]["windows-x86_64"]["deltas"][0]["toSha256"],
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert_eq!(
            value["platforms"]["windows-x86_64"]["deltas"][0]["toSize"],
            95_000_000
        );

        let parsed: UpdateManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, manifest);
    }

    #[test]
    fn select_platform_and_select_delta_edge_cases() {
        let manifest = sample_manifest();

        // Direct platform key match + case-insensitive & whitespace-tolerant hash match
        let delta = select_delta(
            &manifest,
            "windows-x86_64",
            Some("nova"),
            "  1111111111111111111111111111111111111111111111111111111111111111 \n"
                .to_ascii_uppercase()
                .as_str(),
        )
        .expect("should match 1.2.2 delta");
        assert_eq!(delta.from_version, "1.2.2");

        // Fallback via asset_prefix when platform_key is absent
        let platform = select_platform(&manifest, "windows-aarch64", Some("nova"))
            .expect("should fall back to matching asset_prefix");
        assert_eq!(platform.asset_prefix, "nova");
        let delta_fallback = select_delta(
            &manifest,
            "windows-aarch64",
            Some("nova"),
            "2222222222222222222222222222222222222222222222222222222222222222",
        )
        .expect("should match 1.2.1 delta via asset_prefix fallback");
        assert_eq!(delta_fallback.from_version, "1.2.1");

        // Wrong from_sha256 -> None
        assert!(select_delta(
            &manifest,
            "windows-x86_64",
            Some("nova"),
            "9999999999999999999999999999999999999999999999999999999999999999"
        )
        .is_none());

        // Empty local hash -> None
        assert!(select_delta(&manifest, "windows-x86_64", Some("nova"), "   ").is_none());

        // Unknown schemaVersion -> None for both select_platform and select_delta
        let mut bad_schema = manifest.clone();
        bad_schema.schema_version = 2;
        assert!(select_platform(&bad_schema, "windows-x86_64", Some("nova")).is_none());
        assert!(select_delta(
            &bad_schema,
            "windows-x86_64",
            Some("nova"),
            "1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_none());

        // Unknown algorithm -> None for select_delta
        let mut bad_algo = manifest.clone();
        bad_algo.algorithm = "zstd".to_string();
        assert!(select_delta(
            &bad_algo,
            "windows-x86_64",
            Some("nova"),
            "1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_none());

        // Incomplete delta entries (empty asset/sha256/to_sha256 or size == 0) must be skipped
        let mut invalid_deltas = manifest.clone();
        invalid_deltas.platforms.get_mut("windows-x86_64").unwrap().deltas[0].size = 0;
        assert!(select_delta(
            &invalid_deltas,
            "windows-x86_64",
            None,
            "1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_none());

        {
            let entry = invalid_deltas.platforms.get_mut("windows-x86_64").unwrap();
            entry.deltas[0].size = 123;
            entry.deltas[0].asset = "   ".to_string();
        }
        assert!(select_delta(
            &invalid_deltas,
            "windows-x86_64",
            None,
            "1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_none());

        {
            let entry = invalid_deltas.platforms.get_mut("windows-x86_64").unwrap();
            entry.deltas[0].asset = "patch.bin".to_string();
            entry.deltas[0].sha256.clear();
        }
        assert!(select_delta(
            &invalid_deltas,
            "windows-x86_64",
            None,
            "1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_none());

        {
            let entry = invalid_deltas.platforms.get_mut("windows-x86_64").unwrap();
            entry.deltas[0].sha256 = "cccc".to_string();
            entry.deltas[0].to_sha256.clear();
        }
        assert!(select_delta(
            &invalid_deltas,
            "windows-x86_64",
            None,
            "1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_none());
    }

    #[test]
    fn roundtrip_realistic_binary_shifted_blocks_insertions_and_deletions() {
        let dir = tempdir().unwrap();
        let old_path = dir.path().join("old.bin");
        let new_path = dir.path().join("new.bin");
        let patch_path = dir.path().join("delta.patch");
        let out_path = dir.path().join("patched.bin");

        // 512 KiB synthetic binary with realistic shifted blocks and edits.
        let old_data = make_synthetic_binary(512 * 1024, 0x1234_5678_9abc_def0);
        let new_data = mutate_realistic_binary(&old_data);

        fs::write(&old_path, &old_data).unwrap();
        fs::write(&new_path, &new_data).unwrap();

        let summary = create_patch(&old_path, &new_path, &patch_path).unwrap();
        assert_eq!(summary.algorithm, ALGORITHM_BSDIFF40);
        assert_eq!(summary.from_size, old_data.len() as u64);
        assert_eq!(summary.to_size, new_data.len() as u64);
        assert_eq!(summary.from_sha256, sha256_bytes(&old_data));
        assert_eq!(summary.to_sha256, sha256_bytes(&new_data));

        // Verify standard BSDIFF40 header and dramatic size reduction.
        let patch_bytes = fs::read(&patch_path).unwrap();
        assert!(patch_bytes.starts_with(BSDIFF40_MAGIC));
        assert_eq!(patch_bytes.len() as u64, summary.patch_size);
        assert_eq!(sha256_bytes(&patch_bytes), summary.patch_sha256);
        assert!(
            summary.patch_size < summary.to_size / 4,
            "expected substantial delta compression, got {} vs {} bytes",
            summary.patch_size,
            summary.to_size
        );

        // Apply with full SHA-256 + size verification (uppercase hashes to check case-insensitivity).
        let applied = apply_patch(
            &old_path,
            &patch_path,
            &out_path,
            Some(&summary.patch_sha256.to_ascii_uppercase()),
            Some(&summary.to_sha256.to_ascii_uppercase()),
            Some(summary.to_size),
        )
        .unwrap();

        assert_eq!(applied.patch_sha256, summary.patch_sha256);
        assert_eq!(applied.to_sha256, summary.to_sha256);
        assert_eq!(applied.to_size, summary.to_size);
        assert_eq!(fs::read(&out_path).unwrap(), new_data);
        assert_eq!(count_temp_files(dir.path()), 0);
    }

    #[test]
    fn roundtrip_identical_and_empty_edge_cases_and_overwrite_existing() {
        let dir = tempdir().unwrap();

        // Identical files
        let same_a = dir.path().join("same_a.bin");
        let same_b = dir.path().join("same_b.bin");
        let patch = dir.path().join("same.patch");
        let out = dir.path().join("out.bin");
        let data = make_synthetic_binary(32 * 1024, 99);
        fs::write(&same_a, &data).unwrap();
        fs::write(&same_b, &data).unwrap();
        // Pre-populate output file to verify atomic overwrite on Windows & Unix.
        fs::write(&out, b"stale previous content").unwrap();

        let summary = create_patch(&same_a, &same_b, &patch).unwrap();
        assert!(summary.patch_size < 1024);
        let applied = apply_patch(
            &same_a,
            &patch,
            &out,
            Some(&summary.patch_sha256),
            Some(&summary.to_sha256),
            Some(summary.to_size),
        )
        .unwrap();
        assert_eq!(applied.to_sha256, summary.to_sha256);
        assert_eq!(fs::read(&out).unwrap(), data);

        // Empty -> non-empty and non-empty -> empty
        let empty = dir.path().join("empty.bin");
        let small = dir.path().join("small.bin");
        let p1 = dir.path().join("e2s.patch");
        let p2 = dir.path().join("s2e.patch");
        let o1 = dir.path().join("o1.bin");
        let o2 = dir.path().join("o2.bin");
        fs::write(&empty, b"").unwrap();
        fs::write(&small, b"hello nova delta!").unwrap();

        let s1 = create_patch(&empty, &small, &p1).unwrap();
        apply_patch(&empty, &p1, &o1, Some(&s1.patch_sha256), Some(&s1.to_sha256), Some(s1.to_size)).unwrap();
        assert_eq!(fs::read(&o1).unwrap(), b"hello nova delta!");

        let s2 = create_patch(&small, &empty, &p2).unwrap();
        apply_patch(&small, &p2, &o2, Some(&s2.patch_sha256), Some(&s2.to_sha256), Some(s2.to_size)).unwrap();
        assert_eq!(fs::read(&o2).unwrap(), b"");
        assert_eq!(count_temp_files(dir.path()), 0);
    }

    #[test]
    fn rejects_wrong_patch_sha256_to_sha256_to_size_and_wrong_source() {
        let dir = tempdir().unwrap();
        let old_path = dir.path().join("old.bin");
        let wrong_old_path = dir.path().join("wrong_old.bin");
        let new_path = dir.path().join("new.bin");
        let patch_path = dir.path().join("delta.patch");
        let out_path = dir.path().join("out.bin");

        let old_data = make_synthetic_binary(64 * 1024, 7);
        let mut wrong_old_data = old_data.clone();
        wrong_old_data[1234] ^= 0xff;
        let new_data = mutate_realistic_binary(&old_data);

        fs::write(&old_path, &old_data).unwrap();
        fs::write(&wrong_old_path, &wrong_old_data).unwrap();
        fs::write(&new_path, &new_data).unwrap();

        let summary = create_patch(&old_path, &new_path, &patch_path).unwrap();

        // 1. Wrong patch_sha256
        let err = apply_patch(
            &old_path,
            &patch_path,
            &out_path,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            Some(&summary.to_sha256),
            Some(summary.to_size),
        )
        .unwrap_err();
        assert!(matches!(err, DeltaError::HashMismatch { kind: "patch", .. }));
        assert!(!out_path.exists());

        // 2. Wrong to_sha256
        let err = apply_patch(
            &old_path,
            &patch_path,
            &out_path,
            Some(&summary.patch_sha256),
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            Some(summary.to_size),
        )
        .unwrap_err();
        assert!(matches!(err, DeltaError::HashMismatch { kind: "target", .. }));
        assert!(!out_path.exists());

        // 3. Wrong to_size
        let err = apply_patch(
            &old_path,
            &patch_path,
            &out_path,
            Some(&summary.patch_sha256),
            Some(&summary.to_sha256),
            Some(summary.to_size + 1),
        )
        .unwrap_err();
        assert!(matches!(err, DeltaError::SizeMismatch { kind: "target", .. }));
        assert!(!out_path.exists());

        // 4. Wrong source binary (simulating mismatched from_sha256)
        let err = apply_patch(
            &wrong_old_path,
            &patch_path,
            &out_path,
            Some(&summary.patch_sha256),
            Some(&summary.to_sha256),
            Some(summary.to_size),
        )
        .unwrap_err();
        assert!(matches!(err, DeltaError::HashMismatch { kind: "target", .. }));
        assert!(!out_path.exists());
        assert_eq!(count_temp_files(dir.path()), 0);
    }

    #[test]
    fn rejects_corrupted_truncated_and_malicious_patches() {
        let dir = tempdir().unwrap();
        let old_path = dir.path().join("old.bin");
        let new_path = dir.path().join("new.bin");
        let valid_patch = dir.path().join("valid.patch");
        let out_path = dir.path().join("out.bin");

        let old_data = make_synthetic_binary(32 * 1024, 123);
        let new_data = mutate_realistic_binary(&old_data);
        fs::write(&old_path, &old_data).unwrap();
        fs::write(&new_path, &new_data).unwrap();
        create_patch(&old_path, &new_path, &valid_patch).unwrap();
        let valid_bytes = fs::read(&valid_patch).unwrap();

        // 1. Truncated header (< 32 bytes)
        let short_patch = dir.path().join("short.patch");
        fs::write(&short_patch, b"BSDIFF40short").unwrap();
        let err = apply_patch(&old_path, &short_patch, &out_path, None, None, None).unwrap_err();
        assert!(matches!(err, DeltaError::InvalidPatchHeader { .. }));
        assert!(!out_path.exists());

        // 2. Bad magic
        let mut bad_magic = valid_bytes.clone();
        bad_magic[0..8].copy_from_slice(b"NOTBSDIF");
        let bad_magic_path = dir.path().join("bad_magic.patch");
        fs::write(&bad_magic_path, &bad_magic).unwrap();
        let err = apply_patch(&old_path, &bad_magic_path, &out_path, None, None, None).unwrap_err();
        assert!(matches!(err, DeltaError::InvalidPatchHeader { .. }));

        // 3. Negative header lengths (high bit set, guarding against u64 wraparound)
        let mut neg_header = [0u8; 64];
        neg_header[..8].copy_from_slice(BSDIFF40_MAGIC);
        neg_header[8..16].copy_from_slice(&(1u64 << 63 | 16).to_le_bytes()); // -16
        let neg_path = dir.path().join("neg.patch");
        fs::write(&neg_path, &neg_header).unwrap();
        let err = apply_patch(&old_path, &neg_path, &out_path, None, None, None).unwrap_err();
        assert!(matches!(err, DeltaError::InvalidPatchHeader { .. }));

        // 4. Absurd declared target size (> 1 GiB)
        let mut huge_target = [0u8; 64];
        huge_target[..8].copy_from_slice(BSDIFF40_MAGIC);
        huge_target[24..32].copy_from_slice(&(MAX_TARGET_SIZE + 1).to_le_bytes());
        let huge_path = dir.path().join("huge.patch");
        fs::write(&huge_path, &huge_target).unwrap();
        let err = apply_patch(&old_path, &huge_path, &out_path, None, None, None).unwrap_err();
        assert!(matches!(err, DeltaError::SizeLimitExceeded { .. }));

        // 5. Corrupted compressed payload bytes
        let mut flipped = valid_bytes.clone();
        let mid = 32 + (flipped.len() - 32) / 2;
        flipped[mid] ^= 0xff;
        flipped[mid + 1] ^= 0xaa;
        let flipped_path = dir.path().join("flipped.patch");
        fs::write(&flipped_path, &flipped).unwrap();
        let err = apply_patch(&old_path, &flipped_path, &out_path, None, None, None).unwrap_err();
        assert!(matches!(err, DeltaError::PatchApply(_)));
        assert!(!out_path.exists());

        // 6. Header section lengths exceeding patch length
        let mut bad_sections = [0u8; 64];
        bad_sections[..8].copy_from_slice(BSDIFF40_MAGIC);
        bad_sections[8..16].copy_from_slice(&1000u64.to_le_bytes());
        bad_sections[16..24].copy_from_slice(&1000u64.to_le_bytes());
        bad_sections[24..32].copy_from_slice(&64u64.to_le_bytes());
        let bad_sections_path = dir.path().join("bad_sections.patch");
        fs::write(&bad_sections_path, &bad_sections).unwrap();
        let err = apply_patch(&old_path, &bad_sections_path, &out_path, None, None, None).unwrap_err();
        assert!(matches!(err, DeltaError::InvalidPatchHeader { .. }));

        // 7. Expected target size over MAX_TARGET_SIZE rejected upfront
        let err = apply_patch(
            &old_path,
            &valid_patch,
            &out_path,
            None,
            None,
            Some(MAX_TARGET_SIZE + 1),
        )
        .unwrap_err();
        assert!(matches!(err, DeltaError::SizeLimitExceeded { .. }));

        assert_eq!(count_temp_files(dir.path()), 0);
    }

    #[test]
    fn roundtrip_large_parallel_synthetic_binary_and_atomic_failure_preservation() {
        let dir = tempdir().unwrap();
        let old_path = dir.path().join("large_old.bin");
        let new_path = dir.path().join("large_new.bin");
        let patch_path = dir.path().join("large.patch");
        let out_path = dir.path().join("large_out.bin");

        // 2 MiB buffer exceeds qbsdiff's 512 KiB parallel chunk threshold.
        let old_data = make_synthetic_binary(2 * 1024 * 1024, 0xfeed_face_cafe_babe);
        let new_data = mutate_realistic_binary(&old_data);
        fs::write(&old_path, &old_data).unwrap();
        fs::write(&new_path, &new_data).unwrap();

        let summary = create_patch(&old_path, &new_path, &patch_path).unwrap();
        assert!(
            summary.patch_size < summary.to_size / 10,
            "expected >90% delta reduction on 2 MiB binary, got {} vs {} bytes",
            summary.patch_size,
            summary.to_size
        );

        // Existing destination must remain untouched when target verification fails.
        fs::write(&out_path, b"original-untouched-bytes").unwrap();
        let err = apply_patch(
            &old_path,
            &patch_path,
            &out_path,
            Some(&summary.patch_sha256),
            Some("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
            Some(summary.to_size),
        )
        .unwrap_err();
        assert!(matches!(err, DeltaError::HashMismatch { kind: "target", .. }));
        assert_eq!(fs::read(&out_path).unwrap(), b"original-untouched-bytes");
        assert_eq!(count_temp_files(dir.path()), 0);

        // Now apply with matching hashes and verify byte-for-byte identity.
        let applied = apply_patch(
            &old_path,
            &patch_path,
            &out_path,
            Some(&summary.patch_sha256),
            Some(&summary.to_sha256),
            Some(summary.to_size),
        )
        .unwrap();
        assert_eq!(applied.to_sha256, summary.to_sha256);
        assert_eq!(applied.to_size, summary.to_size);
        assert_eq!(fs::read(&out_path).unwrap(), new_data);
        assert_eq!(count_temp_files(dir.path()), 0);
    }
}
