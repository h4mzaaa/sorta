# Sorta

**Sorta** is a lightweight, reliable desktop and folder auto-organizer for Windows 10 and 11 (x64), written in stable Rust. It is free and open source under the GNU GPL v3.0 or later, with every feature unlocked and optional donations.

[English](#english) · [العربية](#العربية)

---

<a id="english"></a>

## English

### What Sorta is

Sorta watches the folders you choose and files things where you want them, using rules you create. It lives in the system tray, speaks English and Arabic (with full right-to-left layout), and ships two free themes: **Amber** (default) and **Teal**.

- **Free, no paid tier.** Every feature and both themes are free. Safety features (preview, undo, logs, exclusions) are never paid.
- **Private by design.** No telemetry, analytics, or file uploads. The only network use is the optional update check, which is off by default.
- **Careful with your files.** Sorta only works inside folders you add, never overwrites an existing file, and never permanently deletes anything — removed items go to the Recycle Bin.
- Author: **h4mza** · Repository: <https://github.com/h4mzaaa/sorta> · License: GPL-3.0-or-later (`LICENSE.txt`).

### Download and install (official builds only)

1. Download Sorta **only from the official release page**: <https://github.com/h4mzaaa/sorta/releases>. Do not use mirrors, repacks or third-party download sites.
2. On the release page, open the published **SHA-256** checksum for the file you downloaded. On Windows you can compare it in PowerShell:

   ```powershell
   Get-FileHash .\Sorta-1.0.0-x64-setup.exe -Algorithm SHA256
   ```

   The printed hash must match the published SHA-256 exactly. If it does not, delete the file and download again from the official release page.
3. Run the installer (`Sorta-1.0.0-x64-setup.exe`). It installs for your user account only, under `%LOCALAPPDATA%\Programs\Sorta`, and does not ask for administrator rights. It shows `EULA.txt` (the same terms as the welcome screen, version 2.0); you must accept them to continue.

#### SmartScreen guidance for unsigned builds

Sorta releases are currently **not code signed**. Because Windows SmartScreen trusts code-signed apps more, an unsigned installer or executable may show a blue "Windows protected your PC" box even when the file is genuine.

Only after you have downloaded from the official release page **and verified the published SHA-256** as shown above:

1. Click **More info** in the SmartScreen box.
2. Check that the app name and publisher shown match the file you verified.
3. Choose **Run anyway** (the button reads "More info → Run anyway").

If the hash does not match, do not run the file. Sorta will never ask you to weaken or switch off Microsoft Defender, antivirus protection or SmartScreen. **Code signing is the proper fix** for these warnings; once releases are signed by the author, SmartScreen will stop warning about verified downloads.

### Building from source

Requirements:

- Windows 10 or 11 (x64).
- A stable Rust toolchain (developed with Rust 1.101). Dependency versions are pinned in `Cargo.lock`; keep it and build with `--locked`.
- The WebView2 Evergreen Runtime, which is preinstalled on Windows 11 and most Windows 10 PCs. The installer for it is available from Microsoft if needed.

From the repository root:

```powershell
cargo build --release --locked      # builds target\release\sorta.exe (agent + Tauri UI)
cargo test --locked                 # unit and integration tests
cargo clippy --all-targets --locked -- -D warnings
cargo build --locked                # debug build, target\debug\sorta.exe
```

- One executable, two modes: `sorta.exe` with no arguments runs the **agent** (tray icon, folder watcher, cleanup, all file operations). `sorta.exe --ui` runs the separate UI window, which reaches the agent only through a per-user local named pipe. Launching `sorta.exe` starts both as needed.
- The `ui/` folder is embedded into the executable at compile time, so run `cargo build` again after editing anything in `ui/`.
- The Recycle Bin tests marked `#[ignore]` use the real Recycle Bin of a temporary folder; run them only when you are ready (`cargo test -- --ignored`). The regular `cargo test` run does not touch the Recycle Bin or your real folders.

#### Building the installer

1. Install [Inno Setup](https://jrsoftware.org/isinfo.php) 6.3 or later (it provides `ISCC.exe`).
2. Run `cargo build --release --locked` first.
3. Run `ISCC installer\setup.iss` from the repository root. The installer is written to `dist\Sorta-1.0.0-x64-setup.exe`.

`installer/setup.iss` installs per user without administrator rights (`PrivilegesRequired=lowest`, `DefaultDirName={localappdata}\Programs\Sorta`), shows `EULA.txt`, registers Sorta in Installed Apps, sets the AppUserModelID `com.h4mzaaa.sorta` on the Start menu shortcut so toasts appear as Sorta, closes a running Sorta before an upgrade (`CloseApplications=yes`), removes the HKCU `Run` value on uninstall, and asks before deleting your settings. It never turns on Start with Windows by itself. Publish the SHA-256 of the installer next to each release.

### Required assets

| Path | Purpose |
| --- | --- |
| `ui/index.html`, `ui/app.js`, `ui/styles.css` | The plain HTML/CSS/JS interface, embedded into `sorta.exe` at build time (no CDN, no framework, strict CSP). |
| `ui/icons/*.svg`, `ui/icons/LICENSE` | Lucide static SVG icons (ISC License) and their license text. |
| `ui/assets/fonts/Cairo-Regular.ttf`, `ui/assets/fonts/OFL-Cairo.txt` | Embedded Cairo font for Arabic and its SIL OFL 1.1 license text. A copy also lives in `assets/fonts/`. |
| `assets/icons/sorta_active.ico`, `assets/icons/sorta_paused.ico` | Optional design icons (active amber, paused grey). If they are missing, `build.rs` generates valid fallback icons so the project always builds. |
| `SUPPORTERS.txt` | UTF-8 Supporters list, bundled at build time (comments only by default, which hides the section). |
| `THIRD_PARTY_NOTICES.txt` | Third-party license notices, bundled at build time and shown in About. |
| `ui/assets/fonts/OFL-Cairo.txt` | Cairo font license, bundled at build time and shown in About. |
| `LICENSE.txt` | Full, unmodified GNU GPL v3.0 text. |
| `EULA.txt`, `PRIVACY.md` | Terms of Use and safety notice (version 2.0) and the privacy notice. |
| `about.toml`, `about.hbs`, `scripts/generate-notices.mjs` | License notice generation (see below). |
| `installer/setup.iss`, `deny.toml` | Installer script and cargo-deny policy. |
| `ui/logo.svg`, `tauri.conf.json`, `capabilities/default.json` | Favicon, Tauri configuration and the single minimal capability (`core:event:default`). |

### Using Sorta

1. **Welcome screen.** On first run Sorta shows a single welcome card: an optional name and profile photo, the line "Sorta moves files only in folders you choose.", a collapsed **Terms and Privacy** panel (version 2.0) you can expand in English or Arabic, and an unticked "I agree to the Terms and Privacy notice" checkbox. **Continue** stays disabled until you tick it; **Exit** closes the window and leaves Sorta waiting in the tray with file operations off. The accepted terms version and date are stored locally, and Sorta asks again when the terms change.
2. **Onboarding.** Pick from three starter templates (created **disabled**); nothing moves until you review, preview and enable a rule.
3. **Rules.** Create a rule with a source folder, a destination, match filters and duplicate handling. A new or edited rule needs a dry-run **Preview** before it can be enabled. When two rules match the same files, Sorta shows a quiet conflict badge instead of a popup. `Ctrl+T` runs a dry run of the selected rule while the window is focused.
4. **Dashboard.** See what Sorta is watching, what moved today, recycled space, and recent activity with one-click **Undo** on the top pill. Pause/Resume from the dashboard, tray menu, or `Ctrl+P`/the Pause button; Pause stops all file operations.
5. **Weekly cleanup** (off by default). Runs only in folders you pick for cleanup. Files older than 30 days (minimum 7, configurable) are sent to the Recycle Bin after a preview and a confirmation on the first run and after any settings change.
6. **Logs and Undo.** The last 50 actions are kept so you can undo them. Undo never overwrites anything and tells you clearly when a file has changed or is gone. For recycled items, use **Open Recycle Bin**.
7. **Tray menu.** Open, Pause/Resume, Quiet Mode (no toasts while organizing continues), Run Cleanup Now, Open Recycle Bin, Exit. The File menu has Import/Export rules, Open `%APPDATA%\Sorta`, and Factory Reset (with confirmation; never touches your files).
8. **Settings.** Language (English/العربية), theme (Amber/Teal), Start with Windows (off by default), update checks (off by default), dry-run mode, exclusions, and Factory Reset.
9. **Local profile.** Add an optional name and picture (PNG/JPG up to 5 MB). They stay only on this PC: there is no account, password, server or upload. Click the profile at the bottom of the sidebar to edit or remove it; initials are shown when there is no photo. Factory reset deletes the local profile.
10. **Updates** (opt-in, off by default). When enabled, Sorta asks the GitHub Releases API for the latest version, shows a notice if a newer release exists, and lets you skip a version. It never downloads or installs anything by itself; it only opens the release page.
11. **About.** Shows the license and a link to the source code, the full `THIRD_PARTY_NOTICES.txt`, the Cairo font's SIL OFL 1.1 license, and — if present — a Supporters section and one small "Support the project" button.

### Safety limits

- **Only folders you choose.** A rule can read and act only inside its source folder and write inside its destination folder. Protected locations are refused as source or destination: drive roots, the user profile root, Windows, Program Files, ProgramData and AppData.
- **Never permanently deletes.** Duplicate handling and weekly cleanup use the Windows Recycle Bin only, after a fail-closed capability check. Your files can be restored from the Recycle Bin.
- **Never overwrites.** Moves use no-replace renames, so an existing destination file is never overwritten; a conflict is reported and the file is left where it is. Undo also never overwrites.
- **Nothing runs unseen.** New rules start disabled. A rule needs a successful dry-run preview before it can be enabled, and any edit requires a fresh preview. Conflicts between rules are shown as a quiet badge.
- **Skipped files and folders.** Hidden and system files, `.lnk`/`.url` shortcuts, `desktop.ini`/`thumbs.db`, symlinks and junctions, cloud-only placeholders (never forced to download), partially downloaded files (`.crdownload`, `.part`, `.tmp`), and `.git`, `node_modules` and `target` folders are not touched. Files locked by another program are skipped and reported.
- **Cleanup is opt-in.** Weekly cleanup is off by default, works only in folders you pick for cleanup, uses a minimum age of 7 days (default 30, measured from the latest of created, modified and first-seen time), and asks for confirmation after a preview.
- **Local data only.** Settings, activity history (last 50 actions), statistics, the undo journal, the crash log (rotated at 256 KiB) and the local profile stay in `%APPDATA%\Sorta`. Activity history is limited to 50 entries and is cleared by Factory reset, which deletes your local profile too; the uninstaller asks before deleting this folder.
- **One optional network call.** No network activity at all unless you enable update checks. See `PRIVACY.md` for the exact request.

### Privacy

Read **`PRIVACY.md`** for the full notice (version 2.0). In short: no telemetry, analytics, or file uploads; your name and optional profile photo are stored only on this PC and deleted by Factory reset; logs stay local, are size-limited, and can be cleared; the only network use is the optional update check, which shares your IP address and app version with GitHub.

### License, terms and third-party notices

- **Sorta is free software** under the GNU General Public License, version 3 or later (GPL-3.0-or-later). `LICENSE.txt` is the full, unmodified GPL v3.0 text. Every binary release has matching source available from <https://github.com/h4mzaaa/sorta>.
- **`EULA.txt`** (Terms of Use and safety notice, version 2.0) is the same notice you accept on the welcome screen. It is provided "as is", limits liability to the maximum extent permitted by applicable law (nothing excludes liability that cannot legally be excluded, such as gross negligence or wilful misconduct, or removes your mandatory consumer rights), gives explicit permission to read, move, rename and recycle files in the folders you choose, and does **not** add restrictions to, or take away, any rights granted by the GPL.
- **`THIRD_PARTY_NOTICES.txt`** lists every third-party crate in the locked dependency graph with its license text, plus the bundled UI assets: Lucide icons (ISC License) and the Cairo font (SIL Open Font License 1.1, also in `ui/assets/fonts/OFL-Cairo.txt`). The same notices and the Cairo OFL text are shown in **About**, offline.
- **Regenerating the notices.** The canonical tool is [`cargo-about`](https://github.com/EmbarkStudios/cargo-about):

  ```powershell
  cargo install cargo-about --locked
  cargo about generate --locked about.hbs -o THIRD_PARTY_NOTICES.txt
  ```

  `about.toml` lists the accepted licenses and the Windows x64 target; `about.hbs` is a plain-text template that also embeds the Lucide and Cairo license texts. If `cargo-about` is not installed, the dependency-free fallback script produces the same content from `cargo metadata` and the local cargo registry:

  ```powershell
  node scripts\generate-notices.mjs
  ```

  `THIRD_PARTY_NOTICES.txt` is bundled into the executable at build time, so rebuild after regenerating it.
- **License policy check.** [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) is configured in `deny.toml`: the allowed licenses are exactly the ones used by the locked graph (0BSD, Apache-2.0, Apache-2.0 WITH LLVM-exception, BSD-3-Clause, BSL-1.0, CC0-1.0, CDLA-Permissive-2.0, GPL-3.0-or-later, ISC, MIT, MIT-0, MPL-2.0, Unicode-3.0, Unlicense, Zlib — all GPL-3.0-or-later compatible), plus bans on OpenSSL/native-tls, wildcard requirements, unknown registries and unknown git sources, and advisory checks. Run `cargo deny check`.
- Third-party logos and icons are not used; the Lucide icons and the Cairo font are bundled under their compatible licenses with their license texts.

### Supporters list (`SUPPORTERS.txt`)

About can show a small **Supporters** section. The list is the UTF-8 file `SUPPORTERS.txt` in the repository root, read at build time and bundled into the executable, so it works offline and never needs a network connection.

- **Hidden when empty.** The shipped file contains only comments (`#` lines), so the section does not appear until a name is added.
- **Explicit consent only.** A name is added only after the person explicitly agrees to be listed. Pseudonyms are welcome; no real name or contact details are required.
- **Plain text only.** One name per line, up to 48 characters, at most 200 entries. Lines with `<`, `>`, `&`, links, or control and direction-override characters are dropped. Nothing is rendered as markup or a link.
- **Removed on request.** Ask in an issue at <https://github.com/h4mzaaa/sorta> and the name is removed in the next release, no reason needed. (The Supporters.txt entry is removed from the repository and the next build no longer contains it.)
- Because the list is compiled into every copy of Sorta from that build, listed names are public in every download of that release. This policy is also documented in `PRIVACY.md` and in the app's terms.

### Donations

Sorta has **no paid tier**. If the author configures a donation link, one small **"Support the project"** button appears in About and opens that link in your browser. The link is a `donation_url` setting; when it is empty (the default), the button is hidden. There are no popups, reminders or locked features, and donating never unlocks anything.

### Manual test checklist

`docs/manual-test-checklist.md` lists what to check by hand after a build: first run and terms, profile, onboarding, rules and preview, cleanup, undo/logs, tray, updates, About, installer install/upgrade/uninstall and SmartScreen guidance. It marks the checks that automated tests cannot cover, such as the native file pickers and the installer run.

---

<a id="العربية"></a>

<div lang="ar" dir="rtl">

## العربية

**سورتا (Sorta)** منظِّم تلقائي خفيف وموثوق لسطح المكتب والمجلدات على Windows 10 و11 (إصدار 64 بت)، مكتوب بلغة Rust المستقرة. البرنامج مجاني ومفتوح المصدر برخصة GNU GPL الإصدار 3.0 أو أي إصدار لاحق، وجميع الميزات متاحة دون أي مقابل، والتبرعات اختيارية.

### ما هو سورتا؟

يراقب سورتا المجلدات التي تختارها ويرتّب ملفاتها حسب القواعد التي تنشئها. يعمل من شريط النظام (System Tray)، ويدعم الإنجليزية والعربية مع تخطيط كامل من اليمين إلى اليسار، ويوفّر سمتين مجانيتين: **كهرماني** (الافتراضية) و**تركوازي**.

- **مجاني بلا طبقة مدفوعة.** كل الميزات والسمتان مجانيتان. ميزات السلامة (المعاينة، التراجع، السجلات، الاستثناءات) لا تصبح مدفوعة أبداً.
- **الخصوصية أولاً.** لا تتبّع، ولا تحليلات، ولا رفع للملفات. الاستخدام الوحيد للشبكة هو فحص التحديثات الاختياري، وهو متوقف افتراضياً.
- **حذر مع ملفاتك.** يعمل سورتا فقط داخل المجلدات التي تضيفها، ولا يستبدل ملفاً موجوداً أبداً، ولا يحذف شيئاً نهائياً — فالعناصر المُزالة تذهب إلى سلة المحذوفات.
- المؤلف: **h4mza** · المستودع: <https://github.com/h4mzaaa/sorta> · الرخصة: GPL-3.0-or-later (`LICENSE.txt`).

### التنزيل والتثبيت (الإصدارات الرسمية فقط)

1. نزّل سورتا **فقط من صفحة الإصدارات الرسمية**: <https://github.com/h4mzaaa/sorta/releases>. لا تستخدم مواقع أخرى أو نسخاً معاد تجميعها.
2. من صفحة الإصدار، افتح قيمة **SHA-256** المنشورة للملف الذي نزّلته. على Windows يمكنك حسابها في PowerShell:

   ```powershell
   Get-FileHash .\Sorta-1.0.0-x64-setup.exe -Algorithm SHA256
   ```

   يجب أن تطابق القيمة الناتجة قيمة SHA-256 المنشورة تماماً. إذا اختلفت، احذف الملف وأعد التنزيل من صفحة الإصدارات الرسمية.
3. شغّل المثبّت (`Sorta-1.0.0-x64-setup.exe`). يثبّت لحسابك فقط في `%LOCALAPPDATA%\Programs\Sorta` ولا يطلب صلاحيات المسؤول. يعرض `EULA.txt` (وهي الشروط نفسها المعروضة في شاشة الترحيب، الإصدار 2.0) ويجب الموافقة عليها للمتابعة.

#### إرشادات SmartScreen للنسخ غير الموقّعة

إصدارات سورتا **غير موقّعة رقمياً** حالياً. لأن Windows SmartScreen يثق بالتطبيقات الموقّعة أكثر، قد يُظهر مثبّت أو برنامج غير موقّع رسالة زرقاء "Windows protected your PC" حتى لو كان الملف أصلياً.

فقط بعد التنزيل من صفحة الإصدارات الرسمية **والتحقق من قيمة SHA-256 المنشورة** كما هو موضّح أعلاه:

1. اضغط **More info** في رسالة SmartScreen.
2. تأكد من أن اسم التطبيق والناشر المعروضين يطابقان الملف الذي تحققت منه.
3. اختر **Run anyway** (أي "More info → Run anyway").

إذا لم تطابق قيمة التجزئة، فلا تشغّل الملف. لن يطلب منك سورتا أبداً إضعاف حماية Microsoft Defender أو مكافحة الفيروسات أو SmartScreen أو إيقافها. **التوقيع الرقمي (code signing) هو الحل الصحيح** لهذه التحذيرات؛ وعندما يوقّع المؤلف الإصدارات مستقبلاً سيتوقف SmartScreen عن التحذير من التنزيلات الموثّقة.

### البناء من المصدر

المتطلبات:

- Windows 10 أو 11 (إصدار 64 بت).
- سلسلة أدوات Rust المستقرة (طُوّر المشروع بـ Rust 1.101). إصدارات الاعتماديات مثبّتة في `Cargo.lock`؛ احتفظ به وابنِ باستخدام `--locked`.
- WebView2 Evergreen Runtime، وهو مثبّت مسبقاً في Windows 11 وأغلب أجهزة Windows 10. يمكن تنزيله من Microsoft عند الحاجة.

من جذر المستودع:

```powershell
cargo build --release --locked      # ينشئ target\release\sorta.exe (الوكيل + واجهة Tauri)
cargo test --locked                 # اختبارات الوحدة والتكامل
cargo clippy --all-targets --locked -- -D warnings
cargo build --locked                # بناء تصحيحي: target\debug\sorta.exe
```

- ملف تنفيذي واحد بوضعين: `sorta.exe` بدون معاملات يشغّل **الوكيل** (أيقونة الشريط، مراقبة المجلدات، التنظيف، وكل عمليات الملفات). و`sorta.exe --ui` يشغّل نافذة الواجهة المنفصلة التي تتصل بالوكيل فقط عبر أنبوب محلي خاص بالمستخدم. تشغيل `sorta.exe` يبدأ الاثنين عند الحاجة.
- مجلد `ui/` يُدمج داخل الملف التنفيذي وقت الترجمة، لذا أعد تشغيل `cargo build` بعد أي تعديل في `ui/`.
- اختبارات سلة المحذوفات المعلّمة بـ `#[ignore]` تستخدم سلة المحذوفات الحقيقية لمجلد مؤقت؛ شغّلها فقط عندما تكون مستعداً (`cargo test -- --ignored`). التشغيل العادي لـ `cargo test` لا يمس سلة المحذوفات ولا مجلداتك الحقيقية.

#### بناء المثبّت

1. ثبّت [Inno Setup](https://jrsoftware.org/isinfo.php) الإصدار 6.3 أو أحدث (يوفّر `ISCC.exe`).
2. شغّل `cargo build --release --locked` أولاً.
3. شغّل `ISCC installer\setup.iss` من جذر المستودع. يُكتب المثبّت في `dist\Sorta-1.0.0-x64-setup.exe`.

يثبّت `installer/setup.iss` لكل مستخدم دون صلاحيات مسؤول (`PrivilegesRequired=lowest` و`DefaultDirName={localappdata}\Programs\Sorta`)، ويعرض `EULA.txt`، ويسجّل سورتا في التطبيقات المثبّتة (Installed Apps)، ويضبط AppUserModelID بالقيمة `com.h4mzaaa.sorta` على اختصار قائمة ابدأ لتظهر الإشعارات باسم سورتا، ويغلق نسخة سورتا قيد التشغيل قبل الترقية (`CloseApplications=yes`)، ويحذف قيمة `Run` في HKCU عند إلغاء التثبيت، ويسأل قبل حذف إعداداتك. ولا يفعّل التشغيل مع Windows تلقائياً أبداً. انشر قيمة SHA-256 للمثبّت مع كل إصدار.

### الملفات المطلوبة

| المسار | الغرض |
| --- | --- |
| `ui/index.html` و`ui/app.js` و`ui/styles.css` | الواجهة بلغة HTML/CSS/JS بسيطة، تُدمج في `sorta.exe` وقت البناء (بدون CDN أو أطر عمل، مع سياسة CSP صارمة). |
| `ui/icons/*.svg` و`ui/icons/LICENSE` | أيقونات Lucide ثابتة (رخصة ISC) ونص رخصتها. |
| `ui/assets/fonts/Cairo-Regular.ttf` و`ui/assets/fonts/OFL-Cairo.txt` | خط Cairo المدمج للعربية ونص رخصته SIL OFL 1.1. توجد نسخة أيضاً في `assets/fonts/`. |
| `assets/icons/sorta_active.ico` و`assets/icons/sorta_paused.ico` | أيقونات التصميم (اختيارية): النشطة بالكهرماني والمتوقفة بالرمادي. إذا غابت، يولّد `build.rs` أيقونات بديلة صالحة ليبقى المشروع قابلاً للبناء دائماً. |
| `SUPPORTERS.txt` | قائمة الداعمين بترميز UTF-8، تُدمج وقت البناء (تعليقات فقط افتراضياً، وعندها يُخفى القسم). |
| `THIRD_PARTY_NOTICES.txt` | إشعارات تراخيص الأطراف الثالثة، تُدمج وقت البناء وتُعرض في "حول". |
| `ui/assets/fonts/OFL-Cairo.txt` | رخصة خط Cairo، تُدمج وقت البناء وتُعرض في "حول". |
| `LICENSE.txt` | نص GNU GPL الإصدار 3.0 الكامل وغير المعدّل. |
| `EULA.txt` و`PRIVACY.md` | شروط الاستخدام وإشعار السلامة (الإصدار 2.0) وإشعار الخصوصية. |
| `about.toml` و`about.hbs` و`scripts/generate-notices.mjs` | توليد إشعارات التراخيص (انظر أدناه). |
| `installer/setup.iss` و`deny.toml` | نص المثبّت وسياسة cargo-deny. |
| `ui/logo.svg` و`tauri.conf.json` و`capabilities/default.json` | الأيقونة المفضلة وإعدادات Tauri والصلاحية الوحيدة (`core:event:default`). |

### استخدام سورتا

1. **شاشة الترحيب.** عند أول تشغيل يعرض سورتا بطاقة ترحيب واحدة: اسم (اختياري) وصورة شخصية (اختيارية)، وعبارة "Sorta moves files only in folders you choose."، ولوحة **Terms and Privacy** مطوية (الإصدار 2.0) يمكن فتحها بالإنجليزية أو العربية، ومربع اختيار غير محدّد "I agree to the Terms and Privacy notice". يبقى زر **Continue** معطّلاً حتى تحدّده؛ وزر **Exit** يغلق النافذة ويترك سورتا في شريط النظام وعمليات الملفات متوقفة. يُحفظ إصدار الشروط المقبول وتاريخه محلياً، ويسألك سورتا مجدداً عند تغيّر الشروط.
2. **البداية السريعة.** اختر من ثلاثة قوالب جاهزة (تُنشأ **معطّلة**)؛ لا ينتقل أي ملف قبل أن تراجع القاعدة وتعاينها وتفعّلها.
3. **القواعد.** أنشئ قاعدة بمجلد المصدر والوجهة وعوامل المطابقة ومعالجة التكرارات. القاعدة الجديدة أو المعدّلة تحتاج **معاينة** تجريبية قبل تفعيلها. وعندما تطابق قاعدتان الملفات نفسها يعرض سورتا شارة تعارض هادئة بدل النوافذ المنبثقة. `Ctrl+T` يشغّل معاينة تجريبية للقاعدة المحددة عندما تكون النافذة نشطة.
4. **لوحة المعلومات.** تعرض ما يراقبه سورتا، وما نُقل اليوم، والمساحة المعاد تدويرها، وآخر النشاطات مع **تراجع** بضغطة واحدة. الإيقاف المؤقت والتشغيل متاحان من اللوحة أو قائمة الشريط؛ والإيقاف المؤقت يوقف كل عمليات الملفات.
5. **التنظيف الأسبوعي** (متوقف افتراضياً). يعمل فقط في المجلدات التي تختارها للتنظيف. الملفات الأقدم من 30 يوماً (الحد الأدنى 7 أيام، قابل للتعديل) تُرسل إلى سلة المحذوفات بعد معاينة وتأكيد في أول تشغيل وبعد أي تغيير في الإعدادات.
6. **السجلات والتراجع.** يُحتفظ بآخر 50 إجراءً لتتمكن من التراجع عنها. التراجع لا يستبدل أي ملف أبداً ويخبرك بوضوح إذا تغيّر الملف أو اختفى. للعناصر المحذوفة استخدم **Open Recycle Bin**.
7. **قائمة الشريط.** فتح، إيقاف مؤقت/متابعة، الوضع الهادئ (بلا إشعارات مع استمرار الترتيب)، تشغيل التنظيف الآن، فتح سلة المحذوفات، خروج. وتضم قائمة الملف: استيراد/تصدير القواعد، فتح `%APPDATA%\Sorta`، وإعادة ضبط المصنع (مع تأكيد، ولا تمس ملفاتك أبداً).
8. **الإعدادات.** اللغة (English/العربية)، السمة (كهرماني/تركوازي)، التشغيل مع Windows (متوقف افتراضياً)، فحص التحديثات (متوقف افتراضياً)، الوضع التجريبي، الاستثناءات، وإعادة ضبط المصنع.
9. **الملف الشخصي المحلي.** أضف اسماً وصورة اختياريين (PNG/JPG حتى 5 ميغابايت). يبقيان على هذا الجهاز فقط: لا حساب ولا كلمة مرور ولا خادم ولا رفع. اضغط الملف الشخصي أسفل الشريط الجانبي لتعديله أو إزالته؛ وتظهر الأحرف الأولى عند غياب الصورة. إعادة ضبط المصنع تحذف الملف الشخصي المحلي.
10. **التحديثات** (اختيارية، متوقفة افتراضياً). عند تفعيلها يسأل سورتا واجهة GitHub Releases عن أحدث إصدار، ويعرض إشعاراً عند توفر إصدار أحدث، ويتيح تخطّي إصدار معيّن. لا ينزّل أو يثبّت شيئاً بنفسه أبداً، بل يفتح صفحة الإصدار فقط.
11. **حول.** يعرض الرخصة ورابط الكود المصدري، و`THIRD_PARTY_NOTICES.txt` كاملاً، ورخصة خط Cairo من نوع SIL OFL 1.1، وعند وجودها قسم الداعمين وزراً صغيراً واحداً "Support the project".

### حدود السلامة

- **المجلدات التي تختارها فقط.** لا تستطيع القاعدة القراءة والعمل إلا داخل مجلد المصدر والكتابة داخل مجلد الوجهة. المواقع المحمية مرفوضة كمصدر أو وجهة: جذور الأقراص، وجذر ملف المستخدم، وWindows، وProgram Files، وProgramData، وAppData.
- **لا حذف نهائي أبداً.** معالجة التكرارات والتنظيف الأسبوعي يستخدمان سلة المحذوفات في Windows فقط، بعد فحص قدرة صارم. يمكنك استعادة ملفاتك من سلة المحذوفات.
- **لا استبدال أبداً.** تستخدم عمليات النقل إعادة تسمية بلا استبدال، فلا يُستبدل ملف موجود في الوجهة أبداً؛ يُبلَّغ عن التعارض ويبقى الملف في مكانه. والتراجع أيضاً لا يستبدل شيئاً.
- **لا شيء يعمل دون مراجعة.** القواعد الجديدة تبدأ معطّلة. تحتاج القاعدة إلى معاينة تجريبية ناجحة قبل تفعيلها، وأي تعديل يتطلب معاينة جديدة. التعارض بين القواعد يظهر كشارة هادئة.
- **ملفات ومجلدات يتم تخطّيها.** الملفات المخفية والنظامية، واختصارات `.lnk`/`.url`، و`desktop.ini`/`thumbs.db`، والروابط الرمزية والوصلات (junctions)، وعناصر السحابة غير المنزّلة (لا يُجبر سورتا على تنزيلها)، والملفات غير المكتملة (`.crdownload` و`.part` و`.tmp`)، ومجلدات `.git` و`node_modules` و`target` لا تُلمس. والملفات المقفلة ببرنامج آخر تُتخطّى ويُبلَّغ عنها.
- **التنظيف اختياري.** التنظيف الأسبوعي متوقف افتراضياً، ويعمل فقط في مجلدات التنظيف التي تختارها، بحد أدنى للعمر 7 أيام (الافتراضي 30، يُحسب من الأحدث بين وقت الإنشاء والتعديل وأول مشاهدة للملف)، ويطلب تأكيداً بعد المعاينة.
- **بيانات محلية فقط.** الإعدادات وسجل النشاط (آخر 50 إجراءً) والإحصاءات وسجل التراجع وسجل الأعطال (يُدار عند 256 كيلوبايت) والملف الشخصي تبقى في `%APPDATA%\Sorta`. سجل النشاط محدود بـ 50 مدخلاً وتحذفه إعادة ضبط المصنع، التي تحذف ملفك الشخصي أيضاً؛ ويسألك المثبّت قبل حذف هذا المجلد.
- **اتصال شبكي اختياري واحد.** لا يوجد أي نشاط شبكي ما لم تفعّل فحص التحديثات. التفاصيل الكاملة في `PRIVACY.md`.

### الخصوصية

اقرأ **`PRIVACY.md`** للإشعار الكامل (الإصدار 2.0). باختصار: لا تتبّع ولا تحليلات ولا رفع للملفات؛ اسمك وصورتك الاختيارية يُحفظان على هذا الجهاز فقط وتحذفهما إعادة ضبط المصنع؛ السجلات محلية ومحدودة الحجم ويمكن مسحها؛ والاستخدام الوحيد للشبكة هو فحص التحديثات الاختياري الذي يشارك عنوان IP وإصدار التطبيق مع GitHub.

### الرخصة والشروط وإشعارات الأطراف الثالثة

- **سورتا برنامج حر** بموجب رخصة GNU General Public License الإصدار 3 أو أي إصدار لاحق (GPL-3.0-or-later). و`LICENSE.txt` هو نص GPL الإصدار 3.0 الكامل وغير المعدّل. وكل إصدار ثنائي تتوفر شيفرته المصدرية المطابقة على <https://github.com/h4mzaaa/sorta>.
- **`EULA.txt`** (شروط الاستخدام وإشعار السلامة، الإصدار 2.0) هي الإشعار نفسه الذي تقبله في شاشة الترحيب. البرنامج مقدَّم "كما هو"، والمسؤولية محدودة إلى أقصى حد يسمح به القانون المعمول به (لا شيء يستبعد مسؤولية لا يمكن استبعادها قانوناً مثل الإهمال الجسيم أو سوء التصرف المتعمد، ولا يزيل حقوقك الإلزامية كمستهلك)، وتمنح إذناً صريحاً بقراءة ونقل وإعادة تسمية وتدوير الملفات في المجلدات التي تختارها، ولا **تضيف** قيوداً على الحقوق التي يمنحها GPL ولا تنتقص منها.
- **`THIRD_PARTY_NOTICES.txt`** يسرد كل حزمة طرف ثالث في الرسم المثبّت للاعتماديات مع نص رخصتها، إضافة إلى أصول الواجهة المدمجة: أيقونات Lucide (رخصة ISC) وخط Cairo (رخصة SIL Open Font License 1.1، الموجودة أيضاً في `ui/assets/fonts/OFL-Cairo.txt`). وتُعرض الإشعارات نفسها ونص رخصة OFL لخط Cairo في **حول** دون الحاجة إلى الإنترنت.
- **إعادة توليد الإشعارات.** الأداة الأساسية هي [`cargo-about`](https://github.com/EmbarkStudios/cargo-about):

  ```powershell
  cargo install cargo-about --locked
  cargo about generate --locked about.hbs -o THIRD_PARTY_NOTICES.txt
  ```

  يسرد `about.toml` الرخص المقبولة وهدف Windows x64، و`about.hbs` قالب نصي بسيط يتضمن أيضاً نصَّي رخصة Lucide وCairo. وإذا لم يكن `cargo-about` مثبتاً، فالنص البرمجي البديل (بلا اعتماديات) ينتج المحتوى نفسه من `cargo metadata` ومن سجل cargo المحلي:

  ```powershell
  node scripts\generate-notices.mjs
  ```

  يُدمج `THIRD_PARTY_NOTICES.txt` في الملف التنفيذي وقت البناء، لذا أعد البناء بعد إعادة توليده.
- **فحص سياسة الرخص.** تُضبط أداة [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) في `deny.toml`: الرخص المسموحة هي بالضبط الرخص المستخدمة في الرسم المثبّت (0BSD وApache-2.0 وApache-2.0 WITH LLVM-exception وBSD-3-Clause وBSL-1.0 وCC0-1.0 وCDLA-Permissive-2.0 وGPL-3.0-or-later وISC وMIT وMIT-0 وMPL-2.0 وUnicode-3.0 وUnlicense وZlib، وكلها متوافقة مع GPL-3.0-or-later)، مع حظر OpenSSL/native-tls، ومنع متطلبات الإصدارات wildcard، ومنع السجلات ومصادر git غير المعروفة، وفحص التنبيهات الأمنية. شغّل `cargo deny check`.
- لا تُستخدم شعارات أو أيقونات لأطراف ثالثة دون رخصة متوافقة؛ فأيقونات Lucide وخط Cairo مدمجان مع نصَّي رخصتيهما.

### قائمة الداعمين (`SUPPORTERS.txt`)

يمكن أن يعرض قسم "حول" قسماً صغيراً باسم **Supporters**. القائمة هي الملف النصي `SUPPORTERS.txt` بترميز UTF-8 في جذر المستودع، تُقرأ وقت البناء وتُدمج في الملف التنفيذي، لذا تعمل دون إنترنت ولا تحتاج أي اتصال شبكي.

- **تُخفى عندما تكون فارغة.** الملف المرفق يحتوي تعليقات فقط (أسطر تبدأ بـ `#`)، لذا لا يظهر القسم قبل إضافة اسم.
- **بموافقة صريحة فقط.** لا يُضاف اسم إلا بعد موافقة الشخص صراحةً على الظهور. الأسماء المستعارة مرحّب بها، ولا يُطلب اسم حقيقي أو بيانات تواصل.
- **نص عادي فقط.** اسم واحد في كل سطر، بحد أقصى 48 حرفاً و200 مدخل. تُستبعد الأسطر التي تحتوي `<` أو `>` أو `&` أو روابط أو محارف تحكّم أو محارف قلب الاتجاه. ولا يُعرض شيء كوسم أو رابط.
- **تُحذف عند الطلب.** اطلب ذلك في مشكلة (issue) على <https://github.com/h4mzaaa/sorta> وسيُحذف الاسم في الإصدار التالي دون الحاجة إلى سبب. (يُحذف الاسم من ملف Supporters.txt في المستودع ومن البناء التالي.)
- لأن القائمة تُدمج في كل نسخة من سورتا مبنية من ذلك الإصدار، فإن الأسماء المدرجة تكون علنية في كل تنزيل لذلك الإصدار. هذه السياسة موثّقة أيضاً في `PRIVACY.md` وفي شروط التطبيق.

### التبرعات

لا توجد في سورتا **أي طبقة مدفوعة**. إذا أعدّ المؤلف رابط تبرع، يظهر في "حول" زر صغير واحد **"Support the project"** يفتح الرابط في متصفحك. الرابط إعداد `donation_url`، وعندما يكون فارغاً (الافتراضي) يُخفى الزر. لا توجد نوافذ منبثقة ولا تذكيرات ولا ميزات مقفلة، والتبرع لا يفتح أي ميزة.

### قائمة الاختبار اليدوي

تسرد `docs/manual-test-checklist.md` ما يجب التحقق منه يدوياً بعد البناء: أول تشغيل والشروط، الملف الشخصي، البداية السريعة، القواعد والمعاينة، التنظيف، التراجع والسجلات، شريط النظام، التحديثات، "حول"، وتثبيت المثبّت وترقيته وإلغاء تثبيته وإرشادات SmartScreen. وتشير إلى ما لا تستطيع الاختبارات الآلية تغطيته، مثل منتقيات الملفات الأصلية في Windows وتشغيل المثبّت.

</div>
