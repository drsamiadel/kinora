//! Identities shared by the shell extension DLL and the installer in `kinora-explorer`
//! (included there with `#[path]`, so there is one source of truth). Plain constants only.

/// CLSID of the "Kinora" command for files, folders and drives.
pub const CLSID_ITEMS: u128 = 0xdd196766_b380_4272_9af7_19d156cc7ddd;
/// CLSID of the "Kinora" command for the empty space of a folder window (`Directory\Background`).
pub const CLSID_BACKGROUND: u128 = 0x5189ff90_8121_41e5_b632_c675acb74264;

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` (upper case, as in the package manifest).
pub fn clsid_string(v: u128) -> String {
    let h = format!("{v:032X}");
    format!("{{{}-{}-{}-{}-{}}}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// `XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX` without braces (the manifest's GUID format).
pub fn guid_plain(v: u128) -> String {
    clsid_string(v).trim_matches(['{', '}']).to_owned()
}

/// Package identity name.
pub const PACKAGE_NAME: &str = "Kinora.ShellExtension";
/// Publisher of the package = subject of the local signing certificate.
pub const PUBLISHER: &str = "CN=Kinora Local";
/// Simple display name of that certificate (what `CertGetNameString` returns).
pub const CERT_NAME: &str = "Kinora Local";
/// File name of the DLL, next to `kinora.exe`.
pub const DLL_NAME: &str = "kinora_shellext.dll";
/// File name of the app, next to the DLL.
pub const EXE_NAME: &str = "kinora.exe";
/// `kinora.exe --explorer <action> --list <file>`: the complete selection, one path per line in a
/// UTF-8 file under `<data>\explorer\` named `list-*.txt` (deleted after reading).
pub const LIST_ARG: &str = "--list";
/// `kinora.exe --explorer <action> --complete <paths…>`: the complete selection on the command line
/// (no gathering of a multi-process burst as with the classic verbs).
pub const COMPLETE_ARG: &str = "--complete";
/// Prefix of list files.
pub const LIST_PREFIX: &str = "list-";
/// Command lines longer than this (UTF-16 units) pass the paths in a list file instead.
pub const MAX_CMDLINE: usize = 30_000;
