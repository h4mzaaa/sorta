//! Batch 6 static checks for the packaging documents.
//!
//! Covers the license, terms and privacy notices, the generated third-party
//! notices (against the real locked Windows dependency graph), the cargo-about
//! and cargo-deny configuration, the Inno Setup script, the bilingual README,
//! the Supporters list policy and the manual test checklist. Nothing here
//! launches a process except `cargo metadata` (read-only, offline, locked), and
//! nothing reads or writes `%APPDATA%`, the registry or user folders.

use std::collections::{BTreeSet, HashMap};
use std::process::Command;

const LICENSE: &str = include_str!("../LICENSE.txt");
const EULA: &str = include_str!("../EULA.txt");
const PRIVACY: &str = include_str!("../PRIVACY.md");
const README: &str = include_str!("../README.md");
const NOTICES: &str = include_str!("../THIRD_PARTY_NOTICES.txt");
const INSTALLER: &str = include_str!("../installer/setup.iss");
const DENY: &str = include_str!("../deny.toml");
const ABOUT_TOML: &str = include_str!("../about.toml");
const ABOUT_HBS: &str = include_str!("../about.hbs");
const CHECKLIST: &str = include_str!("../docs/manual-test-checklist.md");
const SUPPORTERS: &str = include_str!("../SUPPORTERS.txt");
const CAIRO_LICENSE: &str = include_str!("../ui/assets/fonts/OFL-Cairo.txt");
const LUCIDE_LICENSE: &str = include_str!("../ui/icons/LICENSE");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const APP_JS: &str = include_str!("../ui/app.js");

/// Case-insensitive containment that ignores line wrapping: runs of
/// whitespace (including newlines) collapse to one space on both sides.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    let flat = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    flat(haystack).contains(&flat(needle))
}

fn assert_all(haystack: &str, needles: &[&str], what: &str) {
    for needle in needles {
        assert!(
            contains_ci(haystack, needle),
            "{what} must mention {needle:?}"
        );
    }
}

/// Quoted strings inside the first `[...]` list after `marker`.
fn quoted_list(text: &str, marker: &str) -> BTreeSet<String> {
    let start = text
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker:?}"))
        + marker.len();
    let rest = &text[start..];
    let end = rest.find(']').unwrap_or_else(|| panic!("{marker:?} list closes"));
    rest[..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn deny_allowed_licenses() -> BTreeSet<String> {
    let licenses = DENY
        .find("[licenses]")
        .expect("deny.toml has a [licenses] section");
    quoted_list(&DENY[licenses..], "allow = [")
}

fn about_accepted_licenses() -> BTreeSet<String> {
    quoted_list(ABOUT_TOML, "accepted = [")
}

fn notices_has_section(id: &str) -> bool {
    NOTICES
        .lines()
        .any(|line| line.starts_with(&format!("{id}  (")))
}

fn notices_lists_crate(name: &str, version: &str) -> bool {
    let prefix = format!("  {name} {version}");
    NOTICES.lines().any(|line| {
        line == prefix
            || line
                .strip_prefix(&prefix)
                .is_some_and(|rest| rest.starts_with(" - "))
    })
}

/// SPDX license ids in an expression, treating `/` as `OR` (older crates) and
/// keeping `WITH` exceptions attached to their license.
fn leaf_licenses(expression: &str) -> BTreeSet<String> {
    let spaced = expression
        .replace('/', " OR ")
        .replace('(', " ( ")
        .replace(')', " ) ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut ids = BTreeSet::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        if matches!(token, "(" | ")" | "OR" | "AND" | "WITH") {
            index += 1;
        } else if index + 2 < tokens.len() && tokens[index + 1] == "WITH" {
            ids.insert(format!("{token} WITH {}", tokens[index + 2]));
            index += 3;
        } else {
            ids.insert(token.to_string());
            index += 1;
        }
    }
    ids
}

#[test]
fn gpl_license_text_is_complete_and_unmodified() {
    assert!(LICENSE.starts_with("                    GNU GENERAL PUBLIC LICENSE\n"));
    assert!(LICENSE.contains("Version 3, 29 June 2007"));
    assert!(LICENSE.contains("TERMS AND CONDITIONS"));
    assert!(LICENSE.contains("17. Interpretation of Sections 15 and 16."));
    assert!(LICENSE.contains("END OF TERMS AND CONDITIONS"));
    assert!(LICENSE.contains("https://www.gnu.org/licenses/why-not-lgpl.html"));
    assert!(LICENSE.len() > 34_000, "the full GPL-3.0 text is about 35 KB");
    // The shipped file is the unmodified license text: no app-specific
    // preamble or appended restrictions.
    assert!(!LICENSE.contains("Sorta"));
    assert!(!LICENSE.contains("h4mza"));
}

#[test]
fn eula_is_the_warm_terms_notice_at_version_2_0() {
    let version = sorta::config::TERMS_VERSION;
    assert_eq!(version, "2.0");
    assert!(EULA.contains(&format!("Version {version}")));
    assert!(contains_ci(EULA, "terms version 2.0"));

    // The six points of the welcome screen's terms are all in EULA.txt.
    for clause in ["hello", "permission", "asIs", "liability", "privacy", "profile"] {
        let marker = format!("'terms.clause.{clause}'");
        assert_eq!(
            APP_JS.matches(&marker).count(),
            2,
            "the welcome terms must define {marker} in English and Arabic"
        );
    }
    assert_all(
        EULA,
        &[
            "Sorta is free, open-source software under the GNU General Public License",
            "explicit permission to read, move, rename, and recycle files only inside the folders you choose",
            "Sorta never permanently deletes your files",
            r#"provided "as is", without warranties of any kind"#,
            "You are responsible for the rules you create",
            "New rules start turned off and need a dry-run preview before you enable them",
            "To the maximum extent permitted by applicable law",
            "gross negligence or wilful misconduct",
            "removes your mandatory consumer rights",
            "no telemetry, analytics, or file uploads",
            "Activity logs are stored locally, limited in size, and can be cleared",
            "The only network use is the optional update check, which shares your IP address and app version with GitHub",
            "no account, password, server, or upload",
            "Sorta copies, checks, and resizes the picture you pick into its app data folder",
            "Factory reset deletes your local profile",
        ],
        "EULA.txt",
    );
    // The GPL is never restricted by the terms.
    assert!(contains_ci(EULA, "do not take away any rights the GPL gives you"));
    assert!(contains_ci(EULA, "does not add restrictions to"));
    assert!(contains_ci(EULA, "the GPL governs the software"));
    // Supporters, donations and no paid tier.
    assert_all(
        EULA,
        &[
            "no paid tier",
            "Both themes (Amber and Teal) are free",
            "Support the project",
            "hidden when no link is configured",
            "bundled at build time",
            "works offline",
            "explicit consent",
            "pseudonyms",
            "plain text with no links or markup",
            "removed on request in the next release",
            "THIRD_PARTY_NOTICES.txt",
            "SIL Open Font License 1.1",
            "The full, unmodified license text is in LICENSE.txt",
        ],
        "EULA.txt",
    );
}

#[test]
fn privacy_notice_documents_local_data_network_supporters_and_profile() {
    assert!(PRIVACY.starts_with("# Sorta Privacy Notice"));
    assert!(PRIVACY.contains("**Version 2.0**"));
    assert_all(
        PRIVACY,
        &[
            "no telemetry, analytics, or file uploads",
            "IP address and app version with GitHub",
            "off by default",
            "opt-in",
            "https://api.github.com/repos/h4mzaaa/sorta/releases/latest",
            "User-Agent",
            "Sorta/<version>",
            "never downloads or installs an update by itself",
            "%APPDATA%\\Sorta",
            "config.toml",
            "state.toml",
            "journal.jsonl",
            "profile\\avatar.png",
            "panic.log",
            "256 KiB",
            "50 entries",
            "limited in size",
            "cleared by Factory reset",
            "no account, password, server or upload",
            "resizes it to 160×160",
            "only on this PC",
            "uninstaller asks",
            "explicit consent",
            "Pseudonyms",
            "plain text",
            "removed on request in the next release",
            "works completely offline",
            "hidden when the file contains no names",
            "48 characters",
            "no popups, reminders or locked features",
            "no paid tier",
            "code",
            "mandatory consumer rights",
        ],
        "PRIVACY.md",
    );
    assert!(PRIVACY.contains("`SUPPORTERS.txt`"));
}

#[test]
fn terms_and_docs_agree_on_version_and_update_check() {
    // The in-app text shows the same version and stores the accepted version
    // and date, just like EULA.txt and PRIVACY.md describe.
    assert!(APP_JS.contains("'about.terms.accepted': 'Terms version {version} accepted on {date}.'"));
    assert!(APP_JS.contains("'welcome.version': 'Version {version}'"));
    assert!(contains_ci(
        EULA,
        "stores the accepted terms version (2.0) and the date of acceptance"
    ));
    let terms_version = sorta::config::TERMS_VERSION;
    for (name, doc) in [("EULA.txt", EULA), ("PRIVACY.md", PRIVACY), ("README.md", README)] {
        assert!(
            doc.contains(terms_version),
            "{name} must name terms version {terms_version}"
        );
    }
    // Welcome screen defaults: unticked choice and the plain-language lead.
    assert!(APP_JS.contains("'welcome.lead': 'Sorta moves files only in folders you choose.'"));
    assert!(APP_JS.contains("'welcome.agree': 'I agree to the Terms and Privacy notice'"));
}

#[test]
fn third_party_notices_cover_every_locked_windows_dependency() {
    let max = sorta::ipc::MAX_MESSAGE_BYTES;
    assert!(
        NOTICES.len() > 100_000,
        "real notices with license texts are expected, got {} bytes",
        NOTICES.len()
    );
    assert!(
        NOTICES.len() < max,
        "notices ({} bytes) must fit in one IPC reply (max {max})",
        NOTICES.len()
    );
    assert!(NOTICES.starts_with("THIRD-PARTY SOFTWARE NOTICES FOR SORTA\n"));
    assert!(!NOTICES.contains("generated during packaging"));
    assert!(!NOTICES.to_lowercase().contains("placeholder"));

    // The resolved graph for the shipped target, straight from cargo.
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--offline",
            "--filter-platform",
            "x86_64-pc-windows-msvc",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata should run");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let meta: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata returns JSON");
    let packages: HashMap<&str, &serde_json::Value> = meta["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .map(|package| {
            (
                package["id"].as_str().expect("package id"),
                package,
            )
        })
        .collect();
    let nodes = meta["resolve"]["nodes"].as_array().expect("resolve nodes");
    assert!(nodes.len() > 200, "expected the real Windows dependency graph");
    assert_eq!(
        packages.len(),
        nodes.len(),
        "with one target and no extra members the metadata graph is the resolved graph"
    );

    let mut covered_ids = BTreeSet::new();
    for node in nodes {
        let id = node["id"].as_str().expect("node id");
        let package = packages.get(id).expect("node package exists");
        let name = package["name"].as_str().expect("package name");
        let version = package["version"].as_str().expect("package version");
        let expression = package["license"].as_str().unwrap_or_else(|| {
            panic!("{name} {version} has no license expression")
        });
        assert!(
            notices_lists_crate(name, version),
            "THIRD_PARTY_NOTICES.txt must list {name} {version}"
        );
        for license in leaf_licenses(expression) {
            assert!(
                notices_has_section(&license),
                "THIRD_PARTY_NOTICES.txt must have a section for {license:?} (used by {name} {version})"
            );
            covered_ids.insert(license);
        }
    }

    // Every declared license id is allowed by the policy and listed in the
    // notices; nothing outside the policy slipped in.
    let allowed = deny_allowed_licenses();
    assert_eq!(
        covered_ids, allowed,
        "deny.toml allow list must equal the licenses used by the locked graph"
    );
    for id in &allowed {
        assert!(notices_has_section(id), "missing notices section for {id}");
    }

    // The app itself, bundled UI assets and representative dependencies.
    assert!(NOTICES.contains("  sorta 1.0.0 - Copyright (C) 2026 h4mza"));
    assert!(notices_lists_crate("tauri", "2.13.1"));
    assert!(notices_lists_crate("notify", "9.0.1"));
    assert!(notices_lists_crate("trash", "5.4.2"));
    assert!(NOTICES.contains("Permission is hereby granted, free of charge"));
    assert!(NOTICES.contains("Apache License"));
    assert!(NOTICES.contains("Mozilla Public License Version 2.0"));
    assert!(NOTICES.contains("GNU GENERAL PUBLIC LICENSE"));
    assert!(NOTICES.contains("Bundled UI assets"));
    assert!(NOTICES.contains("Lucide icons (static SVG files in ui/icons/), ISC License"));
    assert!(NOTICES.contains("Cairo font (ui/assets/fonts/Cairo-Regular.ttf), SIL Open Font License 1.1"));
    assert!(NOTICES.contains("SIL OPEN FONT LICENSE Version 1.1"));
    // The license sections come from real license files, never a bogus id.
    assert!(!notices_has_section("/"));
    assert!(!NOTICES.contains("\n/  ("));
}

#[test]
fn notice_sources_agree_on_licenses() {
    let allowed = deny_allowed_licenses();
    assert_eq!(allowed.len(), 15, "expected the 15 licenses actually in use");
    assert_eq!(
        about_accepted_licenses(),
        allowed,
        "about.toml accepted list must match deny.toml allow list"
    );
    assert!(allowed.contains("GPL-3.0-or-later"));
    assert!(allowed.contains("0BSD"));
    for id in &allowed {
        assert!(notices_has_section(id), "notices index/section for {id}");
    }
    // Files and commands referenced by the docs exist and are wired up.
    assert!(ABOUT_TOML.contains("targets = [\"x86_64-pc-windows-msvc\"]"));
    assert!(ABOUT_TOML.contains("cargo about generate --locked about.hbs"));
    for helper in ["{{#each overview}}", "{{#each licenses}}", "{{#each used_by}}", "{{text}}", "{{crate.name}} {{crate.version}}"] {
        assert!(ABOUT_HBS.contains(helper), "about.hbs must use {helper}");
    }
    assert!(!ABOUT_HBS.contains("@@"), "about.hbs placeholders must be filled");
    assert!(ABOUT_HBS.contains("SIL OPEN FONT LICENSE Version 1.1"));
    assert!(ABOUT_HBS.contains("Lucide"));
    assert!(ABOUT_HBS.contains("ISC"));
    let script = include_str!("../scripts/generate-notices.mjs");
    assert!(script.contains("'metadata', '--format-version', '1', '--locked', '--offline'"));
    assert!(script.contains("'THIRD_PARTY_NOTICES.txt'"));
    assert!(script.contains("x86_64-pc-windows-msvc"));
}

#[test]
fn deny_policy_blocks_incompatible_or_unpinned_sources() {
    assert!(DENY.contains("[licenses]"));
    assert!(DENY.contains("[bans]"));
    assert!(DENY.contains("[advisories]"));
    assert!(DENY.contains("[sources]"));
    assert!(DENY.contains("GPL-3.0-or-later"));
    assert!(DENY.contains("0BSD"));
    assert!(DENY.contains("unknown-registry = \"deny\""));
    assert!(DENY.contains("unknown-git = \"deny\""));
    assert!(DENY.contains("wildcards = \"deny\""));
    assert!(DENY.contains("confidence-threshold = 0.93"));
    assert!(DENY.contains("targets = [\"x86_64-pc-windows-msvc\"]"));
    assert!(DENY.contains("use-instead = \"rustls\""));
    // Licenses that would be incompatible with GPL-3.0-or-later are not
    // allowed, and nothing is ignored in the advisory check.
    let allowed = deny_allowed_licenses();
    for forbidden in ["AGPL-3.0-only", "AGPL-3.0-or-later", "SSPL-1.0", "BUSL-1.1", "Elastic-2.0", "Commons-Clause", "OpenSSL", "CPAL-1.0"] {
        assert!(!allowed.contains(forbidden), "{forbidden} must not be allowed");
    }
    assert!(DENY.contains("ignore = []"));
}

#[test]
fn installer_is_per_user_shows_eula_and_cleans_up_safely() {
    assert_all(
        INSTALLER,
        &[
            "PrivilegesRequired=lowest",
            "DefaultDirName={localappdata}\\Programs\\Sorta",
            "LicenseFile=EULA.txt",
            "AppPublisher=h4mza",
            "AppId=",
            "UninstallDisplayIcon=",
            "AppUserModelID",
            "CloseApplications=yes",
            "HKCU",
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "MsgBox",
            "MB_YESNO",
            "Uninstall",
            "THIRD_PARTY_NOTICES.txt",
            "LICENSE.txt",
            "PRIVACY.md",
            "Sorta.exe",
            "com.h4mzaaa.sorta",
            "CreateDesktopIcon",
            "curuninstallstepchanged",
            "regdeletevalue(hkcu, runkey, runvaluename)",
            "deltree(datapath",
        ],
        "installer/setup.iss",
    );
    // Per-user only: never elevated, never weakens security tooling.
    for forbidden in [
        "PrivilegesRequired=admin",
        "PrivilegesRequired=poweruser",
        "DisableRealtimeMonitoring",
        "Add-MpPreference",
        "netsh advfirewall",
        "Set-MpPreference",
    ] {
        assert!(
            !INSTALLER.to_lowercase().contains(&forbidden.to_lowercase()),
            "installer/setup.iss must not contain {forbidden:?}"
        );
    }
    // The installer never creates the Run value itself: it only deletes it.
    assert!(!INSTALLER.contains("ValueName: \"Sorta\""));
    assert!(INSTALLER.contains("RunValueName = 'Sorta';"));
    assert!(INSTALLER.contains("RegDeleteValue(HKCU, RunKey, RunValueName);"));
    // The uninstall prompt defaults to keeping user data (MB_DEFBUTTON2 = No).
    assert!(INSTALLER.contains("MB_YESNO or MB_DEFBUTTON2"));
    // The shortcut AppUserModelID matches tauri.conf.json / the agent's toasts.
    assert!(TAURI_CONF.contains("\"identifier\": \"com.h4mzaaa.sorta\""));
    // CloseApplications is enabled for upgrades, and the EULA shown is the
    // same file shipped in docs.
    assert!(INSTALLER.contains("Source: \"..\\EULA.txt\"; DestDir: \"{app}\\docs\""));
    assert!(INSTALLER.contains("Source: \"..\\target\\release\\sorta.exe\"; DestDir: \"{app}\"; DestName: \"{#MyAppExeName}\""));
}

#[test]
fn readme_is_bilingual_with_build_safety_and_smartscreen_guidance() {
    let required = [
        "English",
        "العربية",
        "lang=\"ar\"",
        "dir=\"rtl\"",
        "cargo build",
        "cargo test",
        "cargo clippy",
        "SHA-256",
        "SmartScreen",
        "More info",
        "Run anyway",
        "code signing",
        "Supporters.txt",
        "SUPPORTERS.txt",
        "THIRD_PARTY_NOTICES.txt",
        "OFL",
        "GPL-3.0",
        "EULA.txt",
        "PRIVACY.md",
        "setup.iss",
        "h4mzaaa/sorta",
        "cargo-about",
        "cargo-deny",
        "OFL-Cairo.txt",
        "https://github.com/h4mzaaa/sorta/releases",
    ];
    for needle in required {
        assert!(README.contains(needle), "README.md must contain {needle:?}");
    }
    let lower = README.to_lowercase();
    for forbidden in [
        "disable windows defender",
        "disable defender",
        "turn off defender",
        "disable antivirus",
    ] {
        assert!(
            !lower.contains(forbidden),
            "README.md must never tell users to {forbidden:?}"
        );
    }
    // Both language sections are complete documents, not a stub translation.
    let arabic_start = README
        .find("<div lang=\"ar\" dir=\"rtl\">")
        .expect("Arabic section is wrapped in an RTL div");
    let english = &README[..arabic_start];
    let arabic = &README[arabic_start..];
    assert!(english.contains("## English"));
    assert!(arabic.contains("## العربية"));
    for heading in [
        "### الخصوصية",
        "### حدود السلامة",
        "### الرخصة والشروط وإشعارات الأطراف الثالثة",
        "### قائمة الداعمين",
        "### التنزيل والتثبيت",
        "### البناء من المصدر",
        "### التبرعات",
        "### قائمة الاختبار اليدوي",
        "#### إرشادات SmartScreen",
    ] {
        assert!(arabic.contains(heading), "Arabic README must contain {heading:?}");
    }
    for needle in [
        "SHA-256",
        "SmartScreen",
        "More info",
        "Run anyway",
        "code signing",
        "SUPPORTERS.txt",
        "THIRD_PARTY_NOTICES.txt",
        "EULA.txt",
        "PRIVACY.md",
        "setup.iss",
        "cargo-about",
        "cargo-deny",
        "OFL-Cairo.txt",
        "https://github.com/h4mzaaa/sorta/releases",
    ] {
        assert!(arabic.contains(needle), "Arabic README must contain {needle:?}");
    }
    // Essential guidance in plain words.
    assert!(contains_ci(README, "only from the official release page"));
    assert!(contains_ci(README, "verified the published SHA-256"));
    assert!(contains_ci(README, "More info → Run anyway"));
    assert!(contains_ci(README, "Code signing is the proper fix"));
    assert!(contains_ci(README, "never ask you to weaken or switch off Microsoft Defender"));
    assert!(contains_ci(README, "no paid tier"));
    assert!(contains_ci(README, "never permanently deletes"));
    assert!(contains_ci(README, "manual-test-checklist.md"));
    // Arabic SmartScreen paragraph carries the same rules.
    assert!(arabic.contains("More info → Run anyway"));
    assert!(arabic.contains("code signing"));
    assert!(arabic.contains("SHA-256"));
}

#[test]
fn supporters_list_is_private_by_default_and_policy_is_documented() {
    // The shipped list is comments only, so About hides the Supporters card.
    assert!(SUPPORTERS.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#')
    }));
    assert!(sorta::notices::supporters().is_empty());
    // The policy text is in the privacy notice, the terms and the README.
    for (name, doc) in [("PRIVACY.md", PRIVACY), ("EULA.txt", EULA), ("README.md", README)] {
        assert!(doc.contains("SUPPORTERS.txt"), "{name} must name SUPPORTERS.txt");
        assert!(
            contains_ci(doc, "explicit consent"),
            "{name} must require explicit consent"
        );
        assert!(contains_ci(doc, "pseudonyms"), "{name} must allow pseudonyms");
        assert!(
            contains_ci(doc, "removed on request"),
            "{name} must promise removal on request"
        );
        assert!(
            contains_ci(doc, "bundled") || contains_ci(doc, "build time") || contains_ci(doc, "compiled into"),
            "{name} must explain the list is bundled at build time"
        );
        assert!(contains_ci(doc, "offline"), "{name} must say the list works offline");
    }
    assert_all(
        PRIVACY,
        &["plain text", "no links", "no markup", "48 characters", "at most 200 entries", "hidden when"],
        "PRIVACY.md supporters policy",
    );
    // Sanitising still holds for the shipped parser.
    let parsed = sorta::notices::parse_supporters("Layla\n<b>x</b>\nhttps://example.com\nسارة\n");
    assert_eq!(parsed, vec!["Layla".to_string(), "سارة".to_string()]);
}

#[test]
fn manual_checklist_names_the_uncovered_manual_steps() {
    assert_all(
        CHECKLIST,
        &[
            "installer/setup.iss",
            "Inno Setup",
            "SmartScreen",
            "More info",
            "Run anyway",
            "SHA-256",
            "code signing",
            "cargo-about",
            "cargo-deny",
            "native file picker",
            "PrivilegesRequired=lowest" ,
            "Installed Apps",
            "AppUserModelID",
            "HKCU",
            "Uninstall",
            "Factory reset",
            "version 2.0",
            "Update checks are off by default",
            "THIRD_PARTY_NOTICES.txt",
            "OFL",
            "not exercised by the Batch 6 build harness",
        ],
        "docs/manual-test-checklist.md",
    );
    assert!(CHECKLIST.contains("Start with Windows"));
}

#[test]
fn bundled_ui_assets_keep_their_license_texts() {
    assert!(LUCIDE_LICENSE.contains("ISC License"));
    assert!(LUCIDE_LICENSE.contains("Permission to use, copy, modify, and/or distribute this software"));
    assert!(CAIRO_LICENSE.contains("SIL OPEN FONT LICENSE Version 1.1"));
    assert!(CAIRO_LICENSE.contains("Copyright 2009 The Cairo Project Authors"));
    assert_eq!(sorta::notices::CAIRO_LICENSE, CAIRO_LICENSE);
    // Both license texts are reproduced in the notices shown in About.
    assert!(NOTICES.contains(LUCIDE_LICENSE.lines().find(|l| l.contains("Permission to use")).expect("Lucide grant")));
    assert!(NOTICES.contains("SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007"));
}
