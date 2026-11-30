//! What a command / file is: the program a startup command runs, its publisher (version info
//! `CompanyName`, else the Authenticode signer), its description, shortcut targets, icons.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::Mutex;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::UI::Shell::{IShellLinkW, SHDefExtractIconW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

use crate::util::{expand_env, from_wide, wide};

/// Version-info strings of a file.
#[derive(Clone, Debug, Default)]
pub struct VersionInfo {
    /// `CompanyName`
    pub company: String,
    /// `FileDescription`
    pub description: String,
    /// `ProductName`
    pub product: String,
}

/// Read `CompanyName` / `FileDescription` / `ProductName` (first translation).
pub fn version_info(path: &Path) -> VersionInfo {
    let mut out = VersionInfo::default();
    let w = wide(&path.to_string_lossy());
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None);
        if size == 0 {
            return out;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, size, buf.as_mut_ptr() as *mut _).is_err() {
            return out;
        }
        let mut langs: Vec<String> = Vec::new();
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let tw = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(tw.as_ptr()), &mut p, &mut len).as_bool() && !p.is_null() {
            let pairs = std::slice::from_raw_parts(p as *const u16, (len / 2) as usize);
            for c in pairs.as_chunks::<2>().0 {
                langs.push(format!("{:04x}{:04x}", c[0], c[1]));
            }
        }
        langs.extend(["040904b0", "040904e4", "000004b0"].iter().map(|s| s.to_string()));
        let get = |field: &str| -> String {
            for l in &langs {
                let q = wide(&format!("\\StringFileInfo\\{l}\\{field}"));
                let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
                let mut len = 0u32;
                if VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut p, &mut len).as_bool() && !p.is_null() && len > 0 {
                    let s = from_wide(std::slice::from_raw_parts(p as *const u16, len as usize));
                    let s = s.trim().to_string();
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
            String::new()
        };
        out.company = get("CompanyName");
        out.description = get("FileDescription");
        out.product = get("ProductName");
    }
    out
}

/// Subject (simple display name) of the file's embedded Authenticode signer, if signed.
pub fn signer(path: &Path) -> Option<String> {
    let w = wide(&path.to_string_lossy());
    unsafe {
        let mut store = HCERTSTORE::default();
        let mut msg: *mut core::ffi::c_void = std::ptr::null_mut();
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            w.as_ptr() as *const _,
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            None,
            None,
            None,
            Some(&mut store),
            Some(&mut msg),
            None,
        )
        .ok()?;
        let mut result = None;
        let mut size = 0u32;
        if CryptMsgGetParam(msg, CMSG_SIGNER_CERT_INFO_PARAM, 0, None, &mut size).is_ok() && size > 0 {
            let mut info = vec![0u8; size as usize];
            if CryptMsgGetParam(msg, CMSG_SIGNER_CERT_INFO_PARAM, 0, Some(info.as_mut_ptr() as *mut _), &mut size).is_ok() {
                let ctx = CertGetSubjectCertificateFromStore(store, X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, info.as_ptr() as *const CERT_INFO);
                if !ctx.is_null() {
                    let mut name = [0u16; 256];
                    let n = CertGetNameStringW(ctx, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut name));
                    if n > 1 {
                        result = Some(from_wide(&name)).filter(|s| !s.trim().is_empty());
                    }
                    let _ = CertFreeCertificateContext(Some(ctx));
                }
            }
        }
        let _ = CryptMsgClose(Some(msg));
        let _ = CertCloseStore(Some(store), 0);
        result
    }
}

static INFO_CACHE: LazyLock<Mutex<HashMap<String, (String, String)>>> = LazyLock::new(Default::default);

/// (publisher, description) of a program, cached by lower-case path. Publisher = version-info
/// company, else the signer's name.
pub fn describe(path: &Path) -> (String, String) {
    let key = path.to_string_lossy().to_lowercase();
    if key.is_empty() {
        return Default::default();
    }
    if let Some(v) = INFO_CACHE.lock().get(&key) {
        return v.clone();
    }
    let vi = version_info(path);
    let mut publisher = vi.company.clone();
    if publisher.is_empty() && path.is_file() {
        publisher = signer(path).unwrap_or_default();
    }
    let desc = if vi.description.is_empty() { vi.product } else { vi.description };
    let v = (publisher, desc);
    let mut c = INFO_CACHE.lock();
    if c.len() > 4000 {
        c.clear();
    }
    c.insert(key, v.clone());
    v
}

/// Does the publisher look like Microsoft?
pub fn is_microsoft(publisher: &str) -> bool {
    publisher.to_ascii_lowercase().contains("microsoft")
}

// ---- command lines ---------------------------------------------------------------------------------

fn windows_dir() -> PathBuf {
    PathBuf::from(std::env::var("SystemRoot").or_else(|_| std::env::var("windir")).unwrap_or_else(|_| "C:\\Windows".into()))
}

/// Is the file inside the Windows folder?
pub fn in_windows_dir(p: &Path) -> bool {
    let w = windows_dir().to_string_lossy().to_lowercase();
    let s = p.to_string_lossy().to_lowercase();
    s.starts_with(&format!("{w}\\"))
}

/// Find a bare program name the way the shell would (System32, Windows, PATH).
pub fn search_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let sys = windows_dir().join("System32").join(name);
    if sys.is_file() {
        return Some(sys);
    }
    let w = wide(name);
    let ext = wide(".exe");
    let mut buf = vec![0u16; 1024];
    let n = unsafe { SearchPathW(PCWSTR::null(), PCWSTR(w.as_ptr()), PCWSTR(ext.as_ptr()), Some(&mut buf), None) };
    (n > 0 && (n as usize) < buf.len()).then(|| PathBuf::from(from_wide(&buf)))
}

/// Split a command line into (program, arguments). Handles quotes, unquoted paths with spaces
/// (`C:\Program Files\X\x.exe -y`), environment variables and bare names on PATH. The program
/// is returned even when it does not exist.
pub fn split_command(cmd: &str) -> (String, String) {
    let cmd = expand_env(cmd.trim());
    if cmd.is_empty() {
        return Default::default();
    }
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"').unwrap_or(rest.len());
        let exe = rest[..end].to_string();
        let args = rest.get(end + 1..).unwrap_or("").trim().to_string();
        return (exe, args);
    }
    // Unquoted: the shortest prefix ending at a space that names an existing file wins.
    let bytes: Vec<(usize, char)> = cmd.char_indices().collect();
    for (i, c) in &bytes {
        if *c == ' ' {
            let cand = &cmd[..*i];
            if exists_program(cand) {
                return (cand.to_string(), cmd[*i + 1..].trim().to_string());
            }
        }
    }
    if exists_program(&cmd) {
        return (cmd.clone(), String::new());
    }
    match cmd.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.trim().to_string()),
        None => (cmd.clone(), String::new()),
    }
}

fn exists_program(p: &str) -> bool {
    let path = Path::new(p);
    if path.is_file() {
        return true;
    }
    if path.extension().is_none() && Path::new(&format!("{p}.exe")).is_file() {
        return true;
    }
    false
}

/// The file whose publisher / icon describes a command: the program, or for hosts
/// (`rundll32`, `cmd /c`, `wscript`, `powershell -File`) the file they run when it can be found.
pub fn program_of(cmd: &str) -> PathBuf {
    let (exe, args) = split_command(cmd);
    let mut p = PathBuf::from(&exe);
    if p.extension().is_none() && !exe.is_empty() {
        let with = PathBuf::from(format!("{exe}.exe"));
        if with.is_file() {
            p = with;
        }
    }
    if !p.is_absolute() || !p.is_file() {
        if let Some(found) = search_path(p.file_name().map(|n| n.to_string_lossy().to_string()).as_deref().unwrap_or(&exe)) {
            p = found;
        }
    }
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let hosted = match name.as_str() {
        "rundll32.exe" => {
            let first = args.trim().trim_start_matches('"');
            let end = first.find([',', '"']).unwrap_or(first.len());
            Some(first[..end].trim().to_string())
        }
        "wscript.exe" | "cscript.exe" => args.split('"').find(|s| s.to_lowercase().ends_with(".vbs") || s.to_lowercase().ends_with(".js")).map(str::to_string),
        _ => None,
    };
    if let Some(h) = hosted.filter(|h| !h.is_empty()) {
        let hp = PathBuf::from(expand_env(&h));
        if hp.is_file() {
            return hp;
        }
        if let Some(f) = search_path(&h) {
            return f;
        }
    }
    p
}

// ---- shortcuts -------------------------------------------------------------------------------------

/// Target path and arguments of a `.lnk` shortcut (COM must be initialised on this thread).
pub fn resolve_lnk(path: &Path) -> Option<(String, String)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let w = wide(&path.to_string_lossy());
        pf.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut target = vec![0u16; 1024];
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
        let mut args = vec![0u16; 2048];
        let _ = link.GetArguments(&mut args);
        Some((from_wide(&target), from_wide(&args)))
    }
}

// ---- icons -----------------------------------------------------------------------------------------

/// An icon as straight-alpha BGRA pixels (top-down rows), ready for a GPUI `RenderImage`.
#[derive(Clone, Debug)]
pub struct Icon {
    /// Width in px.
    pub width: u32,
    /// Height in px.
    pub height: u32,
    /// `width * height * 4` bytes, B G R A.
    pub bgra: Vec<u8>,
}

/// The icon of an exe / file at about `size` px (None when it has none). Any thread.
pub fn icon(path: &Path, size: u32) -> Option<Icon> {
    let w = wide(&path.to_string_lossy());
    let mut large = HICON::default();
    unsafe {
        if SHDefExtractIconW(PCWSTR(w.as_ptr()), 0, 0, Some(&mut large), None, size.clamp(16, 256)).is_err() || large.is_invalid() {
            return None;
        }
        let r = hicon_bgra(large);
        let _ = DestroyIcon(large);
        r
    }
}

fn dib_bits(bmp: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (n > 0).then_some(px)
    }
}

fn hicon_bgra(icon: HICON) -> Option<Icon> {
    let mut ii = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut ii) }.ok()?;
    let result = (|| {
        if ii.hbmColor.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        let got = unsafe { GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut px = dib_bits(ii.hbmColor, w, h)?;
        if px.iter().skip(3).step_by(4).all(|&a| a == 0) {
            let mask = if ii.hbmMask.is_invalid() { None } else { dib_bits(ii.hbmMask, w, h) };
            for (i, a) in px.iter_mut().skip(3).step_by(4).enumerate() {
                *a = match &mask {
                    Some(m) if m[i * 4] != 0 => 0,
                    _ => 255,
                };
            }
        }
        Some(Icon { width: w as u32, height: h as u32, bgra: px })
    })();
    unsafe {
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_quoted_and_plain() {
        assert_eq!(split_command("\"C:\\Program Files\\X\\x.exe\" --min"), ("C:\\Program Files\\X\\x.exe".into(), "--min".into()));
        assert_eq!(split_command("foo.exe -a -b"), ("foo.exe".into(), "-a -b".into()));
        let win = windows_dir();
        let notepad = win.join("System32").join("notepad.exe");
        if notepad.is_file() {
            let cmd = format!("{} /A file.txt", notepad.display());
            assert_eq!(split_command(&cmd).0, notepad.display().to_string());
        }
    }

    #[test]
    fn hosts_resolve() {
        let p = program_of("rundll32.exe shell32.dll,Control_RunDLL");
        assert!(p.to_string_lossy().to_lowercase().ends_with("shell32.dll"), "{p:?}");
        let p = program_of("notepad");
        assert!(p.is_file());
    }

    #[test]
    fn describes_a_windows_file() {
        let p = windows_dir().join("System32").join("notepad.exe");
        if p.is_file() {
            let (publisher, _) = describe(&p);
            assert!(is_microsoft(&publisher), "{publisher}");
        }
    }
}
