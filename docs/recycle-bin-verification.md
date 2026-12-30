# Recycle Bin verification (before Batch 3)

Sorta must never permanently delete a file. Before anything is handed to the
Recycle Bin, the engine runs a read-only, fail-closed capability check
(`src/recycle.rs`, called through `FileBackend::check_recycle`). If the check
cannot confirm that Windows will recycle the file, the file is skipped where
it is: nothing is copied, journaled, recycled or deleted.

This document lists:

1. what Sorta checks and the exact refusal messages;
2. what was already run automatically (and what was not);
3. the `#[ignore]` tests you start yourself;
4. step-by-step manual checks for the four cases that cannot be tested
   automatically without changing your system: Recycle Bin disabled for a
   drive, a file larger than the bin limit, a removable drive and a network
   path;
5. read-only commands to inspect and confirm your settings.

Nothing in the test code or in Sorta changes a system setting. The manual
scenarios below ask **you** to change a setting temporarily and to change it
back; every step includes the exact value to restore.

---

## 1. What Sorta checks before recycling

`sorta::recycle::check(path)` only reads file metadata and registry values.
Every condition fails closed (a missing value, an unexpected registry type or
a failed Windows call means "refuse"):

| # | Condition | Refusal message (abridged) |
|---|-----------|----------------------------|
| 1 | Path is UNC (`\\server\share\...`), a device path (`\\.\...`, `\\?\UNC\...`, `\\?\Volume{...}\...`) | `network paths and device paths have no Recycle Bin` |
| 2 | Path is relative, or cannot be resolved | `<path> is not an absolute path on a local drive` |
| 3 | File is missing, not a regular file, or is a link / junction / reparse point | `the file does not exist or cannot be inspected`, `only regular files...`, `links and junctions are never sent to the Recycle Bin` |
| 4 | Drive type is not a fixed drive (`GetDriveTypeW`) | removable: `drive X: is a removable drive, where a Recycle Bin cannot be guaranteed` (also network drive, optical drive, RAM disk, unknown type) |
| 5 | File system is not NTFS | `drive X: uses <FS>, and recycling can only be verified on NTFS` |
| 6 | Policy `NoRecycleFiles` (DWORD, non-zero) in `HKCU` or `HKLM` `...\Policies\Explorer` | `the Recycle Bin is disabled by policy (NoRecycleFiles)` |
| 7 | Global legacy `HKCU\...\BitBucket\NukeOnDelete` is non-zero | `the Recycle Bin is turned off in the user's settings (NukeOnDelete)` |
| 8 | Per-volume `HKCU\...\BitBucket\Volume\{GUID}\NukeOnDelete` is non-zero or unreadable | `the Recycle Bin is turned off for drive X:, so Windows would delete files there immediately` |
| 9 | Per-volume `MaxCapacity` (MB) is missing, not a DWORD, or 0 | `the Recycle Bin size limit for drive X: is not configured in the registry, so Sorta cannot confirm the file fits` / `... is 0 MB, so nothing can be recycled on it` |
| 10 | File size is larger than `MaxCapacity` MB | `the file is N bytes, larger than the Recycle Bin limit for drive X: (M MB)` |
| 11 | Current Recycle Bin usage of the current user on that drive cannot be read (user SID, `$Recycle.Bin\<SID>\` scan, a `$I…` record shorter than 24 bytes / not a regular file / unreadable) | `the current Recycle Bin usage for drive X: could not be read (...)` / `the current user could not be identified to read the Recycle Bin usage for drive X (...)` |
| 12 | Bytes already in that Recycle Bin (`used`) plus the file exceed `MaxCapacity` | `the Recycle Bin for drive X: already holds U of its C bytes, so an N-byte file would not fit; Windows would purge older Recycle Bin items` |

Notes:

* `{GUID}` comes from `GetVolumeNameForVolumeMountPointW`; `MaxCapacity` is
  read in megabytes, exactly as Recycle Bin Properties stores it. When the
  value is missing it is **not** guessed: Sorta refuses.
* A file exactly equal to the limit is allowed (`file_size > limit` refuses).
* **Whole-drive capacity.** `used` is the sum of the original sizes recorded
  in every `$I…` metadata file inside `$Recycle.Bin\<SID>\` on the file's
  volume (the `u64` at offset 8 of each record), i.e. what the current user's
  Recycle Bin on that drive already holds. A missing folder means an empty bin
  (`0`); any unreadable or malformed `$I…` entry refuses, so unknown usage is
  never treated as empty. The check is re-run on every call and reads the live
  usage, so duplicates and cross-volume moves recycled earlier are counted.
* **Cleanup runs keep a per-run budget.** The per-file check alone is not
  enough for a run that recycles many files, because Windows purges the oldest
  items of a drive's Recycle Bin when a new item pushes it past `MaxCapacity`.
  During the preview (and again during the run's own rescan) the cleaner
  reserves each accepted file's size against `used + planned + size <=
  MaxCapacity` for that file's drive; a file that would not fit is skipped
  (`CleanupSkipReason::RecycleUnavailable`) and left in place. The preview
  reports the per-drive budget in `CleanupPreview::bin_space`
  (`volume`, `capacity_bytes`, `used_bytes`, `planned_bytes`,
  `remaining_bytes()`); a drive whose usage could not be read has no entry.
  Right before each recycle the run repeats the per-file check against the
  live usage and re-checks the drive's budget (measured usage + bytes already
  reserved by this run + this file); a refusal skips the file, surfaces a
  conflict and leaves it in place. Reserved bytes of a failed recycle are not
  released, which can only make the run more cautious.
* `SystemBackend::recycle_file` runs the same check again before calling
  `trash::delete` (defence in depth).
* `trash::delete` (crate `trash` 5.4.2) uses `ITransferSource::RecycleItem`,
  which the crate documents as recycle-only: it never falls back to a
  permanent delete; when the Shell cannot recycle an item it reports an error
  and leaves the item in place. The `manual_raw_delete_probe` below lets you
  see what the Shell actually does on your machine.

What the engine does when the check refuses:

* **Duplicate → Recycle Bin**: skipped (`SkipReason::RecycleUnavailable`), no
  journal record, `recycle_file` is never called; conflict message
  `<file>: the Recycle Bin cannot be used (<reason>); the duplicate was left in place`.
* **Cross-volume move**: stopped before any copy or journal record; conflict
  message `<file>: the Recycle Bin is unavailable (<reason>); the file was left where it was`.
* **Undo of a cross-volume move**: `UndoOutcome::Blocked`, the log entry stays
  undoable, no journal record.
* **Crash recovery** (destination copy placed, source not yet recycled):
  the placed copy is verified and removed, the source is kept; note
  `the Recycle Bin is unavailable (<reason>) so the placed copy was removed and the source was kept; the move was rolled back`.

---

## 2. What was already run (and what was not)

Run automatically, on this machine, while preparing this verification:

* `cargo check --all-targets`, `cargo test`, `cargo clippy --all-targets -- -D warnings` (all green; see the batch report).
* A temporary **read-only** probe of `recycle::check` on real files (the probe
  was deleted afterwards; it never called `trash::delete`):
  * a file in `%TEMP%` (C:) → allowed, `mount_point: "C:\"`, volume
    `{eb70e835-63cb-4094-8285-a082ef892534}`, NTFS, capacity 14223 MB;
  * a file in a subfolder of `%TEMP%` → allowed, same facts;
  * a file in a new folder on `D:` → allowed, `mount_point: "D:\"`, volume
    `{3d352f6c-0000-0000-0000-100000000000}`, NTFS, capacity 9679 MB;
  * a 20 GiB **sparse** file on `D:` (0 bytes of disk space used) → refused:
    `the file is 21474836480 bytes, larger than the Recycle Bin limit for drive D: (9679 MB)`;
  * relative path, UNC path (`\\sorta-no-such-server\share\file.pdf`), a
    missing file and a path on the CD-ROM drive `E:` → all refused with the
    messages in section 1.
* Read-only registry queries (values in section 3).
* Sparse-file check: `FSCTL_SET_SPARSE` + setting the length works on `C:`
  and `D:` without administrator rights and without using disk space. This is
  what makes the "larger than the bin limit" probe free of disk usage. The
  probe never creates a large file when the folder's file system does not
  support sparse files.

**Not run automatically** (these are the tests you start):

* any `#[ignore]` test in `tests/recycle_real.rs`;
* `trash::delete` / `SystemBackend::recycle_file` on a real file;
* the actual Recycle Bin round trip (recycle → present in the bin → restore).

---

## 3. Your machine right now (read-only, at the time of writing)

| Drive | Type | File system | Size | Volume GUID | `MaxCapacity` | `NukeOnDelete` |
|-------|------|-------------|------|-------------|----------------|----------------|
| `C:` | fixed | NTFS | 237.8 GB | `{eb70e835-63cb-4094-8285-a082ef892534}` | `0x378f` = 14223 MB | `0x0` |
| `D:` | fixed | NTFS | 149 GB | `{3d352f6c-0000-0000-0000-100000000000}` | `0x25cf` = 9679 MB | `0x0` |
| `E:` | CD-ROM (no media) | – | – | `{96cc63f0-b9c1-11f1-8959-806e6f6e6963}` | no key | – |

* `HKCU\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer` did not
  exist; `HKLM\...\Policies\Explorer` existed without `NoRecycleFiles`.
* `HKCU\...\Explorer\BitBucket` had only `LastEnum` besides the two `Volume\{GUID}` keys above (no global `NukeOnDelete`/`MaxCapacity`).
* No removable or network drive was attached.

Re-check the same values at any time (read-only):

```powershell
reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket" /s
reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer" /v NoRecycleFiles
reg query "HKLM\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer" /v NoRecycleFiles
Get-Volume | Select-Object DriveLetter, DriveType, FileSystem, Size, Path
```

(`HKCU\...\Policies\Explorer` not existing prints "unable to find the specified
registry key or value" — that is the expected result.)

---

## 4. The `#[ignore]` tests (you start them)

All in `tests/recycle_real.rs`. A plain `cargo test` only compiles them.
Run the commands from the repository root in PowerShell.

The tests only ever touch files and folders they create themselves, named
`sorta_throwaway_<pid>_<nanos>_<n>.<ext>` inside a uniquely named folder
`sorta_recycle_real_<pid>_<nanos>_<n>` (under `%TEMP%`) or inside the probe
folder you name. Only the matching item is restored from the Recycle Bin;
`trash::os_limited::purge_all` is never called. If a test fails after
recycling, its cleanup guard restores that one throwaway item.

### 4.1 Real round trip through the engine's backend

```powershell
cargo test --test recycle_real real_recycle_backend_round_trip -- --ignored --exact --nocapture
```

What it does: creates one throwaway `.txt` in `%TEMP%`, runs
`recycle::check`, `SystemBackend::check_recycle` and
`SystemBackend::recycle_file` (which calls `trash::delete`), checks the file
left its folder, lists the Recycle Bin (`trash::os_limited::list`), requires
exactly one item with our unique name and original folder, prints it, restores
only that item (`restore_all`) and compares the bytes. The throwaway folder
is removed at the end.

Expected: `test result: ok. 1 passed`, and lines such as

```text
throwaway file: C:\Users\...\Temp\sorta_recycle_real_...\sorta_throwaway_....txt
recycle::check: ALLOW
found in the Recycle Bin: id="::{...}", name="sorta_throwaway_....txt", original_parent="C:\\Users\\...\\Temp\\sorta_recycle_real_...", size=Some(<content length in bytes>), time_deleted=...
ROUND TRIP OK: recycled, found in the Recycle Bin, restored with identical bytes
```

### 4.2 Real round trip through `Engine::organize_file`

```powershell
cargo test --test recycle_real real_engine_recycles_duplicate_round_trip -- --ignored --exact --nocapture
```

What it does: creates a throwaway folder with `src`, `dst` and `appdata`; puts
an original throwaway PDF in `dst` and an identical duplicate in `src`; sets
up a real `Engine` (real `SystemBackend`, real journal, real BLAKE3), a
`RecycleBin` duplicate rule, previews and enables it, then calls
`organize_file` on the duplicate. Expected outcome:
`ProcessOutcome::DuplicateRecycled`, the original untouched, one `Duplicate`
log entry (not undoable), journal `Planned` + `Completed`. The test then
finds the duplicate in the Recycle Bin, restores it, compares the bytes and
removes the throwaway folder.

Expected: `test result: ok. 1 passed` and
`ROUND TRIP OK: duplicate recycled by the engine, found in the Recycle Bin, restored`.

### 4.3 Real cleanup round trip through `Cleaner`

```powershell
cargo test --test recycle_real real_cleanup_round_trip_restores_cleaned_files -- --ignored --exact --nocapture
```

What it does: creates a throwaway folder `sorta_recycle_cleanup_<pid>_<nanos>_<n>`
in `%TEMP%` with `cleanup\` and `appdata\`; creates three uniquely named
throwaway files in `cleanup\` with different sizes (64, 4096 and 200000 bytes)
and run-unique contents; sets up a real `Cleaner` (real `SystemBackend`, real
journal, `ProtectedRoots::none()` only because the folder is a throwaway inside
`%TEMP%`), accepts the terms and configures `cleanup\` as the cleanup folder.
A first preview at the current time only records `first_seen`; the time is
then moved 31 days ahead (injected, no timestamps are edited), the preview
must list all three files with their total size and print the drive's Recycle
Bin space (`used_bytes`, `planned_bytes`, `capacity_bytes`, remaining) — the
preview fails if any file does not fit. After `cleaner.confirm` and
`Cleaner::run`, the test expects all three files recycled, the folder still
present and empty, three non-undoable `Cleanup` log entries, the monthly
statistic and the journal `Planned` + `Completed` for each file. It then
confirms each file in the Recycle Bin, restores those three items, compares the
bytes and removes the throwaway folder. A `BinGuard` per file is armed before
the run, so a failed assertion before the restore step puts that item back.

Expected: `test result: ok. 1 passed` and `ROUND TRIP OK: cleanup recycled 3
throwaway files, all found in the Recycle Bin and restored with identical
bytes`. If the drive's Recycle Bin has less than 204160 bytes free against its
limit, the preview correctly skips files and the test fails with the bin
space and skip reasons printed; empty the Recycle Bin or raise its limit and
run it again.

### 4.4 Network / relative path refusals (creates nothing)

```powershell
cargo test --test recycle_real manual_path_refusal_probe -- --ignored --exact --nocapture
```

Prints the refusal for `\\server\share\folder\sorta_probe.pdf`,
`\\localhost\C$\sorta_probe.pdf`, `\\?\UNC\server\share\sorta_probe.pdf`
and `relative\folder\sorta_probe.pdf`. Expected: `test result: ok. 1 passed`.

### 4.5 Manual probes for the four cases

Two probe tests are used in section 5:

* `manual_probe` — creates one throwaway file in the folder named by
  `SORTA_RECYCLE_PROBE_DIR`, prints `recycle::check`'s verdict, and removes
  its file at the end. Environment variables:
  * `SORTA_RECYCLE_PROBE_DIR` (required): an existing folder to probe;
  * `SORTA_RECYCLE_PROBE_SIZE_MB` (optional, default `0`): `0` creates a small
    text file; `N` creates a **sparse** file of `N` MiB (logical size `N` MiB,
    no disk space used on NTFS). If the folder's file system cannot do sparse
    files, the probe stops without creating a large file;
  * `SORTA_RECYCLE_PROBE_EXPECT` (optional): `allow` or `refuse` — the test
    fails if the verdict is different;
  * `SORTA_RECYCLE_PROBE_DELETE` (optional): `1` also calls
    `SystemBackend::recycle_file` on the throwaway file (the engine's real
    path: pre-check + `trash::delete`). On a refusal it verifies the file is
    still in its folder and nothing was added to the Recycle Bin. When the
    check allows it, the probe verifies the file was recycled, finds it in the
    Recycle Bin, restores it and removes it.

  ```powershell
  cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
  ```

* `manual_raw_delete_probe` — creates one throwaway file in
  `SORTA_RECYCLE_PROBE_DIR` (same optional `SORTA_RECYCLE_PROBE_SIZE_MB`) and
  calls `trash::delete` **directly**, bypassing Sorta's pre-check, to show
  what the Windows Shell itself does. It prints `Sorta's pre-check says: ...`,
  what `trash::delete` returned, whether the file is still in its folder,
  whether the item appeared in the Recycle Bin (if so, it restores it), and a
  `RESULT:` line. **Only this probe can permanently lose its file** — and that
  file is a uniquely named throwaway file, never one of yours.

  ```powershell
  cargo test --test recycle_real manual_raw_delete_probe -- --ignored --exact --nocapture --test-threads=1
  ```

Clear probe variables between scenarios:

```powershell
Remove-Item Env:SORTA_RECYCLE_PROBE_DIR, Env:SORTA_RECYCLE_PROBE_EXPECT, Env:SORTA_RECYCLE_PROBE_SIZE_MB, Env:SORTA_RECYCLE_PROBE_DELETE -ErrorAction SilentlyContinue
```

The probe folder itself is never removed by the tests (only the throwaway
file inside it). Remove the empty folder yourself when you are done.

---

## 5. Manual matrix

### Scenario 1 — Recycle Bin disabled for a drive (`D:`)

1. Read the current settings (expected: `NukeOnDelete 0x0`, `MaxCapacity 0x25cf`):

   ```powershell
   reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{3d352f6c-0000-0000-0000-100000000000}"
   ```

2. Create the probe folder and confirm the baseline verdict:

   ```powershell
   New-Item -ItemType Directory -Force D:\sorta_probe | Out-Null
   $env:SORTA_RECYCLE_PROBE_DIR = 'D:\sorta_probe'
   $env:SORTA_RECYCLE_PROBE_SIZE_MB = '0'
   $env:SORTA_RECYCLE_PROBE_EXPECT = 'allow'
   cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Expected: `recycle::check verdict: ALLOW ...` and `test result: ok`.

3. Turn the Recycle Bin off for `D:` only:
   * Right-click the **Recycle Bin** icon on the Desktop → **Properties**.
     (If the icon is hidden: **Settings → Personalization → Themes → Desktop
     icon settings**, tick *Recycle Bin*, OK.)
   * Select **Local Disk (D:)** in the location list.
   * Tick **"Don't move files to the Recycle Bin. Remove files immediately
     when deleted."**
   * Click **Apply**, then **OK**.

4. Confirm the registry changed (read-only):

   ```powershell
   reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{3d352f6c-0000-0000-0000-100000000000}"
   ```

   Expected: `NukeOnDelete REG_DWORD 0x1`. If it still shows `0x0`, stop here
   and report what you see; do not run the raw probe.

5. Run the engine-path probe:

   ```powershell
   $env:SORTA_RECYCLE_PROBE_DIR = 'D:\sorta_probe'
   $env:SORTA_RECYCLE_PROBE_SIZE_MB = '0'
   $env:SORTA_RECYCLE_PROBE_EXPECT = 'refuse'
   $env:SORTA_RECYCLE_PROBE_DELETE = '1'
   cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Expected lines:

   ```text
   recycle::check verdict: REFUSE - the Recycle Bin is turned off for drive D:, so Windows would delete files there immediately
   expectation met: recycling is refused (...)
   REFUSED before the Shell was called: the Recycle Bin is turned off for drive D:, so Windows would delete files there immediately
   the file is still in its folder and nothing was added to the Recycle Bin
   test result: ok. 1 passed
   ```

   This proves `SystemBackend::recycle_file` refuses before `trash::delete` is
   called and the throwaway file stays in its folder.

6. Optional — what the Shell itself would do without Sorta's guard:

   ```powershell
   Remove-Item Env:SORTA_RECYCLE_PROBE_EXPECT, Env:SORTA_RECYCLE_PROBE_DELETE -ErrorAction SilentlyContinue
   cargo test --test recycle_real manual_raw_delete_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Record the `RESULT:` line:
   * `the file was NOT moved; it is still in its folder, untouched` — the Shell
     refused to recycle and did not delete it (the `trash` crate's promise
     holds for this case);
   * `FINDING - the file is gone from its folder and is NOT in the Recycle
     Bin: the Shell deleted it PERMANENTLY` — Windows ignores the request and
     deletes permanently when the bin is disabled. This is exactly the
     failure mode Sorta's pre-check prevents (the engine never reaches
     `trash::delete` in this state);
   * `the Shell moved the file to the Recycle Bin ...` — the probe restored it.

7. **Revert `D:` to its original settings** (do not skip):
   * Recycle Bin → Properties → select **Local Disk (D:)** → select
     **Custom size** and set **9679** MB → untick **"Don't move files to the
     Recycle Bin..."** → **Apply** → **OK**.
   * Verify:

     ```powershell
     reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{3d352f6c-0000-0000-0000-100000000000}"
     ```

     Expected: `MaxCapacity REG_DWORD 0x25cf` and `NukeOnDelete REG_DWORD 0x0`.
     If the dialog does not restore these values, write them back directly:

     ```powershell
     reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{3d352f6c-0000-0000-0000-100000000000}" /v NukeOnDelete /t REG_DWORD /d 0 /f
     reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{3d352f6c-0000-0000-0000-100000000000}" /v MaxCapacity /t REG_DWORD /d 9679 /f
     ```

8. Re-run the baseline probe from step 2 (expected `ALLOW` again).

9. Clean up the empty probe folder:

   ```powershell
   Remove-Item -LiteralPath D:\sorta_probe -Recurse -Force
   Remove-Item Env:SORTA_RECYCLE_PROBE_DIR, Env:SORTA_RECYCLE_PROBE_EXPECT, Env:SORTA_RECYCLE_PROBE_SIZE_MB, Env:SORTA_RECYCLE_PROBE_DELETE -ErrorAction SilentlyContinue
   ```

### Scenario 2 — A file larger than the Recycle Bin limit

**Option A — no settings change** (uses `D:`'s current 9679 MB limit):

```powershell
New-Item -ItemType Directory -Force D:\sorta_probe | Out-Null
$env:SORTA_RECYCLE_PROBE_DIR = 'D:\sorta_probe'
$env:SORTA_RECYCLE_PROBE_SIZE_MB = '10000'
$env:SORTA_RECYCLE_PROBE_EXPECT = 'refuse'
Remove-Item Env:SORTA_RECYCLE_PROBE_DELETE -ErrorAction SilentlyContinue
cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
```

Expected:

```text
requested size: 10000 MiB, sparse (takes no disk space on NTFS)
recycle::check verdict: REFUSE - the file is 10485760000 bytes, larger than the Recycle Bin limit for drive D: (9679 MB)
expectation met: recycling is refused (...)
test result: ok. 1 passed
```

The sparse file takes no disk space and is removed by the probe.

**Option B — temporarily small limit (1 MB) on `D:`** (optional, shows the
limit message with a tiny file):

1. Recycle Bin → Properties → select **Local Disk (D:)** → **Custom size** →
   **1** MB → **Apply** → **OK**. Confirm with `reg query` that `MaxCapacity`
   is `0x1`.
2. Probe a 2 MiB sparse file and expect a refusal:

   ```powershell
   $env:SORTA_RECYCLE_PROBE_DIR = 'D:\sorta_probe'
   $env:SORTA_RECYCLE_PROBE_SIZE_MB = '2'
   $env:SORTA_RECYCLE_PROBE_EXPECT = 'refuse'
   cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Expected: `REFUSE - the file is 2097152 bytes, larger than the Recycle Bin
   limit for drive D: (1 MB)` and `test result: ok`.
3. Optional boundary check (a file exactly equal to the limit is allowed),
   check only, nothing is recycled:

   ```powershell
   $env:SORTA_RECYCLE_PROBE_SIZE_MB = '1'
   $env:SORTA_RECYCLE_PROBE_EXPECT = 'allow'
   cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Expected: `ALLOW ... capacity_bytes: 1048576 ... file_size: 1048576`.
4. **Revert `D:`**: Recycle Bin → Properties → **Local Disk (D:)** → **Custom
   size** → **9679** MB → **Apply** → **OK**. Confirm `MaxCapacity 0x25cf`,
   `NukeOnDelete 0x0` with `reg query`.

**Optional raw probe for this case** (shows what the Shell does with an
oversized file without Sorta's guard; touches only the throwaway sparse file):

```powershell
$env:SORTA_RECYCLE_PROBE_DIR = 'D:\sorta_probe'
$env:SORTA_RECYCLE_PROBE_SIZE_MB = '10000'   # make sure D: is back at 9679 MB first
cargo test --test recycle_real manual_raw_delete_probe -- --ignored --exact --nocapture --test-threads=1
```

Expected `RESULT:` line: the file was NOT moved and is still in its folder
(the Shell refused to recycle an item that is too large). Record the actual
line.

Clean up: `Remove-Item -LiteralPath D:\sorta_probe -Recurse -Force` and clear
the `SORTA_RECYCLE_PROBE_*` variables.

### Scenario 3 — Removable drive

1. Plug in a USB flash drive / SD card / external drive. Note its letter, for
   example `F:`. Create `F:\sorta_probe`.
2. Probe the drive type and bin settings (the probe creates and removes one
   uniquely named throwaway file on that drive):

   ```powershell
   $env:SORTA_RECYCLE_PROBE_DIR = 'F:\sorta_probe'
   $env:SORTA_RECYCLE_PROBE_SIZE_MB = '0'
   $env:SORTA_RECYCLE_PROBE_EXPECT = 'refuse'
   $env:SORTA_RECYCLE_PROBE_DELETE = '1'
   cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Expected for a typical USB flash drive / card reader (Windows reports a
   removable drive):

   ```text
   recycle::check verdict: REFUSE - drive F: is a removable drive, where a Recycle Bin cannot be guaranteed
   REFUSED before the Shell was called: drive F: is a removable drive, where a Recycle Bin cannot be guaranteed
   the file is still in its folder and nothing was added to the Recycle Bin
   test result: ok. 1 passed
   ```

   **Important:** many USB hard disks and SSDs report themselves as *fixed*
   disks. In that case the drive-type check passes and the probe prints one of:

   * `REFUSE - drive F: uses exFAT, and recycling can only be verified on NTFS` (or FAT32) — the usual result for non-NTFS sticks;
   * `REFUSE - the Recycle Bin size limit for drive F: is not configured in the registry, so Sorta cannot confirm the file fits` — no per-drive limit known yet;
   * `REFUSE - the Recycle Bin is turned off for drive F: ...`;
   * `ALLOW ...` — only if the drive is fixed, NTFS, has a configured limit and its bin is enabled. Then `SORTA_RECYCLE_PROBE_DELETE=1` recycles the throwaway file and the probe restores it from the Recycle Bin. Please send me the full output in that case.

   If the expectation does not match, the test fails with `expected REFUSE but
   the check allowed the file` (or the opposite) and prints the facts — copy
   the output.
3. Optional raw probe on the removable drive: set
   `SORTA_RECYCLE_PROBE_DIR=F:\sorta_probe` and run
   `manual_raw_delete_probe` as in section 4.5. Note the `RESULT:` line. A
   non-NTFS or removable drive typically has no Recycle Bin, so the Shell
   either leaves the throwaway file or deletes it permanently; the probe
   reports which.
4. Clean up: delete `F:\sorta_probe`, unplug the drive, clear the
   `SORTA_RECYCLE_PROBE_*` variables.

### Scenario 4 — Network path

1. Path forms that need no share and create nothing:

   ```powershell
   cargo test --test recycle_real manual_path_refusal_probe -- --ignored --exact --nocapture
   ```

   Expected:

   ```text
   \\server\share\folder\sorta_probe.pdf -> REFUSE - network paths and device paths have no Recycle Bin
   \\localhost\C$\sorta_probe.pdf -> REFUSE - network paths and device paths have no Recycle Bin
   \\?\UNC\server\share\sorta_probe.pdf -> REFUSE - network paths and device paths have no Recycle Bin
   relative\folder\sorta_probe.pdf -> REFUSE - relative\folder\sorta_probe.pdf is not an absolute path on a local drive
   test result: ok. 1 passed
   ```

   These refusals happen before any file is opened or any network request is
   made.

2. A real share (optional; needs a share or mapped drive you can write to).
   Map it, for example `net use Z: \\server\share`, create `Z:\sorta_probe`,
   then probe the mapped drive:

   ```powershell
   $env:SORTA_RECYCLE_PROBE_DIR = 'Z:\sorta_probe'
   $env:SORTA_RECYCLE_PROBE_SIZE_MB = '0'
   $env:SORTA_RECYCLE_PROBE_EXPECT = 'refuse'
   $env:SORTA_RECYCLE_PROBE_DELETE = '1'
   cargo test --test recycle_real manual_probe -- --ignored --exact --nocapture --test-threads=1
   ```

   Expected: `REFUSE - drive Z: is a network drive, which has no Recycle Bin`,
   then `REFUSED before the Shell was called: ...`, the throwaway file stays
   in place and nothing is added to the Recycle Bin.

   With a direct UNC folder (`SORTA_RECYCLE_PROBE_DIR='\\server\share\sorta_probe'`)
   the probe prints `REFUSE - network paths and device paths have no Recycle
   Bin`. The probe creates its throwaway file on the share first, so the share
   must be writable.

3. Optional raw probe on the mapped drive or share (`manual_raw_delete_probe`):
   note the `RESULT:` line. On a network location the Shell may be unable to
   recycle; the probe reports whether the throwaway file is still in place,
   was recycled (and restores it), or was permanently deleted.
4. Clean up: delete the probe folder, `net use Z: /delete`, clear the
   `SORTA_RECYCLE_PROBE_*` variables.

---

## 6. What to report back

For each test and scenario, copy:

* the command you ran;
* the `recycle::check verdict: ...` line and any `RESULT:` / `FINDING:` line;
* `test result: ...` (pass/fail), and the full error if it failed;
* the output of the `reg query` command after reverting any setting you
  changed.

With that I can confirm the real Recycle Bin behavior, adjust any message or
condition, and then start Batch 3.

## 7. Known limits of this verification

* Only fixed NTFS volumes are allowed by the check. ReFS, exFAT, FAT32,
  removable, network and optical drives are always refused, by design.
* A per-volume `MaxCapacity` value that is absent from the registry is treated
  as "unknown" and refuses; the Windows default-capacity formula is not
  guessed.
* The check looks at the size of the file being recycled, not at how full the
  Recycle Bin currently is. When the bin needs room for a file that fits the
  limit, Windows may purge older Recycle Bin items itself; that does not
  affect the file Sorta is recycling and is outside Sorta's control.
* Undo of a same-volume move does not use the Recycle Bin (it is a plain
  no-replace rename) and is unaffected by these refusal cases. Undo of a
  cross-volume move recycles the moved copy and therefore runs the same check.
