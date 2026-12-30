//! Fail-closed Recycle Bin capability check.
//!
//! `trash::delete` on Windows calls `ITransferSource::RecycleItem`, which the
//! `trash` crate documents as never permanently deleting an item: when the
//! Shell cannot recycle a file it leaves the file in place and reports why.
//! Sorta does not rely on that alone. Before anything is handed to the
//! Recycle Bin, [`check`] verifies the conditions under which Windows recycles
//! a file instead of deleting it permanently:
//!
//! * the path is an absolute path on a local drive (UNC paths, mapped network
//!   drives and device paths are refused);
//! * the drive is a fixed drive (`GetDriveTypeW` == `DRIVE_FIXED`); removable,
//!   optical, RAM-disk and unknown drive types are refused;
//! * the volume is formatted NTFS (FAT/exFAT volumes have no Recycle Bin and
//!   ReFS is not verified, so both are refused);
//! * the Recycle Bin is not disabled by policy (`NoRecycleFiles`) or by the
//!   user's Recycle Bin settings (`NukeOnDelete`), neither per volume nor at
//!   the legacy global location;
//! * the per-volume size limit (`MaxCapacity`, in MB) is present, readable
//!   and larger than zero, and the file is not larger than that limit. When
//!   the limit is missing it is **not** guessed: the check refuses, because
//!   Sorta cannot then confirm that the file fits.
//! * the current user's Recycle Bin on that volume already holds `used`
//!   bytes, and `used` plus the file fits within the same limit. `used` is
//!   read from the volume's `$Recycle.Bin\<SID>\` folder (the current user's
//!   SID): the original size recorded in every `$I…` metadata file of the
//!   items in the bin is summed. That mirrors what Windows reports as the
//!   bin's contents and what Windows compares against `MaxCapacity` before it
//!   purges the oldest items. A missing folder means an empty bin (`0`); any
//!   `$I…` entry that cannot be read completely refuses, so an unknown usage
//!   is never treated as "empty".
//!
//! Every condition fails closed: a missing value, an unexpected registry type,
//! a failed Win32 call or any other surprise refuses recycling. The engine
//! then skips the file where it is. Nothing in this module writes to files,
//! settings or the registry; it only reads file metadata and registry values.
//!
//! Checking one file at a time against the live usage is enough for a single
//! recycle (every duplicate is checked again right before it is recycled, and
//! the previous duplicates are already counted in the live usage). A cleanup
//! run handles several files in one go, so the cleaner additionally keeps a
//! per-run budget ([`BinSpace`]): the usage measured on the drive **plus** the
//! bytes this preview or run already plans to recycle, and it skips any file
//! that would push the drive's Recycle Bin past its limit.
//!
//! The per-volume settings live in
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{GUID}`
//! (`NukeOnDelete`, `MaxCapacity`), which is where Recycle Bin Properties
//! stores them. That layout is not a documented public API, which is another
//! reason every surprise refuses instead of allowing.
//!
//! What can only be verified on a real machine (a real recycle round trip, a
//! drive whose Recycle Bin is turned off, a file larger than the bin limit, a
//! removable drive and a network path) is covered by the `#[ignore]` tests in
//! `tests/recycle_real.rs` and the manual steps in
//! `docs/recycle-bin-verification.md`.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE,
    WIN32_ERROR,
};
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_ANY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::safety::{file_attributes, is_reparse_attrs, resolve_path, to_wide};

// `GetDriveTypeW` results (winbase.h / fileapi.h). Defined here instead of
// pulling in the whole `Win32_System_WindowsProgramming` feature for seven
// integers.
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// Per-user Recycle Bin settings (what Recycle Bin Properties writes).
const BITBUCKET_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket";
/// Per-volume Recycle Bin settings: `...\BitBucket\Volume\{GUID}`.
const BITBUCKET_VOLUME_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
/// Policy key that holds `NoRecycleFiles`.
const POLICY_EXPLORER_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const NO_RECYCLE_FILES: &str = "NoRecycleFiles";
const NUKE_ON_DELETE: &str = "NukeOnDelete";
const MAX_CAPACITY: &str = "MaxCapacity";
const MEGABYTE: u64 = 1024 * 1024;

/// Bytes of a Windows `$I…` Recycle Bin metadata record that are read: the
/// original file size is stored as a little-endian `u64` at offset 8.
const METADATA_SIZE_OFFSET: usize = 8;
const METADATA_HEADER_LEN: usize = 24;
/// Upper bound for the user token buffer requested from Windows.
const TOKEN_BUFFER_LIMIT: usize = 64 * 1024;
/// Maximum number of sub-authorities in a SID (`SID_MAX_SUB_AUTHORITIES`).
const SID_MAX_SUB_AUTHORITIES: usize = 15;

/// Facts collected for a path that passed the Recycle Bin check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleCapability {
    /// Volume mount point that holds the file (for example `C:\`).
    pub mount_point: String,
    /// Volume GUID (`{...}`) whose registry key holds the per-volume limits.
    pub volume_guid: String,
    /// File system name reported for the volume (`NTFS`).
    pub filesystem: String,
    /// Configured maximum Recycle Bin size for the volume, in bytes.
    pub capacity_bytes: u64,
    /// Bytes currently held in the current user's Recycle Bin on the volume.
    pub used_bytes: u64,
    /// Size of the checked file, in bytes.
    pub file_size: u64,
}

/// Recycle Bin space on one drive, as returned by
/// [`crate::engine::FileBackend::check_recycle`] and tracked per cleanup
/// preview or run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BinSpace {
    /// Mount point of the volume whose Recycle Bin this is (for example
    /// `C:\`); it identifies the drive in reports and messages.
    pub volume: String,
    /// Configured maximum Recycle Bin size for the volume, in bytes.
    pub capacity_bytes: u64,
    /// Bytes the current user's Recycle Bin on the volume already holds.
    pub used_bytes: u64,
    /// Bytes the current preview or run plans to add to the bin on this
    /// volume. Measurements returned by a backend always carry `0` here; the
    /// caller adds what it plans or has recycled.
    pub planned_bytes: u64,
}

impl BinSpace {
    /// Bytes that can still be added to the bin on this volume by the current
    /// preview or run without exceeding the limit (never negative).
    pub fn remaining_bytes(&self) -> u64 {
        self.capacity_bytes
            .saturating_sub(self.used_bytes)
            .saturating_sub(self.planned_bytes)
    }
}

/// True when a `file_size`-byte file fits into a Recycle Bin whose limit is
/// `capacity_bytes`, which already holds `used_bytes` and has `planned_bytes`
/// reserved by the current preview or run. The check is inclusive (a file
/// that fills the bin exactly to its limit fits) and uses checked sums so
/// extreme values never overflow and never fit by accident.
pub fn fits_in_bin(
    used_bytes: u64,
    planned_bytes: u64,
    file_size: u64,
    capacity_bytes: u64,
) -> bool {
    match used_bytes
        .checked_add(planned_bytes)
        .and_then(|committed| committed.checked_add(file_size))
    {
        Some(needed) => needed <= capacity_bytes,
        None => false,
    }
}

/// Why a `file_size`-byte file does not fit into a Recycle Bin that already
/// holds `used_bytes` of its `capacity_bytes` limit.
fn bin_full_problem(used_bytes: u64, file_size: u64, capacity_bytes: u64, volume: &str) -> String {
    let drive = volume.trim_end_matches('\\');
    format!(
        "the Recycle Bin for drive {drive} already holds {used_bytes} of its {capacity_bytes} bytes, so a {file_size}-byte file would not fit; Windows would purge older Recycle Bin items"
    )
}

/// Check whether Windows can be expected to move `path` to the Recycle Bin.
///
/// Returns the gathered facts when recycling is allowed, or a short
/// human-readable reason when it is not. A refusal means "skip the file and
/// leave it where it is"; it never means "delete it some other way".
///
/// The check includes the drive's Recycle Bin capacity: the bytes already in
/// the current user's Recycle Bin on that volume plus this file must fit in
/// the configured limit. When the current usage cannot be read, the check
/// refuses.
pub fn check(path: &Path) -> Result<RecycleCapability, String> {
    let mut capability = volume_and_file(path)?;
    let used_bytes = current_usage(&capability.mount_point)?;
    if !fits_in_bin(
        used_bytes,
        0,
        capability.file_size,
        capability.capacity_bytes,
    ) {
        return Err(bin_full_problem(
            used_bytes,
            capability.file_size,
            capability.capacity_bytes,
            &capability.mount_point,
        ));
    }
    capability.used_bytes = used_bytes;
    Ok(capability)
}

/// Everything [`check`] verifies except the bin's current usage: the path,
/// drive, file system, policy, settings and size limit, plus the fact that
/// the file alone is not larger than the limit.
fn volume_and_file(path: &Path) -> Result<RecycleCapability, String> {
    if is_network_or_device_path(path) {
        return Err("network paths and device paths have no Recycle Bin".to_string());
    }
    let resolved = resolve_path(path)
        .map_err(|_| format!("{} is not an absolute path on a local drive", path.display()))?;
    if resolved.to_string_lossy().replace('/', "\\").starts_with(r"\\") {
        return Err("network paths and device paths have no Recycle Bin".to_string());
    }

    // The file itself: must exist, be a regular file and not a link.
    let meta = fs::symlink_metadata(&resolved)
        .map_err(|_| "the file does not exist or cannot be inspected".to_string())?;
    if !meta.is_file() {
        return Err("only regular files can be sent to the Recycle Bin".to_string());
    }
    let attrs =
        file_attributes(&resolved).map_err(|_| "the file attributes could not be read".to_string())?;
    if is_reparse_attrs(attrs) {
        return Err("links and junctions are never sent to the Recycle Bin".to_string());
    }
    let file_size = meta.len();

    // Mount point of the volume that holds the file.
    let file_wide = to_wide(&resolved);
    let mut mount_buffer = vec![0u16; 32_768];
    // SAFETY: `file_wide` is a NUL-terminated UTF-16 path that outlives the
    // call and `mount_buffer` is a writable buffer whose length in UTF-16
    // units is passed as the buffer size; the call only reads the path and
    // writes the mount point.
    let ok = unsafe {
        GetVolumePathNameW(
            file_wide.as_ptr(),
            mount_buffer.as_mut_ptr(),
            mount_buffer.len() as u32,
        )
    };
    if ok == 0 {
        return Err(format!(
            "the volume holding the file could not be determined ({})",
            last_error_text()
        ));
    }
    let mount_point = plain_mount_point(&utf16_to_string(&mount_buffer));
    if mount_point.is_empty() {
        return Err("the volume mount point could not be determined".to_string());
    }
    let mount_wide = wide_nul(&mount_point);
    let drive = mount_point.trim_end_matches('\\');

    // Only fixed local drives: removable, network, optical and RAM disks are
    // refused. A USB drive that reports itself as fixed still has to pass the
    // NTFS, settings and size checks below.
    // SAFETY: `mount_wide` is a NUL-terminated UTF-16 mount point alive for
    // the call; GetDriveTypeW reads no other pointer.
    let drive_type = unsafe { GetDriveTypeW(mount_wide.as_ptr()) };
    match drive_type {
        DRIVE_FIXED => {}
        DRIVE_REMOVABLE => {
            return Err(format!(
                "drive {drive} is a removable drive, where a Recycle Bin cannot be guaranteed"
            ));
        }
        DRIVE_REMOTE => {
            return Err(format!(
                "drive {drive} is a network drive, which has no Recycle Bin"
            ));
        }
        DRIVE_CDROM => {
            return Err(format!(
                "drive {drive} is an optical drive, which has no Recycle Bin"
            ));
        }
        DRIVE_RAMDISK => {
            return Err(format!(
                "drive {drive} is a RAM disk, which has no Recycle Bin"
            ));
        }
        other => {
            return Err(format!(
                "the type of drive {drive} could not be verified (type {other})"
            ));
        }
    }

    // File system: NTFS only.
    let mut volume_name = vec![0u16; 64];
    let mut filesystem_buffer = vec![0u16; 64];
    let mut serial_number: u32 = 0;
    let mut max_component_length: u32 = 0;
    let mut filesystem_flags: u32 = 0;
    // SAFETY: `mount_wide` is a NUL-terminated mount point; the two name
    // buffers are writable and their lengths in UTF-16 units are passed; the
    // remaining out-parameters point to valid local variables for the call.
    let ok = unsafe {
        GetVolumeInformationW(
            mount_wide.as_ptr(),
            volume_name.as_mut_ptr(),
            volume_name.len() as u32,
            &mut serial_number,
            &mut max_component_length,
            &mut filesystem_flags,
            filesystem_buffer.as_mut_ptr(),
            filesystem_buffer.len() as u32,
        )
    };
    if ok == 0 {
        return Err(format!(
            "the file system of drive {drive} could not be determined ({})",
            last_error_text()
        ));
    }
    let filesystem = utf16_to_string(&filesystem_buffer);
    if !filesystem.eq_ignore_ascii_case("NTFS") {
        let label = if filesystem.is_empty() {
            "an unknown file system"
        } else {
            filesystem.as_str()
        };
        return Err(format!(
            "drive {drive} uses {label}, and recycling can only be verified on NTFS"
        ));
    }

    // Volume GUID name -> the `{GUID}` part used in the Recycle Bin registry key.
    let mut volume_buffer = vec![0u16; 1024];
    // SAFETY: `mount_wide` is a NUL-terminated UTF-16 mount point and
    // `volume_buffer` is a writable buffer whose length is passed as the size.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            mount_wide.as_ptr(),
            volume_buffer.as_mut_ptr(),
            volume_buffer.len() as u32,
        )
    };
    if ok == 0 {
        return Err(format!(
            "the volume identifier for drive {drive} could not be read ({})",
            last_error_text()
        ));
    }
    let volume_name_text = utf16_to_string(&volume_buffer);
    let Some(volume_guid) = volume_guid_from_name(&volume_name_text) else {
        return Err(format!(
            "the volume identifier for drive {drive} has an unexpected form"
        ));
    };

    // Recycle Bin policy and settings (registry reads only).
    if policy_disables_recycle_bin()? {
        return Err("the Recycle Bin is disabled by policy (NoRecycleFiles)".to_string());
    }
    if read_dword(HKEY_CURRENT_USER, BITBUCKET_KEY, NUKE_ON_DELETE)
        .map_err(|reason| format!("the Recycle Bin setting could not be verified ({reason})"))?
        .is_some_and(|value| value != 0)
    {
        return Err("the Recycle Bin is turned off in the user's settings (NukeOnDelete)".to_string());
    }
    let volume_key = format!(r"{BITBUCKET_VOLUME_KEY}\{volume_guid}");
    if read_dword(HKEY_CURRENT_USER, &volume_key, NUKE_ON_DELETE)
        .map_err(|reason| {
            format!("the Recycle Bin setting for drive {drive} could not be verified ({reason})")
        })?
        .is_some_and(|value| value != 0)
    {
        return Err(format!(
            "the Recycle Bin is turned off for drive {drive}, so Windows would delete files there immediately"
        ));
    }
    let capacity_mb = match read_dword(HKEY_CURRENT_USER, &volume_key, MAX_CAPACITY) {
        Ok(Some(value)) => value,
        Ok(None) => {
            return Err(format!(
                "the Recycle Bin size limit for drive {drive} is not configured in the registry, so Sorta cannot confirm the file fits"
            ));
        }
        Err(reason) => {
            return Err(format!(
                "the Recycle Bin size limit for drive {drive} could not be verified ({reason})"
            ));
        }
    };
    if let Some(problem) = capacity_problem(file_size, capacity_mb, drive) {
        return Err(problem);
    }

    Ok(RecycleCapability {
        mount_point,
        volume_guid,
        filesystem,
        capacity_bytes: u64::from(capacity_mb) * MEGABYTE,
        used_bytes: 0,
        file_size,
    })
}

// ---------------------------------------------------------------------------
// Current Recycle Bin usage
// ---------------------------------------------------------------------------

/// Bytes currently held in the current user's Recycle Bin on the volume
/// mounted at `mount_point`.
///
/// Reads `$Recycle.Bin\<SID>\` at the volume root and sums the original size
/// recorded in every `$I…` metadata file. A missing folder means the user has
/// no Recycle Bin on the volume yet (`Ok(0)`). Any other problem - an
/// unreadable folder, an unexpected `$I…` entry, a short or corrupt record,
/// an unknown user SID - is an error: unknown usage is never assumed to be
/// zero.
fn current_usage(mount_point: &str) -> Result<u64, String> {
    let drive = mount_point.trim_end_matches('\\');
    let sid = current_user_sid().map_err(|reason| {
        format!(
            "the current user could not be identified to read the Recycle Bin usage for drive {drive} ({reason})"
        )
    })?;
    let bin_dir = Path::new(mount_point).join("$Recycle.Bin").join(&sid);
    let entries = match fs::read_dir(&bin_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            return Err(format!(
                "the current Recycle Bin usage for drive {drive} could not be read ({err})"
            ));
        }
    };
    let unreadable = |err: io::Error| {
        format!("the current Recycle Bin usage for drive {drive} could not be read ({err})")
    };
    let mut used: u64 = 0;
    for entry in entries {
        let entry = entry.map_err(unreadable)?;
        let name = entry.file_name();
        if !is_metadata_name(&name.to_string_lossy()) {
            continue;
        }
        let size = read_metadata_size(&entry.path()).map_err(unreadable)?;
        used = used.saturating_add(size);
    }
    Ok(used)
}

/// True for the `$I…` files Windows writes next to a recycled item's `$R…`
/// data. Other entries in the Recycle Bin folder (`$R…`, `desktop.ini`, …)
/// carry no original-size record and are ignored.
fn is_metadata_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'$' && bytes[1].eq_ignore_ascii_case(&b'I')
}

/// Read the original file size from one `$I…` metadata record.
///
/// The record must be a regular file of at least [`METADATA_HEADER_LEN`]
/// bytes; the size is the little-endian `u64` at offset 8. Anything else is
/// an error so the usage check fails closed.
fn read_metadata_size(path: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a Recycle Bin metadata entry is not a regular file",
        ));
    }
    let mut file = File::open(path)?;
    let mut header = [0u8; METADATA_HEADER_LEN];
    file.read_exact(&mut header)?;
    let mut size = [0u8; 8];
    size.copy_from_slice(&header[METADATA_SIZE_OFFSET..METADATA_SIZE_OFFSET + 8]);
    Ok(u64::from_le_bytes(size))
}

/// The current user's security identifier in string form (`S-1-5-21-…`),
/// used to locate that user's own Recycle Bin folder on a volume.
pub(crate) fn current_user_sid() -> Result<String, String> {
    // SAFETY: GetCurrentProcess returns the current process pseudo-handle,
    // which owns no resources and must not be closed; OpenProcessToken only
    // opens a token for it and writes the new handle into `token`.
    let mut token: HANDLE = std::ptr::null_mut();
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(format!("OpenProcessToken failed ({})", last_error_text()));
    }
    let result = token_user_sid(token);
    // SAFETY: `token` is a valid handle opened by OpenProcessToken above and
    // has not been closed yet; CloseHandle closes it exactly once.
    unsafe { CloseHandle(token) };
    result
}

/// Read the user SID out of an opened process token.
fn token_user_sid(token: HANDLE) -> Result<String, String> {
    let mut needed: u32 = 0;
    // First call asks for the buffer size: with a null buffer and length 0 it
    // is expected to fail with ERROR_INSUFFICIENT_BUFFER.
    // SAFETY: `token` is a valid token handle; a null buffer with length 0 is
    // the documented way to query the required size; `needed` is a valid
    // out-pointer.
    let ok = unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    if ok == 0 {
        // SAFETY: GetLastError reads the calling thread's last-error code.
        let code = unsafe { GetLastError() };
        if code != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err(format!("GetTokenInformation failed (Windows error {code})"));
        }
    }
    if needed as usize > TOKEN_BUFFER_LIMIT {
        return Err("the user token information is unexpectedly large".to_string());
    }
    let mut buffer = vec![0u8; needed as usize];
    let mut returned: u32 = 0;
    // SAFETY: `buffer` is writable and exactly `needed` bytes long, which is
    // the size Windows asked for; `returned` is a valid out-pointer.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(format!("GetTokenInformation failed ({})", last_error_text()));
    }
    if (returned as usize) > buffer.len() || (returned as usize) < std::mem::size_of::<TOKEN_USER>() {
        return Err("the user token information has an unexpected size".to_string());
    }
    // SAFETY: the buffer holds at least `size_of::<TOKEN_USER>()` initialized
    // bytes written by GetTokenInformation; reading the leading TOKEN_USER
    // (a pointer plus a u32) with an unaligned read is in bounds.
    let user: TOKEN_USER = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>()) };
    let sid = user.User.Sid;
    if sid.is_null() {
        return Err("the user token has no SID".to_string());
    }
    // The SID lives inside `buffer`; turn the pointer into an offset and hand
    // the rest of the buffer to the bounds-checked formatter.
    let base = buffer.as_ptr() as usize;
    let address = sid as usize;
    if address < base || address >= base + buffer.len() {
        return Err("the user SID lies outside the token buffer".to_string());
    }
    sid_to_string(&buffer[address - base..])
}

/// Format a binary SID (`SID` header followed by its sub-authorities) as
/// `S-revision-authority-sub0-…`. Pure, so the parser is unit tested without
/// touching a real token.
fn sid_to_string(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() < 8 {
        return Err("the SID is truncated".to_string());
    }
    let revision = bytes[0];
    let count = usize::from(bytes[1]);
    if count > SID_MAX_SUB_AUTHORITIES {
        return Err("the SID has too many sub-authorities".to_string());
    }
    let needed = 8 + count * 4;
    if bytes.len() < needed {
        return Err("the SID is truncated".to_string());
    }
    // Identifier authority: six big-endian bytes after the revision/count.
    let authority = u64::from_be_bytes([0, 0, bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
    let mut text = format!("S-{revision}-{authority}");
    for index in 0..count {
        let start = 8 + index * 4;
        let value = u32::from_le_bytes([
            bytes[start],
            bytes[start + 1],
            bytes[start + 2],
            bytes[start + 3],
        ]);
        text.push('-');
        text.push_str(&value.to_string());
    }
    Ok(text)
}

/// Why `file_size` does not safely fit into a Recycle Bin limited to
/// `capacity_mb` megabytes, or `None` when it fits.
fn capacity_problem(file_size: u64, capacity_mb: u32, drive: &str) -> Option<String> {
    if capacity_mb == 0 {
        return Some(format!(
            "the Recycle Bin size limit for drive {drive} is 0 MB, so nothing can be recycled on it"
        ));
    }
    let capacity_bytes = u64::from(capacity_mb) * MEGABYTE;
    if file_size > capacity_bytes {
        return Some(format!(
            "the file is {file_size} bytes, larger than the Recycle Bin limit for drive {drive} ({capacity_mb} MB)"
        ));
    }
    None
}

/// True for UNC paths (`\\server\share\...`), device paths (`\\.\...`) and any
/// verbatim path that is not a plain local drive path (`\\?\UNC\...`,
/// `\\?\Volume{...}\...`). Local verbatim drive paths (`\\?\C:\...`) return
/// `false`.
fn is_network_or_device_path(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('/', "\\");
    let Some(rest) = text.strip_prefix(r"\\") else {
        return false;
    };
    if text.starts_with(r"\\.\") {
        return true;
    }
    let Some(rest) = rest.strip_prefix(r"?\") else {
        return true; // \\server\share\... (or anything else starting with \\).
    };
    let bytes = rest.as_bytes();
    !(bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\')
}

/// `GetVolumePathNameW` returns `\\?\C:\` when it is given a `\\?\` path
/// (which is what `resolve_path` produces). Strip that prefix from plain
/// local drive paths so the capability facts and every refusal message say
/// `C:\` / `drive C:` instead of `\\?\C:\`.
fn plain_mount_point(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return rest.to_string();
        }
    }
    raw.to_string()
}

/// True when the `NoRecycleFiles` policy is set to a non-zero value for the
/// current user or the machine. A value that cannot be read as a DWORD is an
/// error, and therefore refuses recycling.
fn policy_disables_recycle_bin() -> Result<bool, String> {
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let value = read_dword(root, POLICY_EXPLORER_KEY, NO_RECYCLE_FILES)
            .map_err(|reason| format!("the Recycle Bin policy could not be verified ({reason})"))?;
        if value.is_some_and(|value| value != 0) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Read a `REG_DWORD` value without modifying the registry.
///
/// * `Ok(Some(value))` - the value exists and is a DWORD.
/// * `Ok(None)` - the key or value does not exist.
/// * `Err(reason)` - the value exists with another type, or could not be read.
fn read_dword(root: HKEY, subkey: &str, value: &str) -> Result<Option<u32>, String> {
    let subkey_wide = wide_nul(subkey);
    let value_wide = wide_nul(value);
    let mut value_type: u32 = 0;
    let mut data: u32 = 0;
    let mut data_length: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: both strings are NUL-terminated UTF-16 buffers alive for the
    // call; `value_type`, `data` and `data_length` are valid writable
    // out-parameters and `data_length` is the exact byte size of `data`.
    // RRF_RT_ANY only reads the value; nothing is written to the registry.
    let status: WIN32_ERROR = unsafe {
        RegGetValueW(
            root,
            subkey_wide.as_ptr(),
            value_wide.as_ptr(),
            RRF_RT_ANY,
            &mut value_type,
            (&mut data as *mut u32).cast(),
            &mut data_length,
        )
    };
    if status == ERROR_SUCCESS {
        if value_type == REG_DWORD && data_length == std::mem::size_of::<u32>() as u32 {
            Ok(Some(data))
        } else {
            Err(format!(
                "{value} has an unexpected registry type ({value_type})"
            ))
        }
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(format!("{value} could not be read (Windows error {status})"))
    }
}

/// Extract `{GUID}` from a volume name such as
/// `\\?\Volume{eb70e835-63cb-4094-8285-a082ef892534}\`.
fn volume_guid_from_name(volume_name: &str) -> Option<String> {
    const PREFIX: &str = r"\\?\Volume";
    let trimmed = volume_name.trim_end_matches('\\');
    let head = trimmed.get(..PREFIX.len())?;
    if !head.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let guid = trimmed.get(PREFIX.len()..)?;
    if guid.len() > 2 && guid.starts_with('{') && guid.ends_with('}') {
        Some(guid.to_string())
    } else {
        None
    }
}

/// Decode a NUL-terminated UTF-16 buffer.
fn utf16_to_string(buffer: &[u16]) -> String {
    let length = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Encode a string as a NUL-terminated UTF-16 buffer.
fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `GetLastError` as "Windows error N: text" for diagnostics.
fn last_error_text() -> String {
    // SAFETY: GetLastError only reads the calling thread's last-error code; it
    // takes no pointers and cannot fail.
    let code = unsafe { GetLastError() };
    if code == 0 {
        return "no error code".to_string();
    }
    let error = io::Error::from_raw_os_error(code as i32);
    format!("Windows error {code}: {error}")
}

// ---------------------------------------------------------------------------
// Unit tests for the pure helpers. Nothing here touches the Recycle Bin or
// the registry; the real-material cases are the ignored tests in
// `tests/recycle_real.rs`.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_guids_are_extracted_from_volume_names() {
        assert_eq!(
            volume_guid_from_name(r"\\?\Volume{eb70e835-63cb-4094-8285-a082ef892534}\"),
            Some("{eb70e835-63cb-4094-8285-a082ef892534}".to_string())
        );
        assert_eq!(
            volume_guid_from_name(r"\\?\volume{ABC}\"),
            Some("{ABC}".to_string())
        );
        assert_eq!(volume_guid_from_name(r"C:\"), None);
        assert_eq!(volume_guid_from_name(r"\\?\Volume{}\"), None);
        assert_eq!(volume_guid_from_name(r"\\?\Volume{abc"), None);
        assert_eq!(volume_guid_from_name(""), None);
        // Multi-byte text around the prefix boundary must not panic.
        assert_eq!(volume_guid_from_name("\\\\?\\Volum\u{e9}{abc}"), None);
        assert_eq!(volume_guid_from_name("\u{e9}"), None);
    }

    #[test]
    fn verbatim_mount_points_become_plain_drive_paths() {
        assert_eq!(plain_mount_point(r"\\?\C:\"), r"C:\");
        assert_eq!(plain_mount_point(r"\\?\d:\Mount\Vol\"), r"d:\Mount\Vol\");
        assert_eq!(plain_mount_point(r"C:\"), r"C:\");
        assert_eq!(plain_mount_point(r"C:\Mount\Vol\"), r"C:\Mount\Vol\");
        // Not a drive path: left untouched (such inputs are refused earlier).
        assert_eq!(plain_mount_point(r"\\?\Volume{abc}\"), r"\\?\Volume{abc}\");
        assert_eq!(plain_mount_point(r"\\?\UNC\server\share\"), r"\\?\UNC\server\share\");
        assert_eq!(plain_mount_point(""), "");
    }

    #[test]
    fn network_and_device_paths_are_recognised() {
        for path in [
            r"\\server\share\file.pdf",
            r"//server/share/file.pdf",
            r"\\?\UNC\server\share\file.pdf",
            r"\\.\C:\temp\file.pdf",
            r"\\?\Volume{eb70e835-63cb-4094-8285-a082ef892534}\file.pdf",
            r"\\?\C:relative",
        ] {
            assert!(is_network_or_device_path(Path::new(path)), "{path}");
        }
        for path in [
            r"C:\Users\me\file.pdf",
            r"c:/Users/me/file.pdf",
            r"\\?\C:\Users\me\file.pdf",
            r"relative\file.pdf",
        ] {
            assert!(!is_network_or_device_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn check_refuses_relative_unc_and_missing_paths() {
        let relative = check(Path::new(r"relative\file.pdf")).expect_err("relative must refuse");
        assert!(relative.contains("absolute"), "{relative}");

        let unc = check(Path::new(r"\\sorta-no-such-server\share\file.pdf"))
            .expect_err("UNC must refuse");
        assert!(unc.contains("network"), "{unc}");

        let unique = format!("sorta_recycle_missing_{}.pdf", std::process::id());
        let missing_path = std::env::temp_dir().join(unique);
        let missing = check(&missing_path).expect_err("missing file must refuse");
        assert!(missing.contains("does not exist"), "{missing}");
    }

    #[test]
    fn capacity_limits_are_fail_closed() {
        // A zero limit means nothing can be recycled.
        assert!(capacity_problem(0, 0, "C:").is_some());
        assert!(capacity_problem(1, 0, "C:").is_some());

        let one_mb = MEGABYTE;
        assert!(capacity_problem(0, 1, "C:").is_none());
        assert!(capacity_problem(one_mb - 1, 1, "C:").is_none());
        assert!(capacity_problem(one_mb, 1, "C:").is_none());

        let problem = capacity_problem(one_mb + 1, 1, "C:").expect("oversized must refuse");
        assert!(problem.contains("larger than the Recycle Bin limit"), "{problem}");
        assert!(problem.contains("drive C:"), "{problem}");
        assert!(capacity_problem(u64::MAX, u32::MAX, "C:").is_some());
    }

    #[test]
    fn bin_fit_includes_existing_usage_and_what_this_run_plans() {
        // Empty bin, 100-byte limit: an exact fit is allowed, one byte more is not.
        assert!(fits_in_bin(0, 0, 100, 100));
        assert!(!fits_in_bin(0, 0, 101, 100));
        // Usage already in the bin counts against the next file.
        assert!(fits_in_bin(70, 0, 30, 100));
        assert!(!fits_in_bin(70, 0, 31, 100));
        // What this run already recycled (planned) counts as well, on top of
        // the measured usage.
        assert!(fits_in_bin(40, 30, 30, 100));
        assert!(!fits_in_bin(40, 30, 31, 100));
        // A full bin fits nothing but an empty file (an empty file adds no
        // bytes, so it can never push the bin past its limit).
        assert!(fits_in_bin(100, 0, 0, 100));
        assert!(!fits_in_bin(100, 0, 1, 100));
        // No room at all: only an empty file still fits.
        assert!(fits_in_bin(0, 0, 0, 0));
        assert!(!fits_in_bin(0, 0, 1, 0));
        // Overflowing sums never fit by accident.
        assert!(!fits_in_bin(u64::MAX, 1, 0, u64::MAX));
        assert!(!fits_in_bin(u64::MAX, 0, 1, u64::MAX));
        assert!(!fits_in_bin(u64::MAX - 10, 20, 0, u64::MAX));
        assert!(!fits_in_bin(0, 0, u64::MAX, u64::MAX - 1));
    }

    #[test]
    fn bin_space_reports_only_what_remains() {
        let space = BinSpace {
            volume: r"C:\".to_string(),
            capacity_bytes: 1_000,
            used_bytes: 400,
            planned_bytes: 250,
        };
        assert_eq!(space.remaining_bytes(), 350);
        // Values beyond the limit never underflow.
        let over = BinSpace {
            capacity_bytes: 1_000,
            used_bytes: 900,
            planned_bytes: 500,
            ..space
        };
        assert_eq!(over.remaining_bytes(), 0);
        let huge = BinSpace {
            capacity_bytes: 0,
            used_bytes: u64::MAX,
            planned_bytes: u64::MAX,
            ..BinSpace::default()
        };
        assert_eq!(huge.remaining_bytes(), 0);
    }

    #[test]
    fn recycle_bin_metadata_names_are_recognised() {
        for name in ["$IABC123.txt", "$I0ABCDEF", "$iabc.pdf", "$I.."] {
            assert!(is_metadata_name(name), "{name}");
        }
        for name in ["$RABC123.txt", "$R0ABCDEF", "desktop.ini", "$", "IABC.txt", "x$Iabc", ""] {
            assert!(!is_metadata_name(name), "{name}");
        }
    }

    #[test]
    fn metadata_size_is_read_from_offset_eight_and_fails_closed() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_recycle_meta_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        let result = (|| -> io::Result<()> {
            // A well-formed record: 8-byte header, u64 size at offset 8,
            // then deletion time and path bytes (ignored here).
            let valid = dir.join("$IABC123.txt");
            let mut record = vec![0u8; 24];
            record[0] = 2;
            record[8..16].copy_from_slice(&1_234_567_890_123u64.to_le_bytes());
            record[16..24].copy_from_slice(&77u64.to_le_bytes());
            fs::write(&valid, &record)?;
            assert_eq!(read_metadata_size(&valid)?, 1_234_567_890_123);

            // Zero-size and maximum-size values are read verbatim.
            let zero = dir.join("$IZERO");
            let mut record = vec![0u8; 24];
            record[16..24].copy_from_slice(&99u64.to_le_bytes());
            fs::write(&zero, &record)?;
            assert_eq!(read_metadata_size(&zero)?, 0);
            let max = dir.join("$IMAX");
            let mut record = vec![0u8; 24];
            record[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
            fs::write(&max, &record)?;
            assert_eq!(read_metadata_size(&max)?, u64::MAX);

            // A short record is an error, never a guessed size.
            let short = dir.join("$ISHORT");
            fs::write(&short, [0u8; 23])?;
            assert!(read_metadata_size(&short).is_err());
            let empty = dir.join("$IEMPTY");
            fs::write(&empty, [])?;
            assert!(read_metadata_size(&empty).is_err());

            // A folder that looks like a metadata record is an error.
            let folder = dir.join("$IFOLDER");
            fs::create_dir(&folder)?;
            assert!(read_metadata_size(&folder).is_err());

            // A missing record is an error.
            assert!(read_metadata_size(&dir.join("$IMISSING")).is_err());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result.expect("metadata size checks");
    }

    #[test]
    fn sids_are_formatted_from_their_binary_form() {
        // S-1-5-21-1004336348-1177238915-682003330-1001 (a typical user SID).
        let mut sid = vec![1u8, 5];
        sid.extend_from_slice(&[0, 0, 0, 0, 0, 5]); // authority 5 (NT authority)
        for sub in [21u32, 1004336348, 1177238915, 682003330, 1001] {
            sid.extend_from_slice(&sub.to_le_bytes());
        }
        assert_eq!(
            sid_to_string(&sid),
            Ok("S-1-5-21-1004336348-1177238915-682003330-1001".to_string())
        );

        // A SID without sub-authorities (S-1-0-0 is not valid, S-1-1-0 is the
        // well-known Everyone SID: authority 1, one sub-authority 0).
        let everyone = [1u8, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        assert_eq!(sid_to_string(&everyone), Ok("S-1-1-0".to_string()));

        // The largest 48-bit authority (2^48 - 1) is printed in decimal.
        let big = [1u8, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        assert_eq!(sid_to_string(&big), Ok("S-1-281474976710655".to_string()));

        // Truncated, empty, oversized and malformed inputs are errors.
        assert!(sid_to_string(&[]).is_err());
        assert!(sid_to_string(&[1, 0, 0, 0, 0, 0, 0]).is_err());
        assert!(sid_to_string(&[1, 1, 0, 0, 0, 0, 0, 5]).is_err(), "one sub-authority missing");
        assert!(sid_to_string(&[1, 6, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0]).is_err(), "truncated list");
        assert!(sid_to_string(&[1, 16, 0, 0, 0, 0, 0, 5]).is_err(), "too many sub-authorities");
        // Extra trailing bytes after a complete SID are harmless.
        let mut padded = everyone.to_vec();
        padded.extend_from_slice(&[0xAA; 8]);
        assert_eq!(sid_to_string(&padded), Ok("S-1-1-0".to_string()));
    }

    #[test]
    fn bin_full_refusal_names_the_drive_and_both_numbers() {
        let problem = bin_full_problem(900, 200, 1_000, r"C:\");
        assert!(problem.contains("drive C:"), "{problem}");
        assert!(problem.contains("900"), "{problem}");
        assert!(problem.contains("1000"), "{problem}");
        assert!(problem.contains("200-byte"), "{problem}");
        assert!(problem.contains("purge older Recycle Bin items"), "{problem}");
        // A mounted volume without a trailing backslash is printed as is.
        let mounted = bin_full_problem(5, 6, 10, r"C:\Mount\Vol\");
        assert!(mounted.contains(r"drive C:\Mount\Vol"), "{mounted}");
    }
}
