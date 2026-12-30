//! File-safety policy shared by the engine, the watcher and the rule editor.
//!
//! Everything here is deterministic and works on real filesystem metadata:
//!
//! * **Protected folders** ([`ProtectedRoots`]) - drive roots, the user
//!   profile root, Windows, Program Files, ProgramData and AppData are refused
//!   as a source or destination.
//! * **Entry classification** ([`classify_entry`]) - hidden, system, reparse
//!   points (symlinks, junctions), cloud placeholders (never forced to
//!   download), `.lnk`/`.url`, `desktop.ini`/`thumbs.db` and partial downloads
//!   (`.crdownload`, `.part`, `.tmp`) are skipped.
//! * **No-replace rename** ([`rename_no_replace`]) - wraps `MoveFileExW` with
//!   flags `0`, so an existing destination can never be overwritten, even when
//!   another process creates it between our check and our rename.
//! * **Path normalisation** - `dunce::canonicalize` resolves existing ancestors
//!   (junctions, 8.3 names, `..`) without the `\\?\` prefix where possible.
//! * **Rule validation** - protected paths, self-referential rules and rule
//!   cycles are rejected before a rule can be enabled or an import accepted.
//! * **Lock probe** - a file is "locked" when another process opened it
//!   without delete sharing (or we lack delete rights), so a rename would fail.
//!
//! The only `unsafe` code in the crate lives in this file and in
//! [`crate::recycle`]: here it is the small set of Win32 calls below, each
//! with a short `SAFETY:` comment. Every path is passed as a NUL-terminated
//! UTF-16 string with the `\\?\` prefix added for absolute paths so long
//! paths work.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS,
    ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesW, GetFileInformationByHandle, MoveFileExW,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
};

use crate::config::{next_rule_id, Rule};

// ---------------------------------------------------------------------------
// Name rules
// ---------------------------------------------------------------------------

/// Folder names that are never descended into or acted upon.
pub const IGNORED_DIR_NAMES: [&str; 3] = [".git", "node_modules", "target"];

/// System-managed file names skipped everywhere.
pub const SYSTEM_FILE_NAMES: [&str; 2] = ["desktop.ini", "thumbs.db"];

/// Shell shortcut extensions skipped everywhere (lowercase, without the dot).
pub const LINK_EXTENSIONS: [&str; 2] = ["lnk", "url"];

/// Extensions of files that are still being downloaded or written.
pub const PARTIAL_EXTENSIONS: [&str; 3] = ["crdownload", "part", "tmp"];

fn extension_lower(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// True for `.lnk` / `.url` shell shortcuts (case-insensitive).
pub fn is_link_file_name(name: &str) -> bool {
    extension_lower(name).is_some_and(|ext| LINK_EXTENSIONS.contains(&ext.as_str()))
}

/// True for `desktop.ini` / `thumbs.db` (case-insensitive).
pub fn is_system_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SYSTEM_FILE_NAMES.contains(&lower.as_str())
}

/// True for `.crdownload`, `.part`, `.tmp` (case-insensitive).
pub fn is_partial_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    PARTIAL_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// True when `name` is one of the ignored folder names (`.git`, `node_modules`,
/// `target`), compared case-insensitively.
pub fn is_ignored_dir_name(name: &OsStr) -> bool {
    let lower = name.to_string_lossy().to_ascii_lowercase();
    IGNORED_DIR_NAMES.contains(&lower.as_str())
}

/// True when any component of `path` is an ignored folder name.
pub fn has_ignored_component(path: &Path) -> bool {
    path.components().any(|component| match component {
        Component::Normal(name) => is_ignored_dir_name(name),
        _ => false,
    })
}

// ---------------------------------------------------------------------------
// Win32 helpers (the only `unsafe` code in the crate outside tests)
// ---------------------------------------------------------------------------

/// Encode `path` as a NUL-terminated UTF-16 buffer. Absolute paths get the
/// `\\?\` (or `\\?\UNC\`) prefix so the Win32 calls are not limited to
/// `MAX_PATH`, and forward slashes are converted to backslashes.
pub(crate) fn to_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let units: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|u| if u == u16::from(b'/') { u16::from(b'\\') } else { u })
        .collect();
    let is_sep = |u: u16| u == u16::from(b'\\');
    let already_verbatim = units.len() >= 4
        && is_sep(units[0])
        && is_sep(units[1])
        && (units[2] == u16::from(b'?') || units[2] == u16::from(b'.'))
        && is_sep(units[3]);

    let mut wide: Vec<u16> = Vec::with_capacity(units.len() + 8);
    if !already_verbatim && path.is_absolute() {
        if units.len() >= 2 && is_sep(units[0]) && is_sep(units[1]) {
            // UNC path: \\server\share\... -> \\?\UNC\server\share\...
            wide.extend(r"\\?\UNC\".encode_utf16());
            wide.extend_from_slice(&units[2..]);
        } else {
            wide.extend(r"\\?\".encode_utf16());
            wide.extend_from_slice(&units);
        }
    } else {
        wide.extend_from_slice(&units);
    }
    wide.push(0);
    wide
}

fn last_os_error() -> io::Error {
    // SAFETY: GetLastError only reads the calling thread's last-error code;
    // it takes no pointers and cannot fail.
    let code = unsafe { GetLastError() };
    io::Error::from_raw_os_error(code as i32)
}

/// Reads Win32 file attributes for `path` **without** following a final
/// symlink or junction (a reparse point reports `FILE_ATTRIBUTE_REPARSE_POINT`).
pub fn file_attributes(path: &Path) -> io::Result<u32> {
    let wide = to_wide(path);
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call;
    // GetFileAttributesW takes no other pointers and does not modify anything.
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(last_os_error());
    }
    Ok(attrs)
}

/// True when a directory entry exists at `path` (links are not followed).
pub fn exists_no_follow(path: &Path) -> bool {
    file_attributes(path).is_ok()
}

/// Win32 volume serial number of the volume that contains `path`. When `path`
/// does not exist yet, the nearest existing ancestor is used.
pub fn volume_id(path: &Path) -> io::Result<u32> {
    let existing = nearest_existing(path)?;
    let wide = to_wide(&existing);
    // SAFETY: `wide` is a valid NUL-terminated buffer for the call; the access
    // mask only asks for attributes, every share mode is enabled, and no
    // security attributes or template handle are passed.
    let handle: HANDLE = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_os_error());
    }

    // SAFETY: BY_HANDLE_FILE_INFORMATION is plain old data (integers and
    // FILETIME pairs), so an all-zero bit pattern is a valid value.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is a valid open handle checked above and `info` is a
    // writable, correctly sized out-parameter for the duration of the call.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        let err = last_os_error();
        // SAFETY: `handle` was opened by CreateFileW above and is closed
        // exactly once here; the value is not used afterwards.
        unsafe { CloseHandle(handle) };
        return Err(err);
    }
    // SAFETY: `handle` is still open and owned by this function; it is closed
    // exactly once here and never used again.
    unsafe { CloseHandle(handle) };
    Ok(info.dwVolumeSerialNumber)
}

fn nearest_existing(path: &Path) -> io::Result<PathBuf> {
    let mut current = if path.is_absolute() {
        lexical_normalize(path)
    } else {
        let cwd = std::env::current_dir()?;
        lexical_normalize(&cwd.join(path))
    };
    loop {
        if fs::symlink_metadata(&current).is_ok() {
            return Ok(current);
        }
        if !current.pop() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no existing ancestor for {}", path.display()),
            ));
        }
    }
}

/// True when another process (or a handle in this process) prevents the file
/// from being renamed away: opening it with `DELETE` access fails with a
/// sharing/lock violation, or we are denied delete access altogether.
///
/// The probe opens and immediately closes a handle; it never modifies, reads
/// or deletes file contents.
pub fn probe_locked(path: &Path) -> io::Result<bool> {
    let wide = to_wide(path);
    // SAFETY: `wide` is a NUL-terminated buffer alive for the call; the handle
    // is opened with DELETE access only to test whether a rename would be
    // permitted (no data is read or written), all sharing modes are offered,
    // and no security attributes or template handle are passed.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: GetLastError only reads the calling thread's last-error code.
        let code = unsafe { GetLastError() };
        return match code {
            ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_ACCESS_DENIED => Ok(true),
            _ => Err(io::Error::from_raw_os_error(code as i32)),
        };
    }
    // SAFETY: `handle` was opened by CreateFileW above; closing it releases the
    // probe immediately and the value is not used again.
    unsafe { CloseHandle(handle) };
    Ok(false)
}

/// Why [`rename_no_replace`] failed.
#[derive(Debug)]
pub enum RenameError {
    /// The destination already exists (or appeared in a race). Nothing changed.
    Collision,
    /// Any other Win32 error (nothing was moved).
    Io(io::Error),
}

/// Atomically rename `from` to `to` **only if `to` does not exist**.
///
/// `MoveFileExW` is called with flags `0`: no `MOVEFILE_REPLACE_EXISTING`
/// (so an existing file is never overwritten and a racing creator makes the
/// call fail with `ERROR_ALREADY_EXISTS`/`ERROR_FILE_EXISTS`) and no
/// `MOVEFILE_COPY_ALLOWED` (so the call never silently does a cross-volume
/// copy). The operation is same-volume only.
pub fn rename_no_replace(from: &Path, to: &Path) -> Result<(), RenameError> {
    let from_wide = to_wide(from);
    let to_wide = to_wide(to);
    // SAFETY: both buffers are NUL-terminated UTF-16 paths that outlive the
    // call. Flags are 0: no replace, no implicit copy; the function performs
    // one atomic same-volume rename and returns 0 on failure.
    let ok = unsafe { MoveFileExW(from_wide.as_ptr(), to_wide.as_ptr(), 0) };
    if ok != 0 {
        return Ok(());
    }
    // SAFETY: GetLastError only reads the calling thread's last-error code.
    let code = unsafe { GetLastError() };
    match code {
        ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => Err(RenameError::Collision),
        _ => Err(RenameError::Io(io::Error::from_raw_os_error(code as i32))),
    }
}

// ---------------------------------------------------------------------------
// Entry classification
// ---------------------------------------------------------------------------

/// Why an entry must be skipped. Mapped 1:1 to `engine::SkipReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryProblem {
    NotFound,
    NotAFile,
    ReparsePoint,
    Hidden,
    System,
    CloudPlaceholder,
    LinkFile,
    SystemFile,
    PartialDownload,
}

/// Classify raw Win32 attributes and a file name. Split out from
/// [`classify_entry`] so placeholder attributes can be unit-tested without a
/// real cloud-sync provider.
pub fn classify_raw(attrs: u32, file_name: &str) -> Option<EntryProblem> {
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Some(EntryProblem::NotAFile);
    }
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Some(EntryProblem::ReparsePoint);
    }
    if attrs & FILE_ATTRIBUTE_HIDDEN != 0 {
        return Some(EntryProblem::Hidden);
    }
    if attrs & FILE_ATTRIBUTE_SYSTEM != 0 {
        return Some(EntryProblem::System);
    }
    // OneDrive / other cloud-sync placeholders: never open them, so the
    // provider is never asked to download the file just to inspect it.
    let cloud = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if attrs & cloud != 0 {
        return Some(EntryProblem::CloudPlaceholder);
    }
    if is_link_file_name(file_name) {
        return Some(EntryProblem::LinkFile);
    }
    if is_system_file_name(file_name) {
        return Some(EntryProblem::SystemFile);
    }
    if is_partial_file_name(file_name) {
        return Some(EntryProblem::PartialDownload);
    }
    None
}

/// True when raw attributes describe a directory.
pub fn is_directory_attrs(attrs: u32) -> bool {
    attrs & FILE_ATTRIBUTE_DIRECTORY != 0
}

/// True when raw attributes describe a reparse point (symlink, junction, ...).
pub fn is_reparse_attrs(attrs: u32) -> bool {
    attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// True when raw attributes mark the entry hidden or system.
pub fn is_hidden_or_system_attrs(attrs: u32) -> bool {
    attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
}

/// Inspect a directory entry without following links and without reading any
/// file contents. Returns `Ok(None)` when the file is acceptable.
pub fn classify_entry(path: &Path) -> io::Result<Option<EntryProblem>> {
    let attrs = match file_attributes(path) {
        Ok(attrs) => attrs,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(EntryProblem::NotFound));
        }
        Err(err) => return Err(err),
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(classify_raw(attrs, &name))
}

// ---------------------------------------------------------------------------
// Collision naming
// ---------------------------------------------------------------------------

/// Candidate destination for the `index`-th attempt: `0` keeps the original
/// name, `1` gives `file (1).pdf`, `2` gives `file (2).pdf`, and so on. The
/// extension of the last dot is kept (`archive.tar (1).gz`).
pub fn collision_name(dir: &Path, file_name: &OsStr, index: u32) -> PathBuf {
    if index == 0 {
        return dir.join(file_name);
    }
    let path = Path::new(file_name);
    let mut name = OsString::new();
    match path.file_stem() {
        Some(stem) => name.push(stem),
        None => name.push(file_name),
    }
    name.push(format!(" ({index})"));
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    dir.join(name)
}

/// Next collision-free candidate in `dir` for `file_name`, starting at
/// `index` (which must be a free slot, e.g. `1` when the plain name is taken).
/// Returns `None` when every slot up to the caller's limit is occupied.
pub fn next_free_collision_name(
    dir: &Path,
    file_name: &OsStr,
    start: u32,
    limit: u32,
) -> Option<(PathBuf, u32)> {
    for index in start..limit {
        let candidate = collision_name(dir, file_name, index);
        if !exists_no_follow(&candidate) {
            return Some((candidate, index));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Path normalisation & comparison keys
// ---------------------------------------------------------------------------

/// Normalise an absolute path lexically (`.`, `..`, duplicate separators)
/// without touching the filesystem. Relative paths are rejected: Sorta never
/// resolves user files against the current working directory.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut prefix: Option<OsString> = None;
    let mut rooted = false;
    let mut parts: Vec<OsString> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => {
                if prefix.is_none() && parts.is_empty() {
                    prefix = Some(p.as_os_str().to_os_string());
                }
            }
            Component::RootDir => {
                rooted = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(part) => parts.push(part.to_os_string()),
        }
    }
    let mut buffer = OsString::new();
    if let Some(prefix) = prefix {
        buffer.push(prefix);
        if rooted {
            buffer.push("\\");
        }
    } else if rooted {
        buffer.push("\\");
    }
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            buffer.push("\\");
        }
        buffer.push(part);
    }
    if buffer.is_empty() {
        buffer.push(".");
    }
    PathBuf::from(buffer)
}

/// Lexically normalised absolute path, or `InvalidInput` for relative paths.
pub fn lexical_absolute(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path is not absolute: {}", path.display()),
        ));
    }
    Ok(lexical_normalize(path))
}

/// Resolve `path` with `dunce::canonicalize`: existing ancestors are
/// canonicalised (junctions, 8.3 names, `..` and case are resolved through the
/// filesystem); components that do not exist yet are appended lexically. Works
/// for destination folders that will only be created later. Returns an error
/// only when `path` is relative.
pub fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let lexical = lexical_absolute(path)?;
    let mut current = lexical.clone();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        match dunce::canonicalize(&current) {
            Ok(mut resolved) => {
                for part in tail.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(_) => match current.file_name().map(|n| n.to_os_string()) {
                Some(name) => {
                    tail.push(name);
                    if !current.pop() {
                        return Ok(lexical);
                    }
                }
                // Drive root or UNC share root that cannot be canonicalised
                // (for example a disconnected drive): keep the lexical form.
                None => return Ok(lexical),
            },
        }
    }
}

/// Resolve the **parent** of a directory entry but keep the final component
/// unresolved, so a symlink or junction entry itself can still be detected by
/// [`classify_entry`] instead of being followed to its target.
pub fn resolve_entry_path(path: &Path) -> io::Result<PathBuf> {
    let lexical = lexical_absolute(path)?;
    let Some(name) = lexical.file_name().map(|n| n.to_os_string()) else {
        return Ok(lexical);
    };
    let Some(parent) = lexical.parent() else {
        return Ok(lexical);
    };
    let resolved_parent = dunce::canonicalize(parent)?;
    Ok(resolved_parent.join(name))
}

/// Case-folded comparison key: backslash separators, lowercase, no trailing
/// separator except for a drive root (`c:\`).
pub fn norm_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while key.len() > 1
        && key.ends_with('\\')
        && !(key.len() == 3 && key.as_bytes()[1] == b':')
    {
        key.pop();
    }
    key
}

/// Resolved comparison key for `path` (see [`resolve_path`] and [`norm_key`]).
pub fn path_key(path: &Path) -> io::Result<String> {
    Ok(norm_key(&resolve_path(path)?))
}

/// True when the key `child` equals `root` or lies inside it. String prefix
/// checks respect folder boundaries (`c:\temp2` is not inside `c:\temp`).
pub fn key_is_same_or_inside(child: &str, root: &str) -> bool {
    if child == root {
        return true;
    }
    if root.ends_with('\\') {
        child.starts_with(root)
    } else {
        child.len() > root.len()
            && child.starts_with(root)
            && child.as_bytes()[root.len()] == b'\\'
    }
}

/// True when the resolved path `path` equals or lies inside `dir`.
pub fn path_is_same_or_inside(path: &Path, dir: &Path) -> bool {
    match (resolve_path(path), resolve_path(dir)) {
        (Ok(p), Ok(d)) => key_is_same_or_inside(&norm_key(&p), &norm_key(&d)),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Protected folders
// ---------------------------------------------------------------------------

/// Which protected location a path belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedKind {
    /// Any drive root (`C:\`) or UNC share root (`\\server\share`).
    DriveRoot,
    /// The user profile folder itself (subfolders like Desktop are allowed).
    ProfileRoot,
    /// The Windows folder and everything inside it.
    Windows,
    /// Program Files / Program Files (x86) and everything inside them.
    ProgramFiles,
    /// ProgramData and everything inside it.
    ProgramData,
    /// AppData (Roaming, Local and the whole `AppData` tree).
    AppData,
    /// A caller-supplied protected folder (tests, future custom exclusions).
    Other,
}

impl ProtectedKind {
    /// Short human-readable label used in validation messages.
    pub fn label(self) -> &'static str {
        match self {
            ProtectedKind::DriveRoot => "a drive root",
            ProtectedKind::ProfileRoot => "the user profile root",
            ProtectedKind::Windows => "the Windows folder",
            ProtectedKind::ProgramFiles => "the Program Files folder",
            ProtectedKind::ProgramData => "the ProgramData folder",
            ProtectedKind::AppData => "the AppData folder",
            ProtectedKind::Other => "a protected folder",
        }
    }
}

/// Folders Sorta refuses to use as a source or destination.
///
/// * `exact` roots are refused only when the path **is** the root (drive
///   roots, the user profile root).
/// * `trees` roots are refused when the path **is** the root or lies anywhere
///   inside it (Windows, Program Files, ProgramData, AppData, custom roots).
///
/// Use [`ProtectedRoots::system`] in production. Tests that must operate in
/// `%TEMP%` (which lives inside `AppData\Local`) inject [`ProtectedRoots::custom`]
/// instead of weakening the system list.
#[derive(Debug, Clone, Default)]
pub struct ProtectedRoots {
    exact: Vec<(String, ProtectedKind)>,
    trees: Vec<(String, ProtectedKind)>,
}

impl ProtectedRoots {
    /// No protected folders at all (only for tests whose roots are temp dirs).
    pub fn none() -> Self {
        Self::default()
    }

    /// The real Windows locations, derived from the environment.
    pub fn system() -> Self {
        let mut roots = Self::default();

        let windows = std::env::var_os("SystemRoot")
            .or_else(|| std::env::var_os("windir"))
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("SystemDrive").map(|drive| PathBuf::from(drive).join("Windows"))
            });
        if let Some(dir) = windows {
            roots.push_tree(&dir, ProtectedKind::Windows);
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(dir) = std::env::var_os(var) {
                roots.push_tree(&PathBuf::from(dir), ProtectedKind::ProgramFiles);
            }
        }
        if let Some(dir) = std::env::var_os("ProgramData") {
            roots.push_tree(&PathBuf::from(dir), ProtectedKind::ProgramData);
        }
        for var in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(var) {
                roots.push_tree(&PathBuf::from(dir), ProtectedKind::AppData);
            }
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let profile = PathBuf::from(profile);
            roots.exact.push((key_of(&profile), ProtectedKind::ProfileRoot));
            roots.push_tree(&profile.join("AppData"), ProtectedKind::AppData);
        }
        roots
    }

    /// Only the given folders are protected (as whole trees). Used by tests
    /// that operate exclusively inside `%TEMP%`.
    pub fn custom(trees: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut roots = Self::default();
        for tree in trees {
            roots.push_tree(&tree, ProtectedKind::Other);
        }
        roots
    }

    fn push_tree(&mut self, dir: &Path, kind: ProtectedKind) {
        self.trees.push((key_of(dir), kind));
    }

    /// Returns which protected location `path` is (or lies in), if any.
    /// Relative paths are always refused.
    pub fn check(&self, path: &Path) -> Option<ProtectedKind> {
        let Ok(lexical) = lexical_absolute(path) else {
            return Some(ProtectedKind::Other);
        };
        if lexical.parent().is_none() {
            return Some(ProtectedKind::DriveRoot);
        }
        let key = key_of(&lexical);
        if let Some((_, kind)) = self.exact.iter().find(|(root, _)| root == &key) {
            return Some(*kind);
        }
        self.trees
            .iter()
            .find(|(root, _)| key_is_same_or_inside(&key, root))
            .map(|(_, kind)| *kind)
    }

    /// Convenience wrapper around [`ProtectedRoots::check`].
    pub fn is_protected(&self, path: &Path) -> bool {
        self.check(path).is_some()
    }

    /// Approximate list of protected trees (for diagnostics and tests).
    pub fn tree_keys(&self) -> Vec<String> {
        self.trees.iter().map(|(key, _)| key.clone()).collect()
    }
}

/// Resolved, case-folded key for a protected-root comparison.
fn key_of(path: &Path) -> String {
    norm_key(&resolve_path(path).unwrap_or_else(|_| lexical_normalize(path)))
}

// ---------------------------------------------------------------------------
// File stamps, hashing and stability
// ---------------------------------------------------------------------------

/// Size and modified time of a file, used to wait until it has stopped changing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Current size and modified time of `path`.
pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let meta = fs::metadata(path)?;
    Ok(FileStamp {
        size: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// Streaming BLAKE3 digest of a file as lowercase hex.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

// ---------------------------------------------------------------------------
// Rule validation and import sanitising
// ---------------------------------------------------------------------------

/// Kind of rule problem found by [`validate_rule`] / [`validate_rule_set`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleIssueKind {
    NonAbsolutePath,
    ProtectedSource,
    ProtectedDestination,
    SourceMissing,
    SourceNotDirectory,
    DestinationIsFile,
    SourceEqualsDestination,
    DestinationInsideSource,
    Cycle,
}

/// One validation problem. `rule_ids` holds the rules involved (more than one
/// for a cycle).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleIssue {
    pub kind: RuleIssueKind,
    pub rule_ids: Vec<u64>,
    pub message: String,
}

impl std::fmt::Display for RuleIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn rule_issue(kind: RuleIssueKind, rule_ids: Vec<u64>, message: String) -> RuleIssue {
    RuleIssue {
        kind,
        rule_ids,
        message,
    }
}

/// Validate a single rule on its own: absolute paths, protected folders, the
/// source folder exists, the destination is not a file, and the destination
/// is neither the source nor inside the source (that would re-process output).
pub fn validate_rule(rule: &Rule, protected: &ProtectedRoots) -> Vec<RuleIssue> {
    let mut issues = Vec::new();
    let label = if rule.name.trim().is_empty() {
        format!("rule {}", rule.id)
    } else {
        format!("rule '{}'", rule.name)
    };

    let source_abs = lexical_absolute(&rule.source);
    let dest_abs = lexical_absolute(&rule.destination);
    if source_abs.is_err() {
        issues.push(rule_issue(
            RuleIssueKind::NonAbsolutePath,
            vec![rule.id],
            format!("{label}: the source folder must be an absolute path"),
        ));
    }
    if dest_abs.is_err() {
        issues.push(rule_issue(
            RuleIssueKind::NonAbsolutePath,
            vec![rule.id],
            format!("{label}: the destination folder must be an absolute path"),
        ));
    }
    if let Some(kind) = protected.check(&rule.source) {
        issues.push(rule_issue(
            RuleIssueKind::ProtectedSource,
            vec![rule.id],
            format!(
                "{label}: {} cannot be used as a source folder",
                kind.label()
            ),
        ));
    }
    if let Some(kind) = protected.check(&rule.destination) {
        issues.push(rule_issue(
            RuleIssueKind::ProtectedDestination,
            vec![rule.id],
            format!(
                "{label}: {} cannot be used as a destination folder",
                kind.label()
            ),
        ));
    }

    if let (Ok(source_abs), Ok(dest_abs)) = (source_abs, dest_abs) {
        let source = resolve_path(&source_abs).unwrap_or(source_abs);
        let dest = resolve_path(&dest_abs).unwrap_or(dest_abs);

        match fs::metadata(&source) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => issues.push(rule_issue(
                RuleIssueKind::SourceNotDirectory,
                vec![rule.id],
                format!("{label}: the source is not a folder"),
            )),
            Err(_) => issues.push(rule_issue(
                RuleIssueKind::SourceMissing,
                vec![rule.id],
                format!("{label}: the source folder does not exist"),
            )),
        }
        if let Ok(meta) = fs::metadata(&dest) {
            if !meta.is_dir() {
                issues.push(rule_issue(
                    RuleIssueKind::DestinationIsFile,
                    vec![rule.id],
                    format!("{label}: the destination exists but is not a folder"),
                ));
            }
        }

        let source_key = norm_key(&source);
        let dest_key = norm_key(&dest);
        if source_key == dest_key {
            issues.push(rule_issue(
                RuleIssueKind::SourceEqualsDestination,
                vec![rule.id],
                format!("{label}: the source and destination folders are the same"),
            ));
        } else if key_is_same_or_inside(&dest_key, &source_key) {
            issues.push(rule_issue(
                RuleIssueKind::DestinationInsideSource,
                vec![rule.id],
                format!(
                    "{label}: the destination is inside the source folder, so the rule would keep re-processing its own output"
                ),
            ));
        }
    }
    issues
}

struct CycleNode {
    id: u64,
    source_key: String,
    dest_key: String,
}

/// Detect rule loops. There is an edge `i -> j` when the destination of rule
/// `i` is the source of rule `j` or lies inside it: files moved by `i` would
/// land in a folder watched by `j`. Any directed cycle is a loop.
///
/// Rules whose paths cannot be resolved (relative, missing drive) are ignored
/// here; [`validate_rule`] reports those separately.
pub fn find_rule_cycles(rules: &[Rule], _protected: &ProtectedRoots) -> Vec<RuleIssue> {
    let nodes: Vec<CycleNode> = rules
        .iter()
        .filter_map(|rule| {
            let source = resolve_path(&rule.source).ok()?;
            let dest = resolve_path(&rule.destination).ok()?;
            Some(CycleNode {
                id: rule.id,
                source_key: norm_key(&source),
                dest_key: norm_key(&dest),
            })
        })
        .collect();
    let count = nodes.len();
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); count];
    for i in 0..count {
        for j in 0..count {
            if i != j && key_is_same_or_inside(&nodes[i].dest_key, &nodes[j].source_key) {
                adjacency[i].push(j);
            }
        }
    }

    let mut color = vec![0u8; count]; // 0 = unvisited, 1 = on stack, 2 = done
    let mut stack: Vec<usize> = Vec::new();
    let mut cycles: Vec<Vec<u64>> = Vec::new();
    for start in 0..count {
        if color[start] == 0 {
            visit_for_cycles(
                start,
                &adjacency,
                &nodes,
                &mut color,
                &mut stack,
                &mut cycles,
            );
        }
    }
    cycles.sort();
    cycles
        .into_iter()
        .map(|ids| {
            let list = ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            rule_issue(
                RuleIssueKind::Cycle,
                ids,
                format!(
                    "rules {list} form a loop: one rule's destination is inside the next rule's source folder, so files would keep being moved back and forth"
                ),
            )
        })
        .collect()
}

fn visit_for_cycles(
    node: usize,
    adjacency: &[Vec<usize>],
    nodes: &[CycleNode],
    color: &mut [u8],
    stack: &mut Vec<usize>,
    cycles: &mut Vec<Vec<u64>>,
) {
    color[node] = 1;
    stack.push(node);
    for &next in &adjacency[node] {
        if color[next] == 0 {
            visit_for_cycles(next, adjacency, nodes, color, stack, cycles);
        } else if color[next] == 1 {
            if let Some(position) = stack.iter().position(|&n| n == next) {
                let mut ids: Vec<u64> = stack[position..].iter().map(|&n| nodes[n].id).collect();
                ids.sort_unstable();
                if !cycles.iter().any(|existing| existing == &ids) {
                    cycles.push(ids);
                }
            }
        }
    }
    stack.pop();
    color[node] = 2;
}

/// Full validation of a rule set: every rule individually plus cycle detection.
pub fn validate_rule_set(rules: &[Rule], protected: &ProtectedRoots) -> Vec<RuleIssue> {
    let mut issues: Vec<RuleIssue> = rules
        .iter()
        .flat_map(|rule| validate_rule(rule, protected))
        .collect();
    issues.extend(find_rule_cycles(rules, protected));
    issues
}

/// True when `path` equals or lies inside the destination folder of **any**
/// rule (enabled or not). The watcher and engine ignore such events so a moved
/// file is never picked up again (the loop guard).
pub fn is_inside_any_destination(path: &Path, rules: &[Rule]) -> bool {
    let candidate = match resolve_entry_path(path) {
        Ok(resolved) => resolved,
        Err(_) => match lexical_absolute(path) {
            Ok(lexical) => lexical,
            Err(_) => return true, // relative paths are never processed
        },
    };
    let key = norm_key(&candidate);
    rules.iter().any(|rule| match resolve_path(&rule.destination) {
        Ok(dest) => key_is_same_or_inside(&key, &norm_key(&dest)),
        Err(_) => false,
    })
}

/// A rule from an import that failed validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedRule {
    pub name: String,
    pub reasons: Vec<String>,
}

/// Result of [`sanitize_imported_rules`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportedRules {
    /// Valid rules, always disabled and not yet previewed, with fresh ids.
    pub accepted: Vec<Rule>,
    /// Rules that were not imported, with the reasons shown to the user.
    pub rejected: Vec<RejectedRule>,
}

/// Validate imported rules. Every accepted rule is forced **disabled** and
/// **not previewed**, gets a fresh id, and has its extension list normalised
/// (trimmed, lowercase, no leading dot). Rules that are invalid on their own or
/// that would close a loop with already accepted rules are rejected.
pub fn sanitize_imported_rules(
    candidates: Vec<Rule>,
    protected: &ProtectedRoots,
) -> ImportedRules {
    let mut result = ImportedRules::default();
    for mut rule in candidates {
        rule.enabled = false;
        rule.previewed = false;
        rule.id = next_rule_id();
        rule.extensions = rule
            .extensions
            .iter()
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect();

        let mut issues = validate_rule(&rule, protected);
        if issues.is_empty() {
            let mut trial = result.accepted.clone();
            trial.push(rule.clone());
            issues = find_rule_cycles(&trial, protected);
        }
        if issues.is_empty() {
            result.accepted.push(rule);
        } else {
            result.rejected.push(RejectedRule {
                name: rule.name,
                reasons: issues.into_iter().map(|issue| issue.message).collect(),
            });
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Unit tests for pure helpers (no files are touched except by temp-dir tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collision_names_follow_windows_style() {
        let dir = Path::new(r"D:\Docs");
        assert_eq!(
            collision_name(dir, OsStr::new("file.pdf"), 0),
            PathBuf::from(r"D:\Docs\file.pdf")
        );
        assert_eq!(
            collision_name(dir, OsStr::new("file.pdf"), 1),
            PathBuf::from(r"D:\Docs\file (1).pdf")
        );
        assert_eq!(
            collision_name(dir, OsStr::new("file.pdf"), 12),
            PathBuf::from(r"D:\Docs\file (12).pdf")
        );
        assert_eq!(
            collision_name(dir, OsStr::new("archive.tar.gz"), 1),
            PathBuf::from(r"D:\Docs\archive.tar (1).gz")
        );
        assert_eq!(
            collision_name(dir, OsStr::new("README"), 2),
            PathBuf::from(r"D:\Docs\README (2)")
        );
        // Non-ASCII names keep their characters (Arabic example).
        assert_eq!(
            collision_name(dir, OsStr::new("تقرير.pdf"), 1),
            PathBuf::from(r"D:\Docs\تقرير (1).pdf")
        );
    }

    #[test]
    fn lexical_normalize_resolves_dots_without_touching_disk() {
        assert_eq!(
            lexical_normalize(Path::new(r"C:\Users\me\Downloads\..\Downloads\.\a.pdf")),
            PathBuf::from(r"C:\Users\me\Downloads\a.pdf")
        );
        assert_eq!(lexical_normalize(Path::new(r"C:\..\..\x")), PathBuf::from(r"C:\x"));
        assert_eq!(lexical_normalize(Path::new(r"C:\")), PathBuf::from(r"C:\"));
        assert_eq!(
            lexical_normalize(Path::new(r"\\server\share\a\..\b")),
            PathBuf::from(r"\\server\share\b")
        );
        assert!(lexical_absolute(Path::new(r"relative\file.pdf")).is_err());
        assert!(lexical_absolute(Path::new(r"C:\a")).is_ok());
    }

    #[test]
    fn keys_respect_folder_boundaries() {
        assert!(key_is_same_or_inside(r"c:\temp\a.pdf", r"c:\temp"));
        assert!(key_is_same_or_inside(r"c:\temp", r"c:\temp"));
        assert!(!key_is_same_or_inside(r"c:\temp2\a.pdf", r"c:\temp"));
        assert!(key_is_same_or_inside(r"c:\windows\system32", r"c:\"));
        assert!(!key_is_same_or_inside(r"d:\windows", r"c:\"));
        assert_eq!(norm_key(Path::new(r"C:\Temp\")), "c:\\temp");
        assert_eq!(norm_key(Path::new(r"C:\")), "c:\\");
    }

    #[test]
    fn ignored_names_and_extensions() {
        assert!(is_partial_file_name("movie.mp4.crdownload"));
        assert!(is_partial_file_name("setup.PART"));
        assert!(is_partial_file_name("notes.tmp"));
        assert!(!is_partial_file_name("template.docx"));
        assert!(is_link_file_name("Shortcut.LNK"));
        assert!(is_link_file_name("site.url"));
        assert!(!is_link_file_name("link.pdf"));
        assert!(is_system_file_name("desktop.ini"));
        assert!(is_system_file_name("Thumbs.DB"));
        assert!(is_ignored_dir_name(OsStr::new("node_modules")));
        assert!(is_ignored_dir_name(OsStr::new(".GIT")));
        assert!(is_ignored_dir_name(OsStr::new("target")));
        assert!(!is_ignored_dir_name(OsStr::new("targets")));
        assert!(has_ignored_component(Path::new(
            r"C:\proj\node_modules\pkg\file.pdf"
        )));
        assert!(!has_ignored_component(Path::new(r"C:\Users\me\Downloads\a.pdf")));
    }

    #[test]
    fn classify_raw_handles_placeholder_and_reparse_flags() {
        const NORMAL: u32 = 128;
        assert_eq!(classify_raw(NORMAL, "a.pdf"), None);
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | NORMAL, "a.pdf"),
            Some(EntryProblem::CloudPlaceholder)
        );
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_OFFLINE | NORMAL, "a.pdf"),
            Some(EntryProblem::CloudPlaceholder)
        );
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_RECALL_ON_OPEN | NORMAL, "a.pdf"),
            Some(EntryProblem::CloudPlaceholder)
        );
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_REPARSE_POINT | NORMAL, "a.pdf"),
            Some(EntryProblem::ReparsePoint)
        );
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_HIDDEN | NORMAL, "a.pdf"),
            Some(EntryProblem::Hidden)
        );
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_SYSTEM | NORMAL, "a.pdf"),
            Some(EntryProblem::System)
        );
        assert_eq!(
            classify_raw(FILE_ATTRIBUTE_DIRECTORY, "folder"),
            Some(EntryProblem::NotAFile)
        );
        assert_eq!(classify_raw(NORMAL, "x.lnk"), Some(EntryProblem::LinkFile));
        assert_eq!(classify_raw(NORMAL, "x.url"), Some(EntryProblem::LinkFile));
        assert_eq!(
            classify_raw(NORMAL, "desktop.ini"),
            Some(EntryProblem::SystemFile)
        );
        assert_eq!(
            classify_raw(NORMAL, "thumbs.db"),
            Some(EntryProblem::SystemFile)
        );
        assert_eq!(
            classify_raw(NORMAL, "setup.exe.part"),
            Some(EntryProblem::PartialDownload)
        );
        assert_eq!(
            classify_raw(NORMAL, "download.crdownload"),
            Some(EntryProblem::PartialDownload)
        );
        assert_eq!(
            classify_raw(NORMAL, "scratch.tmp"),
            Some(EntryProblem::PartialDownload)
        );
    }

    #[test]
    fn system_protected_roots_refuse_dangerous_folders_only() {
        let roots = ProtectedRoots::system();

        // Drive roots (exact) are refused.
        assert_eq!(roots.check(Path::new(r"C:\")), Some(ProtectedKind::DriveRoot));
        assert_eq!(roots.check(Path::new(r"D:\")), Some(ProtectedKind::DriveRoot));
        assert_eq!(
            roots.check(Path::new(r"\\server\share")),
            Some(ProtectedKind::DriveRoot)
        );
        // Ordinary folders on a drive are not drive roots.
        assert_eq!(roots.check(Path::new(r"C:\SortaNotARealFolder\sub")), None);

        // Relative paths are always refused.
        assert!(roots.check(Path::new(r"relative\path")).is_some());

        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let profile = PathBuf::from(profile);
            assert_eq!(roots.check(&profile), Some(ProtectedKind::ProfileRoot));
            // Subfolders of the profile are allowed (Desktop, Downloads, ...).
            assert_eq!(roots.check(&profile.join("Desktop")), None);
            assert_eq!(roots.check(&profile.join("Downloads")), None);
            // AppData is refused as a whole tree.
            assert_eq!(
                roots.check(&profile.join("AppData")),
                Some(ProtectedKind::AppData)
            );
            assert_eq!(
                roots.check(&profile.join("AppData").join("Roaming").join("x")),
                Some(ProtectedKind::AppData)
            );
            assert_eq!(
                roots.check(&profile.join("AppData").join("Local").join("Temp").join("x")),
                Some(ProtectedKind::AppData)
            );
        }
        if let Some(windows) = std::env::var_os("SystemRoot") {
            let windows = PathBuf::from(windows);
            assert!(matches!(
                roots.check(&windows),
                Some(ProtectedKind::Windows)
            ));
            assert_eq!(
                roots.check(&windows.join("System32").join("drivers")),
                Some(ProtectedKind::Windows)
            );
            // A sibling folder that merely shares a name prefix is allowed.
            let sibling = windows.with_file_name("WindowsBackup");
            assert_eq!(roots.check(&sibling), None);
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            let pf = PathBuf::from(pf);
            assert_eq!(roots.check(&pf), Some(ProtectedKind::ProgramFiles));
            assert_eq!(
                roots.check(&pf.join("SomeApp").join("app.exe")),
                Some(ProtectedKind::ProgramFiles)
            );
        }
        if let Some(pd) = std::env::var_os("ProgramData") {
            let pd = PathBuf::from(pd);
            assert_eq!(roots.check(&pd), Some(ProtectedKind::ProgramData));
            assert_eq!(
                roots.check(&pd.join("SomeApp")),
                Some(ProtectedKind::ProgramData)
            );
        }
    }

    #[test]
    fn custom_protected_roots_match_trees_case_insensitively() {
        let roots = ProtectedRoots::custom([PathBuf::from(r"C:\Temp\SortaTest\Protected")]);
        assert_eq!(
            roots.check(Path::new(r"c:\temp\sortatest\protected")),
            Some(ProtectedKind::Other)
        );
        assert_eq!(
            roots.check(Path::new(r"C:\Temp\SortaTest\Protected\sub\file.pdf")),
            Some(ProtectedKind::Other)
        );
        assert_eq!(roots.check(Path::new(r"C:\Temp\SortaTest\Protected2\file.pdf")), None);
        assert_eq!(roots.check(Path::new(r"C:\Temp\SortaTest\Allowed\file.pdf")), None);

        let none = ProtectedRoots::none();
        assert!(!none.is_protected(Path::new(r"C:\Temp\SortaTest\Allowed\file.pdf")));
        // Drive roots are still refused by `check` even without configured trees.
        assert_eq!(none.check(Path::new(r"C:\")), Some(ProtectedKind::DriveRoot));
    }
}
