# Sorta Privacy Notice

**Version 2.0** · Applies to Sorta 1.0.0 for Windows 10/11 (x64) · Author: h4mza · <https://github.com/h4mzaaa/sorta>

This notice is part of the Terms of Use (`EULA.txt`) you accept on Sorta's welcome screen. In short: **Sorta has no telemetry, analytics, or file uploads; your files stay on your PC.** The only network use is the optional update check, which shares your IP address and app version with GitHub.

## The short version

- **No telemetry, no analytics, no file uploads.** Sorta contains no tracking, crash reporting, usage statistics or advertising SDKs.
- **No account.** Sorta has no sign-up, password or server. You do not need to give us any personal information to use it.
- **Local by design.** Settings, activity history, the local profile (optional name and picture) and crash logs stay in `%APPDATA%\Sorta` on this PC.
- **One optional network request.** The update check is off by default. If you turn it on, Sorta asks GitHub for the latest release number. That request reveals your IP address and app version to GitHub.
- **Your files are yours.** Sorta reads, moves, renames and recycles files only in folders you add, and never permanently deletes them.

## What Sorta stores on this PC

Everything below lives in your user profile folder `%APPDATA%\Sorta` and is never sent anywhere.

| File | What it holds | Notes |
| --- | --- | --- |
| `config.toml` | Your settings: language, theme, rules, watched folders, cleanup settings, update-check choice, donation link (if set by you), accepted terms version and date, and your optional profile name. | A backup copy is kept as `config.toml.bak`. If the file is ever unreadable, Sorta keeps it as `config.toml.corrupt` (or `.corrupt-N`) instead of overwriting it and falls back to the backup. |
| `state.toml` | Activity history (the last 50 actions, so Undo works) and dashboard statistics such as files moved and space recycled. | A backup copy is kept as `state.toml.bak`. Activity history is limited to 50 entries, so it cannot grow without bound. |
| `journal.jsonl` | A short write-ahead record of file operations in progress, used to finish or recover safely after a crash or power loss. | Contains file paths inside the folders you chose. |
| `profile\avatar.png` | Your optional profile picture, cropped, resized to 160×160 and stored as PNG. | Created only if you pick a picture. Deleted when you remove the picture, remove your profile, or run Factory reset. |
| `panic.log` (and `panic.log.1`) | Local crash diagnostics: UTC time, thread name, source location and panic message. | Rotated at 256 KiB so it cannot grow without bound. |

You can clear this data at any time:

- **Activity history** is cleared by **Settings → Factory reset**, which resets settings and statistics, deletes your local profile and turns Start with Windows off. (You can also delete `state.toml` after exiting Sorta.)
- **The local profile** (name and picture) can be changed or removed from the profile button at the bottom of the sidebar. Factory reset deletes the whole `profile` folder.
- **Everything** is removed by uninstalling Sorta and answering **Yes** when the uninstaller asks whether to delete your settings, or by deleting `%APPDATA%\Sorta` yourself. The uninstaller asks first and never deletes your settings without your consent.

The `SUPPORTERS.txt` list described below is compiled into the executable at build time, so it is not stored in `%APPDATA%\Sorta`.

## Your files

Sorta reads, moves, renames and recycles files **only inside folders you choose**. It never uploads, copies or transmits file contents or file names anywhere. Protected locations (drive roots, the user profile root, Windows, Program Files, ProgramData and AppData) are refused as sources or destinations, and Sorta skips hidden, system, shortcut, cloud-placeholder and partially downloaded files.

Folder paths and file names that Sorta acts on can appear in your local history, undo record and journal so that Sorta can do its job and undo it. They never leave your PC.

## Network use: the update check (opt-in, off by default)

Sorta makes **one kind of network request**, and only after you turn on **Settings → Updates → Check for updates automatically** (or press the manual check button):

- **Where:** `https://api.github.com/repos/h4mzaaa/sorta/releases/latest` — the GitHub Releases API, operated by GitHub, Inc.
- **When:** when you turn the setting on, each time Sorta starts with the setting on, and whenever you ask it to check now.
- **What is sent:** a standard HTTPS request with the `User-Agent` header `Sorta/<version>` (for example `Sorta/1.0.0`). Like any internet request, it also reveals your **IP address** and the usual connection details (such as the time and TLS information) to GitHub. That is the app version and IP address described in the Terms of Use.
- **What is not sent:** no file names, paths, settings, profile name, profile picture, hardware ID, account or usage statistics.
- **What it does with the answer:** Sorta compares the latest version number with its own and, if a newer release exists, shows the release notes and offers to open the release page in your browser. Sorta never downloads or installs an update by itself. You can skip a version; the choice is stored locally.

GitHub processes the request under its own privacy statement: <https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement>. If you never turn the update check on, Sorta makes no network requests at all.

**Links you click.** About and the update notice contain buttons that open web pages in your default browser: the source code (`https://github.com/h4mzaaa/sorta`), the release page, the GPL license text, and — only if the author configured one and you click it — the donation page. Those pages are ordinary websites; they receive your IP address and normal browser information under their own privacy policies. Sorta itself sends nothing when it opens them.

**Donations.** Sorta has no paid tier and both themes are free. If a donation link is configured, one small "Support the project" button appears in About. It is hidden when no link is configured, and there are no popups, reminders or locked features.

## Local profile (optional name and picture)

Sorta lets you personalise the sidebar with a name and a profile picture. Both are optional and stored **only on this PC**:

- Your name (up to 40 characters) is saved in `config.toml` and shown in the app.
- When you pick a picture, the agent process copies it, checks that it is a PNG or JPG up to 5 MB and at most 4096×4096, crops it to a square, resizes it to 160×160 and stores it as `%APPDATA%\Sorta\profile\avatar.png`. The original file you picked is not modified, moved or uploaded. The UI never reads your files directly: it receives the stored picture from the local agent over the per-user named pipe, which never leaves this PC.
- There is no account, password, server or upload involved.
- **Factory reset** deletes the local profile folder along with your settings and rules. Removing the picture from the profile dialog deletes `avatar.png`; removing your profile resets the name and deletes the picture.

## Logs and diagnostics

- **Activity history** is the Logs page: it records what Sorta moved, renamed or recycled, with time, rule name and paths, so you can understand and undo actions. It is stored locally in `state.toml`, limited in size (50 entries), and cleared by Factory reset.
- **Crash log** `panic.log` records only technical panic details if Sorta ever crashes. It is stored locally, rotated at 256 KiB, and never sent anywhere. Deleting it, or running Factory reset / deleting `%APPDATA%\Sorta`, removes it.
- No log is uploaded, shared or included in any automatic report.

## Supporters list

About can show a **Supporters** section honouring people who chose to support the project.

- The list is read from a UTF-8 plain-text file, `SUPPORTERS.txt`, that is **bundled into the executable at build time**. It works completely offline and is hidden when the file contains no names (the default).
- A name is added **only with the person's explicit consent**. Pseudonyms or nicknames are welcome; no real name, e-mail address or other personal detail is required, and please do not send any.
- Names are displayed as **plain text** with no links and no markup. Lines containing `<`, `>`, `&`, links or control characters are dropped. Each entry is limited to 48 characters and at most 200 entries are shown, so the list cannot be used for advertising or long messages.
- Names are **removed on request in the next release**. To add, change or remove a name, open an issue or contact the author through <https://github.com/h4mzaaa/sorta>. You do not have to give a reason.
- The list ships with every copy of Sorta, so anything you add to it is public in every download of that release. The current list is the comments-only default in the repository.

## What Sorta never does

- No telemetry, analytics, crash reporting, advertising, fingerprinting or A/B experiments.
- No file or folder contents, names, paths or settings uploaded anywhere.
- No background connections when the update check is off.
- No reading of files outside the folders and picture you choose, and no permanent deletion of your files.
- No selling or sharing of personal data — we do not collect any.

## Your rights

Because Sorta does not collect personal data, there is nothing for the author to hand over, correct or delete on a server. You stay in control of everything stored on your PC: change or remove it in the app, run Factory reset, or delete `%APPDATA%\Sorta`. Mandatory consumer rights under your local law are not affected. Requests about the Supporters list are handled as described above.

## Changes to this notice

When this notice or the Terms of Use change, the version number (currently 2.0) changes with them. Sorta stores the version and date you accepted and **asks you to accept the new version before it will organize files again**. The current version of this notice ships with every release as `PRIVACY.md`; the text you accepted on the welcome screen is the same notice summarised in six short points.

## Contact

Questions or requests: open an issue at <https://github.com/h4mzaaa/sorta>.
