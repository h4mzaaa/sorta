/*
 * Sorta UI - plain JavaScript, no framework, no remote content, no build step.
 *
 * Every value shown here comes from the Sorta agent over the local IPC pipe:
 * the page never reads or writes user files, config.toml, state.toml or
 * journal.jsonl. The only bridge is `window.__TAURI__.core.invoke`:
 *
 *   ui_info            fixed metadata (window, protocol version)
 *   agent_request      one typed Request forwarded to the agent; the agent
 *                      validates every path and owns every state change
 *   pick_folder        native folder picker (returns a path string only)
 *   pick_rules_file    native open/save dialog for rules files
 *   pick_profile_picture  native picture picker (returns a path string only;
 *                      the agent validates, resizes and stores the picture)
 *   open_source_code   opens the official repository (fixed URL)
 *   quit_app           exits this window (Exit on the welcome screen)
 *
 * Markup has no inline styles and no inline handlers so it runs under the
 * strict CSP in index.html. Stored data (file names, paths, rule names) is
 * always escaped and isolated with <bdi dir="ltr"> where it is a path or
 * another LTR value; UI strings are localized and follow the page direction.
 */
'use strict';

(() => {
  // -------------------------------------------------------------------------
  // Small helpers
  // -------------------------------------------------------------------------

  // LTR isolate (U+2066 ... U+2069) for plain-text contexts such as aria-label
  // and title attributes. In markup, <bdi dir="ltr"> is the equivalent isolate.
  const isoLtr = (value) => `\u2066${value}\u2069`;

  const ESCAPES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  const esc = (value) => String(value === null || value === undefined ? '' : value).replace(/[&<>"']/g, (ch) => ESCAPES[ch]);

  // <bdi dir="ltr"> is an HTML LTR bidi isolate: stored strings, file names,
  // paths and values such as "8.4 MB" are shown unchanged and never reordered.
  const bdi = (value) => `<bdi dir="ltr" class="ltr">${esc(value)}</bdi>`;
  const num = (value) => `<bdi dir="ltr" class="ltr">${esc(value)}</bdi>`;

  // Lucide icon span (bundled static SVG mask; see icons.css).
  const icon = (name, extra = '') => `<span class="icon icon-${name}${extra ? ` ${extra}` : ''}" aria-hidden="true"></span>`;

  // -------------------------------------------------------------------------
  // Translations (English / Arabic). Values may contain {placeholders} that
  // are filled with ready-made HTML (escaped data or <bdi> isolates).
  // -------------------------------------------------------------------------

  const I18N = {
    en: {
      'brand.tagline': 'Folder organizer',
      'nav.primary': 'Main navigation',
      'nav.secondary': 'More',
      'nav.dashboard': 'Dashboard',
      'nav.rules': 'Rules',
      'nav.cleanup': 'Cleanup',
      'nav.logs': 'Logs',
      'nav.settings': 'Settings',
      'nav.about': 'About',
      'lang.group': 'Language',
      'lang.short.en': 'EN',
      'lang.short.ar': 'العربية',
      'theme.group': 'Theme',
      'theme.amber': 'Amber',
      'theme.teal': 'Teal',

      'common.cancel': 'Cancel',
      'common.close': 'Close',
      'common.save': 'Save',
      'common.discard': 'Discard',
      'common.delete': 'Delete',
      'common.edit': 'Edit',
      'common.tryAgain': 'Try again',
      'common.saving': 'Saving…',
      'common.working': 'Working…',

      'err.lead.agent_unavailable': 'The Sorta agent is not reachable.',
      'err.lead.transport': 'The Sorta agent sent an unreadable reply.',
      'err.lead.internal': 'Something went wrong inside Sorta.',
      'err.lead.bad_request': 'The request was not valid.',
      'err.lead.not_found': 'That item no longer exists.',
      'err.lead.not_previewed': 'This rule needs a dry-run preview first.',
      'err.lead.eula_required': 'The Terms of Use must be accepted first.',
      'err.lead.validation': 'Sorta rejected these settings.',
      'err.lead.blocked': 'That is not allowed right now.',
      'err.lead.io': 'A file or settings read/write failed.',
      'err.lead.generic': 'Something went wrong.',
      'err.noDetail': 'No further details.',

      'boot.loading': 'Connecting to the Sorta agent…',
      'offline.title': 'The Sorta agent is not running',
      'offline.body': 'This window reads and changes everything through the background agent. It reconnects on its own as soon as the agent is available.',
      'offline.details': 'Details',
      'offline.version': 'Window version {version}',
      'offline.close': 'Close window',

      'welcome.title': 'Welcome to Sorta',
      'welcome.lead': 'Sorta moves files only in folders you choose.',
      'welcome.nameLabel': 'Your name (optional)',
      'welcome.namePlaceholder': 'What should Sorta call you?',
      'welcome.photoOptional': 'Profile photo (optional)',
      'welcome.photoHint': 'PNG or JPG, up to 5 MB. Stored only on this PC.',
      'welcome.agree': 'I agree to the Terms and Privacy notice',
      'welcome.termsToggle': 'Terms and Privacy',
      'welcome.version': 'Version {version}',
      'welcome.continue': 'Continue',
      'welcome.continuing': 'Setting things up…',
      'welcome.exit': 'Exit',
      'welcome.exitAria': 'Exit Sorta',
      'terms.clause.hello': 'Hello, and thank you for trying Sorta. Sorta is free, open-source software under the GNU GPL v3.0 or later. These notes are a plain-language safety notice and your permission for Sorta to work with files; they do not take away any rights the GPL gives you.',
      'terms.clause.permission': 'By continuing, you give Sorta explicit permission to read, move, rename, and recycle files only inside the folders you choose. Sorta never permanently deletes your files.',
      'terms.clause.asIs': 'Sorta is provided "as is", without warranties of any kind. You are responsible for the rules you create and for the file operations they perform. New rules start turned off and need a dry-run preview before you enable them.',
      'terms.clause.liability': "To the maximum extent permitted by applicable law, the developer is not liable for any loss or damage arising from your use of Sorta. Nothing in these terms excludes liability that cannot legally be excluded (such as gross negligence or wilful misconduct) or removes your mandatory consumer rights.",
      'terms.clause.privacy': 'Sorta has no telemetry, analytics, or file uploads; your files stay on your PC. Activity logs are stored locally, limited in size, and can be cleared. The only network use is the optional update check, which shares your IP address and app version with GitHub.',
      'terms.clause.profile': 'Your name and optional profile picture are kept only on this PC: no account, password, server, or upload. Sorta copies, checks, and resizes the picture you pick into its app data folder. Factory reset deletes your local profile.',
      'confirm.decline.title': 'Close Sorta for now?',
      'confirm.decline.body': 'Sorta needs your agreement to the Terms and Privacy notice before it can organize files. This window will close and Sorta will wait in the tray with file operations turned off. You can reopen it anytime from the tray.',
      'confirm.decline.ok': 'Close window',

      'profile.localHint': 'Local profile',
      'profile.editAria': 'Edit your local profile',
      'profile.defaultName': 'Sorta',
      'profile.modalTitle': 'Your profile',
      'profile.localNote': 'Your name and photo are stored only on this PC. Nothing is uploaded - no account, no password, no server.',
      'profile.nameLabel': 'Your name',
      'profile.namePlaceholder': 'What should Sorta call you?',
      'profile.photoAdd': 'Add photo',
      'profile.photoChange': 'Change photo',
      'profile.photoRemove': 'Remove photo',
      'profile.remove': 'Remove profile',
      'profile.removeConfirmTitle': 'Remove your local profile?',
      'profile.removeConfirmBody': 'Your name and profile photo will be deleted from this PC. Your rules and settings stay as they are.',
      'profile.removeConfirmOk': 'Remove profile',
      'profile.pickTitle': 'Choose a profile photo',
      'profile.nameTooLong': 'Please keep your name to 40 characters or fewer.',
      'profile.photoError': 'That picture could not be used. Choose a PNG or JPG image, up to 5 MB.',
      'toast.profileNameSaved': 'Profile saved.',
      'toast.profileRemoved': 'Local profile removed.',
      'toast.profilePhotoUpdated': 'Profile photo updated.',
      'toast.profilePhotoRemoved': 'Profile photo removed.',

      'onboard.title': 'Welcome to Sorta',
      'onboard.intro': 'Pick starter rules - they start disabled, and you can change everything later.',
      'onboard.selected': '{n} of {total} selected',
      'onboard.finish': 'Add selected rules',
      'onboard.finishBusy': 'Adding…',
      'onboard.skip': 'Skip for now',
      'onboard.added': 'Starter rules added - all disabled. Preview a rule, then enable it.',
      'onboard.error': 'Some starter rules could not be added.',

      'safe.title': 'Safe mode',
      'safe.body': 'Sorta recovered your settings from the last good backup because config.toml was damaged. A copy of the damaged file was kept. File operations stay paused until you review your settings and resume.',
      'safe.resume': 'I reviewed my settings - resume',
      'toast.safeResumed': 'Safe mode is off. Watching resumed.',

      'top.lastMoved': 'Moved {file}',
      'top.nothingYet': 'Nothing organized yet',
      'top.conflict': 'Conflict',
      'top.conflictTitle': 'Non-fatal conflict',
      'top.conflictNote': 'Sorta kept going and left the affected file untouched.',
      'top.dryRun': 'Dry run',
      'top.update': 'Update {version}',
      'top.updateAria': 'Update available: version {version}. Open Settings.',

      'dash.title': 'Dashboard',
      'dash.subtitle': 'A calm overview of your watched folders and recent activity.',
      'status.watching': 'Watching',
      'status.paused': 'Paused',
      'btn.pause': 'Pause',
      'btn.resume': 'Resume',

      'stat.moved.label': 'Moved today',
      'stat.moved.sub.none': 'No watched folders yet',
      'stat.moved.sub.one': 'Across 1 watched folder',
      'stat.moved.sub.many': 'Across {n} watched folders',
      'stat.rules.label': 'Active rules',
      'stat.rules.value': '{enabled} of {total}',
      'stat.rules.sub.preview.one': '{n} rule needs a dry-run preview',
      'stat.rules.sub.preview.two': '{n} rules need a dry-run preview',
      'stat.rules.sub.preview.many': '{n} rules need a dry-run preview',
      'stat.rules.sub.off.one': '{n} rule is turned off',
      'stat.rules.sub.off.two': '{n} rules are turned off',
      'stat.rules.sub.off.many': '{n} rules are turned off',
      'stat.rules.sub.allOn': 'Every rule is running',
      'stat.rules.sub.none': 'No rules yet',
      'stat.space.label': 'Space recycled this month',
      'stat.space.sub': 'Freed once the Recycle Bin is emptied',

      'folders.title': 'Watched folders',
      'folders.count.one': '1 folder',
      'folders.count.many': '{n} folders',
      'folder.watching': 'Watching',
      'folder.paused': 'Paused',
      'folder.rules.zero': 'No rules yet',
      'folder.rules.one': '{n} rule',
      'folder.rules.two': '{n} rules',
      'folder.rules.many': '{n} rules',
      'folders.emptyTitle': 'No watched folders yet',
      'folders.emptyBody': 'An enabled rule that has passed its dry-run preview adds its source folder here.',
      'folders.emptyAction': 'View rules',

      'activity.title': 'Recent activity',
      'activity.hint': 'Undo available for the last 50 actions',
      'activity.undo': 'Undo',
      'activity.undoAria': 'Undo moving {file}',
      'activity.undoTopAria': 'Undo the last move',
      'activity.emptyTitle': 'No recent activity',
      'activity.emptyBody': 'When Sorta moves a file, it shows up here with a one-click Undo.',
      'activity.emptyAction': 'View rules',

      'rules.title': 'Rules',
      'rules.subtitle': 'Rules run from top to bottom. The first match wins.',
      'rules.count': '{enabled} of {total} enabled',
      'rules.new': 'New rule',
      'rules.info': 'New rules start disabled and need a dry-run preview before they can be enabled.',
      'rules.conflict': '{first} and {second} both match {ext} files. The {second} rule never receives them because the first match wins.',
      'rules.conflictAll': 'every file',
      'rules.conflictMore': '+{n} more',
      'rules.status.active': 'Active',
      'rules.status.disabled': 'Disabled',
      'rules.status.needsPreview': 'Needs preview',
      'rules.toggleAria': '{name}: enabled',
      'rules.expandShow': 'Show details',
      'rules.expandHide': 'Hide details',
      'rules.detail.matches': 'Matches',
      'rules.detail.destination': 'Destination',
      'rules.detail.duplicates': 'Duplicates',
      'rules.pattern.contains': 'Contains',
      'rules.pattern.startsWith': 'Starts with',
      'rules.pattern.endsWith': 'Ends with',
      'rules.match.any': 'Any file',
      'rules.subfolders': 'Month subfolders',
      'rules.subfolders.on': 'On ({pattern})',
      'rules.subfolders.off': 'Off',
      'rules.recursive': 'Watch subfolders',
      'rules.recursive.on': 'On',
      'rules.recursive.off': 'Off',
      'rules.dryRun': 'Dry-run',
      'rules.dryRun.on': 'On',
      'rules.dryRun.off': 'Off',
      'rules.dup.skip': 'Skip',
      'rules.dup.move': 'Move to {folder}',
      'rules.dup.recycle': 'Recycle incoming copy',
      'rules.preview': 'Preview',
      'rules.previewing': 'Previewing…',
      'rules.previewAria': 'Preview {name} (dry-run)',
      'rules.edit': 'Edit',
      'rules.editAria': 'Edit {name}',
      'rules.delete': 'Delete',
      'rules.deleteAria': 'Delete {name}',
      'rules.moveUp': 'Move up',
      'rules.moveDown': 'Move down',
      'rules.moveUpAria': 'Move {name} up',
      'rules.moveDownAria': 'Move {name} down',
      'rules.dragAria': 'Drag to reorder {name}',
      'rules.emptyTitle': 'No rules yet',
      'rules.emptyBody': 'Create a rule, preview what it would match, then enable it. Sorta only touches files that match an enabled rule.',
      'rules.restore': 'Restore starter rules',
      'rules.preview.title': 'Preview result',
      'rules.preview.summary': 'Scanned {scanned}: {planned} would move, {skipped} left alone.',
      'rules.preview.note': 'This preview is read-only. Nothing was moved.',
      'rules.preview.dryRunLive': 'Live runs of this rule are currently dry-run.',
      'rules.preview.planned': 'Planned moves',
      'rules.preview.skipped': 'Left alone',
      'rules.preview.more': '+{n} more',
      'rules.preview.none': 'Nothing to move in this preview.',
      'rules.preview.autoRenamed': 'auto-renamed',
      'rules.preview.errorTitle': 'Preview failed',
      'plan.move': 'Move',
      'plan.move_duplicate': 'Move to _Duplicates',
      'plan.skip_duplicate': 'Duplicate - left in place',
      'plan.recycle_duplicate': 'Duplicate - recycle incoming copy',
      'toast.previewDone': 'Dry-run: {n} matching files would move to {dest}.',
      'toast.previewUnlocked': 'Dry-run: {n} matching files would move to {dest}. This rule is ready to enable now.',
      'toast.previewNone': 'Dry-run finished: no matching files right now.',
      'toast.previewNoneUnlocked': 'Dry-run finished: no matching files right now. The rule is ready to enable for future files.',

      'editor.newTitle': 'New rule',
      'editor.editTitle': 'Edit rule',
      'editor.name': 'Rule name',
      'editor.namePlaceholder': 'e.g. Invoices',
      'editor.source': 'Source folder',
      'editor.destination': 'Destination folder',
      'editor.browse': 'Browse…',
      'editor.browseTitle': 'Choose a folder',
      'editor.extensions': 'Extensions',
      'editor.extPlaceholder': 'jpg, png, pdf',
      'editor.extHint': 'Separate with commas. Leave empty to match any extension.',
      'editor.patterns': 'Filename patterns',
      'editor.patternsHint': 'Optional. Every pattern must match the file name (case-insensitive).',
      'editor.patternAdd': 'Add pattern',
      'editor.patternRemove': 'Remove pattern',
      'editor.patternPlaceholder': 'e.g. invoice',
      'editor.dup': 'Duplicates',
      'editor.dup.skip': 'Skip - leave the incoming copy in place',
      'editor.dup.move': 'Move to _Duplicates',
      'editor.dup.recycle': 'Recycle the incoming copy',
      'editor.opt.recursive': 'Watch subfolders',
      'editor.opt.subfolders': 'Create YYYY/MM month subfolders',
      'editor.opt.dryRun': 'Dry run this rule (plan only, never touch files)',
      'editor.note': 'New rules start disabled. Preview the rule with a dry run, then enable it.',
      'editor.noteEdit': 'Changing paths, extensions, patterns or options disables the rule and requires a new preview.',
      'editor.create': 'Create rule',
      'editor.save': 'Save changes',
      'editor.err.name': 'Enter a name for the rule.',
      'editor.err.source': 'Choose a source folder.',
      'editor.err.destination': 'Choose a destination folder.',
      'editor.err.ext': 'Extensions must look like jpg or 7z (letters, digits, + or -), separated by commas.',
      'editor.err.pattern': 'Enter text for each filename pattern, or remove the empty row.',
      'toast.ruleCreated': 'Rule created. Preview it, then enable it.',
      'toast.ruleSaved': 'Rule saved.',
      'toast.ruleSavedNeedsPreview': 'Rule saved. It was disabled because its paths or patterns changed - preview it again before enabling.',
      'toast.needsPreview': 'Run a preview before enabling this rule.',
      'toast.ruleEnabled': 'Rule enabled. Its source folder is now watched.',
      'toast.ruleDisabled': 'Rule turned off.',
      'toast.ruleDeleted': 'Rule deleted.',
      'toast.restored': 'Starter rules restored - all disabled. Preview each one before enabling.',
      'toast.restoredNone': 'Starter rules are already in your list.',
      'confirm.deleteRule.title': 'Delete this rule?',
      'confirm.deleteRule.body': 'The rule “{name}” will be removed. Files it already organized stay where they are.',
      'confirm.deleteRule.ok': 'Delete rule',

      'skip.no_matching_rule': 'No enabled rule matches this file',
      'skip.rule_not_previewed': 'The matching rule has not been previewed yet',
      'skip.in_destination': 'Inside a rule destination (loop protection)',
      'skip.protected_path': 'Inside a protected folder',
      'skip.ignored_folder': 'Inside an ignored folder (.git, node_modules, target)',
      'skip.not_found': 'The file no longer exists',
      'skip.not_a_file': 'Not a regular file',
      'skip.hidden': 'Hidden file',
      'skip.system': 'System file',
      'skip.reparse_point': 'Link or junction (reparse point)',
      'skip.cloud_placeholder': 'Cloud placeholder that is not downloaded',
      'skip.link_file': 'Shortcut (.lnk, .url)',
      'skip.system_file': 'System-managed file (desktop.ini, thumbs.db)',
      'skip.partial_download': 'Still downloading or being written',
      'skip.locked': 'Open in another app or locked',
      'skip.unstable': 'Kept changing while being checked',
      'skip.recycle_unavailable': 'Recycle Bin unavailable',
      'skip.unreadable': 'Could not be read',
      'skip.unsafe_rule': 'The rule is unsafe and was not applied',
      'skip.no_free_name': 'No free file name at the destination',
      'skip.eula_not_accepted': 'Terms of Use not accepted',
      'skip.paused': 'Sorta is paused',
      'skip.safe_mode': 'Sorta is in safe mode',

      'cleanup.title': 'Cleanup',
      'cleanup.subtitle': 'Recycle old files from folders you choose. Nothing runs until you preview and confirm.',
      'cleanup.note': 'Cleaned files go to the Recycle Bin. Windows can remove old Recycle Bin items when the bin is full, so restore anything you want to keep.',
      'cleanup.settings.title': 'Cleanup settings',
      'cleanup.auto': 'Automatic cleanup',
      'cleanup.autoHint': 'Runs weekly in the background',
      'cleanup.days': 'Move files older than (days)',
      'cleanup.daysHint': 'Between 7 and 3650 days.',
      'cleanup.daysAria': 'Cleanup age in days',
      'cleanup.folders': 'Folders picked for cleanup',
      'cleanup.foldersHint': 'Cleanup only looks inside these folders.',
      'cleanup.foldersEmpty': 'No cleanup folders yet. Add one to choose where cleanup may run.',
      'cleanup.addFolder': 'Add folder',
      'cleanup.pickTitle': 'Choose a cleanup folder',
      'cleanup.removeFolder': 'Remove {path}',
      'cleanup.unsaved': 'Unsaved changes',
      'cleanup.save': 'Save settings',
      'cleanup.err.days': 'Enter a whole number of days between 7 and 3650.',
      'toast.cleanupSaved': 'Cleanup settings saved.',
      'toast.cleanupDiscarded': 'Cleanup changes discarded.',
      'toast.folderDuplicate': 'That folder is already in the cleanup list.',
      'cleanup.previewCard.title': 'Preview and confirm',
      'cleanup.previewCard.hint': 'Cleanup only runs on settings you have previewed and confirmed.',
      'cleanup.confirmedChip': 'Confirmed',
      'cleanup.needsPreviewChip': 'Needs preview',
      'cleanup.confirmedText': 'These cleanup settings are previewed and confirmed. Cleanup can run when it is due.',
      'cleanup.needsPreviewText': 'Preview cleanup and confirm it before cleanup can run.',
      'cleanup.dueChip': 'Due now',
      'cleanup.savedHint': 'Save or discard your cleanup changes before previewing.',
      'cleanup.noFoldersHint': 'Add and save at least one cleanup folder to preview.',
      'cleanup.previewBtn': 'Preview cleanup',
      'cleanup.previewingBtn': 'Previewing…',
      'cleanup.confirmBtn': 'Confirm cleanup',
      'cleanup.confirmingBtn': 'Confirming…',
      'cleanup.runBtn': 'Run Cleanup Now',
      'cleanup.openBin': 'Open Recycle Bin',
      'cleanup.runDisabledHint': 'Preview and confirm cleanup before running it.',
      'cleanup.runPausedHint': 'Resume watching before running cleanup.',
      'cleanup.preview.title': 'Cleanup preview',
      'cleanup.preview.summary': 'Examined {examined} files: {count} eligible ({size}), {skipped} left alone. Older than {days} days.',
      'cleanup.preview.empty': 'No files in your cleanup folders are old enough to clean right now.',
      'cleanup.preview.items': 'Files to recycle',
      'cleanup.preview.refused': 'Refused folders',
      'cleanup.preview.skipped': 'Left alone',
      'cleanup.preview.bin': 'Recycle Bin space',
      'cleanup.preview.binLine': 'Drive {volume}: {planned} planned, {remaining} still free of {capacity}.',
      'cleanup.preview.lastActivity': 'Last activity {when}',
      'cleanup.preview.more': '+{n} more',
      'refusal.relative': 'Cleanup folders must be absolute paths',
      'refusal.missing': 'The folder does not exist',
      'refusal.not_a_folder': 'The path is not a folder',
      'refusal.protected': 'The folder is inside a protected location',
      'refusal.reparse_point': 'The folder is a link or junction',
      'refusal.hidden_or_system': 'The folder is hidden or a system folder',
      'refusal.ignored_folder': 'Inside an ignored folder (.git, node_modules, target)',
      'refusal.unreadable': 'The folder could not be read',
      'cleanup.skip.locked': 'Open in another app or locked',
      'cleanup.skip.changed': 'Changed during the run',
      'cleanup.skip.unreadable': 'Could not be read',
      'cleanup.skip.bin': 'Recycle Bin unavailable',
      'cleanup.run.title': 'Cleanup run',
      'cleanup.run.blocked': 'Cleanup did not run',
      'cleanup.run.summary': 'Recycled {n} files ({size}). {skipped} left alone, {failed} failed.',
      'cleanup.run.none': 'Cleanup ran, but no files were recycled.',
      'cleanup.run.recycled': 'Sent to the Recycle Bin',
      'cleanup.run.failed': 'Failed',
      'cleanup.run.stage.journal': 'journal step',
      'cleanup.run.stage.recycle': 'recycle step',
      'confirm.runCleanup.title': 'Run cleanup now?',
      'confirm.runCleanup.body': 'Sorta will rescan and send {n} eligible files ({size}) to the Recycle Bin. Windows may remove old Recycle Bin items when it is full, so restore anything you want to keep.',
      'confirm.runCleanup.bodyGeneric': 'Sorta will rescan your cleanup folders and send every eligible file to the Recycle Bin. Windows may remove old Recycle Bin items when it is full, so restore anything you want to keep.',
      'confirm.runCleanup.ok': 'Run cleanup',
      'toast.cleanupConfirmed': 'Cleanup settings confirmed. You can run cleanup now.',
      'toast.cleanupPreviewEmpty': 'Preview finished: nothing is old enough to clean right now.',
      'toast.cleanupRan': 'Cleaned {n} files ({size}).',
      'toast.cleanupRanFailed': 'Cleaned {n} files ({size}); {failed} failed. See the report below.',
      'toast.cleanupRanNone': 'Cleanup finished. No files needed cleaning.',
      'toast.cleanupBlocked': 'Cleanup was blocked: {reason}',
      'toast.cleanupStale': 'This preview is out of date. Preview cleanup again.',

      'logs.title': 'Logs',
      'logs.subtitle': 'Every move, rename and cleanup, newest first. Undo is available for the last 50 actions.',
      'logs.count.one': '1 entry',
      'logs.count.many': '{n} entries',
      'logs.emptyTitle': 'No activity yet',
      'logs.emptyBody': 'Moves, renames and cleanups appear here as soon as Sorta performs them.',
      'log.kind.moved': 'Moved',
      'log.kind.recycled': 'Recycled',
      'log.kind.renamed': 'Renamed',
      'log.kind.cleanup': 'Cleanup',
      'log.kind.duplicate': 'Duplicate',
      'log.kind.info': 'Info',
      'log.infoLabel': 'Sorta',

      'settings.title': 'Settings',
      'settings.subtitle': 'Preferences, rules files, updates and maintenance.',
      'settings.appearance.title': 'Appearance & language',
      'settings.languageHint': 'Interface language. English and Arabic are both complete.',
      'settings.themeHint': 'Both themes are free and switch instantly.',
      'settings.behaviour.title': 'Behaviour',
      'settings.quiet': 'Quiet mode',
      'settings.quietHint': 'Silence notifications while files are organized',
      'settings.dryRun': 'Global dry run',
      'settings.dryRunHint': 'Every rule only plans its moves; no file is touched. Shortcut: Ctrl+T',
      'settings.autoStart': 'Start with Windows',
      'settings.autoStartHint': 'Launch Sorta automatically at sign-in',
      'toast.quietOn': 'Quiet mode on.',
      'toast.quietOff': 'Quiet mode off.',
      'toast.dryRunOn': 'Global dry run is on: rules only plan moves, no file is touched.',
      'toast.dryRunOff': 'Global dry run is off: enabled rules move files again.',
      'toast.autoStartOn': 'Sorta will start with Windows.',
      'toast.autoStartOff': 'Sorta will no longer start with Windows.',
      'toast.autoStartStillOff': 'Windows reported that Start with Windows is still off.',
      'toast.autoStartStillOn': 'Windows reported that Start with Windows is still on.',
      'toast.paused': 'Watching paused. New files stay where they are.',
      'toast.resumed': 'Watching resumed.',
      'settings.rulesFiles.title': 'Rules files',
      'settings.rulesFiles.hint': 'Back up your rules or move them to another PC. Imported rules arrive disabled and need a preview.',
      'settings.import': 'Import rules',
      'settings.export': 'Export rules',
      'settings.importPick': 'Choose a rules file to import',
      'settings.exportPick': 'Choose where to save the rules file',
      'settings.importedLine': 'Imported {n} rules (disabled, preview required):',
      'settings.rejectedLine': 'Not imported ({n}):',
      'settings.exportedLine': 'Exported {n} rules to {path}.',
      'toast.imported': 'Imported {n} rules. They start disabled and need a preview.',
      'toast.importedPartial': 'Imported {n} rules; {r} were rejected. Imported rules start disabled.',
      'toast.importNone': 'No rules were imported. See the reasons below.',
      'toast.exported': 'Exported {n} rules to {path}.',
      'settings.updates.title': 'Updates',
      'settings.updates.toggle': 'Check for updates automatically',
      'settings.updates.toggleHint': 'Off by default. Checks GitHub Releases only and never downloads or installs anything by itself. A check reveals your IP address and app version to GitHub.',
      'settings.updates.check': 'Check for updates',
      'settings.updates.checking': 'Checking…',
      'settings.updates.offHint': 'Turn on update checks to check now.',
      'updates.disabled': 'Update checks are turned off. Nothing was contacted.',
      'updates.availableTitle': 'Update available: Sorta {version}',
      'updates.upToDate': 'You are on the latest version (Sorta {version}).',
      'updates.skipped': 'Version {version} was skipped. You will not be reminded about it again.',
      'updates.failed': 'Could not check for updates.',
      'updates.openRelease': 'Open release page',
      'updates.skip': 'Skip this version',
      'updates.pending': 'A newer release is waiting on the Releases page.',
      'toast.updateEnabled': 'Update checks are on. Sorta will check GitHub Releases in the background.',
      'toast.updateDisabled': 'Update checks are off.',
      'toast.updateSkipped': 'You will not be reminded about version {version} again.',
      'settings.shortcuts.title': 'Keyboard shortcuts',
      'settings.shortcuts.pause': 'Pause or resume watching',
      'settings.shortcuts.dryRun': 'Toggle global dry run',
      'settings.shortcuts.esc': 'Close the open dialog or popover',
      'settings.shortcuts.tab': 'Move between controls',
      'settings.shortcuts.note': 'Shortcuts with Ctrl work while the Sorta window is focused and you are not typing in a field.',
      'settings.maintenance.title': 'Data & maintenance',
      'settings.appFolder': 'Sorta app folder',
      'settings.appFolderHint': 'Settings, activity data and the journal live here.',
      'settings.openFolder': 'Open Sorta folder',
      'settings.factory': 'Factory reset',
      'settings.factoryHint': 'Reset all settings and rules to defaults and delete your local profile. Your files are never touched.',
      'settings.factoryBtn': 'Factory reset',
      'confirm.factory.title': 'Reset Sorta to factory defaults?',
      'confirm.factory.body': 'All settings and rules return to their defaults, activity logs and statistics are cleared, Start with Windows is turned off, your local profile (name and photo) is deleted, and you will be asked to accept the Terms of Use again. Your files are never touched.',
      'confirm.factory.ok': 'Reset everything',
      'toast.factoryDone': 'Sorta was reset to factory defaults.',

      'about.title': 'About Sorta',
      'about.subtitle': 'A lightweight, local folder auto-organizer for Windows.',
      'about.tagline': 'Lightweight folder auto-organizer for Windows',
      'about.version': 'Version {version}',
      'about.privacyBadge': '100% local - your files never leave your PC',
      'about.source.title': 'Source code',
      'about.source.body': 'Sorta is free software under the GNU GPL v3.0 or later. The complete source code is published on GitHub so anyone can inspect, build and share it.',
      'about.source.open': 'Open source code',
      'about.support': 'Support the project',
      'about.supportBody': 'Sorta is free and has no paid tier. If it saves you time, you can support its development using the donation link configured by the author.',
      'about.license.title': 'License',
      'about.license.body': 'Sorta is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.',
      'about.license.urlLabel': 'License text',
      'about.privacy.title': 'Privacy',
      'about.privacy.body': 'No telemetry, no analytics and no file uploads. Everything Sorta does stays on this PC. Your name and optional profile photo are stored locally and deleted by Factory reset. The only network use is the optional update check, which shares your IP address and app version with GitHub.',
      'about.terms.title': 'Terms of Use',
      'about.terms.accepted': 'Terms version {version} accepted on {date}.',
      'about.terms.pending': 'The Terms of Use have not been accepted yet.',
      'about.components.title': 'Open-source components',
      'about.components.body': 'Built with Tauri 2 (MIT / Apache-2.0), Rust crates, the Cairo font (SIL OFL 1.1) and Lucide icons (ISC). The bundled third-party notices and Cairo license are shown below.',
      'about.supporters.title': 'Supporters',
      'about.supporters.body': 'Thank you to the people who chose to support Sorta. Names appear only with consent, pseudonyms are welcome, and anyone can ask to be removed in the next release.',
      'about.docs.title': 'Third-party notices & font license',
      'about.docs.thirdParty': 'Third-party notices',
      'about.docs.cairo': 'Cairo font license (SIL OFL 1.1)',
      'about.docs.loading': 'Loading notices…',
      'about.docs.error': 'The notices could not be loaded.',

      'toast.undo.restored': 'Undone - restored to {path}.',
      'toast.undo.restoredRenamed': 'Undone - the original name was taken, so the file was restored as {path}.',
      'toast.undo.changed': 'Not undone: the file at {path} changed after Sorta moved it.',
      'toast.undo.gone': 'Not undone: the file at {path} is no longer there.',
      'toast.undo.notUndoable': 'This action cannot be undone.',
      'toast.undo.blocked': 'Undo is not allowed right now.',
      'toast.undo.failed': 'Undo failed.',
      'toast.undo.unknown': 'Undo finished with an unknown result.',

      'time.justNow': 'just now',
      'time.min.one': '1 min ago',
      'time.min.many': '{n} min ago',
      'time.hr.one': '1 hr ago',
      'time.hr.many': '{n} hr ago',
      'time.yesterday': 'Yesterday',
      'time.day.one': '1 day ago',
      'time.day.many': '{n} days ago',
    },

    ar: {
      'brand.tagline': 'منظّم المجلدات',
      'nav.primary': 'التنقل الرئيسي',
      'nav.secondary': 'خيارات إضافية',
      'nav.dashboard': 'لوحة التحكم',
      'nav.rules': 'القواعد',
      'nav.cleanup': 'التنظيف',
      'nav.logs': 'السجل',
      'nav.settings': 'الإعدادات',
      'nav.about': 'حول',
      'lang.group': 'اللغة',
      'lang.short.en': 'EN',
      'lang.short.ar': 'العربية',
      'theme.group': 'سمة الألوان',
      'theme.amber': 'كهرماني',
      'theme.teal': 'تركوازي',

      'common.cancel': 'إلغاء',
      'common.close': 'إغلاق',
      'common.save': 'حفظ',
      'common.discard': 'تجاهل',
      'common.delete': 'حذف',
      'common.edit': 'تعديل',
      'common.tryAgain': 'إعادة المحاولة',
      'common.saving': 'جارٍ الحفظ…',
      'common.working': 'جارٍ التنفيذ…',

      'err.lead.agent_unavailable': 'تعذّر الوصول إلى وكيل سورتا.',
      'err.lead.transport': 'أرسل وكيل سورتا ردًّا غير مقروء.',
      'err.lead.internal': 'حدث خطأ داخلي في سورتا.',
      'err.lead.bad_request': 'كان الطلب غير صالح.',
      'err.lead.not_found': 'لم يعد هذا العنصر موجودًا.',
      'err.lead.not_previewed': 'تحتاج هذه القاعدة إلى معاينة (تشغيل تجريبي) أولًا.',
      'err.lead.eula_required': 'يجب قبول شروط الاستخدام أولًا.',
      'err.lead.validation': 'رفضت سورتا هذه الإعدادات.',
      'err.lead.blocked': 'هذا الإجراء غير مسموح به الآن.',
      'err.lead.io': 'فشلت قراءة أو كتابة ملف أو الإعدادات.',
      'err.lead.generic': 'حدث خطأ ما.',
      'err.noDetail': 'لا توجد تفاصيل إضافية.',

      'boot.loading': 'جارٍ الاتصال بوكيل سورتا…',
      'offline.title': 'وكيل سورتا لا يعمل',
      'offline.body': 'تقرأ هذه النافذة كل شيء وتغيّره عبر الوكيل العامل في الخلفية. ستُعيد الاتصال تلقائيًا فور توفّر الوكيل.',
      'offline.details': 'التفاصيل',
      'offline.version': 'إصدار النافذة {version}',
      'offline.close': 'إغلاق النافذة',

      'welcome.title': 'مرحبًا بك في سورتا',
      'welcome.lead': 'تنقل سورتا الملفات فقط داخل المجلدات التي تختارها.',
      'welcome.nameLabel': 'اسمك (اختياري)',
      'welcome.namePlaceholder': 'بماذا تحب أن تناديك سورتا؟',
      'welcome.photoOptional': 'صورة الملف الشخصي (اختيارية)',
      'welcome.photoHint': 'صورة PNG أو JPG بحجم أقصى 5 ميغابايت. تُحفظ على هذا الجهاز فقط.',
      'welcome.agree': 'أوافق على الشروط وإشعار الخصوصية',
      'welcome.termsToggle': 'الشروط والخصوصية',
      'welcome.version': 'الإصدار {version}',
      'welcome.continue': 'متابعة',
      'welcome.continuing': 'جارٍ تجهيز كل شيء…',
      'welcome.exit': 'خروج',
      'welcome.exitAria': 'الخروج من سورتا',
      'terms.clause.hello': 'مرحبًا بك، وشكرًا لتجربة سورتا. سورتا برنامج حر ومفتوح المصدر بموجب رخصة GNU GPL الإصدار 3.0 أو أي إصدار لاحق. هذه الملاحظات إشعار سلامة بلغة واضحة وإذن منك لسورتا بالتعامل مع الملفات؛ وهي لا تسلبك أي حق تمنحه لك الرخصة.',
      'terms.clause.permission': 'بمتابعتك، تمنح سورتا إذنًا صريحًا بقراءة ونقل وإعادة تسمية وإعادة تدوير الملفات داخل المجلدات التي تختارها فقط. ولا تحذف سورتا ملفاتك نهائيًا أبدًا.',
      'terms.clause.asIs': 'تُقدَّم سورتا «كما هي» دون أي ضمانات من أي نوع. أنت المسؤول عن القواعد التي تنشئها وعن عمليات الملفات التي تنفّذها. تبدأ القواعد الجديدة متوقفة وتحتاج إلى معاينة (تشغيل تجريبي) قبل تفعيلها.',
      'terms.clause.liability': 'إلى أقصى حد يسمح به القانون الواجب التطبيق، لا يتحمّل المطوّر المسؤولية عن أي خسارة أو ضرر ينشأ عن استخدامك لسورتا. ولا شيء في هذه الشروط يستبعد مسؤولية لا يمكن استبعادها قانونًا (مثل الإهمال الجسيم أو سوء السلوك المتعمد) أو يزيل حقوقك الإلزامية كمستهلك.',
      'terms.clause.privacy': 'لا يوجد في سورتا أي قياس عن بُعد أو تحليلات أو رفع للملفات؛ ملفاتك تبقى على جهازك. تُحفظ سجلات النشاط محليًا وبحجم محدود ويمكن مسحها. الاستخدام الوحيد للشبكة هو فحص التحديثات الاختياري، الذي يشارك عنوان IP الخاص بك وإصدار التطبيق مع GitHub.',
      'terms.clause.profile': 'يُحفظ اسمك وصورتك الاختيارية على هذا الجهاز فقط: بلا حساب ولا كلمة مرور ولا خادم ولا رفع. تنسخ سورتا الصورة التي تختارها وتتحقق منها وتغيّر حجمها داخل مجلد بيانات التطبيق. وتمسح إعادة تعيين المصنع ملفك الشخصي المحلي.',
      'confirm.decline.title': 'إغلاق سورتا الآن؟',
      'confirm.decline.body': 'تحتاج سورتا إلى موافقتك على الشروط وإشعار الخصوصية قبل أن تنظم الملفات. ستُغلق هذه النافذة وستبقى سورتا في شريط النظام مع إيقاف عمليات الملفات. يمكنك إعادة فتحها في أي وقت من شريط النظام.',
      'confirm.decline.ok': 'إغلاق النافذة',

      'profile.localHint': 'ملف شخصي محلي',
      'profile.editAria': 'تعديل ملفك الشخصي المحلي',
      'profile.defaultName': 'سورتا',
      'profile.modalTitle': 'ملفك الشخصي',
      'profile.localNote': 'اسمك وصورتك محفوظان على هذا الجهاز فقط. لا يُرفع أي شيء - بلا حساب ولا كلمة مرور ولا خادم.',
      'profile.nameLabel': 'اسمك',
      'profile.namePlaceholder': 'بماذا تحب أن تناديك سورتا؟',
      'profile.photoAdd': 'إضافة صورة',
      'profile.photoChange': 'تغيير الصورة',
      'profile.photoRemove': 'إزالة الصورة',
      'profile.remove': 'إزالة الملف الشخصي',
      'profile.removeConfirmTitle': 'إزالة ملفك الشخصي المحلي؟',
      'profile.removeConfirmBody': 'سيُحذف اسمك وصورة ملفك الشخصي من هذا الجهاز. ستبقى قواعدك وإعداداتك كما هي.',
      'profile.removeConfirmOk': 'إزالة الملف الشخصي',
      'profile.pickTitle': 'اختر صورة للملف الشخصي',
      'profile.nameTooLong': 'اجعل الاسم 40 حرفًا أو أقل من فضلك.',
      'profile.photoError': 'تعذّر استخدام هذه الصورة. اختر صورة PNG أو JPG بحجم أقصى 5 ميغابايت.',
      'toast.profileNameSaved': 'تم حفظ الملف الشخصي.',
      'toast.profileRemoved': 'تمت إزالة الملف الشخصي المحلي.',
      'toast.profilePhotoUpdated': 'تم تحديث صورة الملف الشخصي.',
      'toast.profilePhotoRemoved': 'تمت إزالة صورة الملف الشخصي.',

      'onboard.title': 'مرحبًا بك في سورتا',
      'onboard.intro': 'اختر قواعد ابتدائية - تبدأ متوقفة، ويمكنك تغيير كل شيء لاحقًا.',
      'onboard.selected': 'المختارة: {n} من {total}',
      'onboard.finish': 'إضافة القواعد المختارة',
      'onboard.finishBusy': 'جارٍ الإضافة…',
      'onboard.skip': 'تخطٍ الآن',
      'onboard.added': 'أُضيفت القواعد الابتدائية - جميعها متوقفة. عاين القاعدة ثم فعّلها.',
      'onboard.error': 'تعذّرت إضافة بعض القواعد الابتدائية.',

      'safe.title': 'الوضع الآمن',
      'safe.body': 'استعادت سورتا إعداداتك من آخر نسخة احتياطية سليمة لأن الملف config.toml كان تالفاً. تم الاحتفاظ بنسخة من الملف التالف. تبقى عمليات الملفات متوقفة حتى تراجع إعداداتك وتستأنف.',
      'safe.resume': 'راجعت إعداداتي - استئناف',
      'toast.safeResumed': 'تم إيقاف الوضع الآمن واستُئنف العمل.',

      'top.lastMoved': 'تم نقل {file}',
      'top.nothingYet': 'لم يتم تنظيم أي شيء بعد',
      'top.conflict': 'تعارض',
      'top.conflictTitle': 'تعارض غير حرج',
      'top.conflictNote': 'تابعت سورتا عملها وتركت الملف المتأثر دون تغيير.',
      'top.dryRun': 'تشغيل تجريبي',
      'top.update': 'تحديث {version}',
      'top.updateAria': 'يتوفر تحديث: الإصدار {version}. افتح الإعدادات.',

      'dash.title': 'لوحة التحكم',
      'dash.subtitle': 'نظرة هادئة على مجلداتك المراقَبة ونشاطك الأخير.',
      'status.watching': 'المراقبة نشطة',
      'status.paused': 'متوقف مؤقتًا',
      'btn.pause': 'إيقاف مؤقت',
      'btn.resume': 'استئناف',

      'stat.moved.label': 'نُقلت اليوم',
      'stat.moved.sub.none': 'لا توجد مجلدات مراقَبة بعد',
      'stat.moved.sub.one': 'عبر مجلد واحد مراقَب',
      'stat.moved.sub.many': 'عبر {n} مجلدات مراقَبة',
      'stat.rules.label': 'قواعد مفعّلة',
      'stat.rules.value': '{enabled} من {total}',
      'stat.rules.sub.preview.one': 'قاعدة واحدة بانتظار المعاينة',
      'stat.rules.sub.preview.two': 'قاعدتان بانتظار المعاينة',
      'stat.rules.sub.preview.many': '{n} قواعد بانتظار المعاينة',
      'stat.rules.sub.off.one': 'قاعدة واحدة متوقفة',
      'stat.rules.sub.off.two': 'قاعدتان متوقفتان',
      'stat.rules.sub.off.many': '{n} قواعد متوقفة',
      'stat.rules.sub.allOn': 'جميع القواعد تعمل',
      'stat.rules.sub.none': 'لم تُنشأ قواعد بعد',
      'stat.space.label': 'المساحة المستعادة هذا الشهر',
      'stat.space.sub': 'تُحرَّر بعد إفراغ سلة المحذوفات',

      'folders.title': 'المجلدات المراقَبة',
      'folders.count.one': 'مجلد واحد',
      'folders.count.many': '{n} مجلدات',
      'folder.watching': 'مراقَبة',
      'folder.paused': 'متوقفة',
      'folder.rules.zero': 'لا قواعد بعد',
      'folder.rules.one': 'قاعدة واحدة',
      'folder.rules.two': 'قاعدتان',
      'folder.rules.many': '{n} قواعد',
      'folders.emptyTitle': 'لا توجد مجلدات مراقَبة بعد',
      'folders.emptyBody': 'تظهر هنا مجلدات المصدر للقواعد المفعّلة التي اجتازت المعاينة (التشغيل التجريبي).',
      'folders.emptyAction': 'عرض القواعد',

      'activity.title': 'النشاط الأخير',
      'activity.hint': 'التراجع متاح لآخر 50 إجراءً',
      'activity.undo': 'تراجع',
      'activity.undoAria': 'التراجع عن نقل {file}',
      'activity.undoTopAria': 'التراجع عن آخر عملية نقل',
      'activity.emptyTitle': 'لا يوجد نشاط حديث',
      'activity.emptyBody': 'عندما ينقل Sorta ملفًا، سيظهر هنا مع زر تراجع بنقرة واحدة.',
      'activity.emptyAction': 'عرض القواعد',

      'rules.title': 'القواعد',
      'rules.subtitle': 'تُطبَّق القواعد من الأعلى إلى الأسفل، والأولوية للقاعدة الأولى المطابقة.',
      'rules.count': 'مفعّلة: {enabled} من {total}',
      'rules.new': 'قاعدة جديدة',
      'rules.info': 'تبدأ القواعد الجديدة متوقفة، وتحتاج إلى معاينة (تشغيل تجريبي) قبل تفعيلها.',
      'rules.conflict': '{first} و{second} تشتركان في مطابقة {ext}، لذا لن تستلم قاعدة {second} أيًّا منها لأن الأولوية للقاعدة الأولى.',
      'rules.conflictAll': 'كل الملفات',
      'rules.conflictMore': '+{n} أخرى',
      'rules.status.active': 'نشطة',
      'rules.status.disabled': 'متوقفة',
      'rules.status.needsPreview': 'تحتاج معاينة',
      'rules.toggleAria': '{name}: مفعّلة',
      'rules.expandShow': 'عرض التفاصيل',
      'rules.expandHide': 'إخفاء التفاصيل',
      'rules.detail.matches': 'المطابقة',
      'rules.detail.destination': 'الوجهة',
      'rules.detail.duplicates': 'المكرّرات',
      'rules.pattern.contains': 'يحتوي على',
      'rules.pattern.startsWith': 'يبدأ بـ',
      'rules.pattern.endsWith': 'ينتهي بـ',
      'rules.match.any': 'أي ملف',
      'rules.subfolders': 'مجلدات الشهر',
      'rules.subfolders.on': 'مفعّلة ({pattern})',
      'rules.subfolders.off': 'متوقفة',
      'rules.recursive': 'مراقبة المجلدات الفرعية',
      'rules.recursive.on': 'مفعّلة',
      'rules.recursive.off': 'متوقفة',
      'rules.dryRun': 'التشغيل التجريبي',
      'rules.dryRun.on': 'مفعّل',
      'rules.dryRun.off': 'متوقف',
      'rules.dup.skip': 'تخطّي',
      'rules.dup.move': 'النقل إلى {folder}',
      'rules.dup.recycle': 'إرسال النسخة الواردة إلى سلة المحذوفات',
      'rules.preview': 'معاينة',
      'rules.previewing': 'جارٍ المعاينة…',
      'rules.previewAria': 'معاينة {name} (تشغيل تجريبي)',
      'rules.edit': 'تعديل',
      'rules.editAria': 'تعديل {name}',
      'rules.delete': 'حذف',
      'rules.deleteAria': 'حذف {name}',
      'rules.moveUp': 'تحريك لأعلى',
      'rules.moveDown': 'تحريك لأسفل',
      'rules.moveUpAria': 'تحريك {name} لأعلى',
      'rules.moveDownAria': 'تحريك {name} لأسفل',
      'rules.dragAria': 'اسحب لإعادة ترتيب {name}',
      'rules.emptyTitle': 'لا توجد قواعد بعد',
      'rules.emptyBody': 'أنشئ قاعدة، وعاين الملفات التي ستطابقها، ثم فعّلها. لا يلمس Sorta إلا الملفات المطابقة لقاعدة مفعّلة.',
      'rules.restore': 'استعادة القواعد الابتدائية',
      'rules.preview.title': 'نتيجة المعاينة',
      'rules.preview.summary': 'فُحص {scanned}: ستُنقل {planned} وتُترك {skipped} دون تغيير.',
      'rules.preview.note': 'هذه المعاينة للقراءة فقط. لم يُنقل أي ملف.',
      'rules.preview.dryRunLive': 'التشغيل الفعلي لهذه القاعدة في الوضع التجريبي حاليًا.',
      'rules.preview.planned': 'العمليات المخططة',
      'rules.preview.skipped': 'تُركت دون تغيير',
      'rules.preview.more': '+{n} أخرى',
      'rules.preview.none': 'لا شيء لنقله في هذه المعاينة.',
      'rules.preview.autoRenamed': 'باسم بديل تلقائي',
      'rules.preview.errorTitle': 'فشلت المعاينة',
      'plan.move': 'نقل',
      'plan.move_duplicate': 'نقل إلى _Duplicates',
      'plan.skip_duplicate': 'مكرر - يُترك في مكانه',
      'plan.recycle_duplicate': 'مكرر - إرسال النسخة الواردة إلى سلة المحذوفات',
      'toast.previewDone': 'التشغيل التجريبي: عدد الملفات المطابقة {n}، وستنتقل إلى {dest}.',
      'toast.previewUnlocked': 'التشغيل التجريبي: عدد الملفات المطابقة {n}، وستنتقل إلى {dest}. القاعدة جاهزة للتفعيل الآن.',
      'toast.previewNone': 'انتهى التشغيل التجريبي: لا توجد ملفات مطابقة حاليًا.',
      'toast.previewNoneUnlocked': 'انتهى التشغيل التجريبي: لا توجد ملفات مطابقة حاليًا. القاعدة جاهزة للتفعيل للملفات المستقبلية.',

      'editor.newTitle': 'قاعدة جديدة',
      'editor.editTitle': 'تعديل القاعدة',
      'editor.name': 'اسم القاعدة',
      'editor.namePlaceholder': 'مثال: الفواتير',
      'editor.source': 'مجلد المصدر',
      'editor.destination': 'مجلد الوجهة',
      'editor.browse': 'استعراض…',
      'editor.browseTitle': 'اختر مجلدًا',
      'editor.extensions': 'الامتدادات',
      'editor.extPlaceholder': 'jpg, png, pdf',
      'editor.extHint': 'افصل بينها بفواصل. اتركها فارغة لمطابقة أي امتداد.',
      'editor.patterns': 'أنماط اسم الملف',
      'editor.patternsHint': 'اختيارية. يجب أن يطابق اسم الملف كل الأنماط (دون تمييز لحالة الأحرف).',
      'editor.patternAdd': 'إضافة نمط',
      'editor.patternRemove': 'إزالة النمط',
      'editor.patternPlaceholder': 'مثال: invoice',
      'editor.dup': 'المكرّرات',
      'editor.dup.skip': 'تخطّي - ترك النسخة الواردة في مكانها',
      'editor.dup.move': 'النقل إلى مجلد _Duplicates',
      'editor.dup.recycle': 'إرسال النسخة الواردة إلى سلة المحذوفات',
      'editor.opt.recursive': 'مراقبة المجلدات الفرعية',
      'editor.opt.subfolders': 'إنشاء مجلدات فرعية YYYY/MM حسب الشهر',
      'editor.opt.dryRun': 'تشغيل تجريبي لهذه القاعدة (تخطيط فقط دون لمس الملفات)',
      'editor.note': 'تبدأ القواعد الجديدة متوقفة. عاين القاعدة بتشغيل تجريبي ثم فعّلها.',
      'editor.noteEdit': 'تغيير المسارات أو الامتدادات أو الأنماط أو الخيارات يوقف القاعدة ويتطلب معاينة جديدة.',
      'editor.create': 'إنشاء القاعدة',
      'editor.save': 'حفظ التعديلات',
      'editor.err.name': 'أدخل اسمًا للقاعدة.',
      'editor.err.source': 'اختر مجلد المصدر.',
      'editor.err.destination': 'اختر مجلد الوجهة.',
      'editor.err.ext': 'يجب أن تكون الامتدادات مثل jpg أو 7z (أحرف وأرقام و+ و-)، مفصولة بفواصل.',
      'editor.err.pattern': 'أدخل نصًّا لكل نمط اسم ملف، أو احذف الصف الفارغ.',
      'toast.ruleCreated': 'أُنشئت القاعدة. عاينها ثم فعّلها.',
      'toast.ruleSaved': 'حُفظت القاعدة.',
      'toast.ruleSavedNeedsPreview': 'حُفظت القاعدة. أُوقفت لأن مساراتها أو أنماطها تغيّرت - عاينها مجددًا قبل تفعيلها.',
      'toast.needsPreview': 'شغّل المعاينة قبل تفعيل هذه القاعدة.',
      'toast.ruleEnabled': 'فُعّلت القاعدة. يُراقَب مجلد مصدرها الآن.',
      'toast.ruleDisabled': 'أُوقفت القاعدة.',
      'toast.ruleDeleted': 'حُذفت القاعدة.',
      'toast.restored': 'أُعيدت القواعد الابتدائية - جميعها متوقفة. عاين كلًّا منها قبل تفعيلها.',
      'toast.restoredNone': 'القواعد الابتدائية موجودة في قائمتك بالفعل.',
      'confirm.deleteRule.title': 'حذف هذه القاعدة؟',
      'confirm.deleteRule.body': 'ستُحذف القاعدة «{name}». تبقى الملفات التي نظّمتها في أماكنها.',
      'confirm.deleteRule.ok': 'حذف القاعدة',

      'skip.no_matching_rule': 'لا توجد قاعدة مفعّلة تطابق هذا الملف',
      'skip.rule_not_previewed': 'القاعدة المطابقة لم تُعايَن بعد',
      'skip.in_destination': 'داخل مجلد وجهة إحدى القواعد (حماية من التكرار)',
      'skip.protected_path': 'داخل مجلد محمي',
      'skip.ignored_folder': 'داخل مجلد مستثنى (.git أو node_modules أو target)',
      'skip.not_found': 'الملف لم يعد موجودًا',
      'skip.not_a_file': 'ليس ملفًا عاديًا',
      'skip.hidden': 'ملف مخفي',
      'skip.system': 'ملف نظام',
      'skip.reparse_point': 'رابط أو نقطة إعادة تحليل (junction)',
      'skip.cloud_placeholder': 'ملف سحابي غير منزَّل بعد',
      'skip.link_file': 'اختصار (.lnk أو .url)',
      'skip.system_file': 'ملف يديره النظام (desktop.ini أو thumbs.db)',
      'skip.partial_download': 'لا يزال قيد التنزيل أو الكتابة',
      'skip.locked': 'مفتوح في تطبيق آخر أو مقفل',
      'skip.unstable': 'استمر في التغيّر أثناء الفحص',
      'skip.recycle_unavailable': 'سلة المحذوفات غير متاحة',
      'skip.unreadable': 'تعذّرت قراءته',
      'skip.unsafe_rule': 'القاعدة غير آمنة ولم تُطبَّق',
      'skip.no_free_name': 'لا يوجد اسم ملف متاح في الوجهة',
      'skip.eula_not_accepted': 'شروط الاستخدام غير مقبولة',
      'skip.paused': 'سورتا متوقفة مؤقتًا',
      'skip.safe_mode': 'سورتا في الوضع الآمن',

      'cleanup.title': 'التنظيف',
      'cleanup.subtitle': 'أرسل الملفات القديمة من مجلدات تختارها إلى سلة المحذوفات. لا شيء يُنفَّذ قبل المعاينة والتأكيد.',
      'cleanup.note': 'تُنقل الملفات التي ينظّفها سورتا إلى سلة المحذوفات. قد يحذف Windows عناصر قديمة من سلة المحذوفات عندما تمتلئ، لذا استعِد أي شيء تريد الاحتفاظ به.',
      'cleanup.settings.title': 'إعدادات التنظيف',
      'cleanup.auto': 'التنظيف التلقائي',
      'cleanup.autoHint': 'يعمل أسبوعيًا في الخلفية',
      'cleanup.days': 'نقل الملفات الأقدم من (أيام)',
      'cleanup.daysHint': 'بين 7 و3650 يومًا.',
      'cleanup.daysAria': 'عمر الملفات بالأيام',
      'cleanup.folders': 'المجلدات المختارة للتنظيف',
      'cleanup.foldersHint': 'لا ينظر التنظيف إلا داخل هذه المجلدات.',
      'cleanup.foldersEmpty': 'لا توجد مجلدات تنظيف بعد. أضف مجلدًا لتحديد المكان الذي يُسمح للتنظيف بالعمل فيه.',
      'cleanup.addFolder': 'إضافة مجلد',
      'cleanup.pickTitle': 'اختر مجلدًا للتنظيف',
      'cleanup.removeFolder': 'إزالة {path}',
      'cleanup.unsaved': 'تغييرات غير محفوظة',
      'cleanup.save': 'حفظ الإعدادات',
      'cleanup.err.days': 'أدخل عددًا صحيحًا من الأيام بين 7 و3650.',
      'toast.cleanupSaved': 'حُفظت إعدادات التنظيف.',
      'toast.cleanupDiscarded': 'أُهملت تغييرات التنظيف.',
      'toast.folderDuplicate': 'هذا المجلد موجود بالفعل في قائمة التنظيف.',
      'cleanup.previewCard.title': 'المعاينة والتأكيد',
      'cleanup.previewCard.hint': 'لا يعمل التنظيف إلا على إعدادات عاينتها وأكّدتها.',
      'cleanup.confirmedChip': 'مؤكَّد',
      'cleanup.needsPreviewChip': 'تحتاج معاينة',
      'cleanup.confirmedText': 'إعدادات التنظيف هذه معايَنة ومؤكَّدة. يمكن للتنظيف أن يعمل عند موعده.',
      'cleanup.needsPreviewText': 'عاين التنظيف وأكّده قبل أن يتمكن من العمل.',
      'cleanup.dueChip': 'مستحق الآن',
      'cleanup.savedHint': 'احفظ تغييرات التنظيف أو أهملها قبل المعاينة.',
      'cleanup.noFoldersHint': 'أضف مجلد تنظيف واحدًا على الأقل واحفظه للمعاينة.',
      'cleanup.previewBtn': 'معاينة التنظيف',
      'cleanup.previewingBtn': 'جارٍ المعاينة…',
      'cleanup.confirmBtn': 'تأكيد التنظيف',
      'cleanup.confirmingBtn': 'جارٍ التأكيد…',
      'cleanup.runBtn': 'تنفيذ التنظيف الآن',
      'cleanup.openBin': 'فتح سلة المحذوفات',
      'cleanup.runDisabledHint': 'عاين التنظيف وأكّده قبل تنفيذه.',
      'cleanup.runPausedHint': 'استأنف المراقبة قبل تنفيذ التنظيف.',
      'cleanup.preview.title': 'معاينة التنظيف',
      'cleanup.preview.summary': 'فُحص {examined} ملفًا: {count} مؤهلة ({size})، و{skipped} تُركت دون تغيير. الأقدم من {days} يومًا.',
      'cleanup.preview.empty': 'لا توجد ملفات في مجلدات التنظيف قديمة بما يكفي لتنظيفها الآن.',
      'cleanup.preview.items': 'ملفات ستُرسل إلى سلة المحذوفات',
      'cleanup.preview.refused': 'مجلدات مرفوضة',
      'cleanup.preview.skipped': 'تُركت دون تغيير',
      'cleanup.preview.bin': 'مساحة سلة المحذوفات',
      'cleanup.preview.binLine': 'القرص {volume}: المخطط {planned}، والمتبقي {remaining} من أصل {capacity}.',
      'cleanup.preview.lastActivity': 'آخر نشاط {when}',
      'cleanup.preview.more': '+{n} أخرى',
      'refusal.relative': 'يجب أن تكون مجلدات التنظيف مسارات مطلقة',
      'refusal.missing': 'المجلد غير موجود',
      'refusal.not_a_folder': 'المسار ليس مجلدًا',
      'refusal.protected': 'المجلد داخل موقع محمي',
      'refusal.reparse_point': 'المجلد رابط أو نقطة إعادة تحليل (junction)',
      'refusal.hidden_or_system': 'المجلد مخفي أو مجلد نظام',
      'refusal.ignored_folder': 'داخل مجلد مستثنى (.git أو node_modules أو target)',
      'refusal.unreadable': 'تعذّرت قراءة المجلد',
      'cleanup.skip.locked': 'مفتوح في تطبيق آخر أو مقفل',
      'cleanup.skip.changed': 'تغيّر أثناء التنفيذ',
      'cleanup.skip.unreadable': 'تعذّرت قراءته',
      'cleanup.skip.bin': 'سلة المحذوفات غير متاحة',
      'cleanup.run.title': 'نتيجة التنظيف',
      'cleanup.run.blocked': 'لم يعمل التنظيف',
      'cleanup.run.summary': 'أُرسل {n} ملفًا ({size}) إلى سلة المحذوفات. تُرك {skipped} دون تغيير وفشل {failed}.',
      'cleanup.run.none': 'عمل التنظيف دون إرسال أي ملف إلى سلة المحذوفات.',
      'cleanup.run.recycled': 'أُرسلت إلى سلة المحذوفات',
      'cleanup.run.failed': 'فشل',
      'cleanup.run.stage.journal': 'خطوة السجل',
      'cleanup.run.stage.recycle': 'خطوة سلة المحذوفات',
      'confirm.runCleanup.title': 'تنفيذ التنظيف الآن؟',
      'confirm.runCleanup.body': 'ستعيد سورتا الفحص وترسل {n} ملفًا مؤهلًا ({size}) إلى سلة المحذوفات. قد يحذف Windows عناصر قديمة من سلة المحذوفات عند امتلائها، لذا استعِد أي شيء تريد الاحتفاظ به.',
      'confirm.runCleanup.bodyGeneric': 'ستعيد سورتا فحص مجلدات التنظيف وترسل كل ملف مؤهل إلى سلة المحذوفات. قد يحذف Windows عناصر قديمة من سلة المحذوفات عند امتلائها، لذا استعِد أي شيء تريد الاحتفاظ به.',
      'confirm.runCleanup.ok': 'تنفيذ التنظيف',
      'toast.cleanupConfirmed': 'تأكيد إعدادات التنظيف. يمكنك تنفيذ التنظيف الآن.',
      'toast.cleanupPreviewEmpty': 'انتهت المعاينة: لا توجد ملفات قديمة بما يكفي لتنظيفها الآن.',
      'toast.cleanupRan': 'تم تنظيف {n} ملف ({size}).',
      'toast.cleanupRanFailed': 'تم تنظيف {n} ملف ({size})؛ وفشل {failed}. راجع التقرير أدناه.',
      'toast.cleanupRanNone': 'انتهى التنظيف. لا توجد ملفات بحاجة إلى تنظيف.',
      'toast.cleanupBlocked': 'تعذّر التنفيذ: {reason}',
      'toast.cleanupStale': 'هذه المعاينة قديمة. عاين التنظيف مجددًا.',

      'logs.title': 'السجل',
      'logs.subtitle': 'كل نقل أو إعادة تسمية أو تنظيف، الأحدث أولًا. التراجع متاح لآخر 50 إجراءً.',
      'logs.count.one': 'إدخال واحد',
      'logs.count.many': '{n} إدخالًا',
      'logs.emptyTitle': 'لا يوجد نشاط بعد',
      'logs.emptyBody': 'تظهر هنا عمليات النقل وإعادة التسمية والتنظيف فور تنفيذها.',
      'log.kind.moved': 'نقل',
      'log.kind.recycled': 'سلة المحذوفات',
      'log.kind.renamed': 'إعادة تسمية',
      'log.kind.cleanup': 'تنظيف',
      'log.kind.duplicate': 'مكرر',
      'log.kind.info': 'معلومة',
      'log.infoLabel': 'سورتا',

      'settings.title': 'الإعدادات',
      'settings.subtitle': 'التفضيلات وملفات القواعد والتحديثات والصيانة.',
      'settings.appearance.title': 'المظهر واللغة',
      'settings.languageHint': 'لغة الواجهة. الإنجليزية والعربية مكتملتان.',
      'settings.themeHint': 'كلتا السمتين مجانية وتُبدَّلان فورًا.',
      'settings.behaviour.title': 'السلوك',
      'settings.quiet': 'الوضع الهادئ',
      'settings.quietHint': 'كتم الإشعارات أثناء تنظيم الملفات',
      'settings.dryRun': 'تشغيل تجريبي شامل',
      'settings.dryRunHint': 'تخطط كل القواعد عملياتها فقط دون لمس أي ملف. الاختصار: Ctrl+T',
      'settings.autoStart': 'التشغيل مع Windows',
      'settings.autoStartHint': 'تشغيل سورتا تلقائيًا عند تسجيل الدخول',
      'toast.quietOn': 'الوضع الهادئ مفعّل.',
      'toast.quietOff': 'الوضع الهادئ متوقف.',
      'toast.dryRunOn': 'التشغيل التجريبي الشامل مفعّل: القواعد تخطط النقل فقط دون لمس أي ملف.',
      'toast.dryRunOff': 'التشغيل التجريبي الشامل متوقف: القواعد المفعّلة تنقل الملفات مجددًا.',
      'toast.autoStartOn': 'ستبدأ سورتا مع Windows.',
      'toast.autoStartOff': 'لن تبدأ سورتا مع Windows بعد الآن.',
      'toast.autoStartStillOff': 'أبلغ Windows أن التشغيل مع Windows ما زال متوقفًا.',
      'toast.autoStartStillOn': 'أبلغ Windows أن التشغيل مع Windows ما زال مفعّلًا.',
      'toast.paused': 'أُوقفت المراقبة مؤقتًا. تبقى الملفات الجديدة في أماكنها.',
      'toast.resumed': 'استُؤنفت المراقبة.',
      'settings.rulesFiles.title': 'ملفات القواعد',
      'settings.rulesFiles.hint': 'انسخ قواعدك احتياطيًا أو انقلها إلى جهاز آخر. تُستورد القواعد متوقفة وتحتاج إلى معاينة.',
      'settings.import': 'استيراد القواعد',
      'settings.export': 'تصدير القواعد',
      'settings.importPick': 'اختر ملف قواعد للاستيراد',
      'settings.exportPick': 'اختر مكان حفظ ملف القواعد',
      'settings.importedLine': 'استُوردت {n} قاعدة (متوقفة وتتطلب معاينة):',
      'settings.rejectedLine': 'لم تُستورد ({n}):',
      'settings.exportedLine': 'صُدّرت {n} قاعدة إلى {path}.',
      'toast.imported': 'استُوردت {n} قاعدة. تبدأ متوقفة وتحتاج إلى معاينة.',
      'toast.importedPartial': 'استُوردت {n} قاعدة ورُفضت {r}. تبدأ المستوردة متوقفة.',
      'toast.importNone': 'لم تُستورد أي قاعدة. راجع الأسباب أدناه.',
      'toast.exported': 'صُدّرت {n} قاعدة إلى {path}.',
      'settings.updates.title': 'التحديثات',
      'settings.updates.toggle': 'التحقق من التحديثات تلقائيًا',
      'settings.updates.toggleHint': 'متوقف افتراضيًا. يتحقق من إصدارات GitHub فقط ولا ينزّل أو يثبّت أي شيء تلقائيًا. يكشف الفحص عنوان IP الخاص بك وإصدار التطبيق لـ GitHub.',
      'settings.updates.check': 'التحقق من التحديثات',
      'settings.updates.checking': 'جارٍ التحقق…',
      'settings.updates.offHint': 'فعّل التحقق من التحديثات لتتمكن من الفحص الآن.',
      'updates.disabled': 'التحقق من التحديثات متوقف. لم يتم الاتصال بأي جهة.',
      'updates.availableTitle': 'تحديث متاح: سورتا {version}',
      'updates.upToDate': 'أنت على الإصدار الأحدث (سورتا {version}).',
      'updates.skipped': 'تم تخطي الإصدار {version}. لن تصلك تذكيرات به مجددًا.',
      'updates.failed': 'تعذّر التحقق من التحديثات.',
      'updates.openRelease': 'فتح صفحة الإصدار',
      'updates.skip': 'تخطي هذا الإصدار',
      'updates.pending': 'يتوفر إصدار أحدث على صفحة الإصدارات.',
      'toast.updateEnabled': 'تم تفعيل التحقق من التحديثات. ستتحقق سورتا من إصدارات GitHub في الخلفية.',
      'toast.updateDisabled': 'تم إيقاف التحقق من التحديثات.',
      'toast.updateSkipped': 'لن تصلك تذكيرات بشأن الإصدار {version} مجددًا.',
      'settings.shortcuts.title': 'اختصارات لوحة المفاتيح',
      'settings.shortcuts.pause': 'إيقاف المراقبة مؤقتًا أو استئنافها',
      'settings.shortcuts.dryRun': 'تبديل التشغيل التجريبي الشامل',
      'settings.shortcuts.esc': 'إغلاق النافذة أو القائمة المفتوحة',
      'settings.shortcuts.tab': 'التنقل بين العناصر',
      'settings.shortcuts.note': 'تعمل الاختصارات مع Ctrl عندما تكون نافذة سورتا في المقدمة ولا تكتب داخل حقل.',
      'settings.maintenance.title': 'البيانات والصيانة',
      'settings.appFolder': 'مجلد بيانات سورتا',
      'settings.appFolderHint': 'تُحفظ هنا الإعدادات وبيانات النشاط والسجل.',
      'settings.openFolder': 'فتح مجلد سورتا',
      'settings.factory': 'إعادة تعيين المصنع',
      'settings.factoryHint': 'إعادة جميع الإعدادات والقواعد إلى الوضع الافتراضي وحذف ملفك الشخصي المحلي. لا تُمس ملفاتك أبدًا.',
      'settings.factoryBtn': 'إعادة تعيين المصنع',
      'confirm.factory.title': 'إعادة سورتا إلى إعدادات المصنع؟',
      'confirm.factory.body': 'تعود جميع الإعدادات والقواعد إلى وضعها الافتراضي، وتُمسح السجلات والإحصاءات، ويُوقف التشغيل مع Windows، ويُحذف ملفك الشخصي المحلي (الاسم والصورة)، وسيُطلب منك قبول شروط الاستخدام مجددًا. لا تُمس ملفاتك أبدًا.',
      'confirm.factory.ok': 'إعادة تعيين الكل',
      'toast.factoryDone': 'أُعيدت سورتا إلى إعدادات المصنع.',

      'about.title': 'حول سورتا',
      'about.subtitle': 'منظّم مجلدات محلي خفيف لنظام Windows.',
      'about.tagline': 'منظّم مجلدات خفيف وسريع لنظام Windows',
      'about.version': 'الإصدار {version}',
      'about.privacyBadge': 'محلي 100% - ملفاتك لا تغادر جهازك أبدًا',
      'about.source.title': 'الشيفرة المصدرية',
      'about.source.body': 'سورتا برنامج حر بموجب رخصة GNU GPL الإصدار 3.0 أو أي إصدار لاحق. الشيفرة المصدرية الكاملة منشورة على GitHub ليتمكن أي شخص من فحصها وبنائها ومشاركتها.',
      'about.source.open': 'فتح الشيفرة المصدرية',
      'about.support': 'ادعم المشروع',
      'about.supportBody': 'سورتا مجاني بلا خطة مدفوعة. إن كان يوفر لك الوقت، يمكنك دعم تطويره عبر رابط التبرع الذي يضبطه المؤلف.',
      'about.license.title': 'الرخصة',
      'about.license.body': 'سورتا برنامج حر: يمكنك إعادة توزيعه و/أو تعديله وفق شروط رخصة GNU العامة للنشر التي تصدرها مؤسسة البرمجيات الحرة، سواء الإصدار 3 من الرخصة أو (حسب اختيارك) أي إصدار لاحق. يُوزَّع على أمل أن يكون مفيدًا، لكن دون أي ضمان، بما في ذلك الضمانات الضمنية لقابلية التسويق أو الملاءمة لغرض معين. راجع رخصة GNU العامة لمزيد من التفاصيل.',
      'about.license.urlLabel': 'نص الرخصة',
      'about.privacy.title': 'الخصوصية',
      'about.privacy.body': 'لا قياس عن بُعد ولا تحليلات ولا رفع ملفات. كل ما تفعله سورتا يبقى على هذا الجهاز. يُحفظ اسمك وصورتك الاختيارية محليًا وتمسحها إعادة تعيين المصنع. الاستخدام الوحيد للشبكة هو فحص التحديثات الاختياري، الذي يشارك عنوان IP الخاص بك وإصدار التطبيق مع GitHub.',
      'about.terms.title': 'شروط الاستخدام',
      'about.terms.accepted': 'تم قبول الشروط الإصدار {version} بتاريخ {date}.',
      'about.terms.pending': 'لم تُقبل شروط الاستخدام بعد.',
      'about.components.title': 'المكوّنات مفتوحة المصدر',
      'about.components.body': 'مبني باستخدام Tauri 2 (رخصة MIT / Apache-2.0)، وحزم Rust، وخط Cairo (رخصة SIL OFL 1.1)، وأيقونات Lucide (رخصة ISC). إشعارات الأطراف الثالثة ورخصة Cairo المضمّنة معروضة أدناه.',
      'about.supporters.title': 'الداعمون',
      'about.supporters.body': 'شكرًا لكل من اختار دعم سورتا. لا تظهر الأسماء إلا بموافقة أصحابها، والأسماء المستعارة مرحّب بها، ويمكن لأي شخص طلب إزالته في الإصدار التالي.',
      'about.docs.title': 'إشعارات الأطراف الثالثة ورخصة الخط',
      'about.docs.thirdParty': 'إشعارات الأطراف الثالثة',
      'about.docs.cairo': 'رخصة خط Cairo (SIL OFL 1.1)',
      'about.docs.loading': 'جارٍ تحميل الإشعارات…',
      'about.docs.error': 'تعذّر تحميل الإشعارات.',

      'toast.undo.restored': 'تم التراجع - أُعيد الملف إلى {path}.',
      'toast.undo.restoredRenamed': 'تم التراجع - كان الاسم الأصلي مستخدمًا، لذا أُعيد الملف باسم {path}.',
      'toast.undo.changed': 'لم يجرِ التراجع: تغيّر الملف في {path} بعد أن نقله سورتا.',
      'toast.undo.gone': 'لم يجرِ التراجع: الملف في {path} لم يعد موجودًا.',
      'toast.undo.notUndoable': 'لا يمكن التراجع عن هذا الإجراء.',
      'toast.undo.blocked': 'التراجع غير مسموح به الآن.',
      'toast.undo.failed': 'فشل التراجع.',
      'toast.undo.unknown': 'انتهى التراجع بنتيجة غير معروفة.',

      'time.justNow': 'الآن',
      'time.min.one': 'منذ دقيقة',
      'time.min.many': 'منذ {n} دقيقة',
      'time.hr.one': 'منذ ساعة',
      'time.hr.many': 'منذ {n} ساعات',
      'time.yesterday': 'أمس',
      'time.day.one': 'منذ يوم',
      'time.day.many': 'منذ {n} أيام',
    },
  };

  // -------------------------------------------------------------------------
  // Localization lookup and formatting
  // -------------------------------------------------------------------------

  function fill(template, vars) {
    return String(template).replace(/\{(\w+)\}/g, (match, key) => (vars && key in vars ? String(vars[key]) : match));
  }

  function t(key, vars) {
    const mine = I18N[state.lang] || I18N.en;
    let template = mine[key];
    if (template === undefined) template = I18N.en[key];
    if (template === undefined) template = key;
    return vars ? fill(template, vars) : template;
  }

  function hasKey(key) {
    return key in (I18N[state.lang] || I18N.en) || key in I18N.en;
  }

  function plural(base, n) {
    const suffix = n === 1 ? 'one' : n === 2 ? 'two' : 'many';
    return `${base}.${suffix}`;
  }

  function oneMany(base, n) {
    return `${base}.${n === 1 ? 'one' : 'many'}`;
  }

  const ERROR_CODES = ['agent_unavailable', 'transport', 'internal', 'bad_request', 'not_found', 'not_previewed', 'eula_required', 'validation', 'blocked', 'io'];

  // Localized lead line plus the agent's own (English) detail, isolated as LTR.
  function errorText(failure) {
    const code = failure && typeof failure.code === 'string' ? failure.code : '';
    const lead = t(`err.lead.${ERROR_CODES.includes(code) ? code : 'generic'}`);
    const message = failure && failure.message ? String(failure.message) : '';
    if (!message) return esc(lead);
    return `${esc(lead)} <bdi dir="ltr" class="err-detail">${esc(message)}</bdi>`;
  }

  // -------------------------------------------------------------------------
  // Constants and state
  // -------------------------------------------------------------------------

  const POLL_MS = 1500;
  const TICK_MS = 500;
  const RECONNECT_MS = 3000;
  const TOAST_MS = 4200;
  const TOAST_WARN_MS = 6500;
  const MAX_TOASTS = 4;
  const FOCUS_EVENT = 'sorta://focus';
  const UNDO_WINDOW = 50;
  const MAX_PROFILE_NAME = 40;
  const LANG_TO_WIRE = { en: 'English', ar: 'Arabic' };
  const PATTERN_TO_WIRE = { contains: 'Contains', startsWith: 'StartsWith', endsWith: 'EndsWith' };
  const IMAGE_EXTS = ['jpg', 'jpeg', 'png', 'gif', 'webp', 'heic', 'heif', 'bmp', 'svg', 'avif', 'tif', 'tiff', 'ico'];
  const ARCHIVE_EXTS = ['zip', 'rar', '7z', 'tar', 'gz', 'bz2', 'xz', 'iso', 'cab'];
  const APP_EXTS = ['exe', 'msi', 'appx', 'msix', 'apxbundle', 'msixbundle', 'apk', 'jar'];

  const state = {
    boot: 'loading', // loading | offline | ready
    offline: { code: '', message: '' },
    info: null,
    snap: null,
    snapJson: '',
    view: 'dashboard',
    lang: 'en',
    theme: 'amber',
    expanded: new Set(),
    editor: null,
    confirm: null,
    onboarding: null,
    // First-run welcome screen state. `name === null` means "not edited yet"
    // and follows config.profile_name; the draft survives language switches.
    welcome: { name: null, checked: false, error: '', busy: false, termsOpen: false, photoBusy: false },
    // Local profile edit dialog: { name, busy, error } or null.
    profileModal: null,
    // Base64 PNG of the stored local profile picture, painted onto a canvas.
    avatarB64: null,
    // Bundled notices for About: { third_party, cairo_license, supporters }.
    notices: null,
    noticesLoading: false,
    noticesError: false,
    popover: null,
    rulePreview: new Map(),
    previewBusy: new Set(),
    cleanupDraft: null,
    cleanupPreview: null,
    cleanupPreviewFor: null,
    cleanupRun: null,
    cleanupBusy: null, // 'save' | 'preview' | 'confirm' | 'run' | 'folders' | null
    cleanupError: null,
    updateBusy: false,
    updateOutcome: null,
    updateError: null,
    importBusy: false,
    importResult: null,
    exportBusy: false,
    exportResult: null,
    busy: 0,
    pendingFocus: null,
    pendingScroll: null,
  };

  let connecting = false;
  let lastAttempt = 0;
  let polling = false;
  let lastPoll = 0;
  let dragState = null;

  // -------------------------------------------------------------------------
  // Formatting helpers
  // -------------------------------------------------------------------------

  function splitBytes(bytes) {
    let n = Number(bytes);
    if (!Number.isFinite(n) || n <= 0) return { value: '0', unit: 'B' };
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    let i = 0;
    while (n >= 1024 && i < units.length - 1) {
      n /= 1024;
      i += 1;
    }
    let text = n.toFixed(i === 0 ? 0 : 1);
    if (text.endsWith('.0')) text = text.slice(0, -2);
    return { value: text, unit: units[i] };
  }

  // Plain-text size for attributes and escaped templates ("8.4 MB").
  function formatBytes(bytes) {
    const parts = splitBytes(bytes);
    return `${parts.value} ${parts.unit}`;
  }

  // Size as localized HTML: LTR isolated number + smaller unit.
  function bytesHtml(bytes) {
    const parts = splitBytes(bytes);
    return `<bdi dir="ltr" class="ltr">${esc(parts.value)} <span class="unit">${esc(parts.unit)}</span></bdi>`;
  }

  // Safe plain-text attribute value. Paths in Arabic UI are wrapped in an LTR
  // isolate (U+2066 ... U+2069) so the bidi algorithm keeps them in order.
  function attr(value) {
    const text = value === null || value === undefined ? '' : String(value);
    return esc(state.lang === 'ar' ? isoLtr(text) : text);
  }

  // Full-path tooltip (title attribute).
  function tip(path) {
    return esc(state.lang === 'ar' ? isoLtr(path || '') : path || '');
  }

  function utcDayStart(nowMs) {
    const d = new Date(nowMs);
    return Math.floor(Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate()) / 1000);
  }

  function utcMonthKey(nowMs) {
    const d = new Date(nowMs);
    return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, '0')}`;
  }

  function shortDate(unix) {
    const d = new Date(Number(unix) * 1000);
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const dd = String(d.getDate()).padStart(2, '0');
    return `${d.getFullYear()}-${mm}-${dd}`;
  }

  function longDate(unix) {
    const n = Number(unix);
    if (!Number.isFinite(n) || n <= 0) return '';
    try {
      const locale = state.lang === 'ar' ? 'ar-u-nu-latn' : 'en-GB';
      return new Intl.DateTimeFormat(locale, { year: 'numeric', month: 'long', day: 'numeric' }).format(new Date(n * 1000));
    } catch (err) {
      return shortDate(n);
    }
  }

  function relTime(unix) {
    const value = Number(unix) || 0;
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - value);
    if (diff < 60) return t('time.justNow');
    const minutes = Math.floor(diff / 60);
    if (minutes < 60) return minutes === 1 ? t('time.min.one') : t('time.min.many', { n: num(minutes) });
    const hours = Math.floor(minutes / 60);
    if (hours < 24) return hours === 1 ? t('time.hr.one') : t('time.hr.many', { n: num(hours) });
    const days = Math.floor(hours / 24);
    if (days === 1) return t('time.yesterday');
    if (days < 14) return t('time.day.many', { n: num(days) });
    return num(shortDate(value));
  }

  // Separators normalised to "/" and lowercased for path comparisons only.
  function normKey(path) {
    return String(path === null || path === undefined ? '' : path).replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
  }

  function trimTrailingSep(path) {
    return String(path === null || path === undefined ? '' : path).replace(/[\\/]+$/, '');
  }

  function basename(path) {
    const parts = trimTrailingSep(path).split(/[\\/]/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : String(path || '');
  }

  // Last two segments of a path, e.g. "Documents\Invoices".
  function tailPath(path) {
    const parts = trimTrailingSep(path).split(/[\\/]/).filter(Boolean);
    if (parts.length === 0) return String(path || '');
    const tail = parts.slice(-2);
    return tail.join('\\');
  }

  function extOf(name) {
    const base = basename(name);
    const dot = base.lastIndexOf('.');
    if (dot <= 0 || dot === base.length - 1) return '';
    return base.slice(dot + 1).toLowerCase();
  }

  function listsEqual(a, b) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) return false;
    return true;
  }

  // Sorted lowercase multiset comparison for extension lists.
  function sameExtSet(a, b) {
    const norm = (list) => (list || []).map((e) => String(e).toLowerCase()).sort();
    return listsEqual(norm(a), norm(b));
  }

  function fileIcon(name) {
    const ext = extOf(name);
    if (IMAGE_EXTS.includes(ext)) return 'image';
    if (ARCHIVE_EXTS.includes(ext)) return 'file-archive';
    if (APP_EXTS.includes(ext)) return 'package';
    return 'file-text';
  }

  function ruleIcon(rule) {
    const exts = (rule.extensions || []).map((e) => String(e).toLowerCase());
    if (exts.length === 0) return 'folder';
    if (exts.some((e) => IMAGE_EXTS.includes(e))) return 'image';
    if (exts.some((e) => APP_EXTS.includes(e))) return 'package';
    if (exts.some((e) => ARCHIVE_EXTS.includes(e))) return 'file-archive';
    return 'file-text';
  }

  function logIcon(kind) {
    switch (kind) {
      case 'Moved':
        return 'file-check-2';
      case 'Renamed':
        return 'file-text';
      case 'Recycled':
      case 'Cleanup':
        return 'recycle';
      case 'Duplicate':
        return 'package';
      default:
        return 'info';
    }
  }

  function kindLabel(kind) {
    const key = `log.kind.${String(kind || 'info').toLowerCase()}`;
    return hasKey(key) ? t(key) : String(kind || '');
  }

  function skipLabel(reason) {
    const key = `skip.${reason}`;
    return hasKey(key) ? t(key) : String(reason);
  }

  // CleanupSkipReason crosses the pipe in snake_case: plain strings for the
  // unit variants ("locked", "changed", "unreadable") and single-key objects
  // for the rest ({"entry": "partial_download"}, {"recycle_unavailable": ".."}).
  function cleanupSkipLabel(reason) {
    if (typeof reason === 'string') {
      const key = `cleanup.skip.${reason.toLowerCase()}`;
      return hasKey(key) ? esc(t(key)) : esc(reason);
    }
    if (reason && typeof reason === 'object') {
      if (typeof reason.entry === 'string') return esc(skipLabel(reason.entry));
      if (typeof reason.recycle_unavailable === 'string') {
        const detail = reason.recycle_unavailable ? ` <bdi dir="ltr" class="ltr">${esc(reason.recycle_unavailable)}</bdi>` : '';
        return `${esc(t('cleanup.skip.bin'))}${detail}`;
      }
      const variant = Object.keys(reason)[0];
      if (variant) {
        const key = `cleanup.skip.${variant.toLowerCase()}`;
        if (hasKey(key)) return esc(t(key));
      }
    }
    return esc(t('cleanup.skip.unreadable'));
  }

  function refusalLabel(refusal) {
    const key = `refusal.${refusal}`;
    return hasKey(key) ? t(key) : String(refusal || '');
  }

  function dupLabel(mode) {
    if (mode === 'MoveToDuplicates') return t('rules.dup.move', { folder: bdi('_Duplicates') });
    if (mode === 'RecycleBin') return t('rules.dup.recycle');
    return t('rules.dup.skip');
  }

  // -------------------------------------------------------------------------
  // Toasts (live outside #app so they survive re-renders and modals)
  // -------------------------------------------------------------------------

  function toast(kind, html, ms) {
    const region = document.getElementById('toast-region');
    if (!region) return;
    while (region.children.length >= MAX_TOASTS) region.removeChild(region.firstElementChild);
    const el = document.createElement('div');
    el.className = `toast is-${kind}`;
    const ic = kind === 'ok' ? 'circle-check' : kind === 'warn' ? 'triangle-alert' : 'info';
    el.innerHTML = `${icon(ic)}<div class="toast-text">${html}</div>`;
    region.appendChild(el);
    const ttl = typeof ms === 'number' ? ms : kind === 'warn' ? TOAST_WARN_MS : TOAST_MS;
    window.setTimeout(() => {
      if (el.parentNode === region) region.removeChild(el);
    }, ttl);
  }

  // -------------------------------------------------------------------------
  // Transport to the agent (Tauri command layer -> named pipe)
  // -------------------------------------------------------------------------

  function tauriCore() {
    return window.__TAURI__ && window.__TAURI__.core ? window.__TAURI__.core : null;
  }

  async function invokeCmd(cmd, args) {
    const core = tauriCore();
    if (!core || typeof core.invoke !== 'function') {
      const err = new Error('Tauri IPC is not available in this window.');
      err.code = 'internal';
      throw err;
    }
    return core.invoke(cmd, args || {});
  }

  function failureFromError(err) {
    if (err && typeof err === 'object') {
      const code = typeof err.code === 'string' ? err.code : 'transport';
      const message = typeof err.message === 'string' ? err.message : String(err);
      return { code, message };
    }
    return { code: 'transport', message: String(err === null || err === undefined ? 'unknown error' : err) };
  }

  // One Request -> one Response. A failed round trip becomes a synthetic
  // transport failure; an agent "error" reply is returned unchanged.
  async function send(request) {
    try {
      const reply = await invokeCmd('agent_request', { request });
      if (!reply || typeof reply !== 'object' || typeof reply.kind !== 'string') {
        return { kind: '__transport_error', code: 'transport', message: 'The Sorta agent sent an empty or unreadable reply.' };
      }
      return reply;
    } catch (err) {
      const failure = failureFromError(err);
      return { kind: '__transport_error', code: failure.code, message: failure.message };
    }
  }

  async function runBusy(fn) {
    state.busy += 1;
    try {
      return await fn();
    } finally {
      state.busy = Math.max(0, state.busy - 1);
    }
  }

  // Fetch the stored local profile picture (a base64 PNG over IPC) when the
  // snapshot says one exists. The agent only reads its own resized copy under
  // the app data folder; the page never touches the user's original file.
  async function loadAvatar() {
    const snap = state.snap;
    if (!snap || !snap.config || !snap.config.profile_picture) {
      state.avatarB64 = null;
      return;
    }
    const reply = await send({ cmd: 'get_profile_picture' });
    if (reply.kind === '__transport_error') return;
    state.avatarB64 = reply.kind === 'profile_picture' && typeof reply.image === 'string' && reply.image ? reply.image : null;
  }

  // Fetch the bundled notices (third-party licenses, Cairo OFL, supporters).
  // They are embedded in the executable, so this works offline.
  async function loadNotices(force = false) {
    if (state.noticesLoading) return;
    if (state.notices && !force) return;
    state.noticesLoading = true;
    state.noticesError = false;
    const reply = await send({ cmd: 'get_notices' });
    state.noticesLoading = false;
    if (reply.kind === 'notices') {
      state.notices = {
        third_party: typeof reply.third_party === 'string' ? reply.third_party : '',
        cairo_license: typeof reply.cairo_license === 'string' ? reply.cairo_license : '',
        supporters: Array.isArray(reply.supporters)
          ? reply.supporters.filter((name) => typeof name === 'string' && name.trim() !== '')
          : [],
      };
      state.noticesError = false;
    } else {
      state.noticesError = true;
    }
    if (state.boot === 'ready' && state.view === 'about' && state.snap && state.snap.terms_accepted && !modalOpen()) render();
  }

  function modalOpen() {
    return !!(state.editor || state.confirm || state.onboarding || state.profileModal);
  }

  function goOffline(failure) {
    const code = failure && failure.code ? failure.code : 'agent_unavailable';
    const message = failure && failure.message ? String(failure.message) : '';
    state.boot = 'offline';
    state.offline = { code, message };
    state.snap = null;
    state.snapJson = '';
    state.editor = null;
    state.confirm = null;
    state.onboarding = null;
    state.profileModal = null;
    state.popover = null;
    state.rulePreview.clear();
    state.previewBusy.clear();
    state.expanded.clear();
    state.cleanupDraft = null;
    state.cleanupPreview = null;
    state.cleanupPreviewFor = null;
    state.cleanupRun = null;
    state.cleanupBusy = null;
    state.cleanupError = null;
    state.updateBusy = false;
    state.updateOutcome = null;
    state.updateError = null;
    state.importBusy = false;
    state.importResult = null;
    state.exportBusy = false;
    state.exportResult = null;
    state.welcome = freshWelcomeState('');
    state.avatarB64 = null;
    state.busy = 0;
    state.pendingFocus = null;
    state.pendingScroll = null;
    render();
  }

  function failConnect(failure) {
    const code = failure && failure.code ? failure.code : 'agent_unavailable';
    const message = failure && failure.message ? String(failure.message) : '';
    if (state.boot === 'ready') {
      goOffline({ code, message });
      return;
    }
    const changed = state.boot !== 'offline' || state.offline.code !== code || state.offline.message !== message;
    state.boot = 'offline';
    state.offline = { code, message };
    state.snap = null;
    state.snapJson = '';
    if (changed) render();
  }

  // Handshake (Ping) + first snapshot. Also used to reconnect while offline.
  async function connect() {
    if (connecting) return;
    connecting = true;
    lastAttempt = Date.now();
    try {
      if (!state.info) {
        try {
          const info = await invokeCmd('ui_info');
          state.info = info && typeof info === 'object' ? info : null;
        } catch (err) {
          failConnect(failureFromError(err));
          return;
        }
      }
      const pong = await send({ cmd: 'ping' });
      if (pong.kind === '__transport_error' || pong.kind === 'error') {
        failConnect({ code: pong.code, message: pong.message });
        return;
      }
      if (pong.kind !== 'pong') {
        failConnect({ code: 'transport', message: `Unexpected reply to ping: ${pong.kind}` });
        return;
      }
      if (state.info && pong.protocol_version !== state.info.protocol_version) {
        failConnect({
          code: 'transport',
          message: `Protocol mismatch: this window speaks version ${state.info.protocol_version}, the agent speaks version ${pong.protocol_version}.`,
        });
        return;
      }
      const reply = await send({ cmd: 'get_snapshot' });
      if (reply.kind === '__transport_error' || reply.kind === 'error') {
        failConnect({ code: reply.code, message: reply.message });
        return;
      }
      if (reply.kind !== 'snapshot' || !reply.snapshot) {
        failConnect({ code: 'transport', message: `Unexpected reply to get_snapshot: ${reply.kind}` });
        return;
      }
      const wasReady = state.boot === 'ready';
      applySnapshot(reply.snapshot);
      state.boot = 'ready';
      state.offline = { code: '', message: '' };
      lastPoll = Date.now();
      // A fresh connection (or reconnect) starts with an unticked, collapsed
      // welcome screen and no open profile dialog.
      state.welcome = freshWelcomeState(reply.snapshot.config.profile_name);
      state.profileModal = null;
      await loadAvatar();
      if (!wasReady) state.pendingFocus = null;
      render();
      if (reply.snapshot.terms_accepted && !state.notices) loadNotices();
    } finally {
      connecting = false;
    }
  }

  // Silent refresh while ready. Re-renders only when something changed and no
  // modal is open, so typing in an editor is never interrupted.
  async function poll() {
    if (state.boot !== 'ready' || state.busy > 0 || polling) return;
    polling = true;
    try {
      const reply = await send({ cmd: 'get_snapshot' });
      if (state.boot !== 'ready') return;
      if (reply.kind === '__transport_error') {
        goOffline({ code: reply.code, message: reply.message });
        return;
      }
      if (reply.kind !== 'snapshot' || !reply.snapshot) return;
      const json = JSON.stringify(reply.snapshot);
      if (json === state.snapJson) return;
      const hadPicture = !!(state.snap && state.snap.config && state.snap.config.profile_picture);
      applySnapshot(reply.snapshot);
      const hasPicture = !!reply.snapshot.config.profile_picture;
      if (hadPicture !== hasPicture || (hasPicture && !state.avatarB64)) {
        await loadAvatar();
        if (state.boot !== 'ready') return;
      }
      if (state.editor || state.confirm || state.profileModal) {
        // Keep the open dialog untouched; the new state renders when it closes.
        syncDocument();
      } else {
        render();
      }
    } finally {
      polling = false;
    }
  }

  function refreshRelTimes() {
    const nodes = document.querySelectorAll('[data-unix]');
    for (const node of nodes) {
      const value = Number(node.getAttribute('data-unix'));
      if (Number.isFinite(value)) node.textContent = relTime(value);
    }
  }

  function tick() {
    if (state.boot === 'offline') {
      if (!connecting && Date.now() - lastAttempt >= RECONNECT_MS) connect();
      return;
    }
    if (state.boot === 'ready' && !polling && !connecting && state.busy === 0 && !modalOpen() && Date.now() - lastPoll >= POLL_MS) {
      lastPoll = Date.now();
      poll();
    }
  }

  // Merge a fresh snapshot into local UI state. Pure: callers render.
  function applySnapshot(snap) {
    if (!snap || typeof snap !== 'object' || !snap.config || !Array.isArray(snap.config.rules)) return;
    state.snap = snap;
    state.snapJson = JSON.stringify(snap);
    state.lang = snap.config.language === 'Arabic' ? 'ar' : 'en';
    state.theme = snap.config.theme === 'teal' ? 'teal' : 'amber';
    const ids = new Set(snap.config.rules.map((rule) => rule.id));
    state.expanded.forEach((id) => {
      if (!ids.has(id)) state.expanded.delete(id);
    });
    state.rulePreview.forEach((_value, id) => {
      if (!ids.has(id)) state.rulePreview.delete(id);
    });
    state.previewBusy.forEach((id) => {
      if (!ids.has(id)) state.previewBusy.delete(id);
    });
    // A cleanup preview only describes the settings it was generated for.
    if (state.cleanupPreview && state.cleanupPreviewFor) {
      const same = state.cleanupPreviewFor.days === snap.config.cleanup_after_days && listsEqual(state.cleanupPreviewFor.folders, snap.config.cleanup_folders || []);
      if (!same) {
        state.cleanupPreview = null;
        state.cleanupPreviewFor = null;
      }
    }
    if (state.cleanupDraft && !cleanupDiffers(state.cleanupDraft)) state.cleanupDraft = null;
    if (!snap.config.update_check_enabled && state.updateOutcome && state.updateOutcome.kind !== 'disabled') {
      state.updateOutcome = null;
      state.updateError = null;
    }
    if (!snap.conflict && state.popover === 'conflict') state.popover = null;
    if (!snap.config.profile_picture) state.avatarB64 = null;
    if (!snap.terms_accepted) {
      if (state.onboarding) state.onboarding = null;
      if (state.profileModal) state.profileModal = null;
    }
  }

  // -------------------------------------------------------------------------
  // Focus management
  // -------------------------------------------------------------------------

  function captureFocus() {
    const el = document.activeElement;
    if (!el || el === document.body || !el.id) return null;
    const info = { id: el.id };
    if (typeof el.selectionStart === 'number' && typeof el.selectionEnd === 'number') {
      try {
        info.start = el.selectionStart;
        info.end = el.selectionEnd;
      } catch (err) {
        // Not a text control.
      }
    }
    return info;
  }

  function pickFocusTarget(selectors) {
    for (const selector of selectors) {
      let el = null;
      try {
        el = document.querySelector(selector);
      } catch (err) {
        el = null;
      }
      if (!el || el.disabled || el.hasAttribute('hidden')) continue;
      return el;
    }
    return null;
  }

  function restoreFocus(info) {
    const hadPending = !!state.pendingFocus;
    const pending = state.pendingFocus;
    state.pendingFocus = null;
    let target = null;
    if (hadPending) target = pickFocusTarget(Array.isArray(pending) ? pending : [pending]);
    if (!target && info) {
      const el = document.getElementById(info.id);
      if (el && !el.disabled) target = el;
    }
    if (!target) return;
    try {
      target.focus({ preventScroll: true });
    } catch (err) {
      // Older engines ignore the options object.
    }
    if (hadPending && typeof target.scrollIntoView === 'function') {
      try {
        target.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      } catch (err) {
        // Ignore scroll failures.
      }
    }
    if (info && target.id === info.id && typeof info.start === 'number' && typeof target.setSelectionRange === 'function') {
      try {
        target.setSelectionRange(info.start, info.end);
      } catch (err) {
        // Not a text input.
      }
    }
  }

  function activeId() {
    const el = document.activeElement;
    return el && el.id ? `#${el.id}` : null;
  }

  // -------------------------------------------------------------------------
  // Local profile helpers (name, initials, avatar canvas)
  // -------------------------------------------------------------------------

  function freshWelcomeState(name) {
    return { name: typeof name === 'string' ? name : '', checked: false, error: '', nameError: '', busy: false, termsOpen: false, photoBusy: false };
  }

  function profileDisplayName(name) {
    const trimmed = String(name === null || name === undefined ? '' : name).trim();
    return trimmed || t('profile.defaultName');
  }

  // Up to two initials: first letters of the first and last word.
  function initialsFor(name) {
    const words = String(name === null || name === undefined ? '' : name).trim().split(/\s+/).filter(Boolean);
    if (words.length === 0) return 'S';
    const first = Array.from(words[0])[0] || '';
    const last = words.length > 1 ? Array.from(words[words.length - 1])[0] || '' : '';
    return (first + last).toUpperCase() || 'S';
  }

  // Avatar markup. With a stored picture the initials are replaced by a canvas
  // (painted from the base64 PNG over IPC, never a data: URI, so the strict
  // CSP stays unchanged). Without a picture the initials are plain text.
  function avatarHtml(name, extraClass = '') {
    const cls = `avatar${extraClass ? ` ${extraClass}` : ''}`;
    const shown = profileDisplayName(name);
    if (state.avatarB64) {
      return `<span class="${cls} avatar-has-photo"><canvas data-avatar-canvas width="160" height="160" role="img" aria-label="${attr(shown)}"></canvas></span>`;
    }
    // Initials come from the shown name, so the localized default name yields
    // its own first letter (S for "Sorta", س for "سورتا") when no name is set.
    return `<span class="${cls}" role="img" aria-label="${attr(shown)}"><span class="avatar-initials" aria-hidden="true">${esc(initialsFor(shown))}</span></span>`;
  }

  // Paint every avatar canvas from state.avatarB64. Uses createImageBitmap on a
  // Blob made from the base64 bytes: no object URL and no data: image, so the
  // page CSP (`img-src 'self'`) is untouched.
  async function paintAvatars() {
    const token = state.avatarB64;
    if (!token) return;
    const nodes = Array.from(document.querySelectorAll('canvas[data-avatar-canvas]'));
    if (nodes.length === 0) return;
    try {
      const raw = atob(token);
      const bytes = new Uint8Array(raw.length);
      for (let i = 0; i < raw.length; i += 1) bytes[i] = raw.charCodeAt(i);
      const bitmap = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
      try {
        nodes.forEach((canvas) => {
          if (state.avatarB64 !== token) return;
          const ctx = canvas.getContext('2d');
          if (!ctx) return;
          ctx.clearRect(0, 0, canvas.width, canvas.height);
          ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
        });
      } finally {
        if (typeof bitmap.close === 'function') bitmap.close();
      }
    } catch (err) {
      // Undecodable image data: fall back to initials instead of a blank circle.
      if (state.avatarB64 === token) {
        state.avatarB64 = null;
        render();
      }
    }
  }

  // -------------------------------------------------------------------------
  // Shared chrome pieces
  // -------------------------------------------------------------------------

  // Inline brand mark: folder silhouette + sorting arrow. Colours come from the
  // active theme tokens; CSS mirrors the arrow in RTL.
  function brandMark(extra = '') {
    return `<svg class="brand-mark${extra ? ` ${extra}` : ''}" viewBox="0 0 34 34" aria-hidden="true" focusable="false">
      <rect class="brand-tile" x="1" y="1" width="32" height="32" rx="8"/>
      <path class="brand-folder" d="M8.2 12.6h5.6l2.1 2.4h9.9a1.6 1.6 0 0 1 1.6 1.6v6.6a1.6 1.6 0 0 1-1.6 1.6H8.2a1.6 1.6 0 0 1-1.6-1.6v-9a1.6 1.6 0 0 1 1.6-1.6Z"/>
      <path class="brand-arrow" d="M13.2 20h7.4m-2.9-2.9 2.9 2.9-2.9 2.9"/>
    </svg>`;
  }

  function navButton(view, ic, label) {
    const active = state.view === view;
    return `<button type="button" class="nav-item${active ? ' is-active' : ''}" id="nav-${view}" data-action="nav" data-view="${view}"${active ? ' aria-current="page"' : ''}>${icon(ic)}<span>${esc(label)}</span></button>`;
  }

  function langSwitch(prefix) {
    const lang = state.lang;
    return `<div class="lang-switch" role="group" aria-label="${attr(t('lang.group'))}">
      <button type="button" class="lang-btn${lang === 'en' ? ' is-active' : ''}" id="${prefix}-lang-en" data-lang="en" data-action="set-lang" aria-pressed="${lang === 'en'}">${esc(t('lang.short.en'))}</button>
      <button type="button" class="lang-btn${lang === 'ar' ? ' is-active' : ''}" id="${prefix}-lang-ar" data-lang="ar" data-action="set-lang" aria-pressed="${lang === 'ar'}">${esc(t('lang.short.ar'))}</button>
    </div>`;
  }

  function themeSwitch(prefix) {
    const theme = state.theme;
    return `<div class="theme-switch" role="group" aria-label="${attr(t('theme.group'))}">
      <button type="button" class="theme-btn${theme === 'amber' ? ' is-active' : ''}" id="${prefix}-theme-amber" data-theme="amber" data-action="set-theme" aria-pressed="${theme === 'amber'}"><span class="swatch swatch-amber" aria-hidden="true"></span><span>${esc(t('theme.amber'))}</span></button>
      <button type="button" class="theme-btn${theme === 'teal' ? ' is-active' : ''}" id="${prefix}-theme-teal" data-theme="teal" data-action="set-theme" aria-pressed="${theme === 'teal'}"><span class="swatch swatch-teal" aria-hidden="true"></span><span>${esc(t('theme.teal'))}</span></button>
    </div>`;
  }

  function renderSidebar() {
    const name = state.snap.config.profile_name || '';
    return `<aside class="sidebar">
      <div class="brand">
        ${brandMark()}
        <div class="brand-text">
          <span class="brand-name">Sorta</span>
          <span class="brand-tagline">${esc(t('brand.tagline'))}</span>
        </div>
      </div>
      <nav class="nav" aria-label="${attr(t('nav.primary'))}">
        ${navButton('dashboard', 'layout-dashboard', t('nav.dashboard'))}
        ${navButton('rules', 'sliders-horizontal', t('nav.rules'))}
        ${navButton('cleanup', 'recycle', t('nav.cleanup'))}
        ${navButton('logs', 'scroll-text', t('nav.logs'))}
      </nav>
      <div class="sidebar-footer">
        <div class="prefs">
          <div class="pref">
            <span class="pref-label" id="pref-lang-label">${esc(t('lang.group'))}</span>
            ${langSwitch('side')}
          </div>
          <div class="pref">
            <span class="pref-label" id="pref-theme-label">${esc(t('theme.group'))}</span>
            ${themeSwitch('side')}
          </div>
        </div>
        <div class="sidebar-divider"></div>
        <nav class="nav" aria-label="${attr(t('nav.secondary'))}">
          ${navButton('settings', 'settings', t('nav.settings'))}
          ${navButton('about', 'info', t('nav.about'))}
        </nav>
        <div class="sidebar-divider"></div>
        <button type="button" class="profile-card" id="profile-open" data-action="profile-open" aria-label="${attr(t('profile.editAria'))}" title="${attr(t('profile.editAria'))}">
          ${avatarHtml(name, 'avatar-md')}
          <span class="profile-card-text">
            <span class="profile-card-name" dir="auto">${esc(profileDisplayName(name))}</span>
            <span class="profile-card-hint">${esc(t('profile.localHint'))}</span>
          </span>
        </button>
      </div>
    </aside>`;
  }

  // Top row inside the page: last moved file + Undo on the start side, quiet
  // state chips (dry run, update offer, conflict) on the end side.
  function renderTopbar() {
    const snap = state.snap;
    const cfg = snap.config;
    const last = snap.last_organized;
    let start = '';
    if (last) {
      const full = last.to || last.from || '';
      const file = basename(full) || t('log.infoLabel');
      start = `<div class="last-pill">
        <span class="last-pill-icon" aria-hidden="true">${icon('file-check-2')}</span>
        <span class="last-pill-text" title="${tip(full)}">${t('top.lastMoved', { file: `<bdi dir="ltr" class="last-pill-file">${esc(file)}</bdi>` })}</span>
        ${last.undoable ? `<button type="button" class="btn btn-ghost btn-sm last-pill-undo" id="top-undo" data-action="undo-last" aria-label="${attr(t('activity.undoTopAria'))}">${icon('undo-2', 'flip-rtl')}<span>${esc(t('activity.undo'))}</span></button>` : ''}
      </div>`;
    }
    let end = '';
    if (cfg.global_dry_run) {
      end += `<span class="chip chip-warn top-chip" title="${attr(t('settings.dryRunHint'))}">${icon('circle-play')}<span>${esc(t('top.dryRun'))}</span></span>`;
    }
    if (snap.update) {
      const version = snap.update.version || '';
      const label = t('top.updateAria', { version });
      end += `<button type="button" class="chip chip-warn top-chip top-chip-btn" id="top-update" data-action="goto-settings-updates" aria-label="${attr(label)}" title="${attr(label)}">${icon('package')}<span>${t('top.update', { version: num(version) })}</span></button>`;
    }
    if (snap.conflict) {
      const open = state.popover === 'conflict';
      end += `<div class="popover-wrap">
        <button type="button" class="chip chip-warn top-chip top-chip-btn${open ? ' is-open' : ''}" id="conflict-btn" data-action="toggle-conflict" aria-haspopup="dialog" aria-expanded="${open}">${icon('triangle-alert')}<span>${esc(t('top.conflict'))}</span></button>
        ${open ? `<div class="popover card" role="dialog" aria-label="${attr(t('top.conflictTitle'))}">
          <div class="popover-head">${icon('triangle-alert')}<span class="popover-title">${esc(t('top.conflictTitle'))}</span></div>
          <p class="popover-msg"><bdi dir="ltr">${esc(snap.conflict.message || '')}</bdi></p>
          <p class="popover-note">${esc(t('top.conflictNote'))}</p>
          <div class="popover-foot">
            <span class="popover-time" data-unix="${Number(snap.conflict.unix) || 0}">${relTime(snap.conflict.unix)}</span>
            <button type="button" class="btn btn-sm" id="popover-close" data-action="close-popover">${esc(t('common.close'))}</button>
          </div>
        </div>` : ''}
      </div>`;
    }
    if (!start && !end) return '';
    return `<div class="topbar"><div class="topbar-start">${start}</div><div class="topbar-end">${end}</div></div>`;
  }

  function renderSafeBanner() {
    return `<div class="banner banner-warn safe-banner" role="alert">
      ${icon('shield-check')}
      <div class="banner-body">
        <div class="banner-title">${esc(t('safe.title'))}</div>
        <div class="banner-text">${esc(t('safe.body'))}</div>
      </div>
      <div class="banner-actions">
        <button type="button" class="btn btn-sm" id="safe-resume" data-action="safe-resume">${esc(t('safe.resume'))}</button>
      </div>
    </div>`;
  }

  // -------------------------------------------------------------------------
  // Full-window screens: loading, offline, terms gate, onboarding
  // -------------------------------------------------------------------------

  function viewLoading() {
    return `<div class="gate" role="main" aria-busy="true">
      <div class="boot-card" role="status" aria-live="polite">
        <span class="spinner" aria-hidden="true"></span>
        <p class="boot-text">${esc(t('boot.loading'))}</p>
      </div>
    </div>`;
  }

  function viewOffline() {
    const version = state.info && state.info.version ? state.info.version : '';
    return `<div class="gate" role="main">
      <div class="gate-card card boot-panel">
        <span class="empty-icon">${icon('app-window')}</span>
        <h1 class="gate-title">${esc(t('offline.title'))}</h1>
        <p class="gate-lead">${esc(t('offline.body'))}</p>
        <div class="offline-detail" role="note">
          <div class="offline-detail-label">${esc(t('offline.details'))}</div>
          <div class="offline-detail-text">${errorText(state.offline)}</div>
        </div>
        ${version ? `<p class="boot-version">${t('offline.version', { version: num(version) })}</p>` : ''}
        <div class="gate-buttons gate-buttons-center">
          <button type="button" class="btn" id="offline-retry" data-action="retry-connect">${icon('circle-play')}<span>${esc(t('common.tryAgain'))}</span></button>
          <button type="button" class="btn btn-ghost" id="offline-close" data-action="quit-app">${esc(t('offline.close'))}</button>
        </div>
      </div>
    </div>`;
  }

  // Terms and Privacy notice in the current language, shown only when the
  // welcome screen's disclosure is expanded.
  function termsClauses() {
    return ['hello', 'permission', 'asIs', 'liability', 'privacy', 'profile']
      .map((key) => `<p class="terms-p">${esc(t(`terms.clause.${key}`))}</p>`)
      .join('');
  }

  // First-run welcome screen: one friendly card with an optional local name
  // and photo, one short visible line about what Sorta does, the collapsed
  // Terms and Privacy notice and one unticked checkbox that gates Continue.
  // Exit stays a small quiet link.
  function viewWelcome() {
    const snap = state.snap;
    const cfg = snap.config;
    const w = state.welcome;
    const versionText = snap.terms_version || '2.0';
    const name = w.name === null ? cfg.profile_name || '' : w.name;
    const hasPhoto = !!cfg.profile_picture;
    const open = !!w.termsOpen;
    const canContinue = w.checked && !w.busy;
    const photoLabel = hasPhoto ? t('profile.photoChange') : t('profile.photoAdd');
    return `<div class="gate gate-welcome-page" role="main">
      <div class="gate-card card gate-welcome" role="dialog" aria-modal="true" aria-labelledby="gate-title">
        <div class="welcome-top">
          <div class="welcome-brand">
            ${brandMark()}
            <span class="welcome-brand-name">Sorta</span>
          </div>
          ${langSwitch('welcome')}
        </div>
        <div class="welcome-heading">
          <h1 class="welcome-title" id="gate-title">${esc(t('welcome.title'))}</h1>
          <p class="welcome-lead">${esc(t('welcome.lead'))}</p>
        </div>
        <div class="welcome-profile">
          <div class="welcome-avatar">${avatarHtml(name, 'avatar-xl')}</div>
          <div class="welcome-fields">
            <div class="field">
              <label class="field-label" for="welcome-name">${esc(t('welcome.nameLabel'))}</label>
              <input type="text" class="input" id="welcome-name" value="${esc(name)}" placeholder="${attr(t('welcome.namePlaceholder'))}" maxlength="${MAX_PROFILE_NAME}" autocomplete="off" spellcheck="false" dir="auto"${w.nameError ? ' aria-describedby="welcome-name-error" aria-invalid="true"' : ''} ${w.busy ? 'disabled' : ''}>
              ${w.nameError ? `<div class="field-error" id="welcome-name-error" role="alert">${w.nameError}</div>` : ''}
            </div>
            <div class="welcome-photo">
              <span class="field-label">${esc(t('welcome.photoOptional'))}</span>
              <div class="welcome-photo-row">
                <button type="button" class="btn btn-sm" id="welcome-photo-pick" data-action="welcome-pick-photo" ${w.busy || w.photoBusy ? 'disabled' : ''}>${icon('image')}<span>${esc(w.photoBusy ? t('common.working') : photoLabel)}</span></button>
                ${hasPhoto ? `<button type="button" class="btn btn-ghost btn-sm" id="welcome-photo-remove" data-action="welcome-remove-photo" ${w.busy || w.photoBusy ? 'disabled' : ''}>${icon('trash-2')}<span>${esc(t('profile.photoRemove'))}</span></button>` : ''}
              </div>
              <div class="field-hint">${esc(t('welcome.photoHint'))}</div>
            </div>
          </div>
        </div>
        <div class="welcome-terms">
          <button type="button" class="terms-toggle" id="terms-toggle" data-action="welcome-toggle-terms" aria-expanded="${open}" aria-controls="terms-panel">
            <span class="terms-toggle-label">${esc(t('welcome.termsToggle'))}</span>
            <span class="terms-toggle-meta">${esc(t('welcome.version', { version: versionText }))}</span>
            ${icon('chevron-down', open ? 'rot-180' : '')}
          </button>
          ${open ? `<div class="terms-panel" id="terms-panel" role="region" aria-label="${attr(t('welcome.termsToggle'))}">
            ${termsClauses()}
          </div>` : ''}
        </div>
        <div class="welcome-consent">
          <label class="check-row" for="terms-check">
            <input type="checkbox" id="terms-check" data-change="terms-check" ${w.checked ? 'checked' : ''} ${w.busy ? 'disabled' : ''}>
            <span>${esc(t('welcome.agree'))}</span>
          </label>
          ${w.error ? `<div class="field-error" role="alert">${w.error}</div>` : ''}
        </div>
        <div class="welcome-actions">
          <button type="button" class="btn btn-primary btn-welcome-continue" id="terms-accept" data-action="terms-accept" ${canContinue ? '' : 'disabled'}>${w.busy ? esc(t('welcome.continuing')) : esc(t('welcome.continue'))}</button>
          <button type="button" class="btn-link-quiet" id="terms-exit" data-action="terms-decline" aria-label="${attr(t('welcome.exitAria'))}" ${w.busy ? 'disabled' : ''}>${esc(t('welcome.exit'))}</button>
        </div>
      </div>
    </div>
    ${state.confirm ? renderConfirm() : ''}`;
  }

  // One-step onboarding with the three starter templates. Templates are added
  // disabled (the agent also forces them disabled) and must be previewed later.
  function viewOnboarding() {
    const snap = state.snap;
    const ob = state.onboarding;
    const templates = snap.starter_templates || [];
    const count = ob.selected.size;
    const cards = templates.map((tpl, index) => {
      const on = ob.selected.has(index);
      const allExts = tpl.extensions || [];
      const exts = allExts.slice(0, 8).map((e) => `<span class="pattern-chip"><span class="pattern-val">.${esc(e)}</span></span>`).join('');
      const more = allExts.length > 8 ? `<span class="tpl-more">${num(`+${allExts.length - 8}`)}</span>` : '';
      return `<label class="tpl-card${on ? ' is-on' : ''}">
        <input type="checkbox" data-change="onboard-toggle" data-index="${index}" ${on ? 'checked' : ''} ${ob.busy ? 'disabled' : ''}>
        <span class="tpl-icon" aria-hidden="true">${icon(ruleIcon(tpl))}</span>
        <span class="tpl-body">
          <span class="tpl-name">${esc(tpl.name)}</span>
          <span class="tpl-route"><span class="tpl-path" title="${tip(tpl.source)}">${bdi(tailPath(tpl.source))}</span>${icon('arrow-right', 'flip-rtl')}<span class="tpl-path" title="${tip(tpl.destination)}">${bdi(tailPath(tpl.destination))}</span></span>
          <span class="tpl-exts">${exts}${more}</span>
        </span>
      </label>`;
    }).join('');
    return `<div class="gate" role="main">
      <div class="gate-card card gate-onboard" role="dialog" aria-modal="true" aria-labelledby="gate-title">
        <div class="gate-head">
          ${brandMark()}
          <div class="gate-heading">
            <h1 class="gate-title" id="gate-title">${esc(t('onboard.title'))}</h1>
            <p class="gate-lead">${esc(t('onboard.intro'))}</p>
          </div>
        </div>
        <div class="tpl-grid">${cards}</div>
        ${ob.errorHtml ? `<div class="field-error" role="alert">${ob.errorHtml}</div>` : ''}
        <div class="gate-actions">
          <span class="gate-count">${esc(t('onboard.selected', { n: String(count), total: String(templates.length) }))}</span>
          <div class="gate-buttons">
            <button type="button" class="btn btn-ghost" id="onboard-skip" data-action="onboard-skip" ${ob.busy ? 'disabled' : ''}>${esc(t('onboard.skip'))}</button>
            <button type="button" class="btn btn-primary" id="onboard-finish" data-action="onboard-finish" ${ob.busy || count === 0 ? 'disabled' : ''}>${ob.busy ? esc(t('onboard.finishBusy')) : esc(t('onboard.finish'))}</button>
          </div>
        </div>
      </div>
    </div>`;
  }

  // -------------------------------------------------------------------------
  // Shell and top-level render
  // -------------------------------------------------------------------------

  function viewShell() {
    const snap = state.snap;
    let content = '';
    switch (state.view) {
      case 'rules':
        content = viewRules();
        break;
      case 'cleanup':
        content = viewCleanup();
        break;
      case 'logs':
        content = viewLogs();
        break;
      case 'settings':
        content = viewSettings();
        break;
      case 'about':
        content = viewAbout();
        break;
      default:
        content = viewDashboard();
    }
    return `${renderSidebar()}
      <div class="main">
        <div class="page">
          ${renderTopbar()}
          ${snap.safe_mode ? renderSafeBanner() : ''}
          ${content}
        </div>
      </div>
      ${state.editor ? renderEditor() : ''}
      ${state.profileModal ? renderProfileModal() : ''}
      ${state.confirm ? renderConfirm() : ''}`;
  }

  function syncDocument() {
    const root = document.documentElement;
    root.setAttribute('lang', state.lang === 'ar' ? 'ar' : 'en');
    root.setAttribute('dir', state.lang === 'ar' ? 'rtl' : 'ltr');
    root.setAttribute('data-theme', state.theme === 'teal' ? 'teal' : 'amber');
    document.title = state.lang === 'ar' ? 'سورتا' : 'Sorta';
  }

  function render() {
    const appEl = document.getElementById('app');
    if (!appEl) return;
    const focusInfo = captureFocus();
    syncDocument();
    let html = '';
    let bare = true;
    if (state.boot === 'ready' && state.snap) {
      if (!state.snap.terms_accepted) {
        html = viewWelcome();
      } else if (state.onboarding) {
        html = viewOnboarding();
      } else {
        html = viewShell();
        bare = false;
      }
    } else if (state.boot === 'offline') {
      html = viewOffline();
    } else {
      html = viewLoading();
    }
    appEl.className = bare ? 'app is-bare' : 'app';
    appEl.innerHTML = html;
    restoreFocus(focusInfo);
    // Avatars are canvases painted from the base64 PNG over IPC (no data: or
    // blob: URL, so the strict CSP stays unchanged).
    paintAvatars();
    if (state.pendingScroll) {
      const scrollSel = state.pendingScroll;
      state.pendingScroll = null;
      const el = document.querySelector(scrollSel);
      if (el && typeof el.scrollIntoView === 'function') {
        try {
          el.scrollIntoView({ block: 'start' });
        } catch (err) {
          // Ignore scroll failures.
        }
      }
    }
  }

  // -------------------------------------------------------------------------
  // Small shared pieces
  // -------------------------------------------------------------------------

  function emptyState(ic, titleKey, bodyKey, actionHtml, extraClass = '') {
    return `<div class="empty-state card${extraClass ? ` ${extraClass}` : ''}">
      <span class="empty-icon">${icon(ic)}</span>
      <h2 class="empty-title">${esc(t(titleKey))}</h2>
      <p class="empty-body">${esc(t(bodyKey))}</p>
      ${actionHtml ? `<div class="empty-actions">${actionHtml}</div>` : ''}
    </div>`;
  }

  function rulesSummary(rules) {
    const total = rules.length;
    let enabled = 0;
    let needsPreview = 0;
    for (const rule of rules) {
      if (rule.enabled) enabled += 1;
      else if (!rule.previewed) needsPreview += 1;
    }
    return { total, enabled, needsPreview, off: total - enabled };
  }

  // Enabled, previewed rules with the same source folder as the watched folder.
  function rulesForFolder(wf, rules) {
    const key = normKey(wf.path);
    const prefix = `${key}/`;
    let exact = 0;
    let nested = 0;
    for (const rule of rules) {
      if (!rule.enabled || !rule.previewed) continue;
      const src = normKey(rule.source);
      if (src === key) exact += 1;
      else if (wf.recursive && src.startsWith(prefix)) nested += 1;
    }
    return exact || nested;
  }

  function undoButton(entry, index) {
    if (!entry.undoable || index >= UNDO_WINDOW) return '';
    const full = entry.from || entry.to || '';
    const label = t('activity.undoAria', { file: basename(full) || t('log.infoLabel') });
    return `<button type="button" class="btn btn-ghost btn-undo" id="undo-${index}" data-action="undo-entry" data-index="${index}" aria-label="${attr(label)}">${icon('undo-2', 'flip-rtl')}<span>${esc(t('activity.undo'))}</span></button>`;
  }

  // Route line for a log entry: "Downloads \u2192 Documents\Invoices" for moves,
  // otherwise the action label and the folder the file was in.
  function logRoute(entry, full) {
    if (entry.from && entry.to) {
      return `<span class="path" title="${tip(entry.from)}">${bdi(tailPath(entry.from))}</span>${icon('arrow-right', 'flip-rtl')}<span class="path" title="${tip(entry.to)}">${bdi(tailPath(entry.to))}</span>`;
    }
    const label = `<span class="route-kind">${esc(kindLabel(entry.kind))}</span>`;
    if (full) {
      const parent = full.slice(0, Math.max(0, full.length - basename(full).length)).replace(/[\\/]+$/, '');
      if (parent) return `${label}${icon('arrow-right', 'flip-rtl')}<span class="path" title="${tip(parent)}">${bdi(tailPath(parent))}</span>`;
    }
    return label;
  }

  function activityRow(entry, index) {
    const full = entry.to || entry.from || '';
    const name = basename(full) || t('log.infoLabel');
    return `<div class="activity-row">
      <span class="file-icon">${icon(logIcon(entry.kind))}</span>
      <div class="activity-main">
        <div class="activity-file" title="${tip(full)}">${bdi(name)}</div>
        <div class="activity-route">${logRoute(entry, full)}</div>
      </div>
      <span class="activity-time" data-unix="${Number(entry.unix) || 0}">${relTime(entry.unix)}</span>
      ${undoButton(entry, index)}
    </div>`;
  }

  // -------------------------------------------------------------------------
  // Dashboard
  // -------------------------------------------------------------------------

  function folderCard(wf, rules, opsAllowed) {
    const count = rulesForFolder(wf, rules);
    const chip = opsAllowed
      ? `<span class="chip chip-on"><span class="dot"></span>${esc(t('folder.watching'))}</span>`
      : `<span class="chip chip-neutral"><span class="dot"></span>${esc(t('folder.paused'))}</span>`;
    const meta = count === 0 ? t('folder.rules.zero') : t(plural('folder.rules', count), { n: num(count) });
    return `<div class="folder-card card">
      <span class="folder-icon">${icon('folder-open')}</span>
      <div class="folder-name" title="${tip(wf.path)}">${bdi(basename(wf.path))}</div>
      ${chip}
      <div class="folder-path" title="${tip(wf.path)}">${bdi(wf.path)}</div>
      <div class="folder-meta">${meta}</div>
    </div>`;
  }

  function viewDashboard() {
    const snap = state.snap;
    const cfg = snap.config;
    const rules = cfg.rules || [];
    const folders = snap.watched_folders || [];
    const logs = snap.logs || [];
    const opsAllowed = !!snap.file_ops_allowed;
    const summary = rulesSummary(rules);

    const dayStart = utcDayStart(Date.now());
    const movedToday = logs.filter((entry) => (entry.kind === 'Moved' || entry.kind === 'Renamed') && Number(entry.unix) >= dayStart).length;
    const monthKey = utcMonthKey(Date.now());
    const spaceBytes = snap.stats && snap.stats.month_key === monthKey ? Number(snap.stats.cleaned_this_month_bytes) || 0 : 0;

    let movedSub;
    if (folders.length === 0) movedSub = t('stat.moved.sub.none');
    else if (folders.length === 1) movedSub = t('stat.moved.sub.one');
    else movedSub = t('stat.moved.sub.many', { n: num(folders.length) });

    let rulesSub;
    if (summary.total === 0) rulesSub = esc(t('stat.rules.sub.none'));
    else if (summary.needsPreview > 0) rulesSub = t(plural('stat.rules.sub.preview', summary.needsPreview), { n: num(summary.needsPreview) });
    else if (summary.off > 0) rulesSub = t(plural('stat.rules.sub.off', summary.off), { n: num(summary.off) });
    else rulesSub = esc(t('stat.rules.sub.allOn'));

    const pauseLabel = opsAllowed ? t('btn.pause') : t('btn.resume');
    const viewRulesBtn = `<button type="button" class="btn" data-action="nav" data-view="rules">${icon('sliders-horizontal')}<span>${esc(t('folders.emptyAction'))}</span></button>`;
    const activityRulesBtn = `<button type="button" class="btn" data-action="nav" data-view="rules">${icon('sliders-horizontal')}<span>${esc(t('activity.emptyAction'))}</span></button>`;

    const folderSection = folders.length
      ? `<div class="folder-grid">${folders.map((wf) => folderCard(wf, rules, opsAllowed)).join('')}</div>`
      : emptyState('folder-open', 'folders.emptyTitle', 'folders.emptyBody', viewRulesBtn);

    const activitySection = logs.length
      ? `<div class="activity-list card">${logs.slice(0, 6).map((entry, index) => activityRow(entry, index)).join('')}</div>`
      : emptyState('inbox', 'activity.emptyTitle', 'activity.emptyBody', activityRulesBtn);

    return `<div class="page-header">
        <div class="page-heading">
          <h1 class="page-title">${esc(t('dash.title'))}</h1>
          <p class="page-subtitle">${esc(t('dash.subtitle'))}</p>
        </div>
        <div class="page-actions">
          <span class="status-pill${opsAllowed ? ' is-on' : ''}" role="status"><span class="status-dot"></span>${esc(opsAllowed ? t('status.watching') : t('status.paused'))}</span>
          <button type="button" class="btn" id="btn-pause" data-action="toggle-pause" title="${attr(t('settings.shortcuts.pause'))}" ${snap.safe_mode ? 'disabled' : ''}>${icon(opsAllowed ? 'pause' : 'play')}<span>${esc(pauseLabel)}</span></button>
        </div>
      </div>

      <div class="stats">
        <div class="stat-card card">
          <div class="stat-head"><span class="stat-label">${esc(t('stat.moved.label'))}</span><span class="stat-icon">${icon('file-check-2')}</span></div>
          <div class="stat-value">${num(movedToday)}</div>
          <div class="stat-sub">${movedSub}</div>
        </div>
        <div class="stat-card card">
          <div class="stat-head"><span class="stat-label">${esc(t('stat.rules.label'))}</span><span class="stat-icon">${icon('sliders-horizontal')}</span></div>
          <div class="stat-value">${t('stat.rules.value', { enabled: num(summary.enabled), total: num(summary.total) })}</div>
          <div class="stat-sub">${rulesSub}</div>
        </div>
        <div class="stat-card card">
          <div class="stat-head"><span class="stat-label">${esc(t('stat.space.label'))}</span><span class="stat-icon">${icon('recycle')}</span></div>
          <div class="stat-value">${bytesHtml(spaceBytes)}</div>
          <div class="stat-sub">${esc(t('stat.space.sub'))}</div>
        </div>
      </div>

      <section class="section" aria-labelledby="folders-title">
        <div class="section-head">
          <h2 class="section-title" id="folders-title">${esc(t('folders.title'))}</h2>
          <span class="section-hint">${t(oneMany('folders.count', folders.length), { n: num(folders.length) })}</span>
        </div>
        ${folderSection}
      </section>

      <section class="section" aria-labelledby="activity-title">
        <div class="section-head">
          <h2 class="section-title" id="activity-title">${esc(t('activity.title'))}</h2>
          <span class="section-hint">${esc(t('activity.hint'))}</span>
        </div>
        ${activitySection}
      </section>`;
  }

  // -------------------------------------------------------------------------
  // Rules
  // -------------------------------------------------------------------------

  function ruleConflicts(rules) {
    const list = [];
    for (let i = 0; i < rules.length; i += 1) {
      const first = rules[i];
      if (!first.enabled || (first.filename_rules || []).length) continue;
      for (let j = i + 1; j < rules.length; j += 1) {
        const second = rules[j];
        if (!second.enabled || (second.filename_rules || []).length) continue;
        const a = (first.extensions || []).map((e) => String(e).toLowerCase());
        const b = (second.extensions || []).map((e) => String(e).toLowerCase());
        let exts = null;
        if (a.length > 0 && b.length > 0) {
          const overlap = Array.from(new Set(a.filter((e) => b.includes(e))));
          if (overlap.length === 0) continue;
          exts = overlap;
        }
        list.push({ first, second, exts });
      }
    }
    return list;
  }

  function renderRuleBanners(conflicts) {
    const shown = conflicts.slice(0, 4);
    const more = conflicts.length - shown.length;
    const items = shown.map((c, idx) => {
      const ext = c.exts ? `<bdi dir="ltr" class="ext">${esc(c.exts.map((e) => `.${e}`).join(', '))}</bdi>` : esc(t('rules.conflictAll'));
      let line = t('rules.conflict', {
        first: `<strong class="conflict-name">${esc(c.first.name)}</strong>`,
        second: `<strong class="conflict-name">${esc(c.second.name)}</strong>`,
        ext,
      });
      if (idx === shown.length - 1 && more > 0) line += ` <span class="conflict-more">${t('rules.conflictMore', { n: num(more) })}</span>`;
      return `<div class="banner banner-warn" role="status">${icon('triangle-alert')}<div class="banner-body">${line}</div></div>`;
    }).join('');
    return `<div class="banners">
      <div class="banner banner-info">${icon('shield-check')}<div class="banner-body">${esc(t('rules.info'))}</div></div>
      ${items}
    </div>`;
  }

  const PATTERN_LABEL = {
    Contains: 'rules.pattern.contains',
    StartsWith: 'rules.pattern.startsWith',
    EndsWith: 'rules.pattern.endsWith',
  };

  function matchChips(rule) {
    const chips = [];
    for (const ext of rule.extensions || []) {
      chips.push(`<span class="pattern-chip"><span class="pattern-val">.${esc(ext)}</span></span>`);
    }
    for (const raw of rule.filename_rules || []) {
      if (!raw || typeof raw !== 'object') continue;
      const entry = Object.entries(raw)[0];
      if (!entry) continue;
      const [kind, value] = entry;
      const labelKey = PATTERN_LABEL[kind];
      const label = labelKey && hasKey(labelKey) ? t(labelKey) : kind;
      chips.push(`<span class="pattern-chip"><span class="pattern-key">${esc(label)}</span><span class="pattern-val">${esc(value)}</span></span>`);
    }
    if (chips.length === 0) chips.push(`<span class="pattern-chip">${esc(t('rules.match.any'))}</span>`);
    return chips.join('');
  }

  function previewPanel(rule) {
    const entry = state.rulePreview.get(rule.id);
    if (!entry) return '';
    if (entry.error) {
      return `<div class="preview-panel preview-error">
        <div class="preview-head">${icon('triangle-alert')}<span class="preview-title">${esc(t('rules.preview.errorTitle'))}</span></div>
        <div class="result-error" role="alert">${errorText(entry.error)}</div>
      </div>`;
    }
    const report = entry.report || {};
    const planned = Array.isArray(report.planned) ? report.planned : [];
    const skipped = Array.isArray(report.skipped) ? report.skipped : [];
    const planRows = planned.slice(0, 8).map((item) => {
      const source = item.source || '';
      const dest = item.destination || '';
      const kind = String(item.action || 'move');
      const negative = kind === 'skip_duplicate' || kind === 'recycle_duplicate';
      const chipClass = negative ? 'mini-chip-neutral' : 'mini-chip-accent';
      const labelKey = `plan.${kind}`;
      const label = hasKey(labelKey) ? t(labelKey) : kind;
      const renamed = item.collision_renamed ? `<span class="mini-chip mini-chip-warn">${esc(t('rules.preview.autoRenamed'))}</span>` : '';
      const target = dest
        ? `${icon('arrow-right', 'flip-rtl')}<span class="preview-dest" title="${tip(dest)}">${bdi(tailPath(dest))}</span>`
        : '';
      return `<div class="preview-row">
        <span class="mini-chip ${chipClass}">${esc(label)}</span>
        <span class="preview-file" title="${tip(source)}">${bdi(basename(source))}</span>
        ${target}
        ${renamed}
      </div>`;
    }).join('');
    const skipRows = skipped.slice(0, 5).map((item) => {
      const path = item.path || '';
      return `<div class="preview-row">
        <span class="preview-file" title="${tip(path)}">${bdi(basename(path))}</span>
        <span class="mini-chip mini-chip-neutral">${esc(skipLabel(item.reason))}</span>
      </div>`;
    }).join('');
    const morePlanned = planned.length > 8 ? `<div class="preview-more">${t('rules.preview.more', { n: num(planned.length - 8) })}</div>` : '';
    const moreSkipped = skipped.length > 5 ? `<div class="preview-more">${t('rules.preview.more', { n: num(skipped.length - 5) })}</div>` : '';
    return `<div class="preview-panel">
      <div class="preview-head">${icon('circle-play')}<span class="preview-title">${esc(t('rules.preview.title'))}</span></div>
      <div class="preview-summary">${t('rules.preview.summary', { scanned: num(report.scanned || 0), planned: num(planned.length), skipped: num(skipped.length) })}</div>
      <div class="preview-note">${icon('info')}<span>${esc(t('rules.preview.note'))}</span></div>
      ${report.dry_run ? `<div class="preview-note preview-note-warn">${icon('circle-play')}<span>${esc(t('rules.preview.dryRunLive'))}</span></div>` : ''}
      ${planned.length
        ? `<div class="preview-group"><div class="preview-group-title">${esc(t('rules.preview.planned'))}</div>${planRows}${morePlanned}</div>`
        : `<div class="preview-empty">${esc(t('rules.preview.none'))}</div>`}
      ${skipped.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('rules.preview.skipped'))}</div>${skipRows}${moreSkipped}</div>` : ''}
    </div>`;
  }

  function ruleStatusChip(rule) {
    if (rule.enabled) return `<span class="chip chip-on"><span class="dot"></span>${esc(t('rules.status.active'))}</span>`;
    if (!rule.previewed) return `<span class="chip chip-warn"><span class="dot"></span>${esc(t('rules.status.needsPreview'))}</span>`;
    return `<span class="chip chip-neutral"><span class="dot"></span>${esc(t('rules.status.disabled'))}</span>`;
  }

  function ruleCard(rule, index, rules) {
    const open = state.expanded.has(rule.id);
    const busy = state.previewBusy.has(rule.id);
    const toggleLabel = t('rules.toggleAria', { name: rule.name });
    const expandLabel = t(open ? 'rules.expandHide' : 'rules.expandShow');
    const mainAria = `${rule.name} - ${expandLabel}`;
    const head = `<div class="rule-head" data-rule-id="${rule.id}">
      <span class="rule-grip" draggable="true" data-drag-handle="${rule.id}" title="${attr(t('rules.dragAria', { name: rule.name }))}">${icon('grip-vertical')}</span>
      <span class="rule-icon">${icon(ruleIcon(rule))}</span>
      <button type="button" class="rule-main rule-main-btn" id="rule-main-${rule.id}" data-action="rule-toggle-expand" data-id="${rule.id}" aria-expanded="${open}" aria-controls="rule-body-${rule.id}" aria-label="${attr(mainAria)}">
        <span class="rule-name">${esc(rule.name)}</span>
        <span class="rule-route"><span class="path" title="${tip(rule.source)}">${bdi(tailPath(rule.source))}</span>${icon('arrow-right', 'flip-rtl')}<span class="path" title="${tip(rule.destination)}">${bdi(tailPath(rule.destination))}</span></span>
      </button>
      ${ruleStatusChip(rule)}
      <button type="button" class="switch" id="rule-switch-${rule.id}" role="switch" aria-checked="${rule.enabled}" aria-label="${attr(toggleLabel)}" data-action="rule-toggle-enabled" data-id="${rule.id}"><span class="switch-knob"></span></button>
      <button type="button" class="rule-chevron" id="rule-chevron-${rule.id}" data-action="rule-toggle-expand" data-id="${rule.id}" aria-expanded="${open}" aria-controls="rule-body-${rule.id}" aria-label="${attr(expandLabel)}">${icon('chevron-down')}</button>
    </div>`;
    if (!open) return `<article class="rule-card card" data-rule-card="${rule.id}">${head}</article>`;
    const subfolders = rule.date_subfolders ? t('rules.subfolders.on', { pattern: 'YYYY/MM' }) : t('rules.subfolders.off');
    const body = `<div class="rule-body" id="rule-body-${rule.id}">
      <div class="rule-details">
        <div class="detail">
          <div class="detail-label">${esc(t('rules.detail.matches'))}</div>
          <div class="pattern-list">${matchChips(rule)}</div>
          <div class="detail-sub">${esc(t('rules.subfolders'))}: ${esc(subfolders)}</div>
          <div class="detail-sub">${esc(t('rules.recursive'))}: ${esc(t(rule.recursive ? 'rules.recursive.on' : 'rules.recursive.off'))}</div>
        </div>
        <div class="detail">
          <div class="detail-label">${esc(t('rules.detail.destination'))}</div>
          <span class="detail-line"><bdi class="path" title="${tip(rule.destination)}">${esc(rule.destination)}</bdi></span>
          <div class="detail-sub">${esc(t('rules.dryRun'))}: ${esc(t(rule.dry_run ? 'rules.dryRun.on' : 'rules.dryRun.off'))}</div>
        </div>
        <div class="detail">
          <div class="detail-label">${esc(t('rules.detail.duplicates'))}</div>
          <span class="detail-line">${dupLabel(rule.duplicate_mode)}</span>
        </div>
      </div>
      ${previewPanel(rule)}
      <div class="rule-foot">
        <div class="rule-foot-group">
          <button type="button" class="btn" id="rule-preview-${rule.id}" data-action="rule-preview" data-id="${rule.id}" aria-label="${attr(t('rules.previewAria', { name: rule.name }))}" ${busy ? 'disabled' : ''}>${icon('circle-play')}<span>${esc(busy ? t('rules.previewing') : t('rules.preview'))}</span></button>
          <button type="button" class="btn" id="rule-edit-${rule.id}" data-action="rule-edit" data-id="${rule.id}" aria-label="${attr(t('rules.editAria', { name: rule.name }))}">${icon('file-text')}<span>${esc(t('rules.edit'))}</span></button>
        </div>
        <div class="rule-foot-group">
          <button type="button" class="btn btn-ghost btn-icon" id="rule-up-${rule.id}" data-action="rule-move" data-dir="-1" data-id="${rule.id}" aria-label="${attr(t('rules.moveUpAria', { name: rule.name }))}" title="${attr(t('rules.moveUp'))}" ${index === 0 ? 'disabled' : ''}>${icon('chevron-down', 'rot-180')}</button>
          <button type="button" class="btn btn-ghost btn-icon" id="rule-down-${rule.id}" data-action="rule-move" data-dir="1" data-id="${rule.id}" aria-label="${attr(t('rules.moveDownAria', { name: rule.name }))}" title="${attr(t('rules.moveDown'))}" ${index === rules.length - 1 ? 'disabled' : ''}>${icon('chevron-down')}</button>
          <button type="button" class="btn btn-danger" id="rule-delete-${rule.id}" data-action="rule-delete" data-id="${rule.id}" aria-label="${attr(t('rules.deleteAria', { name: rule.name }))}">${icon('trash-2')}<span>${esc(t('rules.delete'))}</span></button>
        </div>
      </div>
    </div>`;
    return `<article class="rule-card card is-open" data-rule-card="${rule.id}">${head}${body}</article>`;
  }

  function viewRules() {
    const rules = state.snap.config.rules || [];
    const summary = rulesSummary(rules);
    const conflicts = ruleConflicts(rules);
    const header = `<div class="page-header">
      <div class="page-heading">
        <h1 class="page-title">${esc(t('rules.title'))}</h1>
        <p class="page-subtitle">${esc(t('rules.subtitle'))}${summary.total > 0 ? `<span class="sep">·</span>${esc(t('rules.count', { enabled: String(summary.enabled), total: String(summary.total) }))}` : ''}</p>
      </div>
      <div class="page-actions">
        ${summary.total > 0 ? `<button type="button" class="btn btn-primary" id="rule-new" data-action="rule-new">${icon('plus')}<span>${esc(t('rules.new'))}</span></button>` : ''}
      </div>
    </div>`;
    let list;
    if (summary.total === 0) {
      list = emptyState(
        'sparkles',
        'rules.emptyTitle',
        'rules.emptyBody',
        `<button type="button" class="btn btn-primary" id="rule-new-empty" data-action="rule-new">${icon('plus')}<span>${esc(t('rules.new'))}</span></button>
         <button type="button" class="btn" id="rules-restore-empty" data-action="rules-restore">${icon('sparkles')}<span>${esc(t('rules.restore'))}</span></button>`,
        'rules-empty'
      );
    } else {
      list = `<div class="rule-list">${rules.map((rule, index) => ruleCard(rule, index, rules)).join('')}</div>
        <div class="rules-foot">
          <button type="button" class="btn btn-ghost" id="rules-restore" data-action="rules-restore">${icon('sparkles')}<span>${esc(t('rules.restore'))}</span></button>
        </div>`;
    }
    return `${header}${renderRuleBanners(conflicts)}${list}`;
  }

  // -------------------------------------------------------------------------
  // Rule editor
  // -------------------------------------------------------------------------

  const PATTERN_TO_UI = { Contains: 'contains', StartsWith: 'startsWith', EndsWith: 'endsWith' };
  const DUPLICATE_MODES = ['Skip', 'MoveToDuplicates', 'RecycleBin'];

  function newEditorDraft() {
    return {
      mode: 'new',
      id: 0,
      name: '',
      source: '',
      destination: '',
      extensions: '',
      patterns: [],
      duplicate_mode: 'Skip',
      date_subfolders: false,
      dry_run: false,
      recursive: true,
      busy: false,
      errorHtml: '',
      original: null,
      prevEnabled: false,
      returnTo: 'rule-new',
    };
  }

  function editEditorDraft(rule) {
    const patterns = [];
    for (const raw of rule.filename_rules || []) {
      if (!raw || typeof raw !== 'object') continue;
      const entry = Object.entries(raw)[0];
      if (!entry) continue;
      patterns.push({ kind: PATTERN_TO_UI[entry[0]] || 'contains', text: String(entry[1]) });
    }
    return {
      mode: 'edit',
      id: rule.id,
      name: rule.name || '',
      source: rule.source || '',
      destination: rule.destination || '',
      extensions: (rule.extensions || []).join(', '),
      patterns,
      duplicate_mode: rule.duplicate_mode || 'Skip',
      date_subfolders: !!rule.date_subfolders,
      dry_run: !!rule.dry_run,
      recursive: !!rule.recursive,
      busy: false,
      errorHtml: '',
      original: {
        enabled: !!rule.enabled,
        previewed: !!rule.previewed,
      },
      prevEnabled: !!rule.enabled,
      returnTo: `#rule-edit-${rule.id}`,
    };
  }

  function renderEditor() {
    const ed = state.editor;
    if (!ed) return '';
    const title = ed.mode === 'new' ? t('editor.newTitle') : t('editor.editTitle');
    const patternRows = ed.patterns.map((p, i) => `<div class="pattern-row">
        <select class="select pattern-kind" id="pattern-kind-${i}" data-editor-input="pattern-kind" data-index="${i}" aria-label="${attr(t('editor.patterns'))}" ${ed.busy ? 'disabled' : ''}>
          ${['contains', 'startsWith', 'endsWith'].map((k) => `<option value="${k}"${p.kind === k ? ' selected' : ''}>${esc(t(`rules.pattern.${k}`))}</option>`).join('')}
        </select>
        <input type="text" class="input pattern-text" id="pattern-text-${i}" data-editor-input="pattern-text" data-index="${i}" value="${esc(p.text)}" placeholder="${attr(t('editor.patternPlaceholder'))}" aria-label="${attr(t('editor.patterns'))}" autocomplete="off" spellcheck="false" dir="auto" ${ed.busy ? 'disabled' : ''}>
        <button type="button" class="btn btn-ghost btn-icon" id="editor-pattern-remove-${i}" data-action="editor-pattern-remove" data-index="${i}" aria-label="${attr(t('editor.patternRemove'))}" title="${attr(t('editor.patternRemove'))}" ${ed.busy ? 'disabled' : ''}>${icon('trash-2')}</button>
      </div>`).join('');
    const dupOptions = DUPLICATE_MODES.map((mode) => {
      const key = mode === 'MoveToDuplicates' ? 'editor.dup.move' : mode === 'RecycleBin' ? 'editor.dup.recycle' : 'editor.dup.skip';
      return `<option value="${mode}"${ed.duplicate_mode === mode ? ' selected' : ''}>${esc(t(key))}</option>`;
    }).join('');
    return `<div class="modal-overlay" data-overlay="editor">
      <div class="modal card" role="dialog" aria-modal="true" aria-labelledby="editor-title">
        <div class="modal-head">
          <h2 class="modal-title" id="editor-title">${esc(title)}</h2>
          <button type="button" class="btn btn-ghost btn-icon modal-close" id="editor-close-x" data-action="editor-close" aria-label="${attr(t('common.close'))}" title="${attr(t('common.close'))}" ${ed.busy ? 'disabled' : ''}>${icon('plus', 'rot-45')}</button>
        </div>
        <div class="modal-body">
          <div class="field">
            <label class="field-label" for="rule-name">${esc(t('editor.name'))}</label>
            <input type="text" class="input" id="rule-name" data-editor-input="name" value="${esc(ed.name)}" placeholder="${attr(t('editor.namePlaceholder'))}" autocomplete="off" maxlength="120" ${ed.busy ? 'disabled' : ''}>
          </div>
          <div class="field">
            <label class="field-label" for="rule-source">${esc(t('editor.source'))}</label>
            <div class="input-row">
              <input type="text" class="input ltr-input" id="rule-source" data-editor-input="source" value="${esc(ed.source)}" dir="ltr" autocomplete="off" spellcheck="false" ${ed.busy ? 'disabled' : ''}>
              <button type="button" class="btn" id="rule-source-browse" data-action="editor-browse" data-target="source" aria-label="${attr(t('editor.browseTitle'))}" ${ed.busy ? 'disabled' : ''}>${icon('folder-open')}<span>${esc(t('editor.browse'))}</span></button>
            </div>
          </div>
          <div class="field">
            <label class="field-label" for="rule-destination">${esc(t('editor.destination'))}</label>
            <div class="input-row">
              <input type="text" class="input ltr-input" id="rule-destination" data-editor-input="destination" value="${esc(ed.destination)}" dir="ltr" autocomplete="off" spellcheck="false" ${ed.busy ? 'disabled' : ''}>
              <button type="button" class="btn" id="rule-destination-browse" data-action="editor-browse" data-target="destination" aria-label="${attr(t('editor.browseTitle'))}" ${ed.busy ? 'disabled' : ''}>${icon('folder-open')}<span>${esc(t('editor.browse'))}</span></button>
            </div>
          </div>
          <div class="field-row">
            <div class="field">
              <label class="field-label" for="rule-extensions">${esc(t('editor.extensions'))}</label>
              <input type="text" class="input ltr-input" id="rule-extensions" data-editor-input="extensions" value="${esc(ed.extensions)}" placeholder="${esc(t('editor.extPlaceholder'))}" dir="ltr" autocomplete="off" spellcheck="false" aria-describedby="rule-ext-hint" ${ed.busy ? 'disabled' : ''}>
              <div class="field-hint" id="rule-ext-hint">${esc(t('editor.extHint'))}</div>
            </div>
            <div class="field">
              <label class="field-label" for="rule-duplicates">${esc(t('editor.dup'))}</label>
              <select class="select" id="rule-duplicates" data-editor-input="duplicate_mode" ${ed.busy ? 'disabled' : ''}>${dupOptions}</select>
            </div>
          </div>
          <div class="field">
            <div class="field-label">${esc(t('editor.patterns'))}</div>
            <div class="field-hint">${esc(t('editor.patternsHint'))}</div>
            ${patternRows ? `<div class="pattern-rows">${patternRows}</div>` : ''}
            <div class="form-actions">
              <button type="button" class="btn btn-sm" id="editor-pattern-add" data-action="editor-pattern-add" ${ed.busy ? 'disabled' : ''}>${icon('plus')}<span>${esc(t('editor.patternAdd'))}</span></button>
            </div>
          </div>
          <div class="check-list">
            <label class="check-row" for="rule-recursive"><input type="checkbox" id="rule-recursive" data-editor-input="recursive" ${ed.recursive ? 'checked' : ''} ${ed.busy ? 'disabled' : ''}><span>${esc(t('editor.opt.recursive'))}</span></label>
            <label class="check-row" for="rule-subfolders"><input type="checkbox" id="rule-subfolders" data-editor-input="date_subfolders" ${ed.date_subfolders ? 'checked' : ''} ${ed.busy ? 'disabled' : ''}><span>${esc(t('editor.opt.subfolders'))}</span></label>
            <label class="check-row" for="rule-dryrun"><input type="checkbox" id="rule-dryrun" data-editor-input="dry_run" ${ed.dry_run ? 'checked' : ''} ${ed.busy ? 'disabled' : ''}><span>${esc(t('editor.opt.dryRun'))}</span></label>
          </div>
          <div class="form-hint">${icon('info')}<span>${esc(t(ed.mode === 'new' ? 'editor.note' : 'editor.noteEdit'))}</span></div>
          ${ed.errorHtml ? `<div class="field-error" role="alert">${ed.errorHtml}</div>` : ''}
        </div>
        <div class="modal-actions">
          <button type="button" class="btn btn-ghost" id="editor-cancel" data-action="editor-close" ${ed.busy ? 'disabled' : ''}>${esc(t('common.cancel'))}</button>
          <button type="button" class="btn btn-primary" id="editor-save" data-action="editor-save" ${ed.busy ? 'disabled' : ''}>${ed.busy ? esc(t('common.saving')) : esc(t(ed.mode === 'new' ? 'editor.create' : 'editor.save'))}</button>
        </div>
      </div>
    </div>`;
  }

  function syncEditorFromDom() {
    const ed = state.editor;
    if (!ed) return;
    const text = (id, field) => {
      const el = document.getElementById(id);
      if (el) ed[field] = el.value;
    };
    text('rule-name', 'name');
    text('rule-source', 'source');
    text('rule-destination', 'destination');
    text('rule-extensions', 'extensions');
    const dup = document.getElementById('rule-duplicates');
    if (dup) ed.duplicate_mode = dup.value;
    const check = (id, field) => {
      const el = document.getElementById(id);
      if (el) ed[field] = !!el.checked;
    };
    check('rule-recursive', 'recursive');
    check('rule-subfolders', 'date_subfolders');
    check('rule-dryrun', 'dry_run');
    document.querySelectorAll('[data-editor-input="pattern-kind"]').forEach((el) => {
      const index = Number(el.getAttribute('data-index'));
      if (index >= 0 && index < ed.patterns.length) ed.patterns[index].kind = el.value;
    });
    document.querySelectorAll('[data-editor-input="pattern-text"]').forEach((el) => {
      const index = Number(el.getAttribute('data-index'));
      if (index >= 0 && index < ed.patterns.length) ed.patterns[index].text = el.value;
    });
  }

  // Returns the normalised extension list, or null when a token is invalid.
  function parseExtensions(text) {
    const tokens = String(text || '').split(/[\s,;]+/).filter(Boolean);
    const out = [];
    for (const token of tokens) {
      let value = token.toLowerCase();
      while (value.startsWith('*') || value.startsWith('.')) value = value.slice(1);
      if (!/^[a-z0-9][a-z0-9+-]*$/.test(value)) return null;
      if (!out.includes(value)) out.push(value);
    }
    return out;
  }

  function openEditor(draft) {
    state.editor = draft;
    state.pendingFocus = draft.mode === 'new' ? ['#rule-name'] : ['#rule-name'];
    render();
  }

  function closeEditor() {
    const ed = state.editor;
    if (!ed || ed.busy) return;
    state.editor = null;
    const back = ed.returnTo || 'rule-new';
    state.pendingFocus = [back, '#rule-new', '#rule-new-empty'];
    render();
  }

  async function saveEditor() {
    const ed = state.editor;
    if (!ed || ed.busy) return;
    syncEditorFromDom();
    const name = ed.name.trim();
    const source = ed.source.trim();
    const destination = ed.destination.trim();
    let error = '';
    let focusSel = null;
    const patterns = [];
    let extensions = [];
    if (!name) {
      error = t('editor.err.name');
      focusSel = '#rule-name';
    } else if (!source) {
      error = t('editor.err.source');
      focusSel = '#rule-source';
    } else if (!destination) {
      error = t('editor.err.destination');
      focusSel = '#rule-destination';
    }
    if (!error) {
      extensions = parseExtensions(ed.extensions);
      if (extensions === null) {
        error = t('editor.err.ext');
        focusSel = '#rule-extensions';
      }
    }
    if (!error) {
      let badIndex = -1;
      for (let i = 0; i < ed.patterns.length; i += 1) {
        const text = String(ed.patterns[i].text || '').trim();
        if (!text) {
          badIndex = i;
          break;
        }
        patterns.push({ [PATTERN_TO_WIRE[ed.patterns[i].kind] || 'Contains']: text });
      }
      if (badIndex >= 0) {
        error = t('editor.err.pattern');
        focusSel = `#pattern-text-${badIndex}`;
      }
    }
    if (error) {
      ed.errorHtml = esc(error);
      state.pendingFocus = [focusSel || '#editor-save'];
      render();
      return;
    }
    const base = ed.mode === 'edit' && ed.original ? ed.original : { enabled: false, previewed: false };
    const rule = {
      id: ed.id,
      name,
      source,
      destination,
      extensions,
      filename_rules: patterns,
      enabled: !!base.enabled,
      previewed: !!base.previewed,
      date_subfolders: !!ed.date_subfolders,
      duplicate_mode: ed.duplicate_mode || 'Skip',
      dry_run: !!ed.dry_run,
      recursive: !!ed.recursive,
    };
    ed.busy = true;
    ed.errorHtml = '';
    render();
    const mode = ed.mode;
    const ruleId = ed.id;
    const wasEnabled = ed.prevEnabled;
    const reply = await runBusy(() => send({ cmd: 'upsert_rule', rule }));
    if (state.editor !== ed) return;
    if (reply.kind === '__transport_error') {
      ed.busy = false;
      goOffline(reply);
      return;
    }
    ed.busy = false;
    if (reply.kind === 'error') {
      ed.errorHtml = errorText(reply);
      state.pendingFocus = ['#editor-save'];
      render();
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      ed.errorHtml = errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` });
      state.pendingFocus = ['#editor-save'];
      render();
      return;
    }
    const next = reply.snapshot;
    state.editor = null;
    applySnapshot(next);
    state.view = 'rules';
    const rules = next.config.rules || [];
    if (mode === 'new') {
      const created = rules.length ? rules[rules.length - 1] : null;
      if (created) {
        state.expanded.add(created.id);
        state.pendingFocus = [`#rule-preview-${created.id}`, `#rule-main-${created.id}`];
        state.pendingScroll = `#rule-main-${created.id}`;
      } else {
        state.pendingFocus = ['#rule-new'];
      }
      render();
      toast('ok', esc(t('toast.ruleCreated')));
      return;
    }
    const updated = rules.find((r) => r.id === ruleId) || null;
    if (updated && wasEnabled && !updated.enabled) {
      state.pendingFocus = [`#rule-preview-${updated.id}`, `#rule-edit-${updated.id}`, `#rule-main-${updated.id}`];
      render();
      toast('warn', esc(t('toast.ruleSavedNeedsPreview')));
    } else {
      state.pendingFocus = [`#rule-edit-${ruleId}`, `#rule-main-${ruleId}`, '#rule-new'];
      render();
      toast('ok', esc(t('toast.ruleSaved')));
    }
  }

  async function browseEditorFolder(target) {
    const ed = state.editor;
    if (!ed || ed.busy) return;
    const buttonId = target === 'source' ? 'rule-source-browse' : 'rule-destination-browse';
    try {
      const picked = await runBusy(() => invokeCmd('pick_folder', { title: t('editor.browseTitle') }));
      if (!state.editor) return;
      if (typeof picked === 'string' && picked) {
        ed[target] = picked;
        ed.errorHtml = '';
        state.pendingFocus = [`#${buttonId}`];
        render();
      }
    } catch (err) {
      toast('warn', errorText(failureFromError(err)));
      state.pendingFocus = [`#${buttonId}`];
      render();
    }
  }

  // -------------------------------------------------------------------------
  // Local profile dialog (edit name or photo, remove the local profile)
  // -------------------------------------------------------------------------

  function renderProfileModal() {
    const pm = state.profileModal;
    if (!pm) return '';
    const cfg = state.snap ? state.snap.config : {};
    const hasPhoto = !!cfg.profile_picture;
    return `<div class="modal-overlay" data-overlay="profile">
      <div class="modal modal-profile card" role="dialog" aria-modal="true" aria-labelledby="profile-title">
        <div class="modal-head">
          <h2 class="modal-title" id="profile-title">${esc(t('profile.modalTitle'))}</h2>
          <button type="button" class="btn btn-ghost btn-icon modal-close" id="profile-close-x" data-action="profile-close" aria-label="${attr(t('common.close'))}" title="${attr(t('common.close'))}" ${pm.busy ? 'disabled' : ''}>${icon('plus', 'rot-45')}</button>
        </div>
        <div class="modal-body">
          <div class="profile-edit">
            <div class="profile-edit-avatar">${avatarHtml(pm.name, 'avatar-xl')}</div>
            <div class="profile-photo-actions">
              <button type="button" class="btn btn-sm" id="profile-photo-pick" data-action="profile-pick-photo" ${pm.busy ? 'disabled' : ''}>${icon('image')}<span>${esc(hasPhoto ? t('profile.photoChange') : t('profile.photoAdd'))}</span></button>
              ${hasPhoto ? `<button type="button" class="btn btn-ghost btn-sm" id="profile-photo-remove" data-action="profile-remove-photo" ${pm.busy ? 'disabled' : ''}>${icon('trash-2')}<span>${esc(t('profile.photoRemove'))}</span></button>` : ''}
              <div class="field-hint">${esc(t('welcome.photoHint'))}</div>
            </div>
          </div>
          <div class="field">
            <label class="field-label" for="profile-name">${esc(t('profile.nameLabel'))}</label>
            <input type="text" class="input" id="profile-name" value="${esc(pm.name)}" placeholder="${attr(t('profile.namePlaceholder'))}" maxlength="${MAX_PROFILE_NAME}" autocomplete="off" spellcheck="false" dir="auto" ${pm.busy ? 'disabled' : ''}>
          </div>
          <p class="profile-local-note">${icon('shield-check')}<span>${esc(t('profile.localNote'))}</span></p>
          ${pm.error ? `<div class="field-error" id="profile-error" role="alert">${pm.error}</div>` : ''}
        </div>
        <div class="modal-actions profile-actions">
          <button type="button" class="btn btn-sm btn-danger" id="profile-remove" data-action="profile-remove" ${pm.busy ? 'disabled' : ''}>${icon('trash-2')}<span>${esc(t('profile.remove'))}</span></button>
          <div class="profile-actions-end">
            <button type="button" class="btn btn-ghost" id="profile-cancel" data-action="profile-close" ${pm.busy ? 'disabled' : ''}>${esc(t('common.cancel'))}</button>
            <button type="button" class="btn btn-primary" id="profile-save" data-action="profile-save" ${pm.busy ? 'disabled' : ''}>${pm.busy ? esc(t('common.saving')) : esc(t('common.save'))}</button>
          </div>
        </div>
      </div>
    </div>`;
  }

  // -------------------------------------------------------------------------
  // Confirmation dialog
  // -------------------------------------------------------------------------

  function renderConfirm() {
    const cf = state.confirm;
    if (!cf) return '';
    const okClass = cf.danger ? 'btn-danger-solid' : 'btn-primary';
    return `<div class="modal-overlay" data-overlay="confirm">
      <div class="modal modal-sm card" role="alertdialog" aria-modal="true" aria-labelledby="confirm-title" aria-describedby="confirm-body">
        <h2 class="modal-title" id="confirm-title">${esc(cf.title)}</h2>
        <div class="modal-body"><p class="confirm-body" id="confirm-body">${cf.bodyHtml}</p></div>
        <div class="modal-actions">
          <button type="button" class="btn btn-ghost" id="confirm-cancel" data-action="confirm-cancel" ${cf.busy ? 'disabled' : ''}>${esc(t('common.cancel'))}</button>
          <button type="button" class="btn ${okClass}" id="confirm-ok" data-action="confirm-ok" ${cf.busy ? 'disabled' : ''}>${esc(cf.busy ? t('common.working') : cf.okLabel)}</button>
        </div>
      </div>
    </div>`;
  }

  function openConfirm(options) {
    const returnTo = options.returnTo || activeId();
    state.confirm = {
      title: options.title || '',
      bodyHtml: options.bodyHtml || '',
      okLabel: options.okLabel || t('common.save'),
      danger: !!options.danger,
      action: options.action,
      busy: false,
      returnTo,
      data: options.data || {},
    };
    state.pendingFocus = ['#confirm-cancel'];
    render();
  }

  function cancelConfirm() {
    const cf = state.confirm;
    if (!cf || cf.busy) return;
    state.confirm = null;
    state.pendingFocus = cf.returnTo ? [cf.returnTo] : null;
    render();
  }

  function expectOk(reply) {
    if (reply && reply.kind === 'ok' && reply.snapshot) return reply.snapshot;
    return null;
  }

  async function confirmOk() {
    const cf = state.confirm;
    if (!cf || cf.busy) return;
    if (typeof cf.action === 'function') await cf.action(cf);
  }

  async function doDeclineTerms(cf) {
    cf.busy = true;
    state.welcome.busy = true;
    render();
    try {
      await invokeCmd('quit_app');
    } catch (err) {
      if (state.confirm === cf) state.confirm = null;
      state.welcome.busy = false;
      toast('warn', errorText(failureFromError(err)));
      render();
    }
  }

  async function doDeleteRule(cf) {
    if (cf.busy) return;
    cf.busy = true;
    render();
    const ruleId = cf.data.ruleId;
    const before = state.snap ? state.snap.config.rules || [] : [];
    const index = before.findIndex((r) => r.id === ruleId);
    const neighbour = index >= 0 ? before[index + 1] || before[index - 1] || null : null;
    const reply = await runBusy(() => send({ cmd: 'delete_rule', rule_id: ruleId }));
    if (state.confirm === cf) state.confirm = null;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      toast('warn', errorText(reply));
      state.pendingFocus = [`#rule-main-${ruleId}`, '#rule-new'];
      render();
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      render();
      return;
    }
    state.expanded.delete(ruleId);
    state.rulePreview.delete(ruleId);
    state.previewBusy.delete(ruleId);
    applySnapshot(reply.snapshot);
    state.pendingFocus = [neighbour ? `#rule-main-${neighbour.id}` : '#rule-new', '#rule-new', '#rule-new-empty'];
    render();
    toast('ok', esc(t('toast.ruleDeleted')));
  }

  // -------------------------------------------------------------------------
  // Cleanup
  // -------------------------------------------------------------------------

  function cleanupConfig() {
    const cfg = state.snap.config;
    return {
      enabled: !!cfg.cleanup_enabled,
      days: Number(cfg.cleanup_after_days) || 0,
      folders: Array.isArray(cfg.cleanup_folders) ? cfg.cleanup_folders.slice() : [],
    };
  }

  function cleanupDraftState() {
    if (state.cleanupDraft) return state.cleanupDraft;
    const cfg = cleanupConfig();
    return { enabled: cfg.enabled, days: String(cfg.days), folders: cfg.folders.slice(), error: '' };
  }

  function cleanupDiffers(d) {
    const cfg = cleanupConfig();
    if (!!d.enabled !== cfg.enabled) return true;
    const text = String(d.days === null || d.days === undefined ? '' : d.days).trim();
    if (!/^\d+$/.test(text)) return true;
    if (Number(text) !== Number(cfg.days)) return true;
    return !listsEqual(d.folders || [], cfg.folders);
  }

  function cleanupDirty() {
    return !!(state.cleanupDraft && cleanupDiffers(state.cleanupDraft));
  }

  function touchCleanup(patch) {
    const base = cleanupDraftState();
    const next = {
      enabled: !!base.enabled,
      days: String(base.days),
      folders: (base.folders || []).slice(),
      error: '',
      ...patch,
    };
    state.cleanupDraft = cleanupDiffers(next) ? next : null;
  }

  function cleanupPreviewMatchesConfig() {
    if (!state.cleanupPreview || !state.cleanupPreviewFor) return false;
    const cfg = cleanupConfig();
    return state.cleanupPreviewFor.days === cfg.days && listsEqual(state.cleanupPreviewFor.folders, cfg.folders);
  }

  function relTimePlain(unix) {
    const value = Number(unix) || 0;
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - value);
    if (diff < 60) return t('time.justNow');
    const minutes = Math.floor(diff / 60);
    if (minutes < 60) return minutes === 1 ? t('time.min.one') : t('time.min.many', { n: minutes });
    const hours = Math.floor(minutes / 60);
    if (hours < 24) return hours === 1 ? t('time.hr.one') : t('time.hr.many', { n: hours });
    const days = Math.floor(hours / 24);
    if (days === 1) return t('time.yesterday');
    if (days < 14) return t('time.day.many', { n: days });
    return shortDate(value);
  }

  function refusedRows(refused) {
    return refused.map((r) => `<div class="preview-row">
      <span class="preview-file" title="${tip(r.path)}">${bdi(r.path)}</span>
      <span class="mini-chip mini-chip-warn" title="${attr(r.detail || '')}">${esc(refusalLabel(r.reason))}</span>
    </div>`).join('');
  }

  function cleanupPreviewPanel(pv) {
    const items = Array.isArray(pv.items) ? pv.items : [];
    const refused = Array.isArray(pv.refused_folders) ? pv.refused_folders : [];
    const skipped = Array.isArray(pv.skipped) ? pv.skipped : [];
    const space = Array.isArray(pv.bin_space) ? pv.bin_space : [];
    const itemRows = items.slice(0, 12).map((item) => `<div class="preview-row">
        <span class="preview-file" title="${tip(item.path)}">${bdi(basename(item.path))}</span>
        <span class="preview-size">${bytesHtml(item.size)}</span>
        <span class="preview-when" data-unix="${Number(item.last_activity_unix) || 0}" title="${attr(t('cleanup.preview.lastActivity', { when: relTimePlain(item.last_activity_unix) }))}">${relTime(item.last_activity_unix)}</span>
      </div>`).join('');
    const skipRows = skipped.slice(0, 6).map((s) => `<div class="preview-row">
        <span class="preview-file" title="${tip(s.path)}">${bdi(basename(s.path))}</span>
        <span class="mini-chip mini-chip-neutral">${cleanupSkipLabel(s.reason)}</span>
      </div>`).join('');
    const binLines = space.map((b) => {
      const cap = Number(b.capacity_bytes) || 0;
      const used = Number(b.used_bytes) || 0;
      const planned = Number(b.planned_bytes) || 0;
      const remaining = Math.max(0, cap - used - planned);
      return `<div class="bin-line">${t('cleanup.preview.binLine', {
        volume: bdi(b.volume || ''),
        planned: bytesHtml(planned),
        remaining: bytesHtml(remaining),
        capacity: bytesHtml(cap),
      })}</div>`;
    }).join('');
    return `<div class="result-panel card">
      <div class="result-head">
        ${icon('circle-play')}
        <h2 class="result-title">${esc(t('cleanup.preview.title'))}</h2>
        <span class="result-time" data-unix="${Number(pv.generated_unix) || 0}">${relTime(pv.generated_unix)}</span>
      </div>
      <div class="result-body">
        <div class="result-summary">${t('cleanup.preview.summary', {
          examined: num(pv.examined_files || 0),
          count: num(items.length),
          size: bytesHtml(pv.total_bytes || 0),
          skipped: num(skipped.length),
          days: num(pv.days || 0),
        })}</div>
        ${items.length
          ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.preview.items'))}</div>${itemRows}${items.length > 12 ? `<div class="preview-more">${t('cleanup.preview.more', { n: num(items.length - 12) })}</div>` : ''}</div>`
          : `<div class="preview-empty">${esc(t('cleanup.preview.empty'))}</div>`}
        ${refused.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.preview.refused'))}</div>${refusedRows(refused)}</div>` : ''}
        ${binLines ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.preview.bin'))}</div>${binLines}</div>` : ''}
        ${skipped.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.preview.skipped'))}</div>${skipRows}${skipped.length > 6 ? `<div class="preview-more">${t('cleanup.preview.more', { n: num(skipped.length - 6) })}</div>` : ''}</div>` : ''}
      </div>
    </div>`;
  }

  function cleanupRunPanel(run) {
    if (!run.executed) {
      return `<div class="result-panel card">
        <div class="result-head">${icon('triangle-alert')}<h2 class="result-title">${esc(t('cleanup.run.blocked'))}</h2></div>
        <div class="result-body"><div class="result-summary result-summary-warn"><bdi dir="ltr" class="err-detail">${esc(run.blocked || '')}</bdi></div></div>
      </div>`;
    }
    const recycled = Array.isArray(run.recycled) ? run.recycled : [];
    const failed = Array.isArray(run.failed) ? run.failed : [];
    const skipped = Array.isArray(run.skipped) ? run.skipped : [];
    const refused = Array.isArray(run.refused_folders) ? run.refused_folders : [];
    const n = recycled.length;
    const failedCount = failed.length;
    const skippedCount = skipped.length;
    const recycledRows = recycled.slice(0, 12).map((item) => `<div class="preview-row">
        <span class="preview-file" title="${tip(item.path)}">${bdi(basename(item.path))}</span>
        <span class="preview-size">${bytesHtml(item.size)}</span>
      </div>`).join('');
    const failedRows = failed.map((f) => {
      const stageKey = `cleanup.run.stage.${f.stage || ''}`;
      const stage = hasKey(stageKey) ? t(stageKey) : String(f.stage || '');
      return `<div class="preview-row">
          <span class="preview-file" title="${tip(f.path)}">${bdi(basename(f.path))}</span>
          <span class="mini-chip mini-chip-danger">${esc(stage)}</span>
        </div>
        <div class="preview-fail-detail"><bdi dir="ltr">${esc(f.message || '')}</bdi></div>`;
    }).join('');
    const skipRows = skipped.slice(0, 6).map((s) => `<div class="preview-row">
        <span class="preview-file" title="${tip(s.path)}">${bdi(basename(s.path))}</span>
        <span class="mini-chip mini-chip-neutral">${cleanupSkipLabel(s.reason)}</span>
      </div>`).join('');
    return `<div class="result-panel card">
      <div class="result-head">${icon('recycle')}<h2 class="result-title">${esc(t('cleanup.run.title'))}</h2></div>
      <div class="result-body">
        ${n === 0 && failedCount === 0
          ? `<div class="preview-empty">${esc(t('cleanup.run.none'))}</div>`
          : `<div class="result-summary">${t('cleanup.run.summary', { n: num(n), size: bytesHtml(run.bytes || 0), skipped: num(skippedCount), failed: num(failedCount) })}</div>`}
        ${recycled.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.run.recycled'))}</div>${recycledRows}${recycled.length > 12 ? `<div class="preview-more">${t('cleanup.preview.more', { n: num(recycled.length - 12) })}</div>` : ''}</div>` : ''}
        ${failed.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.run.failed'))}</div>${failedRows}</div>` : ''}
        ${refused.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.preview.refused'))}</div>${refusedRows(refused)}</div>` : ''}
        ${skipped.length ? `<div class="preview-group"><div class="preview-group-title">${esc(t('cleanup.preview.skipped'))}</div>${skipRows}${skipped.length > 6 ? `<div class="preview-more">${t('cleanup.preview.more', { n: num(skipped.length - 6) })}</div>` : ''}</div>` : ''}
      </div>
    </div>`;
  }

  function viewCleanup() {
    const snap = state.snap;
    const cfg = cleanupConfig();
    const draft = cleanupDraftState();
    const dirty = cleanupDirty();
    const busy = state.cleanupBusy;
    const saving = busy === 'save';
    const previewing = busy === 'preview';
    const confirming = busy === 'confirm';
    const running = busy === 'run';

    const folderRows = draft.folders.map((p, i) => `<div class="folder-row">
        <span class="folder-row-icon" aria-hidden="true">${icon('folder')}</span>
        <span class="folder-row-path" title="${tip(p)}">${bdi(p)}</span>
        <button type="button" class="btn btn-ghost btn-icon" id="cleanup-remove-${i}" data-action="cleanup-remove-folder" data-index="${i}" aria-label="${attr(t('cleanup.removeFolder', { path: p }))}" title="${attr(t('cleanup.removeFolder', { path: p }))}" ${saving ? 'disabled' : ''}>${icon('plus', 'rot-45')}</button>
      </div>`).join('');

    const settingsCard = `<div class="form-card card">
      <div class="form-card-head">
        <h2 class="form-card-title">${esc(t('cleanup.settings.title'))}</h2>
        ${dirty ? `<span class="chip chip-warn" id="cleanup-unsaved"><span class="dot"></span>${esc(t('cleanup.unsaved'))}</span>` : ''}
      </div>
      <div class="form-card-body">
        <div class="toggle-row">
          <div class="toggle-text"><div class="toggle-title">${esc(t('cleanup.auto'))}</div><div class="toggle-hint">${esc(t('cleanup.autoHint'))}</div></div>
          <button type="button" class="switch" id="cleanup-enabled" role="switch" aria-checked="${draft.enabled}" aria-label="${attr(t('cleanup.auto'))}" data-action="cleanup-toggle-enabled" ${saving ? 'disabled' : ''}><span class="switch-knob"></span></button>
        </div>
        <div class="field">
          <label class="field-label" for="cleanup-days">${esc(t('cleanup.days'))}</label>
          <input type="text" class="input input-days" id="cleanup-days" inputmode="numeric" dir="ltr" autocomplete="off" value="${esc(draft.days)}" aria-label="${attr(t('cleanup.daysAria'))}" aria-describedby="cleanup-days-hint" ${saving ? 'disabled' : ''}>
          <div class="field-hint" id="cleanup-days-hint">${esc(t('cleanup.daysHint'))}</div>
        </div>
        <div class="field">
          <div class="field-label">${esc(t('cleanup.folders'))}</div>
          <div class="field-hint">${esc(t('cleanup.foldersHint'))}</div>
          ${draft.folders.length ? `<div class="folder-rows">${folderRows}</div>` : `<div class="inline-empty">${esc(t('cleanup.foldersEmpty'))}</div>`}
          <div class="form-actions">
            <button type="button" class="btn" id="cleanup-add-folder" data-action="cleanup-add-folder" ${saving ? 'disabled' : ''}>${icon('plus')}<span>${esc(t('cleanup.addFolder'))}</span></button>
          </div>
        </div>
        ${draft.error ? `<div class="field-error" role="alert">${esc(draft.error)}</div>` : ''}
        ${dirty ? `<div class="form-actions form-actions-end">
          <button type="button" class="btn btn-ghost" id="cleanup-discard" data-action="cleanup-discard" ${saving ? 'disabled' : ''}>${esc(t('common.discard'))}</button>
          <button type="button" class="btn btn-primary" id="cleanup-save" data-action="cleanup-save" ${saving ? 'disabled' : ''}>${saving ? esc(t('common.saving')) : esc(t('cleanup.save'))}</button>
        </div>` : ''}
      </div>
    </div>`;

    const daysValid = cfg.days >= 7 && cfg.days <= 3650;
    const previewDisabled = !!busy || dirty || cfg.folders.length === 0 || !daysValid;
    const confirmDisabled = !!busy || dirty || snap.cleanup_confirmed || !state.cleanupPreview || !cleanupPreviewMatchesConfig();
    const runDisabled = !!busy || dirty || !snap.cleanup_confirmed || !snap.file_ops_allowed || cfg.folders.length === 0;
    let hint = '';
    if (dirty) hint = t('cleanup.savedHint');
    else if (cfg.folders.length === 0) hint = t('cleanup.noFoldersHint');
    else if (runDisabled) hint = snap.cleanup_confirmed ? t('cleanup.runPausedHint') : t('cleanup.runDisabledHint');

    const previewCard = `<div class="form-card card">
      <div class="form-card-head">
        <h2 class="form-card-title">${esc(t('cleanup.previewCard.title'))}</h2>
        <div class="chip-row">
          ${snap.cleanup_due ? `<span class="chip chip-warn"><span class="dot"></span>${esc(t('cleanup.dueChip'))}</span>` : ''}
          ${snap.cleanup_confirmed
            ? `<span class="chip chip-on"><span class="dot"></span>${esc(t('cleanup.confirmedChip'))}</span>`
            : `<span class="chip chip-warn"><span class="dot"></span>${esc(t('cleanup.needsPreviewChip'))}</span>`}
        </div>
      </div>
      <div class="form-card-body">
        <p class="form-text">${esc(t(snap.cleanup_confirmed ? 'cleanup.confirmedText' : 'cleanup.needsPreviewText'))}</p>
        <div class="form-actions">
          <button type="button" class="btn" id="cleanup-preview" data-action="cleanup-preview" ${previewDisabled ? 'disabled' : ''}>${icon('circle-play')}<span>${esc(previewing ? t('cleanup.previewingBtn') : t('cleanup.previewBtn'))}</span></button>
          <button type="button" class="btn" id="cleanup-confirm" data-action="cleanup-confirm" ${confirmDisabled ? 'disabled' : ''}>${icon('shield-check')}<span>${esc(confirming ? t('cleanup.confirmingBtn') : t('cleanup.confirmBtn'))}</span></button>
          <button type="button" class="btn btn-primary" id="cleanup-run" data-action="cleanup-run" ${runDisabled ? 'disabled' : ''}>${icon('recycle')}<span>${esc(running ? t('common.working') : t('cleanup.runBtn'))}</span></button>
          <button type="button" class="btn btn-ghost" id="cleanup-open-bin" data-action="open-recycle-bin">${icon('folder-open')}<span>${esc(t('cleanup.openBin'))}</span></button>
        </div>
        ${hint ? `<div class="form-hint">${icon('info')}<span>${esc(hint)}</span></div>` : ''}
        ${state.cleanupError ? `<div class="result-error" role="alert">${errorText(state.cleanupError)}</div>` : ''}
      </div>
    </div>`;

    const previewPanel = state.cleanupPreview && cleanupPreviewMatchesConfig() ? cleanupPreviewPanel(state.cleanupPreview) : '';
    const runPanel = state.cleanupRun ? cleanupRunPanel(state.cleanupRun) : '';

    return `<div class="page-header">
        <div class="page-heading">
          <h1 class="page-title">${esc(t('cleanup.title'))}</h1>
          <p class="page-subtitle">${esc(t('cleanup.subtitle'))}</p>
        </div>
      </div>
      <div class="banners">
        <div class="banner banner-info">${icon('info')}<div class="banner-body">${esc(t('cleanup.note'))}</div></div>
      </div>
      <div class="stack">
        ${settingsCard}
        ${previewCard}
        ${previewPanel}
        ${runPanel}
      </div>`;
  }

  // -------------------------------------------------------------------------
  // Logs
  // -------------------------------------------------------------------------

  function logRow(entry, index) {
    const full = entry.to || entry.from || '';
    const name = basename(full) || t('log.infoLabel');
    const kind = String(entry.kind || 'Info');
    return `<div class="activity-row log-row">
      <span class="file-icon">${icon(logIcon(kind))}</span>
      <div class="activity-main">
        <div class="activity-file" title="${tip(full)}">${bdi(name)}</div>
        <div class="activity-route">${logRoute(entry, full)}</div>
      </div>
      <div class="log-side">
        <span class="chip chip-neutral log-kind-chip">${esc(kindLabel(kind))}</span>
        <span class="activity-time" data-unix="${Number(entry.unix) || 0}">${relTime(entry.unix)}</span>
        ${undoButton(entry, index)}
      </div>
    </div>`;
  }

  function viewLogs() {
    const logs = state.snap.logs || [];
    const rulesBtn = `<button type="button" class="btn" data-action="nav" data-view="rules">${icon('sliders-horizontal')}<span>${esc(t('activity.emptyAction'))}</span></button>`;
    const body = logs.length
      ? `<div class="activity-list card logs-list">${logs.map((entry, index) => logRow(entry, index)).join('')}</div>`
      : emptyState('scroll-text', 'logs.emptyTitle', 'logs.emptyBody', rulesBtn);
    return `<div class="page-header">
        <div class="page-heading">
          <h1 class="page-title">${esc(t('logs.title'))}</h1>
          <p class="page-subtitle">${esc(t('logs.subtitle'))}</p>
        </div>
        <div class="page-actions">
          <span class="chip chip-neutral">${t(oneMany('logs.count', logs.length), { n: num(logs.length) })}</span>
        </div>
      </div>
      ${body}`;
  }

  // -------------------------------------------------------------------------
  // Settings
  // -------------------------------------------------------------------------

  function renderImportResult() {
    const r = state.importResult;
    if (!r) return '';
    let html = '';
    if (r.error) html += `<div class="result-error" role="alert">${errorText(r.error)}</div>`;
    const accepted = Array.isArray(r.accepted) ? r.accepted : [];
    const rejected = Array.isArray(r.rejected) ? r.rejected : [];
    if (accepted.length) {
      html += `<div class="import-block">
        <div class="import-line">${t('settings.importedLine', { n: num(accepted.length) })}</div>
        <ul class="import-list">${accepted.map((rule) => `<li>${icon('check')}<span>${esc(rule.name || '')}</span></li>`).join('')}</ul>
      </div>`;
    } else if (!r.error && rejected.length === 0) {
      html += `<div class="import-line">${esc(t('toast.importNone'))}</div>`;
    }
    if (rejected.length) {
      html += `<div class="import-block">
        <div class="import-line">${t('settings.rejectedLine', { n: num(rejected.length) })}</div>
        <ul class="import-list import-list-bad">${rejected.map((item) => `<li>${icon('triangle-alert')}<span class="rejected-name">${esc(item.name || '?')}</span><span class="rejected-why"><bdi dir="ltr">${esc((item.reasons || []).join('; '))}</bdi></span></li>`).join('')}</ul>
      </div>`;
    }
    return `<div class="import-result" role="status">${html}</div>`;
  }

  function renderExportResult() {
    const r = state.exportResult;
    if (!r) return '';
    if (r.error) return `<div class="result-error" role="alert">${errorText(r.error)}</div>`;
    return `<div class="result-ok" role="status">${icon('circle-check')}<span>${t('settings.exportedLine', { n: num(r.count || 0), path: `<bdi dir="ltr">${esc(r.path || '')}</bdi>` })}</span></div>`;
  }

  // The agent serialises UpdateOutcome as "Disabled" or {"Available":{...}} etc.
  function normalizeUpdateOutcome(outcome) {
    if (outcome === 'Disabled') return { kind: 'disabled' };
    if (outcome && typeof outcome === 'object') {
      if (outcome.Available) return { kind: 'available', info: outcome.Available };
      if (outcome.UpToDate) return { kind: 'upToDate', latest: outcome.UpToDate.latest || '' };
      if (outcome.Skipped) return { kind: 'skipped', version: outcome.Skipped.version || '' };
      if (outcome.Failed) return { kind: 'failed', message: outcome.Failed.message || '' };
    }
    return null;
  }

  function renderUpdateOutcome() {
    const o = state.updateOutcome;
    if (!o) return '';
    switch (o.kind) {
      case 'disabled':
        return `<div class="update-panel">${icon('info')}<span>${esc(t('updates.disabled'))}</span></div>`;
      case 'upToDate':
        return `<div class="update-panel">${icon('circle-check')}<span>${t('updates.upToDate', { version: num(o.latest || state.snap.version || '') })}</span></div>`;
      case 'skipped':
        return `<div class="update-panel">${icon('info')}<span>${t('updates.skipped', { version: num(o.version) })}</span></div>`;
      case 'failed':
        return `<div class="result-error" role="alert">${esc(t('updates.failed'))} <bdi dir="ltr" class="err-detail">${esc(o.message)}</bdi></div>`;
      default:
        return '';
    }
  }

  function currentUpdateOffer() {
    const o = state.updateOutcome;
    if (o && o.kind === 'available' && o.info) return { info: o.info, fromCheck: true };
    if (state.snap && state.snap.update) return { info: state.snap.update, fromCheck: false };
    return null;
  }

  function renderUpdateOffer() {
    const offer = currentUpdateOffer();
    if (!offer) return '';
    const info = offer.info || {};
    const version = info.version || '';
    const notes = info.notes || '';
    return `<div class="update-offer">
      <div class="update-offer-head">${icon('package')}<span class="update-offer-title">${t('updates.availableTitle', { version: num(version) })}</span></div>
      ${!offer.fromCheck ? `<div class="form-hint">${icon('info')}<span>${esc(t('updates.pending'))}</span></div>` : ''}
      ${notes ? `<p class="update-notes"><bdi dir="ltr">${esc(notes)}</bdi></p>` : ''}
      <div class="form-actions">
        <button type="button" class="btn btn-primary" id="update-open" data-action="update-open">${icon('app-window')}<span>${esc(t('updates.openRelease'))}</span></button>
        <button type="button" class="btn btn-ghost" id="update-skip" data-action="update-skip" ${state.updateBusy ? 'disabled' : ''}>${esc(t('updates.skip'))}</button>
      </div>
    </div>`;
  }

  function shortcutRow(labelKey, keys) {
    return `<div class="shortcut-row">
      <span>${esc(t(labelKey))}</span>
      <bdi dir="ltr" class="kbd-combo">${keys.map((k) => `<kbd class="kbd">${esc(k)}</kbd>`).join('')}</bdi>
    </div>`;
  }

  function viewSettings() {
    const snap = state.snap;
    const cfg = snap.config;
    const busy = state.busy > 0;

    const appearance = `<div class="form-card card">
      <div class="form-card-head"><h2 class="form-card-title">${esc(t('settings.appearance.title'))}</h2></div>
      <div class="form-card-body">
        <div class="settings-row">
          <div class="settings-text"><div class="settings-label">${esc(t('lang.group'))}</div><div class="settings-hint">${esc(t('settings.languageHint'))}</div></div>
          <div class="settings-control">${langSwitch('set')}</div>
        </div>
        <div class="settings-row">
          <div class="settings-text"><div class="settings-label">${esc(t('theme.group'))}</div><div class="settings-hint">${esc(t('settings.themeHint'))}</div></div>
          <div class="settings-control">${themeSwitch('set')}</div>
        </div>
      </div>
    </div>`;

    const behaviour = `<div class="form-card card">
      <div class="form-card-head"><h2 class="form-card-title">${esc(t('settings.behaviour.title'))}</h2></div>
      <div class="form-card-body">
        <div class="toggle-row">
          <div class="toggle-text"><div class="toggle-title">${esc(t('settings.quiet'))}</div><div class="toggle-hint">${esc(t('settings.quietHint'))}</div></div>
          <button type="button" class="switch" id="setting-quiet" role="switch" aria-checked="${!!cfg.quiet_mode}" aria-label="${attr(t('settings.quiet'))}" data-action="toggle-quiet"><span class="switch-knob"></span></button>
        </div>
        <div class="toggle-row">
          <div class="toggle-text"><div class="toggle-title">${esc(t('settings.dryRun'))}</div><div class="toggle-hint">${esc(t('settings.dryRunHint'))}</div></div>
          <button type="button" class="switch" id="setting-dry-run" role="switch" aria-checked="${!!cfg.global_dry_run}" aria-label="${attr(t('settings.dryRun'))}" data-action="toggle-dry-run"><span class="switch-knob"></span></button>
        </div>
        <div class="toggle-row">
          <div class="toggle-text"><div class="toggle-title">${esc(t('settings.autoStart'))}</div><div class="toggle-hint">${esc(t('settings.autoStartHint'))}</div></div>
          <button type="button" class="switch" id="setting-autostart" role="switch" aria-checked="${!!snap.auto_start}" aria-label="${attr(t('settings.autoStart'))}" data-action="toggle-autostart"><span class="switch-knob"></span></button>
        </div>
      </div>
    </div>`;

    const rulesFiles = `<div class="form-card card">
      <div class="form-card-head"><h2 class="form-card-title">${esc(t('settings.rulesFiles.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('settings.rulesFiles.hint'))}</p>
        <div class="form-actions">
          <button type="button" class="btn" id="import-rules" data-action="import-rules" ${state.importBusy ? 'disabled' : ''}>${icon('scroll-text')}<span>${esc(state.importBusy ? t('common.working') : t('settings.import'))}</span></button>
          <button type="button" class="btn" id="export-rules" data-action="export-rules" ${state.exportBusy ? 'disabled' : ''}>${icon('file-archive')}<span>${esc(state.exportBusy ? t('common.working') : t('settings.export'))}</span></button>
        </div>
        ${renderImportResult()}
        ${renderExportResult()}
      </div>
    </div>`;

    const updates = `<div class="form-card card" id="settings-updates">
      <div class="form-card-head"><h2 class="form-card-title">${esc(t('settings.updates.title'))}</h2></div>
      <div class="form-card-body">
        <div class="toggle-row">
          <div class="toggle-text"><div class="toggle-title">${esc(t('settings.updates.toggle'))}</div><div class="toggle-hint">${esc(t('settings.updates.toggleHint'))}</div></div>
          <button type="button" class="switch" id="update-toggle" role="switch" aria-checked="${!!cfg.update_check_enabled}" aria-label="${attr(t('settings.updates.toggle'))}" data-action="toggle-updates"><span class="switch-knob"></span></button>
        </div>
        <div class="form-actions">
          <button type="button" class="btn" id="update-check" data-action="check-updates" ${!cfg.update_check_enabled || state.updateBusy ? 'disabled' : ''}>${icon('circle-play')}<span>${esc(state.updateBusy ? t('settings.updates.checking') : t('settings.updates.check'))}</span></button>
        </div>
        ${!cfg.update_check_enabled ? `<div class="form-hint">${icon('info')}<span>${esc(t('settings.updates.offHint'))}</span></div>` : ''}
        ${state.updateError ? `<div class="result-error" role="alert">${errorText(state.updateError)}</div>` : ''}
        ${renderUpdateOutcome()}
        ${renderUpdateOffer()}
      </div>
    </div>`;

    const shortcuts = `<div class="form-card card">
      <div class="form-card-head"><h2 class="form-card-title">${esc(t('settings.shortcuts.title'))}</h2></div>
      <div class="form-card-body">
        ${shortcutRow('settings.shortcuts.pause', ['Ctrl', 'P'])}
        ${shortcutRow('settings.shortcuts.dryRun', ['Ctrl', 'T'])}
        ${shortcutRow('settings.shortcuts.esc', ['Esc'])}
        ${shortcutRow('settings.shortcuts.tab', ['Tab'])}
        <div class="form-hint">${icon('info')}<span>${esc(t('settings.shortcuts.note'))}</span></div>
      </div>
    </div>`;

    const maintenance = `<div class="form-card card">
      <div class="form-card-head"><h2 class="form-card-title">${esc(t('settings.maintenance.title'))}</h2></div>
      <div class="form-card-body">
        <div class="settings-row">
          <div class="settings-text">
            <div class="settings-label">${esc(t('settings.appFolder'))}</div>
            <div class="settings-hint">${esc(t('settings.appFolderHint'))}</div>
            <div class="settings-path" title="${tip(snap.app_data_dir)}">${bdi(snap.app_data_dir)}</div>
          </div>
          <div class="settings-control"><button type="button" class="btn" id="open-app-folder" data-action="open-app-folder">${icon('folder-open')}<span>${esc(t('settings.openFolder'))}</span></button></div>
        </div>
        <div class="settings-row">
          <div class="settings-text">
            <div class="settings-label">${esc(t('settings.factory'))}</div>
            <div class="settings-hint">${esc(t('settings.factoryHint'))}</div>
          </div>
          <div class="settings-control"><button type="button" class="btn btn-danger-solid" id="factory-reset" data-action="factory-reset">${icon('trash-2')}<span>${esc(t('settings.factoryBtn'))}</span></button></div>
        </div>
      </div>
    </div>`;

    return `<div class="page-header">
        <div class="page-heading">
          <h1 class="page-title">${esc(t('settings.title'))}</h1>
          <p class="page-subtitle">${esc(t('settings.subtitle'))}</p>
        </div>
      </div>
      <div class="stack"${busy ? ' aria-busy="true"' : ''}>
        ${appearance}
        ${behaviour}
        ${rulesFiles}
        ${updates}
        ${shortcuts}
        ${maintenance}
      </div>`;
  }

  // -------------------------------------------------------------------------
  // About
  // -------------------------------------------------------------------------

  function viewAbout() {
    const snap = state.snap;
    const cfg = snap.config;
    const version = snap.version || (state.info && state.info.version) || '';
    const sourceUrl = (state.info && state.info.source_url) || 'https://github.com/h4mzaaa/sorta';
    const donation = typeof cfg.donation_url === 'string' ? cfg.donation_url.trim() : '';
    const termsLine = cfg.accepted_terms_version && cfg.accepted_terms_unix
      ? t('about.terms.accepted', { version: bdi(cfg.accepted_terms_version), date: bdi(longDate(cfg.accepted_terms_unix)) })
      : esc(t('about.terms.pending'));

    const hero = `<div class="about-hero card">
      ${brandMark('brand-mark-lg')}
      <div class="about-hero-text">
        <div class="about-name">Sorta</div>
        <div class="about-tagline">${esc(t('about.tagline'))}</div>
        <div class="about-version">${t('about.version', { version: num(version) })}</div>
      </div>
      <span class="chip chip-on privacy-badge">${icon('shield-check')}<span>${esc(t('about.privacyBadge'))}</span></span>
    </div>`;

    const source = `<div class="form-card card">
      <div class="form-card-head">${icon('scroll-text')}<h2 class="form-card-title">${esc(t('about.source.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('about.source.body'))}</p>
        <div class="about-link" dir="ltr">${bdi(sourceUrl)}</div>
        <div class="form-actions"><button type="button" class="btn btn-primary" id="about-source" data-action="open-source-code">${icon('app-window')}<span>${esc(t('about.source.open'))}</span></button></div>
      </div>
    </div>`;

    const support = donation ? `<div class="form-card card">
      <div class="form-card-head">${icon('sparkles')}<h2 class="form-card-title">${esc(t('about.support'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('about.supportBody'))}</p>
        <div class="form-actions"><button type="button" class="btn" id="about-donate" data-action="open-donation">${icon('sparkles')}<span>${esc(t('about.support'))}</span></button></div>
      </div>
    </div>` : '';

    const license = `<div class="form-card card">
      <div class="form-card-head">${icon('file-text')}<h2 class="form-card-title">${esc(t('about.license.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('about.license.body'))}</p>
        <div class="about-link-row">
          <span class="settings-label">${esc(t('about.license.urlLabel'))}</span>
          <bdi dir="ltr" class="about-url">https://www.gnu.org/licenses/gpl-3.0.html</bdi>
        </div>
      </div>
    </div>`;

    const privacy = `<div class="form-card card">
      <div class="form-card-head">${icon('shield-check')}<h2 class="form-card-title">${esc(t('about.privacy.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('about.privacy.body'))}</p>
      </div>
    </div>`;

    const terms = `<div class="form-card card">
      <div class="form-card-head">${icon('receipt-text')}<h2 class="form-card-title">${esc(t('about.terms.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${termsLine}</p>
      </div>
    </div>`;

    const components = `<div class="form-card card">
      <div class="form-card-head">${icon('package')}<h2 class="form-card-title">${esc(t('about.components.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('about.components.body'))}</p>
      </div>
    </div>`;

    // Supporters come from the bundled SUPPORTERS.txt (sanitized by the agent).
    // The whole card is hidden while the list is empty.
    const supporters = state.notices && Array.isArray(state.notices.supporters) ? state.notices.supporters : [];
    const supportersCard = supporters.length > 0 ? `<div class="form-card card about-docs-card">
      <div class="form-card-head">${icon('sparkles')}<h2 class="form-card-title">${esc(t('about.supporters.title'))}</h2></div>
      <div class="form-card-body">
        <p class="form-text">${esc(t('about.supporters.body'))}</p>
        <ul class="supporters-list">${supporters.map((name) => `<li><bdi>${esc(name)}</bdi></li>`).join('')}</ul>
      </div>
    </div>` : '';

    // Third-party notices and the Cairo font license, embedded at build time so
    // they work offline. Collapsed until opened; Retry appears if loading failed.
    let docsBody = '';
    if (state.notices) {
      docsBody = `<details class="about-docs">
          <summary><span class="about-docs-label">${icon('file-text')}<span>${esc(t('about.docs.thirdParty'))}</span></span>${icon('chevron-down', 'about-docs-chevron')}</summary>
          <pre class="notice-text" dir="ltr" tabindex="0" aria-label="${attr(t('about.docs.thirdParty'))}">${esc(state.notices.third_party)}</pre>
        </details>
        <details class="about-docs">
          <summary><span class="about-docs-label">${icon('file-text')}<span>${esc(t('about.docs.cairo'))}</span></span>${icon('chevron-down', 'about-docs-chevron')}</summary>
          <pre class="notice-text" dir="ltr" tabindex="0" aria-label="${attr(t('about.docs.cairo'))}">${esc(state.notices.cairo_license)}</pre>
        </details>`;
    } else if (state.noticesLoading) {
      docsBody = `<p class="form-text" role="status">${esc(t('about.docs.loading'))}</p>`;
    } else {
      docsBody = `<p class="form-text" role="status">${esc(t('about.docs.error'))}</p>
        <div class="form-actions"><button type="button" class="btn btn-sm" id="notices-retry" data-action="notices-retry">${icon('circle-play')}<span>${esc(t('common.tryAgain'))}</span></button></div>`;
    }
    const docs = `<div class="form-card card about-docs-card">
      <div class="form-card-head">${icon('file-text')}<h2 class="form-card-title">${esc(t('about.docs.title'))}</h2></div>
      <div class="form-card-body about-docs-body">${docsBody}</div>
    </div>`;

    return `<div class="page-header">
        <div class="page-heading">
          <h1 class="page-title">${esc(t('about.title'))}</h1>
          <p class="page-subtitle">${esc(t('about.subtitle'))}</p>
        </div>
      </div>
      <div class="about-stack">
        ${hero}
        <div class="about-grid">
          ${source}
          ${support}
          ${license}
          ${privacy}
          ${terms}
          ${components}
          ${supportersCard}
          ${docs}
        </div>
      </div>`;
  }

  // -------------------------------------------------------------------------
  // Action handlers
  // -------------------------------------------------------------------------

  function findRule(id) {
    if (!state.snap) return null;
    const rules = state.snap.config.rules || [];
    for (const rule of rules) if (String(rule.id) === String(id)) return rule;
    return null;
  }

  // One config patch through save_config. On success the snapshot is applied
  // and {ok: true} is returned; on failure {ok: false, failure}.
  async function saveConfigPatch(patch, opts = {}) {
    const snap = state.snap;
    if (!snap) return { ok: false, failure: { code: 'internal', message: 'No snapshot is loaded.' } };
    const config = { ...snap.config, ...patch };
    const reply = await runBusy(() => send({ cmd: 'save_config', config }));
    if (reply.kind === '__transport_error') {
      if (state.boot === 'ready') goOffline(reply);
      return { ok: false, failure: reply, offline: true };
    }
    if (reply.kind === 'error') {
      if (!opts.silent) toast('warn', errorText(reply));
      return { ok: false, failure: { code: reply.code, message: reply.message } };
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      if (!opts.silent) toast('warn', errorText(failure));
      return { ok: false, failure };
    }
    applySnapshot(reply.snapshot);
    return { ok: true, snapshot: reply.snapshot };
  }

  async function shellAction(cmd) {
    const reply = await runBusy(() => send({ cmd }));
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'ok') {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    if (reply.snapshot) {
      applySnapshot(reply.snapshot);
      render();
    }
  }

  async function switchLanguage(lang) {
    if (!state.snap || state.lang === lang) return;
    const previous = state.lang;
    const focusBefore = activeId();
    state.lang = lang;
    syncDocument();
    render();
    const result = await saveConfigPatch({ language: LANG_TO_WIRE[lang] || 'English' }, { silent: true });
    if (!result.ok && !result.offline && state.boot === 'ready') {
      state.lang = previous;
      syncDocument();
      state.pendingFocus = focusBefore ? [focusBefore] : null;
      render();
      toast('warn', errorText(result.failure));
    }
  }

  async function switchTheme(theme) {
    if (!state.snap || state.theme === theme) return;
    const previous = state.theme;
    const focusBefore = activeId();
    state.theme = theme;
    render();
    const result = await saveConfigPatch({ theme: theme === 'teal' ? 'teal' : 'amber' }, { silent: true });
    if (!result.ok && !result.offline && state.boot === 'ready') {
      state.theme = previous;
      state.pendingFocus = focusBefore ? [focusBefore] : null;
      render();
      toast('warn', errorText(result.failure));
    }
  }

  async function togglePause() {
    const snap = state.snap;
    if (!snap || snap.safe_mode) return;
    const next = !snap.config.paused;
    const result = await saveConfigPatch({ paused: next }, { silent: true });
    if (!result.ok) {
      if (!result.offline && state.boot === 'ready') {
        state.pendingFocus = ['#btn-pause'];
        render();
        toast('warn', errorText(result.failure));
      }
      return;
    }
    state.pendingFocus = ['#btn-pause'];
    render();
    toast(next ? 'info' : 'ok', esc(t(next ? 'toast.paused' : 'toast.resumed')));
  }

  async function resumeAfterReview() {
    const reply = await runBusy(() => send({ cmd: 'resume_after_review' }));
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    applySnapshot(reply.snapshot);
    state.pendingFocus = ['#btn-pause', `#nav-${state.view}`];
    render();
    toast('ok', esc(t('toast.safeResumed')));
  }

  async function toggleQuiet() {
    const snap = state.snap;
    if (!snap) return;
    const next = !snap.config.quiet_mode;
    const result = await saveConfigPatch({ quiet_mode: next }, { silent: true });
    if (!result.ok) {
      if (!result.offline && state.boot === 'ready') {
        state.pendingFocus = ['#setting-quiet'];
        render();
        toast('warn', errorText(result.failure));
      }
      return;
    }
    state.pendingFocus = ['#setting-quiet'];
    render();
    toast('ok', esc(t(next ? 'toast.quietOn' : 'toast.quietOff')));
  }

  async function toggleDryRun() {
    const snap = state.snap;
    if (!snap) return;
    const next = !snap.config.global_dry_run;
    const result = await saveConfigPatch({ global_dry_run: next }, { silent: true });
    if (!result.ok) {
      if (!result.offline && state.boot === 'ready') {
        state.pendingFocus = [state.view === 'settings' ? '#setting-dry-run' : '#nav-dashboard'];
        render();
        toast('warn', errorText(result.failure));
      }
      return;
    }
    state.pendingFocus = [state.view === 'settings' ? '#setting-dry-run' : '#btn-pause', '#btn-pause', `#nav-${state.view}`];
    render();
    toast(next ? 'warn' : 'ok', esc(t(next ? 'toast.dryRunOn' : 'toast.dryRunOff')));
  }

  async function toggleAutoStart() {
    const snap = state.snap;
    if (!snap) return;
    const next = !snap.auto_start;
    const reply = await runBusy(() => send({ cmd: 'set_auto_start', enabled: next }));
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.pendingFocus = ['#setting-autostart'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'auto_start' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    applySnapshot(reply.snapshot);
    const actual = !!reply.enabled;
    state.pendingFocus = ['#setting-autostart'];
    render();
    if (actual === next) toast('ok', esc(t(next ? 'toast.autoStartOn' : 'toast.autoStartOff')));
    else toast('warn', esc(t(next ? 'toast.autoStartStillOff' : 'toast.autoStartStillOn')));
  }

  async function doUndo(request, controlId) {
    const reply = await runBusy(() => send(request));
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      toast('warn', errorText(reply));
      state.pendingFocus = controlId ? [controlId, `#nav-${state.view}`] : null;
      render();
      return;
    }
    if (reply.kind !== 'undo' || !reply.snapshot || !reply.outcome) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    applySnapshot(reply.snapshot);
    const outcome = reply.outcome;
    const kindName = outcome.outcome;
    const pathHtml = (p) => `<bdi dir="ltr">${esc(p || '')}</bdi>`;
    let toastKind = 'ok';
    let html = '';
    if (kindName === 'restored') {
      const restoredTo = outcome.to || outcome.from || '';
      html = outcome.collision_renamed
        ? t('toast.undo.restoredRenamed', { path: pathHtml(restoredTo) })
        : t('toast.undo.restored', { path: pathHtml(restoredTo) });
    } else if (kindName === 'changed') {
      toastKind = 'warn';
      html = t('toast.undo.changed', { path: pathHtml(outcome.path) });
    } else if (kindName === 'gone') {
      toastKind = 'warn';
      html = t('toast.undo.gone', { path: pathHtml(outcome.path) });
    } else if (kindName === 'not_undoable') {
      toastKind = 'warn';
      html = `${esc(t('toast.undo.notUndoable'))}${outcome.reason ? ` <bdi dir="ltr" class="err-detail">${esc(outcome.reason)}</bdi>` : ''}`;
    } else if (kindName === 'blocked') {
      toastKind = 'warn';
      html = `${esc(t('toast.undo.blocked'))}${outcome.reason ? ` <bdi dir="ltr" class="err-detail">${esc(outcome.reason)}</bdi>` : ''}`;
    } else if (kindName === 'failed') {
      toastKind = 'warn';
      const detail = [outcome.stage, outcome.error].filter(Boolean).join(': ');
      html = `${esc(t('toast.undo.failed'))}${detail ? ` <bdi dir="ltr" class="err-detail">${esc(detail)}</bdi>` : ''}`;
    } else {
      toastKind = 'warn';
      html = esc(t('toast.undo.unknown'));
    }
    state.pendingFocus = controlId ? [controlId, `#nav-${state.view}`] : [`#nav-${state.view}`];
    render();
    toast(toastKind, html);
  }

  // -- Rule actions --

  async function toggleRuleEnabled(rule) {
    const turningOn = !rule.enabled;
    if (turningOn && !rule.previewed) {
      state.expanded.add(rule.id);
      state.pendingFocus = [`#rule-preview-${rule.id}`, `#rule-main-${rule.id}`];
      render();
      toast('warn', esc(t('toast.needsPreview')));
      return;
    }
    const reply = await runBusy(() => send({ cmd: 'set_rule_enabled', rule_id: rule.id, enabled: turningOn }));
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      if (reply.code === 'not_previewed') {
        state.expanded.add(rule.id);
        state.pendingFocus = [`#rule-preview-${rule.id}`, `#rule-main-${rule.id}`];
      } else {
        state.pendingFocus = [`#rule-switch-${rule.id}`];
      }
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    applySnapshot(reply.snapshot);
    const after = (reply.snapshot.config.rules || []).find((r) => r.id === rule.id);
    state.pendingFocus = [`#rule-switch-${rule.id}`, `#rule-main-${rule.id}`];
    render();
    if (after) toast(turningOn ? 'ok' : 'info', esc(t(turningOn ? 'toast.ruleEnabled' : 'toast.ruleDisabled')));
  }

  async function previewRule(rule) {
    if (state.previewBusy.has(rule.id)) return;
    state.previewBusy.add(rule.id);
    render();
    const reply = await runBusy(() => send({ cmd: 'preview_rule', rule_id: rule.id }));
    state.previewBusy.delete(rule.id);
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.rulePreview.set(rule.id, { error: { code: reply.code, message: reply.message } });
      state.expanded.add(rule.id);
      state.pendingFocus = [`#rule-preview-${rule.id}`, `#rule-main-${rule.id}`];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'rule_preview' || !reply.snapshot || !reply.report) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      render();
      return;
    }
    const report = reply.report;
    const wasPreviewed = !!rule.previewed;
    applySnapshot(reply.snapshot);
    const after = (reply.snapshot.config.rules || []).find((r) => r.id === rule.id) || rule;
    state.rulePreview.set(rule.id, { report });
    state.expanded.add(rule.id);
    state.pendingFocus = [`#rule-preview-${rule.id}`, `#rule-main-${rule.id}`];
    render();
    const planned = Array.isArray(report.planned) ? report.planned.length : 0;
    const dest = `<bdi dir="ltr">${esc(tailPath(after.destination || rule.destination || ''))}</bdi>`;
    const unlocked = !wasPreviewed && !!after.previewed;
    if (planned > 0) {
      const key = unlocked ? 'toast.previewUnlocked' : 'toast.previewDone';
      toast('ok', t(key, { n: num(planned), dest }));
    } else {
      const key = unlocked ? 'toast.previewNoneUnlocked' : 'toast.previewNone';
      toast('ok', esc(t(key)));
    }
  }

  async function moveRule(ruleId, dir) {
    const rules = state.snap ? state.snap.config.rules || [] : [];
    const index = rules.findIndex((r) => r.id === ruleId);
    const target = index + dir;
    if (index < 0 || target < 0 || target >= rules.length) return;
    const ids = rules.map((r) => r.id);
    const [moved] = ids.splice(index, 1);
    ids.splice(target, 0, moved);
    await reorderRules(ids, [`#rule-${dir < 0 ? 'up' : 'down'}-${ruleId}`, `#rule-main-${ruleId}`]);
  }

  async function reorderRules(ids, focusSelectors) {
    const reply = await runBusy(() => send({ cmd: 'reorder_rules', rule_ids: ids }));
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      toast('warn', errorText(reply));
      if (focusSelectors) {
        state.pendingFocus = focusSelectors;
        render();
      }
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    applySnapshot(reply.snapshot);
    if (focusSelectors) state.pendingFocus = focusSelectors;
    render();
  }

  function templateMatches(rule, tpl) {
    return normKey(rule.source) === normKey(tpl.source) && normKey(rule.destination) === normKey(tpl.destination) && sameExtSet(rule.extensions, tpl.extensions);
  }

  async function restoreTemplates() {
    const snap = state.snap;
    if (!snap) return;
    const existing = snap.config.rules || [];
    const templates = snap.starter_templates || [];
    const missing = templates.filter((tpl) => !existing.some((rule) => templateMatches(rule, tpl)));
    if (missing.length === 0) {
      toast('info', esc(t('toast.restoredNone')));
      return;
    }
    let lastSnapshot = null;
    let added = 0;
    let failure = null;
    for (const tpl of missing) {
      const rule = { ...tpl, id: 0, enabled: false, previewed: false };
      const reply = await runBusy(() => send({ cmd: 'upsert_rule', rule }));
      if (reply.kind === '__transport_error') {
        goOffline(reply);
        return;
      }
      if (reply.kind === 'error') {
        failure = reply;
        break;
      }
      if (reply.kind === 'ok' && reply.snapshot) {
        lastSnapshot = reply.snapshot;
        added += 1;
      } else {
        failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
        break;
      }
    }
    if (lastSnapshot) applySnapshot(lastSnapshot);
    state.view = 'rules';
    state.pendingFocus = ['#rules-restore', '#rule-new', '#rule-new-empty'];
    render();
    if (failure) toast('warn', errorText(failure));
    else if (added > 0) toast('ok', esc(t('toast.restored')));
  }

  // -- Welcome, terms and onboarding --

  function validProfileName(raw) {
    const name = String(raw === null || raw === undefined ? '' : raw).trim();
    return Array.from(name).length <= MAX_PROFILE_NAME;
  }

  // Friendly, localized text for picture problems; other failures keep the
  // usual localized lead plus the agent's detail.
  function photoErrorText(reply) {
    if (reply && (reply.code === 'validation' || reply.code === 'not_found')) return esc(t('profile.photoError'));
    return errorText(reply);
  }

  // Continue on the welcome screen: save the optional draft name first (only
  // when it changed), then accept the terms. The agent applies the same name
  // rules, so a rejected name never blocks the consent request silently.
  async function acceptTerms() {
    const w = state.welcome;
    const snap = state.snap;
    if (!snap || !w.checked || w.busy) return;
    const draftName = String(w.name === null ? snap.config.profile_name || '' : w.name).trim();
    if (!validProfileName(draftName)) {
      w.nameError = esc(t('profile.nameTooLong'));
      state.pendingFocus = ['#welcome-name'];
      render();
      return;
    }
    const showOnboarding = !!snap.show_onboarding && (snap.starter_templates || []).length > 0;
    w.busy = true;
    w.error = '';
    w.nameError = '';
    render();
    if (draftName !== (snap.config.profile_name || '')) {
      const nameReply = await runBusy(() => send({ cmd: 'set_profile_name', name: draftName }));
      if (nameReply.kind === '__transport_error') {
        w.busy = false;
        goOffline(nameReply);
        return;
      }
      if (nameReply.kind !== 'ok' || !nameReply.snapshot) {
        w.busy = false;
        w.nameError = nameReply.kind === 'error'
          ? errorText(nameReply)
          : errorText({ code: 'transport', message: `Unexpected reply: ${nameReply.kind}` });
        state.pendingFocus = ['#welcome-name'];
        render();
        return;
      }
      applySnapshot(nameReply.snapshot);
    }
    const reply = await runBusy(() => send({ cmd: 'accept_terms' }));
    w.busy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      w.error = errorText(reply);
      state.pendingFocus = ['#terms-accept'];
      render();
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      w.error = errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` });
      render();
      return;
    }
    applySnapshot(reply.snapshot);
    if (showOnboarding) {
      const count = (reply.snapshot.starter_templates || []).length;
      const selected = new Set();
      for (let i = 0; i < count; i += 1) selected.add(i);
      state.onboarding = { selected, busy: false, errorHtml: '' };
      state.pendingFocus = ['#onboard-finish'];
    } else {
      state.pendingFocus = ['#btn-pause', '#nav-dashboard'];
    }
    render();
    if (!state.notices) loadNotices();
  }

  // Pick a picture with the native dialog (the webview only gets the path)
  // and hand it to the agent, which validates, resizes and stores it.
  async function pickWelcomePhoto() {
    const w = state.welcome;
    if (w.photoBusy || w.busy) return;
    w.photoBusy = true;
    render();
    let picked = null;
    let pickFailure = null;
    try {
      picked = await invokeCmd('pick_profile_picture', { title: t('profile.pickTitle') });
    } catch (err) {
      pickFailure = failureFromError(err);
    }
    if (pickFailure) {
      w.photoBusy = false;
      state.pendingFocus = ['#welcome-photo-pick'];
      render();
      toast('warn', errorText(pickFailure));
      return;
    }
    if (!picked) {
      w.photoBusy = false;
      state.pendingFocus = ['#welcome-photo-pick'];
      render();
      return;
    }
    const reply = await runBusy(() => send({ cmd: 'set_profile_picture', path: String(picked) }));
    if (state.boot !== 'ready' || !state.snap || state.snap.terms_accepted) return;
    w.photoBusy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      const failure = reply.kind === 'error' ? reply : { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.pendingFocus = ['#welcome-photo-pick'];
      render();
      toast('warn', photoErrorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    await loadAvatar();
    state.pendingFocus = ['#welcome-photo-pick', '#welcome-photo-remove'];
    render();
    toast('ok', esc(t('toast.profilePhotoUpdated')));
  }

  async function removeWelcomePhoto() {
    const w = state.welcome;
    if (w.photoBusy || w.busy) return;
    w.photoBusy = true;
    render();
    const reply = await runBusy(() => send({ cmd: 'remove_profile_picture' }));
    if (state.boot !== 'ready' || !state.snap || state.snap.terms_accepted) return;
    w.photoBusy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      const failure = reply.kind === 'error' ? reply : { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.pendingFocus = ['#welcome-photo-pick'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    state.avatarB64 = null;
    state.pendingFocus = ['#welcome-photo-pick'];
    render();
    toast('ok', esc(t('toast.profilePhotoRemoved')));
  }

  // -- Local profile dialog --

  function openProfileModal() {
    const snap = state.snap;
    if (!snap) return;
    state.profileModal = { name: snap.config.profile_name || '', busy: false, error: '' };
    state.pendingFocus = ['#profile-name'];
    render();
  }

  function closeProfileModal() {
    const pm = state.profileModal;
    if (!pm || pm.busy) return;
    state.profileModal = null;
    state.pendingFocus = ['#profile-open'];
    render();
  }

  async function saveProfile() {
    const pm = state.profileModal;
    const snap = state.snap;
    if (!pm || pm.busy || !snap) return;
    const name = String(pm.name === null || pm.name === undefined ? '' : pm.name).trim();
    if (!validProfileName(name)) {
      pm.error = esc(t('profile.nameTooLong'));
      state.pendingFocus = ['#profile-name'];
      render();
      return;
    }
    pm.busy = true;
    pm.error = '';
    render();
    const reply = await runBusy(() => send({ cmd: 'set_profile_name', name }));
    if (state.profileModal !== pm) return;
    pm.busy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      pm.error = reply.kind === 'error'
        ? errorText(reply)
        : errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` });
      render();
      return;
    }
    applySnapshot(reply.snapshot);
    state.profileModal = null;
    state.pendingFocus = ['#profile-open'];
    render();
    toast('ok', esc(t('toast.profileNameSaved')));
  }

  async function pickProfilePhoto() {
    const pm = state.profileModal;
    if (!pm || pm.busy) return;
    pm.busy = true;
    pm.error = '';
    render();
    let picked = null;
    let pickFailure = null;
    try {
      picked = await invokeCmd('pick_profile_picture', { title: t('profile.pickTitle') });
    } catch (err) {
      pickFailure = failureFromError(err);
    }
    if (state.profileModal !== pm) return;
    if (pickFailure) {
      pm.busy = false;
      pm.error = errorText(pickFailure);
      render();
      return;
    }
    if (!picked) {
      pm.busy = false;
      state.pendingFocus = ['#profile-photo-pick'];
      render();
      return;
    }
    const reply = await runBusy(() => send({ cmd: 'set_profile_picture', path: String(picked) }));
    if (state.profileModal !== pm) return;
    pm.busy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      pm.error = photoErrorText(reply.kind === 'error' ? reply : { code: 'transport', message: `Unexpected reply: ${reply.kind}` });
      render();
      return;
    }
    applySnapshot(reply.snapshot);
    await loadAvatar();
    if (state.profileModal !== pm) {
      render();
      return;
    }
    state.pendingFocus = ['#profile-photo-pick'];
    render();
    toast('ok', esc(t('toast.profilePhotoUpdated')));
  }

  async function removeProfilePhoto() {
    const pm = state.profileModal;
    if (!pm || pm.busy) return;
    pm.busy = true;
    pm.error = '';
    render();
    const reply = await runBusy(() => send({ cmd: 'remove_profile_picture' }));
    if (state.profileModal !== pm) return;
    pm.busy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      pm.error = reply.kind === 'error'
        ? errorText(reply)
        : errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` });
      render();
      return;
    }
    applySnapshot(reply.snapshot);
    state.avatarB64 = null;
    state.pendingFocus = ['#profile-photo-pick'];
    render();
    toast('ok', esc(t('toast.profilePhotoRemoved')));
  }

  // Called from the confirmation opened by "Remove profile": delete the photo
  // and clear the display name. Rules and settings are untouched.
  async function doRemoveProfile(cf) {
    if (cf.busy) return;
    cf.busy = true;
    render();
    const reply = await runBusy(() => send({ cmd: 'remove_profile_picture' }));
    if (state.confirm !== cf) return;
    if (reply.kind === '__transport_error') {
      state.confirm = null;
      goOffline(reply);
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      state.confirm = null;
      state.pendingFocus = ['#profile-open'];
      render();
      toast('warn', errorText(reply.kind === 'error' ? reply : { code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      return;
    }
    applySnapshot(reply.snapshot);
    state.avatarB64 = null;
    const nameReply = await runBusy(() => send({ cmd: 'set_profile_name', name: '' }));
    if (state.confirm !== cf) return;
    state.confirm = null;
    if (nameReply.kind === '__transport_error') {
      goOffline(nameReply);
      return;
    }
    if (nameReply.kind === 'ok' && nameReply.snapshot) {
      applySnapshot(nameReply.snapshot);
      state.pendingFocus = ['#profile-open'];
      render();
      toast('ok', esc(t('toast.profileRemoved')));
      return;
    }
    state.pendingFocus = ['#profile-open'];
    render();
    toast('warn', errorText(nameReply.kind === 'error' ? nameReply : { code: 'transport', message: `Unexpected reply: ${nameReply.kind}` }));
  }

  async function finishOnboarding() {
    const ob = state.onboarding;
    if (!ob || ob.busy) return;
    const snap = state.snap;
    if (!snap) return;
    const templates = snap.starter_templates || [];
    const chosen = templates.filter((_tpl, index) => ob.selected.has(index));
    if (chosen.length === 0) return;
    ob.busy = true;
    ob.errorHtml = '';
    render();
    let lastSnapshot = null;
    let added = 0;
    let failure = null;
    for (const tpl of chosen) {
      const rule = { ...tpl, id: 0, enabled: false, previewed: false };
      const reply = await runBusy(() => send({ cmd: 'upsert_rule', rule }));
      if (reply.kind === '__transport_error') {
        ob.busy = false;
        goOffline(reply);
        return;
      }
      if (reply.kind === 'error') {
        failure = reply;
        break;
      }
      if (reply.kind === 'ok' && reply.snapshot) {
        lastSnapshot = reply.snapshot;
        added += 1;
      } else {
        failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
        break;
      }
    }
    if (state.onboarding !== ob) return;
    ob.busy = false;
    if (lastSnapshot) applySnapshot(lastSnapshot);
    if (added === 0) {
      ob.errorHtml = errorText(failure || { code: 'transport', message: 'The agent did not confirm any added rule.' });
      render();
      return;
    }
    state.onboarding = null;
    state.view = 'rules';
    const rules = state.snap.config.rules || [];
    const firstNew = rules.length >= added ? rules[rules.length - added] : null;
    if (firstNew) {
      state.expanded.add(firstNew.id);
      state.pendingFocus = [`#rule-preview-${firstNew.id}`, `#rule-main-${firstNew.id}`];
      state.pendingScroll = `#rule-main-${firstNew.id}`;
    } else {
      state.pendingFocus = ['#rule-new'];
    }
    render();
    if (failure) toast('warn', errorText(failure));
    else toast('ok', esc(t('onboard.added')));
  }

  // -- Cleanup actions --

  async function addCleanupFolder() {
    if (state.cleanupBusy === 'save') return;
    let picked = null;
    try {
      picked = await runBusy(() => invokeCmd('pick_folder', { title: t('cleanup.pickTitle') }));
    } catch (err) {
      const failure = failureFromError(err);
      state.pendingFocus = ['#cleanup-add-folder'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    if (state.boot !== 'ready' || !state.snap) return;
    if (typeof picked !== 'string' || !picked) return;
    const draft = cleanupDraftState();
    if ((draft.folders || []).some((p) => normKey(p) === normKey(picked))) {
      state.pendingFocus = ['#cleanup-add-folder'];
      render();
      toast('warn', esc(t('toast.folderDuplicate')));
      return;
    }
    touchCleanup({ folders: [...(draft.folders || []), picked], error: '' });
    state.pendingFocus = ['#cleanup-add-folder'];
    render();
  }

  function removeCleanupFolder(index) {
    if (state.cleanupBusy === 'save') return;
    const draft = cleanupDraftState();
    const folders = (draft.folders || []).slice();
    if (!Number.isFinite(index) || index < 0 || index >= folders.length) return;
    folders.splice(index, 1);
    touchCleanup({ folders, error: '' });
    state.pendingFocus = ['#cleanup-add-folder'];
    render();
  }

  function toggleCleanupEnabled() {
    if (state.cleanupBusy === 'save') return;
    const draft = cleanupDraftState();
    touchCleanup({ enabled: !draft.enabled });
    render();
  }

  function discardCleanup() {
    if (state.cleanupBusy === 'save') return;
    state.cleanupDraft = null;
    state.pendingFocus = ['#cleanup-days'];
    render();
    toast('info', esc(t('toast.cleanupDiscarded')));
  }

  async function saveCleanup() {
    if (state.cleanupBusy) return;
    const raw = cleanupDraftState();
    const daysText = String(raw.days === null || raw.days === undefined ? '' : raw.days).trim();
    const daysNumber = Number(daysText);
    const valid = /^\d+$/.test(daysText) && daysNumber >= 7 && daysNumber <= 3650;
    if (!valid) {
      state.cleanupDraft = { enabled: !!raw.enabled, days: String(raw.days), folders: (raw.folders || []).slice(), error: t('cleanup.err.days') };
      state.pendingFocus = ['#cleanup-days'];
      render();
      return;
    }
    const before = cleanupConfig();
    state.cleanupBusy = 'save';
    state.cleanupError = null;
    render();
    const result = await saveConfigPatch(
      { cleanup_enabled: !!raw.enabled, cleanup_after_days: daysNumber, cleanup_folders: (raw.folders || []).slice() },
      { silent: true }
    );
    state.cleanupBusy = null;
    if (result.ok) {
      state.cleanupDraft = null;
      const after = cleanupConfig();
      const changed = after.days !== before.days || !listsEqual(after.folders, before.folders);
      if (changed) {
        state.cleanupPreview = null;
        state.cleanupPreviewFor = null;
        state.cleanupRun = null;
        state.cleanupError = null;
      }
      state.pendingFocus = ['#cleanup-days'];
      render();
      toast('ok', esc(t('toast.cleanupSaved')));
      return;
    }
    state.cleanupError = { code: result.failure.code, message: result.failure.message };
    state.pendingFocus = ['#cleanup-save'];
    render();
    if (!result.offline && state.boot === 'ready') toast('warn', errorText(result.failure));
  }

  async function previewCleanup() {
    if (state.cleanupBusy || cleanupDirty()) return;
    state.cleanupBusy = 'preview';
    state.cleanupError = null;
    render();
    const reply = await runBusy(() => send({ cmd: 'preview_cleanup' }));
    state.cleanupBusy = null;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.cleanupError = { code: reply.code, message: reply.message };
      state.pendingFocus = ['#cleanup-preview'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'cleanup_preview' || !reply.preview || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.cleanupError = failure;
      state.pendingFocus = ['#cleanup-preview'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    const preview = reply.preview;
    state.cleanupPreview = preview;
    state.cleanupPreviewFor = {
      days: cleanupConfig().days,
      folders: cleanupConfig().folders.slice(),
    };
    state.cleanupRun = null;
    state.cleanupError = null;
    state.pendingFocus = ['#cleanup-confirm', '#cleanup-preview'];
    render();
    if (!Array.isArray(preview.items) || preview.items.length === 0) toast('info', esc(t('toast.cleanupPreviewEmpty')));
  }

  async function confirmCleanup() {
    if (state.cleanupBusy || cleanupDirty()) return;
    const preview = state.cleanupPreview;
    if (!preview || !cleanupPreviewMatchesConfig() || !preview.fingerprint) return;
    state.cleanupBusy = 'confirm';
    state.cleanupError = null;
    render();
    const reply = await runBusy(() => send({ cmd: 'confirm_cleanup', fingerprint: preview.fingerprint }));
    state.cleanupBusy = null;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      if (reply.code === 'blocked') {
        state.cleanupPreview = null;
        state.cleanupPreviewFor = null;
        state.pendingFocus = ['#cleanup-preview'];
        render();
        toast('warn', esc(t('toast.cleanupStale')));
        return;
      }
      state.cleanupError = { code: reply.code, message: reply.message };
      state.pendingFocus = ['#cleanup-confirm', '#cleanup-preview'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.cleanupError = failure;
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    state.cleanupError = null;
    state.pendingFocus = ['#cleanup-run', '#cleanup-preview'];
    render();
    toast('ok', esc(t('toast.cleanupConfirmed')));
  }

  function askRunCleanup() {
    const snap = state.snap;
    if (!snap || state.cleanupBusy || cleanupDirty()) return;
    if (!snap.cleanup_confirmed || !snap.file_ops_allowed) return;
    const preview = state.cleanupPreview && cleanupPreviewMatchesConfig() ? state.cleanupPreview : null;
    let bodyHtml;
    if (preview && Array.isArray(preview.items) && preview.items.length > 0) {
      bodyHtml = t('confirm.runCleanup.body', { n: num(preview.items.length), size: bytesHtml(preview.total_bytes || 0) });
    } else {
      bodyHtml = esc(t('confirm.runCleanup.bodyGeneric'));
    }
    openConfirm({
      title: t('confirm.runCleanup.title'),
      bodyHtml,
      okLabel: t('confirm.runCleanup.ok'),
      danger: true,
      action: doRunCleanup,
      returnTo: '#cleanup-run',
    });
  }

  async function doRunCleanup(cf) {
    if (cf.busy || state.cleanupBusy) return;
    cf.busy = true;
    state.cleanupBusy = 'run';
    render();
    const reply = await runBusy(() => send({ cmd: 'run_cleanup_now' }));
    state.cleanupBusy = null;
    if (state.confirm === cf) state.confirm = null;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.cleanupError = { code: reply.code, message: reply.message };
      state.pendingFocus = ['#cleanup-run', '#cleanup-preview'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'cleanup_run' || !reply.run || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.cleanupError = failure;
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    const run = reply.run;
    state.cleanupRun = run;
    state.cleanupError = null;
    state.pendingFocus = ['#cleanup-run', '#cleanup-preview'];
    if (run.executed) {
      state.cleanupPreview = null;
      state.cleanupPreviewFor = null;
      const count = Array.isArray(run.recycled) ? run.recycled.length : 0;
      const failed = Array.isArray(run.failed) ? run.failed.length : 0;
      const size = Number(run.bytes) || 0;
      render();
      if (count === 0 && failed === 0) toast('ok', esc(t('toast.cleanupRanNone')));
      else if (failed > 0) toast('warn', t('toast.cleanupRanFailed', { n: num(count), size: bytesHtml(size), failed: num(failed) }));
      else toast('ok', t('toast.cleanupRan', { n: num(count), size: bytesHtml(size) }));
    } else {
      render();
      const reason = run.blocked || '';
      toast('warn', t('toast.cleanupBlocked', { reason: `<bdi dir="ltr" class="err-detail">${esc(reason)}</bdi>` }));
    }
  }

  // -- Settings actions --

  async function importRules() {
    if (state.importBusy) return;
    state.importBusy = true;
    state.importResult = null;
    render();
    let picked = null;
    try {
      picked = await runBusy(() => invokeCmd('pick_rules_file', { mode: 'open', title: t('settings.importPick') }));
    } catch (err) {
      const failure = failureFromError(err);
      if (state.boot !== 'ready') return;
      state.importBusy = false;
      state.importResult = { accepted: [], rejected: [], error: failure };
      state.pendingFocus = ['#import-rules'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    if (state.boot !== 'ready' || !state.snap) return;
    if (typeof picked !== 'string' || !picked) {
      state.importBusy = false;
      state.pendingFocus = ['#import-rules'];
      render();
      return;
    }
    const reply = await runBusy(() => send({ cmd: 'import_rules', path: picked }));
    state.importBusy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.importResult = { accepted: [], rejected: [], error: { code: reply.code, message: reply.message } };
      state.pendingFocus = ['#import-rules'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'imported' || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.importResult = { accepted: [], rejected: [], error: failure };
      state.pendingFocus = ['#import-rules'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    const accepted = Array.isArray(reply.accepted) ? reply.accepted : [];
    const rejected = Array.isArray(reply.rejected) ? reply.rejected : [];
    state.importResult = { accepted, rejected, error: null };
    state.pendingFocus = ['#import-rules'];
    render();
    if (accepted.length && rejected.length) toast('warn', t('toast.importedPartial', { n: num(accepted.length), r: num(rejected.length) }));
    else if (accepted.length) toast('ok', t('toast.imported', { n: num(accepted.length) }));
    else toast('warn', esc(t('toast.importNone')));
  }

  async function exportRules() {
    if (state.exportBusy) return;
    state.exportBusy = true;
    state.exportResult = null;
    render();
    let picked = null;
    try {
      picked = await runBusy(() => invokeCmd('pick_rules_file', { mode: 'save', title: t('settings.exportPick') }));
    } catch (err) {
      const failure = failureFromError(err);
      if (state.boot !== 'ready') return;
      state.exportBusy = false;
      state.exportResult = { error: failure, path: '', count: 0 };
      state.pendingFocus = ['#export-rules'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    if (state.boot !== 'ready' || !state.snap) return;
    if (typeof picked !== 'string' || !picked) {
      state.exportBusy = false;
      state.pendingFocus = ['#export-rules'];
      render();
      return;
    }
    const reply = await runBusy(() => send({ cmd: 'export_rules', path: picked }));
    state.exportBusy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.exportResult = { error: { code: reply.code, message: reply.message }, path: '', count: 0 };
      state.pendingFocus = ['#export-rules'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'exported' || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.exportResult = { error: failure, path: '', count: 0 };
      state.pendingFocus = ['#export-rules'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    state.exportResult = { error: null, path: reply.path || '', count: Number(reply.count) || 0 };
    state.pendingFocus = ['#export-rules'];
    render();
    toast('ok', t('toast.exported', { n: num(reply.count || 0), path: `<bdi dir="ltr">${esc(reply.path || '')}</bdi>` }));
  }

  async function toggleUpdates() {
    const snap = state.snap;
    if (!snap) return;
    const next = !snap.config.update_check_enabled;
    const result = await saveConfigPatch({ update_check_enabled: next }, { silent: true });
    if (!result.ok) {
      if (!result.offline && state.boot === 'ready') {
        state.pendingFocus = ['#update-toggle'];
        render();
        toast('warn', errorText(result.failure));
      }
      return;
    }
    if (!next) {
      state.updateOutcome = null;
      state.updateError = null;
    }
    state.pendingFocus = ['#update-toggle'];
    render();
    toast('ok', esc(t(next ? 'toast.updateEnabled' : 'toast.updateDisabled')));
  }

  async function checkUpdates() {
    const snap = state.snap;
    if (!snap || state.updateBusy || !snap.config.update_check_enabled) return;
    state.updateBusy = true;
    state.updateError = null;
    state.updateOutcome = null;
    render();
    const reply = await runBusy(() => send({ cmd: 'check_for_updates' }));
    state.updateBusy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.updateError = { code: reply.code, message: reply.message };
      state.pendingFocus = ['#update-check'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'update' || !reply.snapshot) {
      const failure = { code: 'transport', message: `Unexpected reply: ${reply.kind}` };
      state.updateError = failure;
      state.pendingFocus = ['#update-check'];
      render();
      toast('warn', errorText(failure));
      return;
    }
    applySnapshot(reply.snapshot);
    state.updateOutcome = normalizeUpdateOutcome(reply.outcome);
    state.updateError = null;
    state.pendingFocus = ['#update-check'];
    render();
  }

  async function skipUpdate() {
    const offer = currentUpdateOffer();
    if (!offer || state.updateBusy) return;
    const version = String((offer.info && offer.info.version) || '').trim();
    if (!version) return;
    state.updateBusy = true;
    render();
    const reply = await runBusy(() => send({ cmd: 'skip_update_version', version }));
    state.updateBusy = false;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      state.pendingFocus = ['#update-check'];
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      render();
      return;
    }
    applySnapshot(reply.snapshot);
    state.updateOutcome = { kind: 'skipped', version };
    state.updateError = null;
    state.pendingFocus = ['#update-check'];
    render();
    toast('ok', t('toast.updateSkipped', { version: num(version) }));
  }

  async function openSourceCode() {
    try {
      await runBusy(() => invokeCmd('open_source_code'));
    } catch (err) {
      toast('warn', errorText(failureFromError(err)));
    }
  }

  async function quitApp() {
    try {
      await invokeCmd('quit_app');
    } catch (err) {
      toast('warn', errorText(failureFromError(err)));
    }
  }

  async function doFactoryReset(cf) {
    if (cf.busy) return;
    cf.busy = true;
    render();
    const reply = await runBusy(() => send({ cmd: 'factory_reset' }));
    if (state.confirm === cf) state.confirm = null;
    if (reply.kind === '__transport_error') {
      goOffline(reply);
      return;
    }
    if (reply.kind === 'error') {
      // The settings may already be reset (for example when only turning off
      // Start with Windows failed), so pick up whatever the agent reports.
      const fresh = await send({ cmd: 'get_snapshot' });
      if (fresh.kind === 'snapshot' && fresh.snapshot) {
        applySnapshot(fresh.snapshot);
        if (!fresh.snapshot.terms_accepted) {
          state.welcome = freshWelcomeState(fresh.snapshot.config.profile_name || '');
          state.avatarB64 = null;
          state.profileModal = null;
          state.pendingFocus = ['#terms-check'];
        }
      }
      render();
      toast('warn', errorText(reply));
      return;
    }
    if (reply.kind !== 'ok' || !reply.snapshot) {
      toast('warn', errorText({ code: 'transport', message: `Unexpected reply: ${reply.kind}` }));
      render();
      return;
    }
    state.editor = null;
    state.onboarding = null;
    state.profileModal = null;
    state.popover = null;
    state.rulePreview.clear();
    state.previewBusy.clear();
    state.expanded.clear();
    state.cleanupDraft = null;
    state.cleanupPreview = null;
    state.cleanupPreviewFor = null;
    state.cleanupRun = null;
    state.cleanupBusy = null;
    state.cleanupError = null;
    state.updateBusy = false;
    state.updateOutcome = null;
    state.updateError = null;
    state.importBusy = false;
    state.importResult = null;
    state.exportBusy = false;
    state.exportResult = null;
    state.welcome = freshWelcomeState('');
    state.avatarB64 = null;
    state.view = 'dashboard';
    applySnapshot(reply.snapshot);
    state.pendingFocus = reply.snapshot.terms_accepted ? ['#nav-dashboard'] : ['#terms-check'];
    render();
    toast('ok', esc(t('toast.factoryDone')));
  }

  function retryConnect() {
    if (connecting) return;
    state.boot = 'loading';
    render();
    connect();
  }

  const ACTIONS = {
    nav: (el) => {
      const view = el.getAttribute('data-view');
      if (!['dashboard', 'rules', 'cleanup', 'logs', 'settings', 'about'].includes(view) || state.view === view) return;
      state.view = view;
      state.popover = null;
      state.pendingScroll = null;
      state.pendingFocus = null;
      // Notices are embedded in the agent; fetch them on first visit to About
      // (normally already prefetched after connecting).
      if (view === 'about' && !state.notices && !state.noticesLoading) loadNotices();
      render();
      const main = document.querySelector('.main');
      if (main) main.scrollTop = 0;
    },
    'set-lang': (el) => switchLanguage(el.getAttribute('data-lang') === 'ar' ? 'ar' : 'en'),
    'set-theme': (el) => switchTheme(el.getAttribute('data-theme') === 'teal' ? 'teal' : 'amber'),
    'toggle-pause': () => togglePause(),
    'safe-resume': () => resumeAfterReview(),
    'undo-last': (el) => doUndo({ cmd: 'undo_last' }, el.id),
    'undo-entry': (el) => {
      const index = Number(el.getAttribute('data-index'));
      if (!Number.isFinite(index) || index < 0 || index >= UNDO_WINDOW) return;
      return doUndo({ cmd: 'undo_entry', index }, el.id);
    },
    'toggle-conflict': () => {
      state.popover = state.popover === 'conflict' ? null : 'conflict';
      state.pendingFocus = state.popover === 'conflict' ? ['#popover-close', '#conflict-btn'] : ['#conflict-btn'];
      render();
    },
    'close-popover': () => {
      state.popover = null;
      state.pendingFocus = ['#conflict-btn'];
      render();
    },
    'goto-settings-updates': () => {
      state.view = 'settings';
      state.popover = null;
      state.pendingFocus = ['#settings-updates'];
      state.pendingScroll = '#settings-updates';
      render();
    },
    'rule-new': () => openEditor(newEditorDraft()),
    'rule-toggle-expand': (el) => {
      const id = Number(el.getAttribute('data-id'));
      if (!Number.isFinite(id)) return;
      if (state.expanded.has(id)) state.expanded.delete(id);
      else state.expanded.add(id);
      render();
    },
    'rule-toggle-enabled': (el) => {
      const rule = findRule(el.getAttribute('data-id'));
      if (rule) return toggleRuleEnabled(rule);
    },
    'rule-preview': (el) => {
      const rule = findRule(el.getAttribute('data-id'));
      if (rule) return previewRule(rule);
    },
    'rule-edit': (el) => {
      const rule = findRule(el.getAttribute('data-id'));
      if (rule) openEditor(editEditorDraft(rule));
    },
    'rule-delete': (el) => {
      const rule = findRule(el.getAttribute('data-id'));
      if (!rule) return;
      openConfirm({
        title: t('confirm.deleteRule.title'),
        bodyHtml: t('confirm.deleteRule.body', { name: esc(rule.name) }),
        okLabel: t('confirm.deleteRule.ok'),
        danger: true,
        action: doDeleteRule,
        data: { ruleId: rule.id },
        returnTo: `#rule-delete-${rule.id}`,
      });
    },
    'rule-move': (el) => {
      const rule = findRule(el.getAttribute('data-id'));
      const dir = Number(el.getAttribute('data-dir'));
      if (rule && (dir === 1 || dir === -1)) return moveRule(rule.id, dir);
    },
    'rules-restore': () => restoreTemplates(),
    'editor-close': () => closeEditor(),
    'editor-save': () => saveEditor(),
    'editor-browse': (el) => browseEditorFolder(el.getAttribute('data-target') === 'destination' ? 'destination' : 'source'),
    'editor-pattern-add': () => {
      const ed = state.editor;
      if (!ed || ed.busy) return;
      ed.patterns.push({ kind: 'contains', text: '' });
      state.pendingFocus = [`#pattern-text-${ed.patterns.length - 1}`];
      render();
    },
    'editor-pattern-remove': (el) => {
      const ed = state.editor;
      if (!ed || ed.busy) return;
      const index = Number(el.getAttribute('data-index'));
      if (!Number.isFinite(index) || index < 0 || index >= ed.patterns.length) return;
      ed.patterns.splice(index, 1);
      state.pendingFocus = ['#editor-pattern-add'];
      render();
    },
    'confirm-ok': () => confirmOk(),
    'confirm-cancel': () => cancelConfirm(),
    'terms-accept': () => acceptTerms(),
    'terms-decline': () => {
      openConfirm({
        title: t('confirm.decline.title'),
        bodyHtml: esc(t('confirm.decline.body')),
        okLabel: t('confirm.decline.ok'),
        danger: true,
        action: doDeclineTerms,
        returnTo: '#terms-exit',
      });
    },
    'welcome-toggle-terms': () => {
      const w = state.welcome;
      if (w.busy) return;
      w.termsOpen = !w.termsOpen;
      render();
    },
    'welcome-pick-photo': () => pickWelcomePhoto(),
    'welcome-remove-photo': () => removeWelcomePhoto(),
    'profile-open': () => openProfileModal(),
    'profile-close': () => closeProfileModal(),
    'profile-save': () => saveProfile(),
    'profile-pick-photo': () => pickProfilePhoto(),
    'profile-remove-photo': () => removeProfilePhoto(),
    'profile-remove': () => {
      const pm = state.profileModal;
      if (!pm || pm.busy) return;
      // Close the edit dialog first; the confirmation returns to the sidebar.
      state.profileModal = null;
      openConfirm({
        title: t('profile.removeConfirmTitle'),
        bodyHtml: esc(t('profile.removeConfirmBody')),
        okLabel: t('profile.removeConfirmOk'),
        danger: true,
        action: doRemoveProfile,
        returnTo: '#profile-open',
      });
    },
    'notices-retry': () => {
      loadNotices(true);
      render();
    },
    'onboard-finish': () => finishOnboarding(),
    'onboard-skip': () => {
      const ob = state.onboarding;
      if (!ob || ob.busy) return;
      state.onboarding = null;
      state.view = 'dashboard';
      state.pendingFocus = ['#nav-dashboard'];
      render();
    },
    'cleanup-add-folder': () => addCleanupFolder(),
    'cleanup-remove-folder': (el) => removeCleanupFolder(Number(el.getAttribute('data-index'))),
    'cleanup-save': () => saveCleanup(),
    'cleanup-discard': () => discardCleanup(),
    'cleanup-toggle-enabled': () => toggleCleanupEnabled(),
    'cleanup-preview': () => previewCleanup(),
    'cleanup-confirm': () => confirmCleanup(),
    'cleanup-run': () => askRunCleanup(),
    'open-recycle-bin': () => shellAction('open_recycle_bin'),
    'toggle-quiet': () => toggleQuiet(),
    'toggle-dry-run': () => toggleDryRun(),
    'toggle-autostart': () => toggleAutoStart(),
    'import-rules': () => importRules(),
    'export-rules': () => exportRules(),
    'toggle-updates': () => toggleUpdates(),
    'check-updates': () => checkUpdates(),
    'update-open': () => shellAction('open_release_page'),
    'update-skip': () => skipUpdate(),
    'open-app-folder': () => shellAction('open_app_folder'),
    'factory-reset': () => {
      openConfirm({
        title: t('confirm.factory.title'),
        bodyHtml: esc(t('confirm.factory.body')),
        okLabel: t('confirm.factory.ok'),
        danger: true,
        action: doFactoryReset,
        returnTo: '#factory-reset',
      });
    },
    'open-source-code': () => openSourceCode(),
    'open-donation': () => shellAction('open_donation_page'),
    'retry-connect': () => retryConnect(),
    'quit-app': () => quitApp(),
  };

  // -------------------------------------------------------------------------
  // Event wiring
  // -------------------------------------------------------------------------

  function closestFrom(target, selector) {
    if (!target || typeof target.closest !== 'function') return null;
    return target.closest(selector);
  }

  async function onAppClick(event) {
    const actionEl = closestFrom(event.target, '[data-action]');
    if (!actionEl) {
      // Backdrop clicks close the editor or confirmation dialog.
      const target = event.target;
      if (target && target.classList && target.classList.contains('modal-overlay')) {
        const overlay = target.getAttribute('data-overlay');
        if (overlay === 'editor') closeEditor();
        else if (overlay === 'profile') closeProfileModal();
        else if (overlay === 'confirm') cancelConfirm();
        return;
      }
      // Clicking anywhere outside the conflict popover closes it.
      if (state.popover === 'conflict' && !closestFrom(target, '.popover-wrap')) {
        state.popover = null;
        render();
      }
      return;
    }
    if (actionEl.disabled) return;
    const action = actionEl.getAttribute('data-action');
    const handler = ACTIONS[action];
    if (!handler) return;
    if (state.popover === 'conflict' && action !== 'toggle-conflict' && !closestFrom(actionEl, '.popover-wrap')) {
      state.popover = null;
    }
    event.preventDefault();
    await handler(actionEl, event);
  }

  function onAppChange(event) {
    const el = event.target;
    if (!el || !el.getAttribute) return;
    const change = el.getAttribute('data-change');
    if (change === 'terms-check') {
      state.welcome.checked = !!el.checked;
      state.welcome.error = '';
      render();
      return;
    }
    if (change === 'onboard-toggle') {
      const ob = state.onboarding;
      if (!ob || ob.busy) return;
      const index = Number(el.getAttribute('data-index'));
      if (!Number.isFinite(index)) return;
      if (el.checked) ob.selected.add(index);
      else ob.selected.delete(index);
      render();
      return;
    }
    if (el.getAttribute('data-editor-input')) syncEditorElement(el);
  }

  function syncEditorElement(el) {
    const ed = state.editor;
    if (!ed) return;
    const field = el.getAttribute('data-editor-input');
    if (field === 'pattern-kind' || field === 'pattern-text') {
      const index = Number(el.getAttribute('data-index'));
      if (Number.isFinite(index) && index >= 0 && index < ed.patterns.length) {
        if (field === 'pattern-kind') ed.patterns[index].kind = el.value;
        else ed.patterns[index].text = el.value;
      }
      return;
    }
    if (field === 'recursive' || field === 'date_subfolders' || field === 'dry_run') {
      ed[field] = !!el.checked;
      return;
    }
    ed[field] = el.value;
  }

  // Replace one avatar node in place while its text field is being edited, so
  // the initials follow the name without a full render (focus stays put).
  function refreshLiveAvatar(selector, name, extraClass) {
    const current = document.querySelector(selector);
    if (!current) return;
    const holder = document.createElement('span');
    holder.innerHTML = avatarHtml(name, extraClass);
    const next = holder.firstElementChild;
    if (!next) return;
    current.replaceWith(next);
    if (state.avatarB64) paintAvatars();
  }

  // Clear an inline name error without re-rendering (the user is typing).
  function clearNameError(input, errorEl, stateObj) {
    if (!stateObj.nameError) return;
    stateObj.nameError = '';
    if (errorEl && errorEl.parentNode) errorEl.parentNode.removeChild(errorEl);
    input.removeAttribute('aria-describedby');
    input.removeAttribute('aria-invalid');
  }

  function onAppInput(event) {
    const el = event.target;
    if (!el || !el.getAttribute) return;
    if (el.getAttribute('data-editor-input')) {
      syncEditorElement(el);
      return;
    }
    if (el.id === 'welcome-name') {
      const w = state.welcome;
      if (w.busy) return;
      w.name = el.value;
      clearNameError(el, document.getElementById('welcome-name-error'), w);
      refreshLiveAvatar('.welcome-avatar .avatar', el.value, 'avatar-xl');
      return;
    }
    if (el.id === 'profile-name') {
      const pm = state.profileModal;
      if (!pm || pm.busy) return;
      pm.name = el.value;
      if (pm.error) {
        pm.error = '';
        const errEl = document.getElementById('profile-error');
        if (errEl && errEl.parentNode) errEl.parentNode.removeChild(errEl);
      }
      refreshLiveAvatar('.modal-profile .profile-edit-avatar .avatar', el.value, 'avatar-xl');
      return;
    }
    if (el.id === 'cleanup-days') {
      touchCleanup({ days: el.value });
      render();
    }
  }

  function onAppKeydown(event) {
    if (event.key !== 'Enter' || event.isComposing) return;
    const el = event.target;
    if (!el || !el.getAttribute) return;
    if (el.id === 'profile-name') {
      event.preventDefault();
      saveProfile();
      return;
    }
    if (!el.getAttribute('data-editor-input')) return;
    if (el.tagName === 'BUTTON' || el.tagName === 'SELECT') return;
    const ed = state.editor;
    if (!ed || ed.busy) return;
    event.preventDefault();
    saveEditor();
  }

  function clearDropMarkers() {
    document.querySelectorAll('.rule-card.is-drop-before, .rule-card.is-drop-after').forEach((card) => {
      card.classList.remove('is-drop-before', 'is-drop-after');
    });
  }

  function dropTargetFrom(event) {
    if (!dragState) return null;
    const card = closestFrom(event.target, '.rule-card');
    if (!card) return null;
    const id = Number(card.getAttribute('data-rule-card'));
    if (!Number.isFinite(id) || id === dragState.id) return null;
    const rect = card.getBoundingClientRect();
    const after = event.clientY > rect.top + rect.height / 2;
    return { card, id, after };
  }

  function onDragStart(event) {
    const grip = closestFrom(event.target, '[data-drag-handle]');
    if (!grip) return;
    const id = Number(grip.getAttribute('data-drag-handle'));
    if (!Number.isFinite(id)) return;
    dragState = { id };
    try {
      event.dataTransfer.effectAllowed = 'move';
      event.dataTransfer.setData('text/plain', String(id));
    } catch (err) {
      // Some engines restrict dataTransfer writes; the drag still works.
    }
    const card = closestFrom(grip, '.rule-card');
    if (card) window.setTimeout(() => card.classList.add('is-dragging'), 0);
  }

  function onDragOver(event) {
    if (!dragState) return;
    const target = dropTargetFrom(event);
    const overList = closestFrom(event.target, '.rule-list');
    if (!target && overList) event.preventDefault();
    clearDropMarkers();
    if (!target) return;
    event.preventDefault();
    try {
      event.dataTransfer.dropEffect = 'move';
    } catch (err) {
      // Ignore.
    }
    target.card.classList.add(target.after ? 'is-drop-after' : 'is-drop-before');
  }

  function onDrop(event) {
    if (!dragState) return;
    const dragged = dragState;
    const target = dropTargetFrom(event);
    dragState = null;
    clearDropMarkers();
    document.querySelectorAll('.rule-card.is-dragging').forEach((card) => card.classList.remove('is-dragging'));
    if (!target) return;
    event.preventDefault();
    const rules = state.snap ? state.snap.config.rules || [] : [];
    const ids = rules.map((r) => r.id);
    const without = ids.filter((id) => id !== dragged.id);
    const index = without.indexOf(target.id);
    if (index < 0) return;
    without.splice(target.after ? index + 1 : index, 0, dragged.id);
    if (listsEqual(without, ids)) return;
    reorderRules(without, [`#rule-main-${dragged.id}`, `#rule-main-${target.id}`]);
  }

  function onDragEnd() {
    dragState = null;
    clearDropMarkers();
    document.querySelectorAll('.rule-card.is-dragging').forEach((card) => card.classList.remove('is-dragging'));
  }

  function isTypingTarget(target) {
    if (!target || !target.tagName) return false;
    const tag = target.tagName;
    return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || !!target.isContentEditable;
  }

  function onDocumentKeydown(event) {
    const key = event.key;
    if (key === 'Escape') {
      if (state.confirm) {
        event.preventDefault();
        cancelConfirm();
        return;
      }
      if (state.editor) {
        event.preventDefault();
        closeEditor();
        return;
      }
      if (state.profileModal) {
        event.preventDefault();
        closeProfileModal();
        return;
      }
      if (state.popover === 'conflict') {
        event.preventDefault();
        state.popover = null;
        state.pendingFocus = ['#conflict-btn'];
        render();
      }
      return;
    }
    if (key === 'Tab') {
      const overlay = document.querySelector('.modal-overlay');
      if (!overlay) return;
      const modal = overlay.querySelector('.modal');
      if (!modal) return;
      const focusables = Array.from(modal.querySelectorAll('button, input, select, textarea, a[href], [tabindex]:not([tabindex="-1"])'))
        .filter((el) => !el.disabled && !el.hasAttribute('hidden') && el.offsetParent !== null);
      if (focusables.length === 0) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const active = document.activeElement;
      if (event.shiftKey) {
        if (active === first || !modal.contains(active)) {
          event.preventDefault();
          last.focus();
        }
      } else if (active === last || !modal.contains(active)) {
        event.preventDefault();
        first.focus();
      }
      return;
    }
    if (!event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
    const lower = String(key || '').toLowerCase();
    if (lower !== 't' && lower !== 'p') return;
    if (isTypingTarget(event.target)) return;
    if (state.boot !== 'ready' || !state.snap || !state.snap.terms_accepted) return;
    if (modalOpen()) return;
    if (lower === 't') {
      event.preventDefault();
      toggleDryRun();
      return;
    }
    if (state.snap.safe_mode) return;
    event.preventDefault();
    togglePause();
  }

  // -------------------------------------------------------------------------
  // Boot
  // -------------------------------------------------------------------------

  function init() {
    const appEl = document.getElementById('app');
    if (!appEl) return;
    appEl.addEventListener('click', onAppClick);
    appEl.addEventListener('change', onAppChange);
    appEl.addEventListener('input', onAppInput);
    appEl.addEventListener('keydown', onAppKeydown);
    appEl.addEventListener('dragstart', onDragStart);
    appEl.addEventListener('dragover', onDragOver);
    appEl.addEventListener('drop', onDrop);
    appEl.addEventListener('dragend', onDragEnd);
    document.addEventListener('keydown', onDocumentKeydown);
    window.setInterval(tick, TICK_MS);
    window.setInterval(refreshRelTimes, 30000);
    render();
    connect();
    const core = tauriCore();
    if (core && core.event && typeof core.event.listen === 'function') {
      core.event.listen(FOCUS_EVENT, () => {
        if (state.boot === 'ready') poll();
        else if (state.boot === 'offline' && !connecting) {
          lastAttempt = 0;
          connect();
        }
      }).catch(() => {});
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
