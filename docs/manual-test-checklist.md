# Sorta Manual Test Checklist

Use this list after building Sorta from source, and before publishing a release. Every check works on a throwaway Windows user profile or with a temporary `APPDATA` folder; never point a test at folders that hold real, irreplaceable files.

Legend:

- **Automated** — covered by `cargo test` and/or the live UI harness; listed so a release check can confirm it still passes.
- **Manual** — cannot be (or was not) exercised by the automated harness and must be checked by hand on a Windows 10/11 x64 PC.

Not exercised by the Batch 6 build harness (all **Manual** below): compiling and running `installer/setup.iss` with Inno Setup, running `cargo-about` and `cargo-deny` (not installed there), the native folder/rule/profile-picture pickers, and the real Recycle Bin tests marked `#[ignore]`.

## 0. Build and gates

- [ ] `node --check ui/app.js` passes.
- [ ] `cargo check --locked` passes.
- [ ] `cargo clippy --all-targets --locked -- -D warnings` passes.
- [ ] `cargo test --locked` passes (the `#[ignore]` Recycle Bin tests are not run by this command).
- [ ] `cargo build --release --locked` passes and produces `target\release\sorta.exe`.
- [ ] Only on a machine where touching the Recycle Bin is acceptable: `cargo test --locked -- --ignored` passes.

## 1. First run, welcome screen and terms (version 2.0)

Start with no `%APPDATA%\Sorta` folder (or use a temporary `APPDATA`).

- [ ] The window opens on a single welcome card titled "Welcome to Sorta", with the line "Sorta moves files only in folders you choose." visible without scrolling. **Manual / Automated**
- [ ] The English and Arabic toggle (EN / AR) is on the welcome screen and switches every string, layout direction and the default name (`Sorta` ↔ `سورتا`). **Automated**
- [ ] Only the current language's terms are shown when the panel is expanded; the card still fits the 860 px window and the terms panel scrolls inside itself. **Automated**
- [ ] **Terms and Privacy** is collapsed by default and expands in place to show six plain-language points (hello/GPL, permission, "as is", liability, privacy, local profile). **Automated**
- [ ] The "I agree to the Terms and Privacy notice" checkbox starts **unticked** and **Continue** is disabled until it is ticked. **Automated**
- [ ] **Exit** is a small quiet link/button, not a second primary button; it exits/closes without accepting anything. **Automated**
- [ ] Ticking the box and pressing **Continue** accepts terms version 2.0 and stores the accepted version and date in `%APPDATA%\Sorta\config.toml`. **Automated** (live harness with temporary `APPDATA`)
- [ ] After accepting, a one-step onboarding shows three starter templates, all created **disabled**. **Automated**
- [ ] Changing `TERMS_VERSION` in `src/config.rs` makes Sorta show the welcome/terms screen again on next launch (do this only in a scratch build). **Manual**
- [ ] Declining/exiting leaves file operations off. **Manual**
- [ ] The on-screen terms, `EULA.txt` and the terms section of `PRIVACY.md` say the same thing and all carry version 2.0. **Automated** (`tests/batch6_docs.rs`)

## 2. Local profile (name and picture)

- [ ] Typing a name on the welcome card shows live initials (no photo) and stores the name only after Continue. **Automated**
- [ ] The name is optional: leaving it empty keeps the localized default name (`Sorta` / `سورتا`). **Automated**
- [ ] Pick a profile picture with the native file picker (PNG and JPG, ≤ 5 MB): the card preview updates, and the stored file is `%APPDATA%\Sorta\profile\avatar.png` at 160×160 PNG. **Manual picker** (the agent's copy/validate/resize step and the canvas preview are **Automated** through the named pipe with a seeded image)
- [ ] A file that is not PNG/JPG, is larger than 5 MB, or is corrupt shows a clear error and stores nothing. **Automated** (agent)
- [ ] The sidebar footer shows the photo or initials, the name, and the "Local profile" caption. **Automated**
- [ ] Clicking the sidebar profile opens the profile dialog; changing the name or picture saves and updates the sidebar. **Automated** (photo add/replace through the pipe; picking a file is **Manual**)
- [ ] Removing the picture returns to initials, deletes `avatar.png` and leaves the name. **Automated**
- [ ] Removing the profile asks for confirmation, resets the name, deletes the picture and leaves rules and settings untouched. **Automated**
- [ ] Factory reset deletes the local profile folder along with settings, logs and rules, and returns to the welcome screen. **Automated**
- [ ] The welcome/profile screens never read user files directly: the UI only receives base64 image bytes from the agent over IPC, and the CSP has no `data:`/`blob:` image sources. **Automated** (static checks)

## 3. Rules, preview and dashboard

- [ ] Creating a rule starts it disabled; enabling requires a dry-run preview after any edit. **Manual**
- [ ] **Preview** lists the exact files that would move or rename, and nothing changes on disk. **Manual**
- [ ] Two rules matching the same files show the quiet conflict badge/banner, not a popup. **Manual**
- [ ] `Ctrl+T` runs a dry run while the window is focused; Pause/Resume (`Ctrl+P`) stops and resumes file operations. **Manual**
- [ ] A file locked by another program is skipped and reported; an existing destination file is never overwritten. **Automated** (engine tests) / **Manual** spot check
- [ ] Undo from the top pill or Logs restores the last move, never overwrites, and clearly reports "file changed" or "file gone". **Manual**
- [ ] Links, junctions, hidden/system files, `.lnk`/`.url`, cloud placeholders, partial downloads and `.git`/`node_modules`/`target` folders are skipped. **Automated** (engine/safety tests)

## 4. Weekly cleanup and logs

- [ ] Weekly cleanup is off by default; it can only target folders picked for cleanup. **Manual**
- [ ] The age threshold defaults to 30 days and refuses anything below 7. **Manual**
- [ ] The first run (and any run after a settings change) shows a preview and requires confirmation; items go to the Recycle Bin only. **Manual**
- [ ] Logs show moves, renames and cleanups newest first, capped at 50 entries. **Automated** (state model) / **Manual** view check
- [ ] `%APPDATA%\Sorta\panic.log` is local, rotated at 256 KiB and never uploaded. **Automated** (logging tests)

## 5. Tray, settings, themes, language

- [ ] The tray icon switches between the amber active icon and the grey paused icon, and its menu has Open, Pause/Resume, Quiet Mode, Run Cleanup Now, Open Recycle Bin and Exit. **Manual**
- [ ] Quiet Mode suppresses toasts while organizing continues. **Manual**
- [ ] Closing the window leaves the agent in the tray; launching `sorta.exe` again focuses the existing window. **Manual**
- [ ] Both themes (Amber and Teal) switch instantly from the sidebar and persist; both are free. **Manual**
- [ ] Language switches instantly between English and Arabic; Arabic sets `dir="rtl"`, moves the sidebar to the right and keeps paths/file names left-to-right inside bidi isolates. **Manual / Automated** (live Arabic run)
- [ ] Start with Windows is off by default and only changes when the user toggles it. **Manual** (do not enable it in automated tests)
- [ ] Import/Export rules works with `.toml` and `.json` from the File menu. **Manual** (native dialogs)
- [ ] Factory reset asks for confirmation, turns Start with Windows off, resets settings/rules/logs/profile and never touches user files. **Automated** (profile/logs/reset via pipe) / **Manual** spot check

## 6. Updates (opt-in)

- [ ] Update checks are off by default, and with them off Sorta makes no network request. **Manual** (verify with a network monitor)
- [ ] Turning checks on (or pressing Check now) contacts only `https://api.github.com/repos/h4mzaaa/sorta/releases/latest` over HTTPS and sends only the app version in the `User-Agent`. **Automated** (updater tests with a fake transport) / **Manual** (network monitor)
- [ ] A newer release shows release notes and a button that opens the release page in the default browser; nothing is downloaded or executed automatically. **Manual**
- [ ] "Skip this version" hides that version until a newer one appears. **Manual**

## 7. About, notices and supporters

- [ ] About shows the GPL-3.0-or-later license text, the source link (`https://github.com/h4mzaaa/sorta`) and the accepted terms version/date. **Automated / Manual** (do not click Open source in automated runs)
- [ ] "Support the project" appears only when `donation_url` is set; it is hidden when empty, and there is only one small button. **Automated** (static/UI)
- [ ] **Third-party notices** expands to the full `THIRD_PARTY_NOTICES.txt` (real license texts for the locked dependency graph, including Lucide ISC and Cairo OFL sections), rendered as plain text. **Automated**
- [ ] **Cairo font license** (SIL OFL 1.1) expands to the full `OFL-Cairo.txt` text. **Automated**
- [ ] The Supporters card is hidden with the comments-only default `SUPPORTERS.txt`. **Automated**
- [ ] Add a temporary name to `SUPPORTERS.txt`, rebuild, and the Supporters card appears offline; markup/link lines are dropped and long names are capped. Remove the name and rebuild afterwards. **Manual** (parser covered by unit tests)
- [ ] `SUPPORTERS.txt` policy (explicit consent, pseudonyms, plain text, removed on request) is documented in `PRIVACY.md`, `README.md` and `EULA.txt`. **Automated**

## 8. Installer (Inno Setup) — all Manual

Build the release executable first, then compile `installer\setup.iss` with Inno Setup 6.3+ (`ISCC installer\setup.iss`). Use a disposable Windows user account or a VM snapshot.

- [ ] `ISCC installer\setup.iss` compiles without errors and writes `dist\Sorta-1.0.0-x64-setup.exe`. **Manual** (not run in the Batch 6 harness: Inno Setup is not installed there)
- [ ] Running the installer shows no UAC prompt (`PrivilegesRequired=lowest`) and installs under `%LOCALAPPDATA%\Programs\Sorta` for the current user only. **Manual**
- [ ] The license page shows `EULA.txt` (version 2.0) and the installer refuses to continue until it is accepted. **Manual**
- [ ] Sorta appears in Windows Settings → Apps (Installed Apps) with the app icon, publisher h4mza and version 1.0.0; uninstalling from there works. **Manual**
- [ ] The Start menu shortcut has the AppUserModelID `com.h4mzaaa.sorta`; a Sorta notification appears with Sorta's name (check Settings → Notifications). **Manual**
- [ ] With Sorta already running (agent and UI), running the installer again closes it before replacing files and the upgrade completes without a "file in use" error. **Manual**
- [ ] Turn on "Start with Windows" inside Sorta (creating `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Sorta`), then uninstall: the Run value is gone. **Manual**
- [ ] Installing does **not** create the HKCU Run value by itself. **Manual**
- [ ] On uninstall with existing `%APPDATA%\Sorta` data, a Yes/No message box asks before deleting settings; **No** keeps the folder, **Yes** deletes it (and files in organized folders are untouched). **Manual**
- [ ] `docs\EULA.txt`, `LICENSE.txt`, `PRIVACY.md` and `THIRD_PARTY_NOTICES.txt` are installed under the app folder. **Manual**

## 9. Signing, SmartScreen and release publishing

- [ ] Only the official release page (`https://github.com/h4mzaaa/sorta/releases`) is advertised as a download source. **Automated** (README checks)
- [ ] Each release publishes a SHA-256 checksum for every file, and the README explains how to verify it before running an unsigned build. **Automated** (README checks)
- [ ] README explains SmartScreen's "More info → Run anyway" for unsigned builds, mentions code signing as the proper fix, and never tells users to disable Defender/antivirus. **Automated** (README checks)
- [ ] On a clean Windows machine, an unsigned installer triggers SmartScreen; after verifying the SHA-256, "More info" → "Run anyway" works. **Manual**
- [ ] Once a code-signing certificate is available: sign `sorta.exe` and the installer, timestamp the signatures, and repeat the install/upgrade/uninstall checks. **Manual**

## 10. Notices and policy tooling — all Manual

- [ ] `cargo install cargo-about --locked` then `cargo about generate --locked about.hbs -o THIRD_PARTY_NOTICES.txt` succeeds and the result lists the same licenses and crates (plus the bundled Lucide and Cairo texts). **Manual** (cargo-about is not installed in the Batch 6 harness; the shipped file was generated with `node scripts\generate-notices.mjs`)
- [ ] `cargo install cargo-deny --locked` then `cargo deny check` passes with `deny.toml` (advisories, bans, licenses and sources). **Manual** (cargo-deny is not installed in the Batch 6 harness)
- [ ] After regenerating `THIRD_PARTY_NOTICES.txt`, rebuild the executable and confirm About shows the new text. **Automated** / **Manual** spot check
