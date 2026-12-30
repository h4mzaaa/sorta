//! Batch 2 integration tests for `sorta::safety`.
//!
//! Everything runs inside uniquely named temporary folders under `%TEMP%`
//! (removed on drop). No user folder, Recycle Bin or registry location is
//! touched. See the Batch 2 report for what is simulated rather than real.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use sorta::config::Rule;
use sorta::safety::{
    classify_entry, exists_no_follow, file_attributes, find_rule_cycles, is_inside_any_destination,
    next_free_collision_name, norm_key, probe_locked, rename_no_replace, resolve_entry_path,
    resolve_path, sanitize_imported_rules, validate_rule, EntryProblem, ProtectedKind,
    ProtectedRoots, RenameError, RuleIssueKind,
};
use windows_sys::Win32::Storage::FileSystem::{
    SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SYSTEM, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

// ---------------------------------------------------------------------------
// Test helpers (temporary folders only)
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_b2_safety_{name}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        clear_attributes(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Reset hidden/system attributes so the temp folder can always be removed.
/// Reparse points are skipped (their target must not be touched).
fn clear_attributes(path: &Path) {
    if let Ok(attrs) = file_attributes(path) {
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 && attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
            let _ = set_attrs(path, FILE_ATTRIBUTE_NORMAL);
        }
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let child = entry.path();
            if let Ok(attrs) = file_attributes(&child) {
                if attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                    clear_attributes(&child);
                }
            }
        }
    }
}

fn set_attrs(path: &Path, attrs: u32) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path alive for the call and
    // SetFileAttributesW reads no other pointer.
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), attrs) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn kinds(issues: &[sorta::safety::RuleIssue]) -> Vec<RuleIssueKind> {
    issues.iter().map(|issue| issue.kind).collect()
}

// ---------------------------------------------------------------------------
// Never overwrite
// ---------------------------------------------------------------------------

#[test]
fn rename_no_replace_never_overwrites_and_reports_collision() -> TestResult {
    let dir = TempDir::new("rename")?;
    let source = dir.path().join("source.txt");
    let existing = dir.path().join("existing.txt");
    let free = dir.path().join("free.txt");
    fs::write(&source, b"new content")?;
    fs::write(&existing, b"precious original")?;

    // Destination exists: collision, and nothing changed.
    match rename_no_replace(&source, &existing) {
        Err(RenameError::Collision) => {}
        other => return Err(format!("expected Collision, got {other:?}").into()),
    }
    assert_eq!(fs::read(&existing)?, b"precious original", "existing file untouched");
    assert_eq!(fs::read(&source)?, b"new content", "source still in place");
    assert!(exists_no_follow(&source));
    assert!(exists_no_follow(&existing));

    // Free destination: exactly one rename, source is gone.
    match rename_no_replace(&source, &free) {
        Ok(()) => {}
        Err(other) => return Err(format!("expected a free rename to succeed, got {other:?}").into()),
    }
    assert!(!exists_no_follow(&source));
    assert_eq!(fs::read(&free)?, b"new content");
    Ok(())
}

#[test]
fn rename_no_replace_does_not_replace_a_directory() -> TestResult {
    let dir = TempDir::new("rename_dir")?;
    let source = dir.path().join("file.txt");
    let target_dir = dir.path().join("folder");
    fs::write(&source, b"data")?;
    fs::create_dir(&target_dir)?;
    match rename_no_replace(&source, &target_dir) {
        Err(RenameError::Collision) | Err(RenameError::Io(_)) => {}
        Ok(()) => return Err("rename over an existing directory must not succeed".into()),
    }
    assert!(source.exists(), "source must remain");
    assert!(target_dir.is_dir());
    Ok(())
}

#[test]
fn next_free_collision_name_skips_taken_names() -> TestResult {
    let dir = TempDir::new("collision_names")?;
    fs::write(dir.path().join("report.pdf"), b"a")?;
    fs::write(dir.path().join("report (1).pdf"), b"b")?;
    let (candidate, index) =
        next_free_collision_name(dir.path(), std::ffi::OsStr::new("report.pdf"), 0, 100)
            .ok_or("expected a free name")?;
    assert_eq!(index, 2);
    assert_eq!(candidate, dir.path().join("report (2).pdf"));
    assert!(next_free_collision_name(dir.path(), std::ffi::OsStr::new("report.pdf"), 0, 2).is_none());
    Ok(())
}

// ---------------------------------------------------------------------------
// Volume id and lock probe (real Win32 calls on temp files)
// ---------------------------------------------------------------------------

#[test]
fn volume_id_works_for_existing_and_not_yet_existing_temp_paths() -> TestResult {
    let dir = TempDir::new("volume")?;
    let existing = sorta::safety::volume_id(dir.path())?;
    let future = sorta::safety::volume_id(&dir.path().join("not-created-yet").join("deeper"))?;
    assert_eq!(existing, future, "nearest existing ancestor gives the same volume");
    Ok(())
}

#[test]
fn probe_locked_detects_exclusive_and_no_delete_share_handles() -> TestResult {
    let dir = TempDir::new("lock")?;
    let file = dir.path().join("locked.txt");
    fs::write(&file, b"hello")?;

    // Nobody holds the file.
    assert!(!probe_locked(&file)?);

    // Another handle without any sharing: rename/delete is impossible.
    let exclusive = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&file)?;
    assert!(probe_locked(&file)?, "exclusive handle must be detected as locked");
    drop(exclusive);
    assert!(!probe_locked(&file)?, "released handle is no longer locked");

    // A reader that allows read+write sharing but not delete sharing: a
    // handle opened with DELETE access (what a rename needs) is refused.
    let no_delete_share = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&file)?;
    assert!(
        probe_locked(&file)?,
        "handle without FILE_SHARE_DELETE must be detected as locked"
    );
    drop(no_delete_share);
    assert!(!probe_locked(&file)?);

    // The probe never changed the file.
    assert_eq!(fs::read(&file)?, b"hello");
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry classification on real attributes / links
// ---------------------------------------------------------------------------

#[test]
fn hidden_and_system_attributes_are_classified() -> TestResult {
    let dir = TempDir::new("attrs")?;
    let file = dir.path().join("marked.txt");
    fs::write(&file, b"x")?;

    assert_eq!(classify_entry(&file)?, None);
    set_attrs(&file, FILE_ATTRIBUTE_HIDDEN)?;
    assert_eq!(classify_entry(&file)?, Some(EntryProblem::Hidden));
    set_attrs(&file, FILE_ATTRIBUTE_SYSTEM)?;
    assert_eq!(classify_entry(&file)?, Some(EntryProblem::System));
    set_attrs(&file, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)?;
    assert_eq!(classify_entry(&file)?, Some(EntryProblem::Hidden));
    set_attrs(&file, FILE_ATTRIBUTE_NORMAL)?;
    assert_eq!(classify_entry(&file)?, None);

    // A folder is never treated as a file.
    let folder = dir.path().join("folder");
    fs::create_dir(&folder)?;
    assert_eq!(classify_entry(&folder)?, Some(EntryProblem::NotAFile));
    Ok(())
}

#[test]
fn name_based_skips_are_reported_for_real_files() -> TestResult {
    let dir = TempDir::new("names")?;
    for (name, expected) in [
        ("shortcut.LNK", EntryProblem::LinkFile),
        ("website.url", EntryProblem::LinkFile),
        ("desktop.ini", EntryProblem::SystemFile),
        ("Thumbs.db", EntryProblem::SystemFile),
        ("movie.mp4.crdownload", EntryProblem::PartialDownload),
        ("archive.zip.part", EntryProblem::PartialDownload),
        ("scratch.tmp", EntryProblem::PartialDownload),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, b"x")?;
        assert_eq!(classify_entry(&path)?, Some(expected), "file {name}");
    }
    let normal = dir.path().join("template.docx");
    fs::write(&normal, b"x")?;
    assert_eq!(classify_entry(&normal)?, None);

    let missing = dir.path().join("missing.pdf");
    assert_eq!(classify_entry(&missing)?, Some(EntryProblem::NotFound));
    Ok(())
}

#[test]
fn junction_is_a_reparse_point_not_descended_and_resolved_for_comparison() -> TestResult {
    let dir = TempDir::new("junction")?;
    let target = dir.path().join("real_target");
    fs::create_dir(&target)?;
    fs::write(target.join("inside.pdf"), b"inside")?;
    let junction = dir.path().join("junction_link");

    // Real NTFS directory junction (does not require administrator rights).
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .current_dir(dir.path())
        .status()?;
    if !status.success() {
        return Err("could not create a directory junction in the temp folder".into());
    }

    let attrs = file_attributes(&junction)?;
    assert_ne!(attrs & FILE_ATTRIBUTE_REPARSE_POINT, 0, "junction has REPARSE_POINT");
    // classify_raw checks DIRECTORY first, so the junction is not a candidate file.
    assert_eq!(classify_entry(&junction)?, Some(EntryProblem::NotAFile));

    // Canonicalisation resolves the junction to its target, which is how the
    // engine prevents a junction from smuggling files past the loop guard.
    let resolved_junction = resolve_path(&junction)?;
    let resolved_target = resolve_path(&target)?;
    assert_eq!(norm_key(&resolved_junction), norm_key(&resolved_target));

    // An entry reached through the junction resolves to the real location.
    let through = resolve_entry_path(&junction.join("inside.pdf"))?;
    assert_eq!(
        norm_key(&through),
        norm_key(&resolved_target.join("inside.pdf"))
    );
    Ok(())
}

#[test]
fn file_symlink_is_a_reparse_point_when_privilege_is_available() -> TestResult {
    let dir = TempDir::new("symlink")?;
    let target = dir.path().join("target.txt");
    fs::write(&target, b"payload")?;
    let link = dir.path().join("link.txt");
    match std::os::windows::fs::symlink_file(&target, &link) {
        Ok(()) => {
            let attrs = file_attributes(&link)?;
            assert_ne!(attrs & FILE_ATTRIBUTE_REPARSE_POINT, 0);
            assert_eq!(classify_entry(&link)?, Some(EntryProblem::ReparsePoint));
            assert!(exists_no_follow(&link));
            let _ = fs::remove_file(&link);
        }
        Err(err) => {
            // Without SeCreateSymbolicLinkPrivilege (or Developer Mode) Windows
            // refuses file symlinks; the junction test covers reparse points.
            eprintln!("note: file symlink test skipped, privilege unavailable: {err}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Protected folders
// ---------------------------------------------------------------------------

#[test]
fn protected_roots_system_checks_are_case_and_separator_insensitive() {
    let roots = ProtectedRoots::system();
    assert_eq!(
        roots.check(Path::new("c:/windows/system32/cmd.exe")),
        Some(ProtectedKind::Windows)
    );
    assert_eq!(roots.check(Path::new("C:/")), Some(ProtectedKind::DriveRoot));
    assert_eq!(
        roots.check(Path::new(r"\\server\share")),
        Some(ProtectedKind::DriveRoot)
    );
    assert!(roots.check(Path::new(r"relative\file.pdf")).is_some());
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let profile = PathBuf::from(profile);
        let slashed = format!("{}/", profile.to_string_lossy().replace('\\', "/"));
        assert_eq!(
            roots.check(Path::new(&slashed)),
            Some(ProtectedKind::ProfileRoot)
        );
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let file = PathBuf::from(pf).join("SortaTest").join("app.exe");
        assert_eq!(roots.check(&file), Some(ProtectedKind::ProgramFiles));
    }
}

#[test]
fn custom_protected_roots_refuse_temps_mixed_case_and_children() -> TestResult {
    let dir = TempDir::new("protected")?;
    let protected_dir = dir.path().join("ProtectedTree");
    fs::create_dir(&protected_dir)?;
    let roots = ProtectedRoots::custom([protected_dir.clone()]);

    assert_eq!(roots.check(&protected_dir), Some(ProtectedKind::Other));
    assert_eq!(
        roots.check(&protected_dir.join("sub").join("a.pdf")),
        Some(ProtectedKind::Other)
    );
    let upper = PathBuf::from(protected_dir.to_string_lossy().to_uppercase());
    assert_eq!(roots.check(&upper), Some(ProtectedKind::Other));
    assert_eq!(roots.check(&dir.path().join("Allowed").join("a.pdf")), None);
    assert_eq!(roots.check(Path::new(r"C:\")), Some(ProtectedKind::DriveRoot));

    let none = ProtectedRoots::none();
    assert_eq!(none.check(&protected_dir), None);
    assert_eq!(none.check(Path::new(r"D:\")), Some(ProtectedKind::DriveRoot));
    Ok(())
}

// ---------------------------------------------------------------------------
// Rule validation, loops, imports
// ---------------------------------------------------------------------------

#[test]
fn validate_rule_reports_missing_relative_protected_and_nested_paths() -> TestResult {
    let dir = TempDir::new("validate")?;
    let src = dir.path().join("src");
    let dst = dir.path().join("dst");
    let protected_dir = dir.path().join("Protected");
    fs::create_dir(&src)?;
    fs::create_dir(&protected_dir)?;
    let not_a_dir = dir.path().join("file.txt");
    fs::write(&not_a_dir, b"x")?;
    let roots = ProtectedRoots::custom([protected_dir.clone()]);

    let good = Rule::new("good", &src, &dst);
    assert!(validate_rule(&good, &roots).is_empty(), "valid rule has no issues");

    let missing = Rule::new("missing", dir.path().join("nope"), &dst);
    assert_eq!(
        kinds(&validate_rule(&missing, &roots)),
        vec![RuleIssueKind::SourceMissing]
    );

    let relative = Rule::new("relative", "relative\\src", &dst);
    assert!(kinds(&validate_rule(&relative, &roots)).contains(&RuleIssueKind::NonAbsolutePath));

    let nested = Rule::new("nested", &src, src.join("out"));
    let nested_issues = validate_rule(&nested, &roots);
    assert_eq!(kinds(&nested_issues), vec![RuleIssueKind::DestinationInsideSource]);
    assert!(nested_issues[0].message.contains("loop") || nested_issues[0].message.contains("inside"));

    let same = Rule::new("same", &src, &src);
    assert_eq!(
        kinds(&validate_rule(&same, &roots)),
        vec![RuleIssueKind::SourceEqualsDestination]
    );

    let dest_file = Rule::new("dest_file", &src, &not_a_dir);
    assert_eq!(
        kinds(&validate_rule(&dest_file, &roots)),
        vec![RuleIssueKind::DestinationIsFile]
    );

    let source_protected = Rule::new("p1", &protected_dir, &dst);
    assert_eq!(
        kinds(&validate_rule(&source_protected, &roots)),
        vec![RuleIssueKind::ProtectedSource]
    );
    let dest_protected = Rule::new("p2", &src, protected_dir.join("sub"));
    assert_eq!(
        kinds(&validate_rule(&dest_protected, &roots)),
        vec![RuleIssueKind::ProtectedDestination]
    );
    Ok(())
}

#[test]
fn rule_cycles_detect_two_and_three_rule_loops_but_allow_chains() -> TestResult {
    let dir = TempDir::new("cycles")?;
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let c = dir.path().join("c");
    let d = dir.path().join("d");
    for path in [&a, &b, &c, &d] {
        fs::create_dir(path)?;
    }
    let roots = ProtectedRoots::none();

    let r1 = Rule::new("a to b", &a, &b);
    let r2 = Rule::new("b to a", &b, &a);
    let cycles = find_rule_cycles(&[r1.clone(), r2.clone()], &roots);
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].kind, RuleIssueKind::Cycle);
    let mut ids = vec![r1.id, r2.id];
    ids.sort_unstable();
    assert_eq!(cycles[0].rule_ids, ids);

    // A chain a -> b -> c is not a loop.
    let r3 = Rule::new("b to c", &b, &c);
    assert!(find_rule_cycles(&[r1.clone(), r3.clone()], &roots).is_empty());

    // Closing the chain with c -> a (destination inside the source of rule 1)
    // creates a three-rule loop.
    let r4 = Rule::new("c to a", &c, &a);
    let cycles = find_rule_cycles(&[r1.clone(), r3.clone(), r4.clone()], &roots);
    assert_eq!(cycles.len(), 1);
    let mut ids = vec![r1.id, r3.id, r4.id];
    ids.sort_unstable();
    assert_eq!(cycles[0].rule_ids, ids);

    // Destination inside another rule's source counts as an edge.
    let into_b_sub = Rule::new("a to b/sub", &a, b.join("sub"));
    let back = Rule::new("b to a", &b, &a);
    let cycles = find_rule_cycles(&[into_b_sub, back], &roots);
    assert_eq!(cycles.len(), 1);

    // A sibling with a shared prefix is not inside.
    let sibling = Rule::new("a to b2", &a, dir.path().join("b2"));
    assert!(find_rule_cycles(&[sibling, r3], &roots).is_empty());
    Ok(())
}

#[test]
fn sanitize_imported_rules_forces_disabled_and_rejects_invalid_and_loop_closers() -> TestResult {
    let dir = TempDir::new("import")?;
    let s1 = dir.path().join("s1");
    let s2 = dir.path().join("s2");
    let protected_dir = dir.path().join("Protected");
    for path in [&s1, &s2, &protected_dir] {
        fs::create_dir(path)?;
    }
    let roots = ProtectedRoots::custom([protected_dir.clone()]);

    let mut valid = Rule::new("Docs", &s1, &s2);
    let original_id = valid.id;
    valid.enabled = true;
    valid.previewed = true;
    valid.extensions = vec![" .PDF ".to_string(), "Docx".to_string(), ".".to_string()];

    let missing_source = Rule::new("Missing", dir.path().join("nope"), &s2);
    let protected_source = Rule::new("Protected", &protected_dir, &s2);
    let closes_loop = Rule::new("Back", &s2, &s1);

    let imported = sanitize_imported_rules(
        vec![
            valid,
            missing_source,
            protected_source,
            closes_loop.clone(),
        ],
        &roots,
    );

    assert_eq!(imported.accepted.len(), 1, "only the valid rule is accepted");
    let accepted = &imported.accepted[0];
    assert_eq!(accepted.name, "Docs");
    assert!(!accepted.enabled, "imported rules are always disabled");
    assert!(!accepted.previewed, "imported rules must be previewed again");
    assert_ne!(accepted.id, original_id, "fresh id assigned");
    assert_eq!(accepted.extensions, vec!["pdf", "docx"]);

    let rejected_names: Vec<&str> = imported
        .rejected
        .iter()
        .map(|rule| rule.name.as_str())
        .collect();
    assert_eq!(rejected_names, vec!["Missing", "Protected", "Back"]);
    assert!(imported
        .rejected
        .iter()
        .all(|rule| !rule.reasons.is_empty()));
    let loop_reason = &imported
        .rejected
        .iter()
        .find(|rule| rule.name == "Back")
        .ok_or("loop-closing rule should be rejected")?
        .reasons;
    assert!(loop_reason.iter().any(|reason| reason.contains("loop")));
    Ok(())
}

#[test]
fn loop_guard_matches_only_paths_inside_destinations() -> TestResult {
    let dir = TempDir::new("guard")?;
    let src = dir.path().join("src");
    let done = dir.path().join("Done");
    let done2 = dir.path().join("Done2");
    fs::create_dir(&src)?;
    fs::create_dir(&done)?;
    fs::create_dir(&done2)?;
    let rule = Rule::new("r", &src, &done);
    let rules = std::slice::from_ref(&rule);

    assert!(is_inside_any_destination(&done.join("a.pdf"), rules));
    assert!(is_inside_any_destination(&done, rules));
    assert!(is_inside_any_destination(&done.join("sub").join("deep").join("a.pdf"), rules));
    // Folder-boundary safety: Done2 is not Done.
    assert!(!is_inside_any_destination(&done2.join("a.pdf"), rules));
    assert!(!is_inside_any_destination(&src.join("a.pdf"), rules));
    // Relative paths are never processed.
    assert!(is_inside_any_destination(Path::new(r"relative\a.pdf"), rules));
    // No rules: nothing is a destination.
    assert!(!is_inside_any_destination(&done.join("a.pdf"), &[]));
    Ok(())
}

#[test]
fn resolve_path_handles_missing_tails_and_entry_resolution_requires_parent() -> TestResult {
    let dir = TempDir::new("resolve")?;
    let future = dir.path().join("a").join("b").join("c.txt");
    let resolved = resolve_path(&future)?;
    assert_eq!(norm_key(&resolved), norm_key(&future));
    assert!(resolve_path(Path::new("relative\\x.txt")).is_err());

    // The final component is kept unresolved, so a missing leaf is okay...
    let entry = resolve_entry_path(&dir.path().join("not-there.txt"))?;
    assert_eq!(norm_key(&entry), norm_key(&dir.path().join("not-there.txt")));
    // ...but a missing parent is a NotFound error.
    let err = match resolve_entry_path(&dir.path().join("missing_dir").join("x.txt")) {
        Ok(_) => return Err("missing parent must fail".into()),
        Err(err) => err,
    };
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    Ok(())
}
