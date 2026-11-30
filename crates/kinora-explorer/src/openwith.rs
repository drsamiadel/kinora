//! "Open with → Kinora" for PDF files, so Kinora is offered on the **first level** of the
//! Windows 11 right-click menu (Open with), not only under "Show more options".
//!
//! ```text
//! HKCU\Software\Classes
//!   Applications\kinora.exe                 FriendlyAppName=Kinora
//!     DefaultIcon                           (default)=<exe>,0
//!     SupportedTypes                        .pdf=""
//!     shell\open\command                    (default)="<exe>" "%1"
//!   Kinora.PDF                              (default)=<"PDF document", translated>
//!     DefaultIcon                           (default)=<exe>,0
//!     Application                           ApplicationName=Kinora  ApplicationIcon=<exe>,0
//!     shell\open\command                    (default)="<exe>" "%1"
//!   .pdf\OpenWithProgids                    Kinora.PDF=""          (only this value is ours)
//! HKCU
//!   Software\Kinora\Capabilities            ApplicationName / ApplicationDescription / Icon
//!     FileAssociations                      .pdf=Kinora.PDF
//!   Software\RegisteredApplications         Kinora=Software\Kinora\Capabilities
//! ```
//!
//! The `Capabilities` + `RegisteredApplications` pair makes Kinora show in Settings → Apps →
//! Default apps, which [`DEFAULT_APPS_URI`] opens. The default PDF app itself is **never**
//! changed here: Windows only lets the user pick it (the hash-protected `UserChoice`).
//!
//! Installed with the menu (`explorer.menu`) when [`KEY`] is on (default on); removed with it,
//! by turning [`KEY`] off, and by `kinora.exe --explorer-uninstall`. Other apps' values under
//! `.pdf\OpenWithProgids` and `RegisteredApplications` are never touched.
//!
//! Archives (opt-in, [`ARCHIVE_KEY`], default **off**) work the same way with the ProgID
//! [`ARCHIVE_PROGID`] for every extension of [`crate::layout::ARCHIVE_EXTS`]
//! (`SupportedTypes`, `.<ext>\OpenWithProgids`, `FileAssociations`). Turning either part off
//! removes only that part's values ([`remove_type`]); the default app is never changed.

use crate::layout::{KeySpec, Store};
#[cfg(test)]
use crate::layout::Val;

/// Settings key: offer Kinora in "Open with" for PDF files (default true).
pub const KEY: &str = "explorer.openWith";
/// ProgID of Kinora's PDF file type.
pub const PROGID: &str = "Kinora.PDF";
/// Settings key: offer Kinora in "Open with" for archives (default false: opt-in).
pub const ARCHIVE_KEY: &str = "explorer.openWithArchives";
/// ProgID of Kinora's archive file type.
pub const ARCHIVE_PROGID: &str = "Kinora.Archive";
/// Name under `RegisteredApplications` (and `registeredAppUser=` of the default-apps page).
pub const APP_NAME: &str = "Kinora";
/// Capabilities key (relative to `HKCU`).
pub const CAPABILITIES: &str = r"Software\Kinora\Capabilities";
/// Parent of [`CAPABILITIES`] (removed when left empty).
pub const VENDOR_KEY: &str = r"Software\Kinora";
/// The registered-applications list (relative to `HKCU`).
pub const REGISTERED_APPS: &str = r"Software\RegisteredApplications";
/// `OpenWithProgids` of `.pdf` (relative to `HKCU\Software\Classes`).
pub const PDF_OPEN_WITH: &str = r".pdf\OpenWithProgids";
/// Settings → Apps → Default apps, on Kinora's page.
pub const DEFAULT_APPS_URI: &str = "ms-settings:defaultapps?registeredAppUser=Kinora";
/// The plain default-apps page (fallback).
pub const DEFAULT_APPS_PLAIN_URI: &str = "ms-settings:defaultapps";

/// The registration: keys under `HKCU\Software\Classes` and keys under `HKCU`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWith {
    /// Relative to `HKCU\Software\Classes`.
    pub classes: Vec<KeySpec>,
    /// Relative to `HKCU`.
    pub user: Vec<KeySpec>,
}

/// File name of the exe (`kinora.exe`), the key name under `Applications`.
pub fn exe_name(exe: &str) -> String {
    exe.rsplit(['\\', '/']).next().filter(|n| !n.is_empty()).unwrap_or("kinora.exe").to_owned()
}

/// `Applications\<exe name>`.
pub fn app_key(exe: &str) -> String {
    format!(r"Applications\{}", exe_name(exe))
}

/// Command line that opens a PDF (`main.rs` routes a `.pdf` argument to the reader).
pub fn open_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

/// The registration for `exe` (PDF files only), strings through `tr`.
pub fn layout(exe: &str, tr: &dyn Fn(&str) -> String) -> OpenWith {
    layout_for(exe, tr, true, false)
}

/// The registration for `exe` with the PDF part and / or the archive part.
pub fn layout_for(exe: &str, tr: &dyn Fn(&str) -> String, pdf: bool, archives: bool) -> OpenWith {
    let icon = format!("{exe},0");
    let app = app_key(exe);
    let cmd = open_command(exe);
    let mut types = KeySpec::new(format!(r"{app}\SupportedTypes"));
    let mut assoc = KeySpec::new(format!(r"{CAPABILITIES}\FileAssociations"));
    let mut classes = vec![
        KeySpec::new(app.clone()).sz("FriendlyAppName", APP_NAME),
        KeySpec::new(format!(r"{app}\DefaultIcon")).sz("", icon.clone()),
        KeySpec::new(format!(r"{app}\shell\open\command")).sz("", cmd.clone()),
    ];
    let mut kind = |progid: &str, name: String, exts: &[&str], classes: &mut Vec<KeySpec>| {
        classes.push(KeySpec::new(progid).sz("", name));
        classes.push(KeySpec::new(format!(r"{progid}\DefaultIcon")).sz("", icon.clone()));
        classes.push(KeySpec::new(format!(r"{progid}\Application")).sz("ApplicationName", APP_NAME).sz("ApplicationIcon", icon.clone()));
        classes.push(KeySpec::new(format!(r"{progid}\shell\open\command")).sz("", cmd.clone()));
        for e in exts {
            types = std::mem::replace(&mut types, KeySpec::new("")).sz(&format!(".{e}"), "");
            assoc = std::mem::replace(&mut assoc, KeySpec::new("")).sz(&format!(".{e}"), progid);
            classes.push(KeySpec::new(format!(r".{e}\OpenWithProgids")).sz(progid, ""));
        }
    };
    if pdf {
        kind(PROGID, tr("PDF document"), &["pdf"], &mut classes);
    }
    if archives {
        kind(ARCHIVE_PROGID, tr("Compressed archive"), &crate::layout::ARCHIVE_EXTS, &mut classes);
    }
    classes.insert(2, types);
    let desc = if archives { tr("Kinora opens PDF files and archives.") } else { tr("Kinora reads and edits PDF files.") };
    let user = vec![
        KeySpec::new(CAPABILITIES).sz("ApplicationName", APP_NAME).sz("ApplicationDescription", desc).sz("ApplicationIcon", icon),
        assoc,
        KeySpec::new(REGISTERED_APPS).sz(APP_NAME, CAPABILITIES),
    ];
    OpenWith { classes, user }
}

/// Remove one file type's part (`exts` + `progid`): the ProgID, our `OpenWithProgids` values,
/// `SupportedTypes` and `FileAssociations` values. `Ok(true)` = something was removed.
pub fn remove_type(classes: &mut dyn Store, user: &mut dyn Store, exe: &str, exts: &[&str], progid: &str) -> Result<bool, String> {
    let mut changed = false;
    let mut err: Option<String> = None;
    let mut note = |r: Result<(), String>, what: &str| {
        if let Err(e) = r {
            err.get_or_insert(format!("{what}: {e}"));
        }
    };
    if classes.exists(progid) {
        note(classes.delete_tree(progid), progid);
        changed = true;
    }
    let types = format!(r"{}\SupportedTypes", app_key(exe));
    let assoc = format!(r"{CAPABILITIES}\FileAssociations");
    for e in exts {
        let ow = format!(r".{e}\OpenWithProgids");
        if classes.get(&ow, progid).is_some() {
            note(classes.delete_value(&ow, progid), &ow);
            changed = true;
        }
        classes.delete_if_empty(&ow);
        classes.delete_if_empty(&format!(".{e}"));
        let ext = format!(".{e}");
        if classes.get(&types, &ext).is_some() {
            note(classes.delete_value(&types, &ext), &types);
            changed = true;
        }
        if user.get(&assoc, &ext).is_some() {
            note(user.delete_value(&assoc, &ext), &assoc);
            changed = true;
        }
    }
    err.map_or(Ok(changed), Err)
}

/// Write every value that differs. `Ok(true)` = something was written.
pub fn sync(classes: &mut dyn Store, user: &mut dyn Store, l: &OpenWith) -> Result<bool, String> {
    let a = write_diff(classes, &l.classes)?;
    let b = write_diff(user, &l.user)?;
    Ok(a || b)
}

fn write_diff(store: &mut dyn Store, keys: &[KeySpec]) -> Result<bool, String> {
    let mut wrote = false;
    for k in keys {
        for (n, v) in &k.values {
            if store.get(&k.path, n).as_ref() != Some(v) {
                store.set(&k.path, n, v).map_err(|e| format!("{}: {e}", k.path))?;
                wrote = true;
            }
        }
    }
    Ok(wrote)
}

/// Is the registration (or any part of it) present?
pub fn present(classes: &dyn Store, user: &dyn Store, exe: &str) -> bool {
    classes.get(PDF_OPEN_WITH, PROGID).is_some()
        || classes.exists(PROGID)
        || classes.exists(ARCHIVE_PROGID)
        || classes.exists(&app_key(exe))
        || user.get(REGISTERED_APPS, APP_NAME).is_some()
        || user.exists(CAPABILITIES)
}

/// Is "Open with → Kinora" fully in place (for PDF files, or for archives)?
pub fn installed(classes: &dyn Store, exe: &str) -> bool {
    let pdf = classes.get(PDF_OPEN_WITH, PROGID).is_some() && classes.exists(&format!(r"{PROGID}\shell\open\command"));
    let arc = classes.get(r".zip\OpenWithProgids", ARCHIVE_PROGID).is_some() && classes.exists(&format!(r"{ARCHIVE_PROGID}\shell\open\command"));
    (pdf || arc) && classes.exists(&app_key(exe))
}

/// Is the archive part in place?
pub fn archives_installed(classes: &dyn Store) -> bool {
    classes.get(r".zip\OpenWithProgids", ARCHIVE_PROGID).is_some()
}

/// Remove everything [`layout`] writes; values of other apps stay. Empty parents we may have
/// created (`.pdf\OpenWithProgids`, `.pdf`, `Software\Kinora`) are removed when empty.
pub fn uninstall(classes: &mut dyn Store, user: &mut dyn Store, exe: &str) -> Result<(), String> {
    let mut err: Option<String> = None;
    let mut note = |r: Result<(), String>, what: &str| {
        if let Err(e) = r {
            err.get_or_insert(format!("{what}: {e}"));
        }
    };
    let mut apps = vec![app_key(exe)];
    if !apps[0].eq_ignore_ascii_case(r"Applications\kinora.exe") {
        apps.push(r"Applications\kinora.exe".into());
    }
    for a in &apps {
        if classes.exists(a) {
            note(classes.delete_tree(a), a);
        }
    }
    if classes.exists(PROGID) {
        note(classes.delete_tree(PROGID), PROGID);
    }
    note(classes.delete_value(PDF_OPEN_WITH, PROGID), PDF_OPEN_WITH);
    classes.delete_if_empty(PDF_OPEN_WITH);
    classes.delete_if_empty(".pdf");
    if classes.exists(ARCHIVE_PROGID) {
        note(classes.delete_tree(ARCHIVE_PROGID), ARCHIVE_PROGID);
    }
    for e in crate::layout::ARCHIVE_EXTS {
        let ow = format!(r".{e}\OpenWithProgids");
        note(classes.delete_value(&ow, ARCHIVE_PROGID), &ow);
        classes.delete_if_empty(&ow);
        classes.delete_if_empty(&format!(".{e}"));
    }
    note(user.delete_value(REGISTERED_APPS, APP_NAME), REGISTERED_APPS);
    if user.exists(CAPABILITIES) {
        note(user.delete_tree(CAPABILITIES), CAPABILITIES);
    }
    user.delete_if_empty(VENDOR_KEY);
    err.map_or(Ok(()), Err)
}

/// Tell Explorer that file associations changed (refreshes "Open with").
pub fn notify_shell() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::MemReg;

    const EXE: &str = r"C:\Users\سامي\Apps\Kinora Beta\kinora.exe";

    fn sz(m: &MemReg, path: &str, name: &str) -> String {
        match m.get(path, name) {
            Some(Val::Sz(s)) => s,
            other => panic!("{path} {name} = {other:?}"),
        }
    }

    #[test]
    fn layout_keys() {
        let l = layout(EXE, &|s| format!("ت:{s}"));
        let mut c = MemReg::default();
        let mut u = MemReg::default();
        assert!(sync(&mut c, &mut u, &l).unwrap());
        // Applications\kinora.exe
        assert_eq!(sz(&c, r"Applications\kinora.exe", "FriendlyAppName"), "Kinora");
        assert_eq!(sz(&c, r"Applications\kinora.exe\SupportedTypes", ".pdf"), "");
        assert_eq!(sz(&c, r"Applications\kinora.exe\DefaultIcon", ""), format!("{EXE},0"));
        assert_eq!(sz(&c, r"Applications\kinora.exe\shell\open\command", ""), format!("\"{EXE}\" \"%1\""));
        // ProgID
        assert_eq!(sz(&c, PROGID, ""), "ت:PDF document");
        assert_eq!(sz(&c, r"Kinora.PDF\DefaultIcon", ""), format!("{EXE},0"));
        assert_eq!(sz(&c, r"Kinora.PDF\Application", "ApplicationName"), "Kinora");
        assert_eq!(sz(&c, r"Kinora.PDF\shell\open\command", ""), format!("\"{EXE}\" \"%1\""));
        assert_eq!(sz(&c, r".pdf\OpenWithProgids", "Kinora.PDF"), "");
        // Default apps registration (HKCU)
        assert_eq!(sz(&u, r"Software\RegisteredApplications", "Kinora"), CAPABILITIES);
        assert_eq!(sz(&u, r"Software\Kinora\Capabilities\FileAssociations", ".pdf"), PROGID);
        assert_eq!(sz(&u, CAPABILITIES, "ApplicationName"), "Kinora");
        assert!(installed(&c, EXE));
        // the default PDF app is never set
        assert!(!c.keys.keys().any(|k| k.contains("userchoice")));
        assert!(c.get(".pdf", "").is_none());
        // same layout: nothing rewritten
        assert!(!sync(&mut c, &mut u, &l).unwrap());
    }

    #[test]
    fn renamed_exe_and_uninstall_keeps_other_apps() {
        let exe = r"D:\tools\Kinora-Dev.exe";
        let mut c = MemReg::default();
        let mut u = MemReg::default();
        // other software
        c.set(PDF_OPEN_WITH, "AcroExch.Document.DC", &Val::Sz(String::new())).unwrap();
        c.set(".pdf", "", &Val::Sz("AcroExch.Document.DC".into())).unwrap();
        u.set(REGISTERED_APPS, "Firefox", &Val::Sz(r"Software\Clients\Firefox\Capabilities".into())).unwrap();
        // an old registration under the default exe name
        c.set(r"Applications\kinora.exe\shell\open\command", "", &Val::Sz("old".into())).unwrap();
        sync(&mut c, &mut u, &layout(exe, &|s| s.to_owned())).unwrap();
        assert!(c.exists(r"Applications\Kinora-Dev.exe\shell\open\command"));
        assert!(present(&c, &u, exe));
        uninstall(&mut c, &mut u, exe).unwrap();
        assert!(!present(&c, &u, exe));
        assert!(!c.exists(r"Applications\kinora.exe"), "old exe name removed too");
        assert!(!c.exists(PROGID));
        assert!(c.get(PDF_OPEN_WITH, PROGID).is_none());
        assert!(c.get(PDF_OPEN_WITH, "AcroExch.Document.DC").is_some(), "other ProgIDs kept");
        assert_eq!(sz(&c, ".pdf", ""), "AcroExch.Document.DC");
        assert!(u.get(REGISTERED_APPS, "Firefox").is_some());
        assert!(u.get(REGISTERED_APPS, APP_NAME).is_none());
        assert!(!u.exists(VENDOR_KEY), "empty vendor key removed");
    }

    #[test]
    fn uninstall_removes_created_empty_parents() {
        let mut c = MemReg::default();
        let mut u = MemReg::default();
        sync(&mut c, &mut u, &layout(EXE, &|s| s.to_owned())).unwrap();
        uninstall(&mut c, &mut u, EXE).unwrap();
        assert!(!c.exists(".pdf"));
        assert!(!u.exists(REGISTERED_APPS) || u.values(REGISTERED_APPS).is_some_and(|v| v.is_empty()));
        // uninstalling twice is fine
        uninstall(&mut c, &mut u, EXE).unwrap();
    }

    #[test]
    fn archives_are_opt_in_and_removable() {
        let mut c = MemReg::default();
        let mut u = MemReg::default();
        // another app's association for .zip stays
        c.set(r".zip\OpenWithProgids", "CompressedFolder", &Val::Sz(String::new())).unwrap();
        c.set(".zip", "", &Val::Sz("CompressedFolder".into())).unwrap();
        // PDF only: nothing for archives
        sync(&mut c, &mut u, &layout(EXE, &|s| s.to_owned())).unwrap();
        assert!(!c.exists(ARCHIVE_PROGID));
        assert!(c.get(r".7z\OpenWithProgids", ARCHIVE_PROGID).is_none());
        // PDF + archives
        assert!(sync(&mut c, &mut u, &layout_for(EXE, &|s| s.to_owned(), true, true)).unwrap());
        for e in crate::layout::ARCHIVE_EXTS {
            assert_eq!(sz(&c, &format!(r".{e}\OpenWithProgids"), ARCHIVE_PROGID), "");
            assert_eq!(sz(&c, r"Applications\kinora.exe\SupportedTypes", &format!(".{e}")), "");
            assert_eq!(sz(&u, r"Software\Kinora\Capabilities\FileAssociations", &format!(".{e}")), ARCHIVE_PROGID);
        }
        assert_eq!(sz(&c, r"Kinora.Archive\shell\open\command", ""), format!("\"{EXE}\" \"%1\""));
        assert!(archives_installed(&c) && installed(&c, EXE));
        assert_eq!(sz(&c, ".zip", ""), "CompressedFolder", "the default app is never changed");
        // archives off again: only their values go
        assert!(remove_type(&mut c, &mut u, EXE, &crate::layout::ARCHIVE_EXTS, ARCHIVE_PROGID).unwrap());
        assert!(!c.exists(ARCHIVE_PROGID));
        assert!(!c.exists(".7z"), "empty parents we created are removed");
        assert!(c.get(r".zip\OpenWithProgids", "CompressedFolder").is_some());
        assert!(c.get(r"Applications\kinora.exe\SupportedTypes", ".zip").is_none());
        assert_eq!(sz(&c, r"Applications\kinora.exe\SupportedTypes", ".pdf"), "");
        assert_eq!(sz(&c, PDF_OPEN_WITH, PROGID), "");
        assert!(!remove_type(&mut c, &mut u, EXE, &crate::layout::ARCHIVE_EXTS, ARCHIVE_PROGID).unwrap(), "nothing left to remove");
        // archives only (PDF part removed), then a full uninstall
        sync(&mut c, &mut u, &layout_for(EXE, &|s| s.to_owned(), false, true)).unwrap();
        remove_type(&mut c, &mut u, EXE, &["pdf"], PROGID).unwrap();
        assert!(!c.exists(PROGID) && installed(&c, EXE));
        uninstall(&mut c, &mut u, EXE).unwrap();
        assert!(!present(&c, &u, EXE));
        assert!(c.get(r".zip\OpenWithProgids", "CompressedFolder").is_some());
    }

    #[test]
    fn exe_names() {
        assert_eq!(exe_name(EXE), "kinora.exe");
        assert_eq!(exe_name("kinora.exe"), "kinora.exe");
        assert_eq!(app_key(r"C:\x\Kinora-Dev.exe"), r"Applications\Kinora-Dev.exe");
    }
}
