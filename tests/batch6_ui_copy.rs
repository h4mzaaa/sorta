//! Batch 6 static checks for the UI (welcome screen, local profile, notices)
//! and the packaging documents.
//!
//! These tests read the files that are embedded into the executable at build
//! time (`ui/`, `tauri.conf.json`, `capabilities/`, the root notices and the
//! Batch 6 documents). They never open a window, touch `%APPDATA%`, the
//! registry or the network.

use std::collections::BTreeSet;

const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const CAPABILITY: &str = include_str!("../capabilities/default.json");
const INDEX_HTML: &str = include_str!("../ui/index.html");
const APP_JS: &str = include_str!("../ui/app.js");
const STYLES: &str = include_str!("../ui/styles.css");

/// The strict webview policy. `img-src 'self'` and no `data:`/`blob:` sources:
/// the local profile picture reaches the UI as base64 over IPC and is painted
/// onto a canvas, never loaded as an image URL.
const STRICT_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self' ipc: http://ipc.localhost; base-uri 'none'; form-action 'none'";

/// Body of one language table inside `const I18N = { en: {...}, ar: {...} }`.
fn i18n_block(lang: &str) -> &'static str {
    let start_marker = format!("\n    {lang}: {{\n");
    let start = APP_JS
        .find(&start_marker)
        .unwrap_or_else(|| panic!("I18N has a `{lang}` block"))
        + start_marker.len();
    let rest = &APP_JS[start..];
    let end = rest
        .find("\n    },\n")
        .unwrap_or_else(|| panic!("the `{lang}` block ends"));
    &rest[..end]
}

/// Every `'key':` defined in one language table.
fn i18n_keys(lang: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for line in i18n_block(lang).lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('\'') {
            if let Some(end) = rest.find("':") {
                keys.insert(rest[..end].to_string());
            }
        }
    }
    keys
}

/// The raw single-line value of a key in one language table.
fn i18n_value(lang: &str, key: &str) -> Option<String> {
    let needle_single = format!("'{key}': '");
    let needle_double = format!("'{key}': \"");
    for line in i18n_block(lang).lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(&needle_single) {
            let end = rest.rfind("',")?;
            return Some(rest[..end].replace("\\'", "'"));
        }
        if let Some(rest) = trimmed.strip_prefix(&needle_double) {
            let end = rest.rfind("\",")?;
            return Some(rest[..end].replace("\\\"", "\""));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Strict CSP and minimal capabilities
// ---------------------------------------------------------------------------

#[test]
fn csp_and_capability_stay_strict() {
    let conf: serde_json::Value =
        serde_json::from_str(TAURI_CONF).expect("tauri.conf.json is valid JSON");
    assert_eq!(
        conf["app"]["security"]["csp"].as_str(),
        Some(STRICT_CSP),
        "tauri.conf.json keeps the strict CSP"
    );
    assert!(
        INDEX_HTML.contains(&format!("content=\"{STRICT_CSP}\"")),
        "index.html keeps the same strict CSP meta tag"
    );
    for forbidden in [
        "unsafe-inline",
        "unsafe-eval",
        "data:",
        "blob:",
        "*",
        "https:",
        "http://*",
    ] {
        assert!(
            !STRICT_CSP.contains(forbidden),
            "the CSP must not contain {forbidden}"
        );
    }
    assert!(STRICT_CSP.contains("img-src 'self';"));
    assert!(STRICT_CSP.contains("script-src 'self';"));

    let cap: serde_json::Value =
        serde_json::from_str(CAPABILITY).expect("capabilities/default.json is valid JSON");
    assert_eq!(cap["windows"], serde_json::json!(["main"]));
    assert_eq!(cap["local"], serde_json::json!(true));
    assert_eq!(
        cap["permissions"],
        serde_json::json!(["core:event:default"]),
        "the webview keeps only the core event bridge"
    );
}

#[test]
fn the_webview_never_builds_data_or_blob_image_urls() {
    for (name, text) in [
        ("ui/app.js", APP_JS),
        ("ui/styles.css", STYLES),
        ("ui/index.html", INDEX_HTML),
    ] {
        for forbidden in [
            "createObjectURL",
            "readAsDataURL",
            "data:image",
            "url(data:",
            "url(\"data:",
            "url('data:",
            "url(blob:",
            "url(\"blob:",
            "url('blob:",
            "src=\"data:",
            "src='data:",
            "src=\"blob:",
            "src='blob:",
            "unsafe-inline",
            "unsafe-eval",
        ] {
            assert!(
                !text.contains(forbidden),
                "{name} must not contain `{forbidden}`"
            );
        }
    }
    // The profile picture path stays: base64 -> bytes -> Blob -> ImageBitmap
    // -> drawImage on the avatar canvas.
    for required in ["atob(", "createImageBitmap", "drawImage(", "function paintAvatars"] {
        assert!(APP_JS.contains(required), "ui/app.js keeps `{required}`");
    }
    // No inline scripts, styles or event handler attributes in the page shell.
    assert!(!INDEX_HTML.contains("<style"));
    assert!(!INDEX_HTML.contains(" style="));
    assert!(!INDEX_HTML.contains("onclick="));
    assert!(!INDEX_HTML.contains("onload="));
    assert!(INDEX_HTML.contains("<script src=\"app.js\" defer></script>"));
    assert!(!INDEX_HTML.contains("<script>"));
    // Markup built in JS never uses an inline style attribute or handler.
    assert!(!APP_JS.contains(" style=\""));
    assert!(!APP_JS.contains(" style='"));
    assert!(!APP_JS.contains("onclick=\""));
    assert!(!APP_JS.contains("onerror=\""));
}

// ---------------------------------------------------------------------------
// Translations: English and Arabic stay in lockstep
// ---------------------------------------------------------------------------

#[test]
fn english_and_arabic_tables_have_the_same_keys() {
    let en = i18n_keys("en");
    let ar = i18n_keys("ar");
    assert!(en.len() > 450, "expected the full English table, got {}", en.len());
    assert!(ar.len() > 450, "expected the full Arabic table, got {}", ar.len());
    let only_en: Vec<&String> = en.difference(&ar).collect();
    let only_ar: Vec<&String> = ar.difference(&en).collect();
    assert!(only_en.is_empty(), "keys missing from Arabic: {only_en:?}");
    assert!(only_ar.is_empty(), "keys missing from English: {only_ar:?}");
    assert_eq!(en, ar);

    // Every literal t('...') call exists in the table. Calls are only counted
    // when `t` is a standalone identifier (not `createElement('div')`,
    // `toast('ok')`, `getAttribute('rule-name')`, ...).
    let mut used = BTreeSet::new();
    let bytes = APP_JS.as_bytes();
    let mut from = 0;
    while let Some(offset) = APP_JS[from..].find("t('") {
        let index = from + offset;
        let standalone = index == 0
            || !(bytes[index - 1].is_ascii_alphanumeric()
                || bytes[index - 1] == b'_'
                || bytes[index - 1] == b'$');
        if standalone {
            let after = &APP_JS[index + 3..];
            if let Some(end) = after.find('\'') {
                used.insert(after[..end].to_string());
            }
        }
        from = index + 3;
    }
    let missing: Vec<&String> = used.difference(&en).collect();
    assert!(missing.is_empty(), "literal translation keys used but not defined: {missing:?}");
}

#[test]
fn welcome_profile_and_notice_copy_exists_in_both_languages() {
    let required = [
        "welcome.title",
        "welcome.lead",
        "welcome.nameLabel",
        "welcome.namePlaceholder",
        "welcome.photoOptional",
        "welcome.photoHint",
        "welcome.agree",
        "welcome.termsToggle",
        "welcome.version",
        "welcome.continue",
        "welcome.exit",
        "terms.clause.hello",
        "terms.clause.permission",
        "terms.clause.asIs",
        "terms.clause.liability",
        "terms.clause.privacy",
        "terms.clause.profile",
        "profile.localHint",
        "profile.editAria",
        "profile.defaultName",
        "profile.modalTitle",
        "profile.localNote",
        "profile.nameLabel",
        "profile.photoAdd",
        "profile.photoChange",
        "profile.photoRemove",
        "profile.remove",
        "profile.removeConfirmTitle",
        "profile.removeConfirmBody",
        "profile.removeConfirmOk",
        "profile.pickTitle",
        "profile.nameTooLong",
        "profile.photoError",
        "about.supporters.title",
        "about.supporters.body",
        "about.docs.title",
        "about.docs.thirdParty",
        "about.docs.cairo",
        "about.docs.loading",
        "about.docs.error",
    ];
    for lang in ["en", "ar"] {
        for key in required {
            let value = i18n_value(lang, key)
                .unwrap_or_else(|| panic!("{lang} is missing the `{key}` text"));
            assert!(!value.trim().is_empty(), "{lang} `{key}` is empty");
        }
    }

    // The friendly welcome screen uses the requested plain wording.
    assert_eq!(
        i18n_value("en", "welcome.title").as_deref(),
        Some("Welcome to Sorta")
    );
    assert_eq!(
        i18n_value("en", "welcome.lead").as_deref(),
        Some("Sorta moves files only in folders you choose.")
    );
    assert_eq!(
        i18n_value("en", "welcome.agree").as_deref(),
        Some("I agree to the Terms and Privacy notice")
    );
    assert_eq!(
        i18n_value("en", "welcome.termsToggle").as_deref(),
        Some("Terms and Privacy")
    );
    // The Arabic welcome screen is real Arabic, not a copy of the English text.
    let ar_lead = i18n_value("ar", "welcome.lead").expect("Arabic welcome line");
    assert!(ar_lead.chars().any(|ch| ('\u{0600}'..='\u{06FF}').contains(&ch)));
    assert!(ar_lead.contains("سورتا"), "the Arabic line uses the Arabic app name");
    let ar_title = i18n_value("ar", "welcome.title").expect("Arabic welcome title");
    assert_ne!(ar_title, "Welcome to Sorta");
    assert!(ar_title.contains("سورتا"));
    // The privacy line says where the name and picture live and what factory
    // reset deletes, in both languages.
    let en_profile = i18n_value("en", "terms.clause.profile").expect("English profile clause");
    for phrase in [
        "only on this PC",
        "no account, password, server, or upload",
        "Factory reset deletes your local profile",
    ] {
        assert!(en_profile.contains(phrase), "profile clause should mention: {phrase}");
    }
}

#[test]
fn terms_clauses_keep_every_required_point() {
    let en = i18n_block("en");
    for phrase in [
        "GNU GPL v3.0 or later",
        "do not take away any rights the GPL gives you",
        "explicit permission to read, move, rename, and recycle files only inside the folders you choose",
        "never permanently deletes your files",
        "provided \"as is\", without warranties of any kind",
        "To the maximum extent permitted by applicable law",
        "Nothing in these terms excludes liability that cannot legally be excluded",
        "gross negligence or wilful misconduct",
        "removes your mandatory consumer rights",
        "no telemetry, analytics, or file uploads",
        "Activity logs are stored locally, limited in size, and can be cleared",
        "The only network use is the optional update check",
        "IP address and app version with GitHub",
    ] {
        assert!(en.contains(phrase), "English terms lost a required point: {phrase}");
    }
    // All six clauses exist in Arabic as well.
    let ar = i18n_block("ar");
    for key in [
        "terms.clause.hello",
        "terms.clause.permission",
        "terms.clause.asIs",
        "terms.clause.liability",
        "terms.clause.privacy",
        "terms.clause.profile",
    ] {
        assert!(ar.contains(&format!("'{key}':")), "Arabic terms missing {key}");
    }
    // The old cold terms wall is gone: no two-column layout and none of the
    // old standalone terms keys (the About card keeps its own about.terms.*).
    for stale in [
        "viewTerms",
        "state.terms",
        "terms-columns",
        "terms-block",
    ] {
        assert!(!APP_JS.contains(stale), "ui/app.js still contains `{stale}`");
        assert!(!STYLES.contains(stale), "ui/styles.css still contains `{stale}`");
    }
    for old_key in [
        "terms.title",
        "terms.intro",
        "terms.acceptLabel",
        "terms.required",
        "terms.langEn",
        "terms.langAr",
        "terms.accepting",
    ] {
        let quoted = format!("'{old_key}'");
        let defined = format!("'{old_key}':");
        assert!(!APP_JS.contains(&quoted), "ui/app.js still defines `{old_key}`");
        assert!(!en.contains(&defined), "English table still has `{old_key}`");
        assert!(!ar.contains(&defined), "Arabic table still has `{old_key}`");
    }
}

// ---------------------------------------------------------------------------
// Welcome screen, local profile and notices rendering
// ---------------------------------------------------------------------------

#[test]
fn welcome_terms_are_collapsed_and_continue_is_gated_by_an_unticked_box() {
    let start = APP_JS
        .find("function viewWelcome()")
        .expect("viewWelcome is defined");
    let end = APP_JS[start..]
        .find("\n  // -----")
        .map(|offset| start + offset)
        .unwrap_or(APP_JS.len());
    let view = &APP_JS[start..end];

    // Terms: a toggle with aria-expanded and a panel that only exists when open.
    assert!(view.contains("id=\"terms-toggle\""));
    assert!(view.contains("aria-expanded=\"${open}\""));
    assert!(view.contains("aria-controls=\"terms-panel\""));
    assert!(view.contains("const open = !!w.termsOpen;"));
    assert!(view.contains("${open ? `<div class=\"terms-panel\" id=\"terms-panel\""));
    assert!(view.contains("${termsClauses()}"));
    // One unticked checkbox and a Continue button disabled until it is ticked.
    assert!(view.contains("type=\"checkbox\" id=\"terms-check\" data-change=\"terms-check\" ${w.checked ? 'checked' : ''}"));
    assert!(view.contains("const canContinue = w.checked && !w.busy;"));
    assert!(view.contains("id=\"terms-accept\" data-action=\"terms-accept\" ${canContinue ? '' : 'disabled'}"));
    // Small quiet Exit link and the EN/AR switch on the welcome card.
    assert!(view.contains("id=\"terms-exit\" data-action=\"terms-decline\""));
    assert!(view.contains("btn-link-quiet"));
    assert!(view.contains("${langSwitch('welcome')}"));
    // No language columns: the open terms are in the current language only.
    assert!(!view.contains("lang=\"en\""));
    assert!(!view.contains("lang=\"ar\""));

    // A fresh welcome state starts unticked and collapsed.
    let fresh_start = APP_JS
        .find("function freshWelcomeState(name)")
        .expect("freshWelcomeState is defined");
    let fresh = &APP_JS[fresh_start..fresh_start + 260];
    assert!(fresh.contains("checked: false"));
    assert!(fresh.contains("termsOpen: false"));
    assert!(fresh.contains("photoBusy: false"));
}

#[test]
fn local_profile_is_in_the_sidebar_and_editable_without_an_account() {
    // Sidebar shows the avatar and name and opens the profile dialog.
    let side_start = APP_JS
        .find("function renderSidebar()")
        .expect("renderSidebar is defined");
    let side = &APP_JS[side_start..side_start + 2600];
    assert!(side.contains("id=\"profile-open\""));
    assert!(side.contains("data-action=\"profile-open\""));
    assert!(side.contains("${avatarHtml(name, 'avatar-md')}"));
    assert!(side.contains("profileDisplayName(name)"));
    assert!(side.contains("profile.localHint"));

    // Dialog: edit name, change/remove photo, remove the local profile.
    let modal_start = APP_JS
        .find("function renderProfileModal()")
        .expect("renderProfileModal is defined");
    let modal = &APP_JS[modal_start..modal_start + 4200];
    for required in [
        "id=\"profile-name\"",
        "data-action=\"profile-pick-photo\"",
        "data-action=\"profile-remove-photo\"",
        "data-action=\"profile-remove\"",
        "id=\"profile-save\"",
        "profile.localNote",
        "profile-error",
    ] {
        assert!(modal.contains(required), "profile dialog missing {required}");
    }
    // Actions exist for every control, and Remove profile returns to the
    // sidebar after clearing the picture and the name.
    for action in [
        "'profile-open':",
        "'profile-close':",
        "'profile-save':",
        "'profile-pick-photo':",
        "'profile-remove-photo':",
        "'profile-remove':",
        "function openProfileModal()",
        "function closeProfileModal()",
        "function saveProfile()",
        "function pickProfilePhoto()",
        "function removeProfilePhoto()",
        "function doRemoveProfile(cf)",
        "function refreshLiveAvatar(",
        "function loadAvatar(",
    ] {
        assert!(APP_JS.contains(action), "ui/app.js missing {action}");
    }
    // The dialog note promises local-only storage in both languages.
    for lang in ["en", "ar"] {
        let note = i18n_value(lang, "profile.localNote").expect("local profile note");
        assert!(!note.trim().is_empty());
    }
    assert!(i18n_value("en", "profile.localNote")
        .expect("English local note")
        .contains("only on this PC"));
    // With no custom name the avatar shows the initial of the localized
    // default name (S for "Sorta", س for "سورتا"), not a hard-coded Latin S.
    let avatar_start = APP_JS
        .find("function avatarHtml(name, extraClass = '')")
        .expect("avatarHtml is defined");
    let avatar = &APP_JS[avatar_start..avatar_start + 900];
    assert!(avatar.contains("const shown = profileDisplayName(name);"));
    assert!(avatar.contains("initialsFor(shown)"));

    // The agent is the only side that validates, resizes and stores the photo.
    let pick_start = APP_JS
        .find("async function pickWelcomePhoto()")
        .expect("pickWelcomePhoto is defined");
    let pick = &APP_JS[pick_start..pick_start + 1500];
    assert!(pick.contains("invokeCmd('pick_profile_picture'"));
    assert!(pick.contains("cmd: 'set_profile_picture', path: String(picked)"));
    // The UI asks for a path string from the native dialog; it never reads the
    // file itself (no Fetch/FileReader APIs in the webview).
    for forbidden in ["FileReader", "fetch(", "XMLHttpRequest", "window.__TAURI__.fs"] {
        assert!(!APP_JS.contains(forbidden), "ui/app.js must not use {forbidden}");
    }
    // Factory reset clears the local profile UI state too.
    let reset_start = APP_JS
        .find("async function doFactoryReset(cf)")
        .expect("doFactoryReset is defined");
    let reset = &APP_JS[reset_start..reset_start + 2600];
    assert!(reset.contains("state.profileModal = null;"));
    assert!(reset.contains("state.welcome = freshWelcomeState('');"));
    assert!(reset.contains("state.avatarB64 = null;"));
}

#[test]
fn about_shows_notices_offline_and_hides_empty_supporters() {
    let about_start = APP_JS
        .find("function viewAbout()")
        .expect("viewAbout is defined");
    let about_end = APP_JS[about_start..]
        .find("\n  // -----")
        .map(|offset| about_start + offset)
        .unwrap_or(APP_JS.len());
    let about = &APP_JS[about_start..about_end];

    // Supporters card only when the bundled list has at least one name.
    assert!(about.contains("const supporters = state.notices && Array.isArray(state.notices.supporters) ? state.notices.supporters : [];"));
    assert!(about.contains("supporters.length > 0 ? `<div class=\"form-card card about-docs-card\">"));
    assert!(about.contains("about.supporters.title"));
    assert!(about.contains("<ul class=\"supporters-list\">${supporters.map((name) => `<li><bdi>${esc(name)}</bdi></li>`).join('')}</ul>"));
    // Notices and Cairo license are collapsed <details> with preformatted,
    // escaped, LTR text and a retry state on failure.
    assert!(about.contains("<details class=\"about-docs\">"));
    assert!(about.contains("<pre class=\"notice-text\" dir=\"ltr\" tabindex=\"0\""));
    assert!(about.contains("esc(state.notices.third_party)"));
    assert!(about.contains("esc(state.notices.cairo_license)"));
    assert!(about.contains("about.docs.loading"));
    assert!(about.contains("about.docs.error"));
    assert!(about.contains("id=\"notices-retry\""));
    // The loading/retry path is wired to the read-only notices request.
    assert!(APP_JS.contains("cmd: 'get_notices'"));
    assert!(APP_JS.contains("'notices-retry':"));
}
