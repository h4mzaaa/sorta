//! Bilingual (English / Arabic) localization for Sorta.
//!
//! This module owns:
//!  * [`Language`] - the UI language enum (persisted in the config),
//!  * [`MsgKey`] - a compile-checked enum covering every user-facing string,
//!  * [`tr`] - the lookup returning a `&'static str` for the active language.
//!
//! The UI process is a Tauri 2 WebView (`ui/`), so Arabic shaping and bidi
//! layout happen in the browser engine; the Cairo font is embedded there and
//! the Rust side only owns language-neutral strings and formatting helpers.
//!
//! Parameterized messages (e.g. "Moved invoice.pdf -> Work") live in small
//! helper functions at the bottom of this file so the UI never hand-rolls
//! string formatting. Stored strings, file names and paths are never modified
//! here; RTL display ordering belongs to the UI layer.

use serde::{Deserialize, Serialize};

/// UI languages supported by Sorta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Language {
    /// English (default).
    #[default]
    English,
    /// Arabic - activates right-to-left layout.
    Arabic,
}

impl Language {
    /// Whether this language renders right-to-left.
    pub fn is_rtl(self) -> bool {
        matches!(self, Language::Arabic)
    }

    /// ISO 639-1 code ("en" / "ar").
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Arabic => "ar",
        }
    }

    /// Native display name (shown in the language picker).
    pub fn display_name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Arabic => "العربية",
        }
    }
}

/// Every user-facing string in Sorta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsgKey {
    // --- Brand / navigation ---
    AppName,
    TabDashboard,
    TabRules,
    TabCleanup,
    TabLogs,
    TabSettings,
    TabAbout,

    // --- Header / global actions ---
    BtnPause,
    BtnResume,
    BtnDryRun,
    BtnUndo,
    BtnOpenRecycleBin,
    BtnRunCleanupNow,
    BtnFactoryReset,
    BtnImportRules,
    BtnExportRules,
    BtnOpenAppFolder,
    QuietMode,
    ConflictBadge,
    StatusActive,
    StatusPaused,
    StatusDryRun,
    NothingYet,

    // --- Dashboard ---
    StatSavedSpace,
    StatCleanedMonth,
    StatFilesOrganized,
    StatLastCleanup,
    Never,
    DashboardTagline,

    // --- Rules ---
    RulesEmpty,
    RuleSource,
    RuleDestination,
    RuleExtensions,
    RulePatterns,
    RuleContains,
    RuleStartsWith,
    RuleEndsWith,
    RuleDuplicateMode,
    DuplicateSkip,
    DuplicateMove,
    DuplicateRecycle,
    RuleDateSubfolders,
    RuleDryRun,
    RuleEnabled,
    RuleNameLabel,
    PresetsTitle,
    PresetImages,
    PresetVideos,
    PresetDocuments,
    PresetApps,
    PresetArchives,
    BtnAddRule,
    BtnEdit,
    BtnDelete,
    BtnSave,
    BtnCancel,
    BtnClose,

    // --- Cleanup ---
    CleanupTitle,
    CleanupAgeDays,
    CleanupWeekly,
    CleanupPreview,
    CleanupConfirm,
    CleanupFoldersLabel,
    CleanupOff,
    /// Honest wording: recycled files live in the Recycle Bin, which Windows
    /// may purge when it is full. Never promise that they are kept forever.
    CleanupRecycleNote,
    CleanupPreviewRequired,
    CleanupNothingFound,

    // --- Logs ---
    LogsEmpty,
    LogMoved,
    LogRecycled,
    LogRenamed,
    LogCleanup,
    LogDuplicate,
    LogInfo,
    ClearLogs,

    // --- Settings ---
    LanguageLabel,
    LangEnglish,
    LangArabic,
    StartupLabel,
    StartupHint,
    QuietHint,

    // --- About ---
    AboutTitle,
    AboutTagline,
    AboutVersion,
    AboutLicenses,
    AboutPrivacy,
    SupportProject,
    Supporters,

    // --- EULA ---
    EulaTitle,
    EulaIntro,
    EulaClauseAsIs,
    EulaClauseLiability,
    EulaClausePermission,
    EulaClausePrivacy,
    EulaAcceptLabel,
    EulaDecline,
    EulaRequired,

    // --- Safe mode (config recovered from backup) ---
    SafeModeTitle,
    SafeModeBody,
    SafeModeResume,

    // --- Onboarding wizard ---
    WizardTitle,
    WizardIntro,
    WizardTemplateImages,
    WizardTemplateVideos,
    WizardTemplateDocuments,
    WizardFinish,
    WizardSkip,

    // --- Tray / file menu ---
    TrayOpen,
    TrayExit,
    FactoryResetConfirm,

    // --- Updates ---
    UpdateAvailable,
    UpdateUpToDate,
    UpdateCheckFailed,
    BtnSkipVersion,
    BtnCheckUpdates,
    BtnInstallUpdate,

    // --- Conflicts ---
    ConflictTitle,
    ConflictDismiss,

    // --- Misc ---
    Ok,
}

/// Resolve a message key for the given language.
pub fn tr(lang: Language, key: MsgKey) -> &'static str {
    match lang {
        Language::English => english(key),
        Language::Arabic => arabic(key),
    }
}

fn english(key: MsgKey) -> &'static str {
    match key {
        MsgKey::AppName => crate::config::PRODUCT_NAME,
        MsgKey::TabDashboard => "Dashboard",
        MsgKey::TabRules => "Rules",
        MsgKey::TabCleanup => "Cleanup",
        MsgKey::TabLogs => "Logs",
        MsgKey::TabSettings => "Settings",
        MsgKey::TabAbout => "About & Terms",

        MsgKey::BtnPause => "Pause",
        MsgKey::BtnResume => "Resume",
        MsgKey::BtnDryRun => "Dry Run",
        MsgKey::BtnUndo => "Undo",
        MsgKey::BtnOpenRecycleBin => "Open Recycle Bin",
        MsgKey::BtnRunCleanupNow => "Run Cleanup Now",
        MsgKey::BtnFactoryReset => "Factory Reset",
        MsgKey::BtnImportRules => "Import Rules",
        MsgKey::BtnExportRules => "Export Rules",
        MsgKey::BtnOpenAppFolder => "Open Sorta Folder",
        MsgKey::QuietMode => "Quiet Mode",
        MsgKey::ConflictBadge => "Conflict",
        MsgKey::StatusActive => "Active",
        MsgKey::StatusPaused => "Paused",
        MsgKey::StatusDryRun => "Dry Run",
        MsgKey::NothingYet => "Nothing organized yet",

        MsgKey::StatSavedSpace => "Space saved from duplicates",
        MsgKey::StatCleanedMonth => "Cleaned this month",
        MsgKey::StatFilesOrganized => "Files organized",
        MsgKey::StatLastCleanup => "Last cleanup",
        MsgKey::Never => "Never",
        MsgKey::DashboardTagline => "Your folders, quietly organized.",

        MsgKey::RulesEmpty => "No rules yet - add one or pick a preset.",
        MsgKey::RuleSource => "Source",
        MsgKey::RuleDestination => "Destination",
        MsgKey::RuleExtensions => "Extensions",
        MsgKey::RulePatterns => "Filename patterns",
        MsgKey::RuleContains => "Contains",
        MsgKey::RuleStartsWith => "Starts with",
        MsgKey::RuleEndsWith => "Ends with",
        MsgKey::RuleDuplicateMode => "Duplicates",
        MsgKey::DuplicateSkip => "Skip",
        MsgKey::DuplicateMove => "Move to _Duplicates",
        MsgKey::DuplicateRecycle => "Recycle incoming copy",
        MsgKey::RuleDateSubfolders => "YYYY/MM subfolders",
        MsgKey::RuleDryRun => "Dry run this rule",
        MsgKey::RuleEnabled => "Enabled",
        MsgKey::RuleNameLabel => "Rule name",
        MsgKey::PresetsTitle => "Quick presets",
        MsgKey::PresetImages => "Images",
        MsgKey::PresetVideos => "Videos",
        MsgKey::PresetDocuments => "Documents",
        MsgKey::PresetApps => "Apps & Installers",
        MsgKey::PresetArchives => "Archives",
        MsgKey::BtnAddRule => "Add Rule",
        MsgKey::BtnEdit => "Edit",
        MsgKey::BtnDelete => "Delete",
        MsgKey::BtnSave => "Save",
        MsgKey::BtnCancel => "Cancel",
        MsgKey::BtnClose => "Close",

        MsgKey::CleanupTitle => "Automatic cleanup",
        MsgKey::CleanupAgeDays => "Move files older than (days)",
        MsgKey::CleanupWeekly => "Runs weekly in the background",
        MsgKey::CleanupPreview => "Preview cleanup",
        MsgKey::CleanupConfirm => "Confirm cleanup",
        MsgKey::CleanupFoldersLabel => "Folders picked for cleanup",
        MsgKey::CleanupOff => "Cleanup is off",
        MsgKey::CleanupRecycleNote => {
            "Cleaned files go to the Recycle Bin. Windows can remove old Recycle Bin items when \
             the bin is full, so restore anything you want to keep."
        }
        MsgKey::CleanupPreviewRequired => {
            "Preview cleanup and confirm it before cleanup can run."
        }
        MsgKey::CleanupNothingFound => {
            "No files in your cleanup folders are old enough to clean right now."
        }

        MsgKey::LogsEmpty => "No activity yet.",
        MsgKey::LogMoved => "Moved",
        MsgKey::LogRecycled => "Recycled",
        MsgKey::LogRenamed => "Renamed",
        MsgKey::LogCleanup => "Cleanup",
        MsgKey::LogDuplicate => "Duplicate",
        MsgKey::LogInfo => "Info",
        MsgKey::ClearLogs => "Clear logs",

        MsgKey::LanguageLabel => "Language",
        MsgKey::LangEnglish => "English",
        MsgKey::LangArabic => "Arabic",
        MsgKey::StartupLabel => "Start with Windows",
        MsgKey::StartupHint => "Launch Sorta automatically at sign-in",
        MsgKey::QuietHint => "Silence notifications while files are organized",

        MsgKey::AboutTitle => "About Sorta",
        MsgKey::AboutTagline => "Lightweight folder auto-organizer for Windows",
        MsgKey::AboutVersion => "Version",
        MsgKey::AboutLicenses => "Open-source licenses",
        MsgKey::AboutPrivacy => "100% local - your files never leave your PC",
        MsgKey::SupportProject => "Support the project",
        MsgKey::Supporters => "Supporters",

        MsgKey::EulaTitle => "Sorta End-User License Agreement",
        MsgKey::EulaIntro => "Please review the terms below before you continue.",
        MsgKey::EulaClauseAsIs => {
            "Sorta is provided \"AS IS\", without warranty of any kind. You are responsible for the \
             rules you create and the file operations they perform."
        }
        MsgKey::EulaClauseLiability => {
            "To the maximum extent permitted by applicable law, the developer's liability is \
             limited. Nothing here excludes liability that cannot legally be excluded (such as \
             gross negligence or wilful misconduct) or removes your mandatory consumer rights."
        }
        MsgKey::EulaClausePermission => {
            "By accepting, you explicitly grant Sorta permission to read, move, rename, and recycle \
             files inside the folders you select."
        }
        MsgKey::EulaClausePrivacy => {
            "Sorta has no telemetry, analytics, or file uploads - your files stay local. The only \
             network use is the opt-in update check, which reveals your IP address and app version \
             to GitHub."
        }
        MsgKey::EulaAcceptLabel => "I accept the terms",
        MsgKey::EulaDecline => "Decline",
        MsgKey::EulaRequired => "You must accept the agreement to use Sorta.",

        MsgKey::SafeModeTitle => "Safe mode",
        MsgKey::SafeModeBody => {
            "Sorta recovered your settings from the last good backup because config.toml was \
             damaged. A copy of the damaged file was kept. File operations stay paused until you \
             review your settings and resume."
        }
        MsgKey::SafeModeResume => "I reviewed my settings - resume",

        MsgKey::WizardTitle => "Welcome to Sorta",
        MsgKey::WizardIntro => "Pick starter rules - they start disabled, and you can change everything later.",
        MsgKey::WizardTemplateImages => "Downloads -> Pictures",
        MsgKey::WizardTemplateVideos => "Downloads -> Videos",
        MsgKey::WizardTemplateDocuments => "Downloads -> Documents",
        MsgKey::WizardFinish => "Finish setup",
        MsgKey::WizardSkip => "Skip for now",

        MsgKey::TrayOpen => "Open Sorta",
        MsgKey::TrayExit => "Exit",
        MsgKey::FactoryResetConfirm => "Reset all rules and settings to defaults? Your files are never touched.",

        MsgKey::UpdateAvailable => "Update available",
        MsgKey::UpdateUpToDate => "You're up to date",
        MsgKey::UpdateCheckFailed => "Could not check for updates",
        MsgKey::BtnSkipVersion => "Skip this version",
        MsgKey::BtnCheckUpdates => "Check for updates",
        MsgKey::BtnInstallUpdate => "Open release page",

        MsgKey::ConflictTitle => "Non-fatal conflict",
        MsgKey::ConflictDismiss => "Dismiss",

        MsgKey::Ok => "OK",
    }
}

fn arabic(key: MsgKey) -> &'static str {
    match key {
        MsgKey::AppName => "سورتا",
        MsgKey::TabDashboard => "لوحة التحكم",
        MsgKey::TabRules => "القواعد",
        MsgKey::TabCleanup => "التنظيف",
        MsgKey::TabLogs => "السجل",
        MsgKey::TabSettings => "الإعدادات",
        MsgKey::TabAbout => "حول والشروط",

        MsgKey::BtnPause => "إيقاف مؤقت",
        MsgKey::BtnResume => "استئناف",
        MsgKey::BtnDryRun => "تشغيل تجريبي",
        MsgKey::BtnUndo => "تراجع",
        MsgKey::BtnOpenRecycleBin => "فتح سلة المحذوفات",
        MsgKey::BtnRunCleanupNow => "تنفيذ التنظيف الآن",
        MsgKey::BtnFactoryReset => "إعادة تعيين المصنع",
        MsgKey::BtnImportRules => "استيراد القواعد",
        MsgKey::BtnExportRules => "تصدير القواعد",
        MsgKey::BtnOpenAppFolder => "فتح مجلد سورتا",
        MsgKey::QuietMode => "الوضع الهادئ",
        MsgKey::ConflictBadge => "تعارض",
        MsgKey::StatusActive => "نشطة",
        MsgKey::StatusPaused => "متوقفة مؤقتاً",
        MsgKey::StatusDryRun => "تجريبي",
        MsgKey::NothingYet => "لم يتم تنظيم أي شيء بعد",

        MsgKey::StatSavedSpace => "المساحة المحفوظة من المكررات",
        MsgKey::StatCleanedMonth => "تم تنظيفه هذا الشهر",
        MsgKey::StatFilesOrganized => "الملفات المنظَّمة",
        MsgKey::StatLastCleanup => "آخر تنظيف",
        MsgKey::Never => "أبداً",
        MsgKey::DashboardTagline => "مجلداتك، تُنظَّم بهدوء.",

        MsgKey::RulesEmpty => "لا توجد قواعد بعد - أضف قاعدة أو اختر قالباً.",
        MsgKey::RuleSource => "المصدر",
        MsgKey::RuleDestination => "الوجهة",
        MsgKey::RuleExtensions => "الامتدادات",
        MsgKey::RulePatterns => "أنماط أسماء الملفات",
        MsgKey::RuleContains => "يحتوي على",
        MsgKey::RuleStartsWith => "يبدأ بـ",
        MsgKey::RuleEndsWith => "ينتهي بـ",
        MsgKey::RuleDuplicateMode => "المكررات",
        MsgKey::DuplicateSkip => "تخطي",
        MsgKey::DuplicateMove => "النقل إلى _Duplicates",
        MsgKey::DuplicateRecycle => "إعادة تدوير النسخة الواردة",
        MsgKey::RuleDateSubfolders => "مجلدات فرعية YYYY/MM",
        MsgKey::RuleDryRun => "تشغيل تجريبي لهذه القاعدة",
        MsgKey::RuleEnabled => "مفعّلة",
        MsgKey::RuleNameLabel => "اسم القاعدة",
        MsgKey::PresetsTitle => "قوالب سريعة",
        MsgKey::PresetImages => "الصور",
        MsgKey::PresetVideos => "مقاطع الفيديو",
        MsgKey::PresetDocuments => "المستندات",
        MsgKey::PresetApps => "التطبيقات والمثبّتات",
        MsgKey::PresetArchives => "الأرشيفات",
        MsgKey::BtnAddRule => "إضافة قاعدة",
        MsgKey::BtnEdit => "تعديل",
        MsgKey::BtnDelete => "حذف",
        MsgKey::BtnSave => "حفظ",
        MsgKey::BtnCancel => "إلغاء",
        MsgKey::BtnClose => "إغلاق",

        MsgKey::CleanupTitle => "التنظيف التلقائي",
        MsgKey::CleanupAgeDays => "نقل الملفات الأقدم من (أيام)",
        MsgKey::CleanupWeekly => "يعمل أسبوعياً في الخلفية",
        MsgKey::CleanupPreview => "معاينة التنظيف",
        MsgKey::CleanupConfirm => "تأكيد التنظيف",
        MsgKey::CleanupFoldersLabel => "المجلدات المختارة للتنظيف",
        MsgKey::CleanupOff => "التنظيف متوقف",
        MsgKey::CleanupRecycleNote => {
            "تُنقل الملفات التي ينظّفها سورتا إلى سلة المحذوفات. قد يحذف Windows عناصر قديمة من \
             سلة المحذوفات عندما تمتلئ، لذا استعِد أي شيء تريد الاحتفاظ به."
        }
        MsgKey::CleanupPreviewRequired => "عاين التنظيف وأكّده قبل أن يتمكن من العمل.",
        MsgKey::CleanupNothingFound => {
            "لا توجد ملفات في مجلدات التنظيف قديمة بما يكفي لتنظيفها الآن."
        }

        MsgKey::LogsEmpty => "لا يوجد نشاط بعد.",
        MsgKey::LogMoved => "نقل",
        MsgKey::LogRecycled => "سلة المحذوفات",
        MsgKey::LogRenamed => "إعادة تسمية",
        MsgKey::LogCleanup => "تنظيف",
        MsgKey::LogDuplicate => "مكرر",
        MsgKey::LogInfo => "معلومة",
        MsgKey::ClearLogs => "مسح السجلات",

        MsgKey::LanguageLabel => "اللغة",
        MsgKey::LangEnglish => "الإنجليزية",
        MsgKey::LangArabic => "العربية",
        MsgKey::StartupLabel => "التشغيل مع Windows",
        MsgKey::StartupHint => "تشغيل سورتا تلقائياً عند تسجيل الدخول",
        MsgKey::QuietHint => "كتم الإشعارات أثناء تنظيم الملفات",

        MsgKey::AboutTitle => "حول سورتا",
        MsgKey::AboutTagline => "منظّم مجلدات خفيف وسريع لنظام Windows",
        MsgKey::AboutVersion => "الإصدار",
        MsgKey::AboutLicenses => "تراخيص مفتوحة المصدر",
        MsgKey::AboutPrivacy => "محلي 100% - ملفاتك لا تغادر جهازك أبداً",
        MsgKey::SupportProject => "ادعم المشروع",
        MsgKey::Supporters => "الداعمون",

        MsgKey::EulaTitle => "اتفاقية ترخيص المستخدم النهائي لسورتا",
        MsgKey::EulaIntro => "يرجى مراجعة الشروط أدناه قبل المتابعة.",
        MsgKey::EulaClauseAsIs => {
            "يُقدَّم سورتا «كما هو» دون أي ضمان من أي نوع. أنت المسؤول عن القواعد التي تنشئها \
             وعن عمليات الملفات التي تنفذها."
        }
        MsgKey::EulaClauseLiability => {
            "إلى أقصى حد يسمح به القانون الواجب التطبيق، تكون مسؤولية المطوّر محدودة. لا شيء هنا \
             يستبعد المسؤولية التي لا يمكن قانوناً استبعادها (مثل الإهمال الجسيم أو سوء السلوك \
             المتعمد) أو يزيل حقوقك الإلزامية كمستهلك."
        }
        MsgKey::EulaClausePermission => {
            "بموافقتك، تمنح سورتا صراحةً إذنًا بقراءة ونقل وإعادة تسمية وإعادة تدوير الملفات \
             داخل المجلدات التي تختارها."
        }
        MsgKey::EulaClausePrivacy => {
            "سورتا بلا أي قياس عن بُعد أو تحليلات أو رفع ملفات - تبقى ملفاتك محلية. استخدام \
             الشبكة الوحيد هو فحص التحديثات الاختياري، الذي يكشف عنوان IP الخاص بك وإصدار التطبيق \
             إلى GitHub."
        }
        MsgKey::EulaAcceptLabel => "أوافق على الشروط",
        MsgKey::EulaDecline => "رفض",
        MsgKey::EulaRequired => "يجب قبول الاتفاقية لاستخدام سورتا.",

        MsgKey::SafeModeTitle => "الوضع الآمن",
        MsgKey::SafeModeBody => {
            "استعادت سورتا إعداداتك من آخر نسخة احتياطية سليمة لأن الملف config.toml كان تالفاً. \
             تم الاحتفاظ بنسخة من الملف التالف. تبقى عمليات الملفات متوقفة حتى تراجع إعداداتك \
             وتستأنف."
        }
        MsgKey::SafeModeResume => "راجعت إعداداتي - استئناف",

        MsgKey::WizardTitle => "مرحباً بك في سورتا",
        MsgKey::WizardIntro => "اختر قواعد ابتدائية - تبدأ متوقفة، ويمكنك تغيير كل شيء لاحقاً.",
        MsgKey::WizardTemplateImages => "التنزيلات ← الصور",
        MsgKey::WizardTemplateVideos => "التنزيلات ← مقاطع الفيديو",
        MsgKey::WizardTemplateDocuments => "التنزيلات ← المستندات",
        MsgKey::WizardFinish => "إنهاء الإعداد",
        MsgKey::WizardSkip => "تخطٍ الآن",

        MsgKey::TrayOpen => "فتح سورتا",
        MsgKey::TrayExit => "خروج",
        MsgKey::FactoryResetConfirm => "إعادة تعيين جميع القواعد والإعدادات إلى الوضع الافتراضي؟ لن تُمس ملفاتك أبداً.",

        MsgKey::UpdateAvailable => "تحديث متاح",
        MsgKey::UpdateUpToDate => "أنت على الإصدار الأحدث",
        MsgKey::UpdateCheckFailed => "تعذر التحقق من التحديثات",
        MsgKey::BtnSkipVersion => "تخطي هذا الإصدار",
        MsgKey::BtnCheckUpdates => "التحقق من التحديثات",
        MsgKey::BtnInstallUpdate => "فتح صفحة الإصدار",

        MsgKey::ConflictTitle => "تعارض غير حرج",
        MsgKey::ConflictDismiss => "تجاهل",

        MsgKey::Ok => "حسنًا",
    }
}

/// "Moved invoice.pdf -> Work"
pub fn moved_message(lang: Language, file: &str, destination: &str) -> String {
    match lang {
        Language::English => format!("Moved {file} -> {destination}"),
        Language::Arabic => format!("تم نقل {file} إلى {destination}"),
    }
}

/// "Recycled invoice.pdf"
pub fn recycled_message(lang: Language, file: &str) -> String {
    match lang {
        Language::English => format!("Recycled {file}"),
        Language::Arabic => format!("أُرسل {file} إلى سلة المحذوفات"),
    }
}

/// "Renamed photo.jpg -> photo (1).jpg"
pub fn renamed_message(lang: Language, from: &str, to: &str) -> String {
    match lang {
        Language::English => format!("Renamed {from} -> {to}"),
        Language::Arabic => format!("أُعيدت تسمية {from} إلى {to}"),
    }
}

/// "Cleaned 12 files (8.4 MB)"
pub fn cleanup_summary(lang: Language, files: u64, bytes: u64) -> String {
    let size = bytes_human(lang, bytes);
    match lang {
        Language::English => format!("Cleaned {files} files ({size})"),
        Language::Arabic => format!("تم تنظيف {files} ملف ({size})"),
    }
}

/// "Update available: Sorta 1.1.0"
pub fn update_available_message(lang: Language, version: &str) -> String {
    match lang {
        Language::English => format!("Update available: Sorta {version}"),
        Language::Arabic => format!("تحديث متاح: سورتا {version}"),
    }
}

/// Human-readable byte size, e.g. "12.4 MB".
pub fn bytes_human(_lang: Language, bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every message key, so new keys cannot be added without translations.
    const ALL_KEYS: &[MsgKey] = &[
        MsgKey::AppName,
        MsgKey::TabDashboard,
        MsgKey::TabRules,
        MsgKey::TabCleanup,
        MsgKey::TabLogs,
        MsgKey::TabSettings,
        MsgKey::TabAbout,
        MsgKey::BtnPause,
        MsgKey::BtnResume,
        MsgKey::BtnDryRun,
        MsgKey::BtnUndo,
        MsgKey::BtnOpenRecycleBin,
        MsgKey::BtnRunCleanupNow,
        MsgKey::BtnFactoryReset,
        MsgKey::BtnImportRules,
        MsgKey::BtnExportRules,
        MsgKey::BtnOpenAppFolder,
        MsgKey::QuietMode,
        MsgKey::ConflictBadge,
        MsgKey::StatusActive,
        MsgKey::StatusPaused,
        MsgKey::StatusDryRun,
        MsgKey::NothingYet,
        MsgKey::StatSavedSpace,
        MsgKey::StatCleanedMonth,
        MsgKey::StatFilesOrganized,
        MsgKey::StatLastCleanup,
        MsgKey::Never,
        MsgKey::DashboardTagline,
        MsgKey::RulesEmpty,
        MsgKey::RuleSource,
        MsgKey::RuleDestination,
        MsgKey::RuleExtensions,
        MsgKey::RulePatterns,
        MsgKey::RuleContains,
        MsgKey::RuleStartsWith,
        MsgKey::RuleEndsWith,
        MsgKey::RuleDuplicateMode,
        MsgKey::DuplicateSkip,
        MsgKey::DuplicateMove,
        MsgKey::DuplicateRecycle,
        MsgKey::RuleDateSubfolders,
        MsgKey::RuleDryRun,
        MsgKey::RuleEnabled,
        MsgKey::RuleNameLabel,
        MsgKey::PresetsTitle,
        MsgKey::PresetImages,
        MsgKey::PresetVideos,
        MsgKey::PresetDocuments,
        MsgKey::PresetApps,
        MsgKey::PresetArchives,
        MsgKey::BtnAddRule,
        MsgKey::BtnEdit,
        MsgKey::BtnDelete,
        MsgKey::BtnSave,
        MsgKey::BtnCancel,
        MsgKey::BtnClose,
        MsgKey::CleanupTitle,
        MsgKey::CleanupAgeDays,
        MsgKey::CleanupWeekly,
        MsgKey::CleanupPreview,
        MsgKey::CleanupConfirm,
        MsgKey::CleanupFoldersLabel,
        MsgKey::CleanupOff,
        MsgKey::CleanupRecycleNote,
        MsgKey::CleanupPreviewRequired,
        MsgKey::CleanupNothingFound,
        MsgKey::LogsEmpty,
        MsgKey::LogMoved,
        MsgKey::LogRecycled,
        MsgKey::LogRenamed,
        MsgKey::LogCleanup,
        MsgKey::LogDuplicate,
        MsgKey::LogInfo,
        MsgKey::ClearLogs,
        MsgKey::LanguageLabel,
        MsgKey::LangEnglish,
        MsgKey::LangArabic,
        MsgKey::StartupLabel,
        MsgKey::StartupHint,
        MsgKey::QuietHint,
        MsgKey::AboutTitle,
        MsgKey::AboutTagline,
        MsgKey::AboutVersion,
        MsgKey::AboutLicenses,
        MsgKey::AboutPrivacy,
        MsgKey::SupportProject,
        MsgKey::Supporters,
        MsgKey::EulaTitle,
        MsgKey::EulaIntro,
        MsgKey::EulaClauseAsIs,
        MsgKey::EulaClauseLiability,
        MsgKey::EulaClausePermission,
        MsgKey::EulaClausePrivacy,
        MsgKey::EulaAcceptLabel,
        MsgKey::EulaDecline,
        MsgKey::EulaRequired,
        MsgKey::SafeModeTitle,
        MsgKey::SafeModeBody,
        MsgKey::SafeModeResume,
        MsgKey::WizardTitle,
        MsgKey::WizardIntro,
        MsgKey::WizardTemplateImages,
        MsgKey::WizardTemplateVideos,
        MsgKey::WizardTemplateDocuments,
        MsgKey::WizardFinish,
        MsgKey::WizardSkip,
        MsgKey::TrayOpen,
        MsgKey::TrayExit,
        MsgKey::FactoryResetConfirm,
        MsgKey::UpdateAvailable,
        MsgKey::UpdateUpToDate,
        MsgKey::UpdateCheckFailed,
        MsgKey::BtnSkipVersion,
        MsgKey::BtnCheckUpdates,
        MsgKey::BtnInstallUpdate,
        MsgKey::ConflictTitle,
        MsgKey::ConflictDismiss,
        MsgKey::Ok,
    ];

    const CLEANUP_KEYS: &[MsgKey] = &[
        MsgKey::CleanupTitle,
        MsgKey::CleanupAgeDays,
        MsgKey::CleanupWeekly,
        MsgKey::CleanupPreview,
        MsgKey::CleanupConfirm,
        MsgKey::CleanupFoldersLabel,
        MsgKey::CleanupOff,
        MsgKey::CleanupRecycleNote,
        MsgKey::CleanupPreviewRequired,
        MsgKey::CleanupNothingFound,
    ];

    #[test]
    fn every_key_is_translated_in_both_languages() {
        for key in ALL_KEYS {
            assert!(!english(*key).trim().is_empty(), "missing English: {key:?}");
            assert!(!arabic(*key).trim().is_empty(), "missing Arabic: {key:?}");
        }
    }

    #[test]
    fn app_name_comes_from_the_product_constant() {
        assert_eq!(tr(Language::English, MsgKey::AppName), crate::config::PRODUCT_NAME);
    }

    #[test]
    fn cleanup_text_never_promises_recycled_files_are_kept_forever() {
        // Windows can purge old Recycle Bin items when the bin is full, so no
        // cleanup string may promise that recycled files stay recoverable.
        let forbidden_en = [
            "forever",
            "permanent",
            "always",
            "never deleted",
            "never removed",
            "guaranteed",
        ];
        let forbidden_ar = ["إلى الأبد", "دائماً", "مضمون", "مضمونة"];
        for key in CLEANUP_KEYS {
            let en = english(*key).to_lowercase();
            for word in forbidden_en {
                assert!(!en.contains(word), "{key:?} promises too much: {en}");
            }
            let ar = arabic(*key);
            for word in forbidden_ar {
                assert!(!ar.contains(word), "{key:?} promises too much: {ar}");
            }
            assert!(!tr(Language::English, *key).trim().is_empty());
            assert!(!tr(Language::Arabic, *key).trim().is_empty());
        }
    }

    #[test]
    fn cleanup_note_explains_recycle_bin_purge_in_both_languages() {
        let en = english(MsgKey::CleanupRecycleNote);
        assert!(en.contains("Recycle Bin"));
        assert!(en.contains("full"));
        let ar = arabic(MsgKey::CleanupRecycleNote);
        assert!(ar.contains("سلة المحذوفات"));
        assert!(ar.contains("تمتلئ"));
    }
}
