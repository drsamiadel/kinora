//! Round trips (ZIP, 7z, TAR.GZ, TAR.ZST, with and without passwords, Arabic names), zip-slip
//! and absolute-path entries, links, the zip-bomb guard, overwrite answers and previews.
//!
//! RAR: Kinora cannot create RAR files and no RAR fixture is shipped, so RAR extraction is not
//! covered here (the UnRAR code path is exercised by hand).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use kinora_archive::create::{create, CreateFormat, CreateRequest};
use kinora_archive::extract::{extract, Ask, Conflict, ConflictChoice, Control, ExtractRequest, Resolution};
use kinora_archive::names::NameEncoding;
use kinora_archive::safety::{BombInfo, Limits};
use kinora_archive::{list, Error};

/// The test tree: Arabic / Turkish names, nested folders, an empty file and an empty folder.
fn make_tree(root: &Path) -> PathBuf {
    let top = root.join("مشروع");
    std::fs::create_dir_all(top.join("صور").join("رحلة 2024")).unwrap();
    std::fs::create_dir_all(top.join("مجلد فارغ")).unwrap();
    std::fs::write(top.join("ملاحظات.txt"), "مرحبا بالعالم\nHello Kinora\n".repeat(50)).unwrap();
    std::fs::write(top.join("Türkçe dosya.md"), "Çok güzel ğüşıöç").unwrap();
    let bin: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(top.join("صور").join("رحلة 2024").join("صورة.bin"), &bin).unwrap();
    std::fs::write(top.join("فارغ.txt"), "").unwrap();
    top
}

/// relative path ('/') → Some(content) for files, None for folders.
fn snapshot(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                out.insert(rel, None);
                walk(base, &p, out);
            } else {
                out.insert(rel, Some(std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut m = BTreeMap::new();
    walk(root, root, &mut m);
    m
}

fn req(fmt: CreateFormat, inputs: Vec<PathBuf>, dest: PathBuf, pw: Option<&str>, names: bool) -> CreateRequest {
    CreateRequest { inputs, dest, format: fmt, level: 5, password: pw.map(str::to_owned), encrypt_names: names }
}

fn ex(archive: &Path, dest: &Path, pw: Option<&str>) -> ExtractRequest {
    let mut r = ExtractRequest::all(archive, dest);
    r.password = pw.map(str::to_owned);
    r
}

#[test]
fn roundtrip_every_writable_format() {
    let d = tempfile::tempdir().unwrap();
    let top = make_tree(d.path());
    let want = snapshot(d.path());
    for fmt in CreateFormat::ALL {
        let pws: &[Option<&str>] = if fmt.password() { &[None, Some("كلمة سر 123")] } else { &[None] };
        for pw in pws {
            let dest = d.path().join(format!("out{}", fmt.ext()));
            let made = create(&req(fmt, vec![top.clone()], dest.clone(), *pw, true), &Control::quiet()).unwrap();
            assert!(made.size > 0, "{fmt:?}");
            assert_eq!(made.files, 4);
            // listing (7z with encrypted names needs the password)
            let l = list(&made.path, *pw, NameEncoding::Auto).unwrap();
            let names: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
            assert!(names.contains(&"مشروع/صور/رحلة 2024/صورة.bin"), "{fmt:?} {names:?}");
            assert!(names.contains(&"مشروع/مجلد فارغ"), "{fmt:?} {names:?}");
            assert_eq!(l.any_encrypted(), pw.is_some(), "{fmt:?}");
            let bin = l.entries.iter().find(|e| e.path.ends_with("صورة.bin")).unwrap();
            assert_eq!(bin.size, 300_000);
            assert!(bin.modified.is_some());
            // extract and compare
            let out = tempfile::tempdir().unwrap();
            let s = extract(&ex(&made.path, out.path(), *pw), &Control::quiet()).unwrap();
            assert!(s.skipped.is_empty(), "{fmt:?} {:?}", s.skipped);
            assert_eq!(s.files, 4, "{fmt:?}");
            assert_eq!(snapshot(out.path()), want, "{fmt:?} pw={pw:?}");
            std::fs::remove_file(&made.path).unwrap();
        }
    }
}

#[test]
fn passwords_are_required_and_checked() {
    let d = tempfile::tempdir().unwrap();
    let top = make_tree(d.path());
    for fmt in [CreateFormat::Zip, CreateFormat::SevenZ] {
        let made = create(&req(fmt, vec![top.clone()], d.path().join(format!("p{}", fmt.ext())), Some("secret"), false), &Control::quiet()).unwrap();
        let out = tempfile::tempdir().unwrap();
        assert_eq!(extract(&ex(&made.path, out.path(), None), &Control::quiet()), Err(Error::PasswordNeeded), "{fmt:?}");
        assert!(std::fs::read_dir(out.path()).unwrap().next().is_none(), "nothing written without a password");
        let wrong = extract(&ex(&made.path, out.path(), Some("nope")), &Control::quiet());
        assert_eq!(wrong, Err(Error::WrongPassword), "{fmt:?}");
        assert!(extract(&ex(&made.path, out.path(), Some("secret")), &Control::quiet()).is_ok());
    }
    // 7z with encrypted names: even the listing needs the password
    let made = create(&req(CreateFormat::SevenZ, vec![top.clone()], d.path().join("names.7z"), Some("secret"), true), &Control::quiet()).unwrap();
    assert_eq!(list(&made.path, None, NameEncoding::Auto).err(), Some(Error::PasswordNeeded));
    assert_eq!(list(&made.path, Some("bad"), NameEncoding::Auto).err(), Some(Error::WrongPassword));
    let l = list(&made.path, Some("secret"), NameEncoding::Auto).unwrap();
    assert!(l.encrypted_names);
    // the raw file does not contain the names
    let raw = std::fs::read(&made.path).unwrap();
    let needle = "ملاحظات".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    assert!(!raw.windows(needle.len()).any(|w| w == needle.as_slice()));
}

// ---- hand-made ZIPs (raw names: traversal, legacy encodings) ------------------------------------

/// A stored (uncompressed) ZIP with raw name bytes; `flag_utf8` sets bit 11.
fn raw_zip(entries: &[(&[u8], &[u8])], flag_utf8: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    let flags: u16 = if flag_utf8 { 0x0800 } else { 0 };
    for (name, data) in entries {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let crc = crc.sum();
        let off = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x5821u16.to_le_bytes()); // 2024-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x5821u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 6]); // extra, comment, disk
        central.extend_from_slice(&[0; 2]); // internal attrs
        central.extend_from_slice(&[0; 4]); // external attrs
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(name);
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn zip_slip_absolute_and_stream_names_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let zip = d.path().join("evil.zip");
    let bad: [&[u8]; 8] = [b"../evil1.txt", b"ok/../../evil2.txt", b"/abs.txt", b"\\abs2.txt", b"C:/drive.txt", b"c:drive2.txt", b"file.txt:ads", b"a/.. /evil3.txt"];
    let mut entries: Vec<(&[u8], &[u8])> = bad.iter().map(|n| (*n, b"pwned".as_slice())).collect();
    entries.push((b"good/fine.txt", b"fine"));
    entries.push((b"..\\win.txt", b"pwned"));
    std::fs::write(&zip, raw_zip(&entries, false)).unwrap();
    let dest = d.path().join("inner").join("dest");
    let s = extract(&ExtractRequest::all(&zip, &dest), &Control::quiet()).unwrap();
    assert_eq!(s.files, 1, "{:?} {:?}", s.skipped, snapshot(&dest).keys().collect::<Vec<_>>());
    assert_eq!(std::fs::read(dest.join("good").join("fine.txt")).unwrap(), b"fine");
    assert_eq!(s.skipped.len(), bad.len() + 1, "{:?}", s.skipped);
    // nothing landed anywhere else
    for p in [d.path().join("evil1.txt"), d.path().join("inner").join("evil1.txt"), d.path().join("inner").join("evil2.txt"), d.path().join("abs.txt"), d.path().join("win.txt"), d.path().join("inner").join("win.txt")] {
        assert!(!p.exists(), "{}", p.display());
    }
    assert!(!Path::new(r"C:\drive.txt").exists() || std::fs::read(r"C:\drive.txt").unwrap() != b"pwned");
    let names: Vec<String> = snapshot(&dest).into_keys().collect();
    assert_eq!(names, vec!["good".to_string(), "good/fine.txt".to_string()]);
}

#[test]
fn legacy_arabic_zip_names() {
    let d = tempfile::tempdir().unwrap();
    let zip = d.path().join("old.zip");
    // "ملف.txt" and "صور/ا.txt" in Windows-1256, no UTF-8 flag
    let n1: &[u8] = &[0xE3, 0xE1, 0xDD, b'.', b't', b'x', b't'];
    let n2: &[u8] = &[0xD5, 0xE6, 0xD1, b'/', 0xC7, b'.', b't', b'x', b't'];
    std::fs::write(&zip, raw_zip(&[(n1, b"1"), (n2, b"2")], false)).unwrap();
    let l = list(&zip, None, NameEncoding::Auto).unwrap();
    let names: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, vec!["ملف.txt", "صور/ا.txt"]);
    assert_eq!(l.legacy_names, Some(NameEncoding::Cp1256));
    // forced CP437 gives the DOS reading
    let l437 = list(&zip, None, NameEncoding::Cp437).unwrap();
    assert_ne!(l437.entries[0].path, "ملف.txt");
    let out = tempfile::tempdir().unwrap();
    extract(&ExtractRequest::all(&zip, out.path()), &Control::quiet()).unwrap();
    assert_eq!(std::fs::read(out.path().join("ملف.txt")).unwrap(), b"1");
    assert_eq!(std::fs::read(out.path().join("صور").join("ا.txt")).unwrap(), b"2");
    // UTF-8 names with the flag
    let zip8 = d.path().join("utf8.zip");
    std::fs::write(&zip8, raw_zip(&[("مجلد/ملف ١.txt".as_bytes(), b"x")], true)).unwrap();
    assert_eq!(list(&zip8, None, NameEncoding::Auto).unwrap().entries[0].path, "مجلد/ملف ١.txt");
}

// ---- links ---------------------------------------------------------------------------------------

#[test]
fn tar_links_are_not_extracted() {
    let d = tempfile::tempdir().unwrap();
    let t = d.path().join("links.tar");
    {
        let mut b = tar::Builder::new(std::fs::File::create(&t).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.set_link_name(r"C:\Windows").unwrap();
        b.append_data(&mut h, "evil-link", std::io::empty()).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Regular);
        h.set_size(2);
        b.append_data(&mut h, "evil-link/x.txt", &b"no"[..]).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(2);
        b.append_data(&mut h, "real.txt", &b"ok"[..]).unwrap();
        b.finish().unwrap();
    }
    let out = tempfile::tempdir().unwrap();
    let s = extract(&ExtractRequest::all(&t, out.path()), &Control::quiet()).unwrap();
    assert!(s.skipped.iter().any(|(n, _)| n == "evil-link"));
    assert!(!kinora_archive::safety::is_link(&out.path().join("evil-link")));
    assert_eq!(std::fs::read(out.path().join("real.txt")).unwrap(), b"ok");
    // "evil-link/x.txt" went into a plain folder inside the target, never C:\Windows
    assert!(!Path::new(r"C:\Windows\x.txt").exists());
}

#[test]
fn junction_inside_the_target_is_not_followed() {
    let d = tempfile::tempdir().unwrap();
    let outside = d.path().join("outside");
    let dest = d.path().join("dest");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    let j = dest.join("j");
    let ok = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&j).arg(&outside).output().map(|o| o.status.success()).unwrap_or(false);
    if !ok {
        eprintln!("mklink /J failed; junction test skipped");
        return;
    }
    let zip = d.path().join("j.zip");
    std::fs::write(&zip, raw_zip(&[(b"j/planted.txt", b"x"), (b"fine.txt", b"y")], false)).unwrap();
    let s = extract(&ExtractRequest::all(&zip, &dest), &Control::quiet()).unwrap();
    assert!(!outside.join("planted.txt").exists(), "wrote through the junction");
    assert_eq!(s.files, 1);
    assert_eq!(s.skipped.len(), 1);
    let _ = std::fs::remove_dir(&j);
}

// ---- zip bombs -------------------------------------------------------------------------------------

#[test]
fn bomb_ratio_guard_triggers() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("zeros.bin");
    std::fs::write(&src, vec![0u8; 8 << 20]).unwrap();
    let limits = Limits { max_total: 1 << 40, max_ratio: 20.0, ratio_floor: 1 << 20, max_entries: 1000 };
    // declared sizes (ZIP): refused before anything is written
    let zip = create(&req(CreateFormat::Zip, vec![src.clone()], d.path().join("bomb.zip"), None, false), &Control::quiet()).unwrap();
    let out = d.path().join("out");
    let mut r = ExtractRequest::all(&zip.path, &out);
    r.limits = limits;
    assert_eq!(extract(&r, &Control::quiet()), Err(Error::Cancelled));
    assert!(!out.join("zeros.bin").exists());
    // ... and extracted when the user says go on
    let yes = Control::new(Box::new(Yes), Box::new(|| {}));
    assert_eq!(extract(&r, &yes).unwrap().files, 1);
    // no declared size (.gz): stopped while writing, the partial file removed
    let gz = d.path().join("zeros.bin.gz");
    {
        let mut e = flate2::write::GzEncoder::new(std::fs::File::create(&gz).unwrap(), flate2::Compression::best());
        e.write_all(&vec![0u8; 8 << 20]).unwrap();
        e.finish().unwrap();
    }
    let out2 = d.path().join("out2");
    let mut r = ExtractRequest::all(&gz, &out2);
    r.limits = limits;
    assert_eq!(extract(&r, &Control::quiet()), Err(Error::Cancelled));
    assert!(std::fs::read_dir(&out2).unwrap().next().is_none(), "partial file left behind");
    // a sane archive passes
    std::fs::write(d.path().join("small.txt"), "hello ".repeat(100)).unwrap();
    let ok = create(&req(CreateFormat::Zip, vec![d.path().join("small.txt")], d.path().join("small.zip"), None, false), &Control::quiet()).unwrap();
    let mut r = ExtractRequest::all(&ok.path, d.path().join("out3"));
    r.limits = limits;
    assert!(extract(&r, &Control::quiet()).is_ok());
}

struct Yes;
impl Ask for Yes {
    fn conflict(&self, _: &Conflict) -> ConflictChoice {
        ConflictChoice { resolution: Resolution::Overwrite, all: true }
    }
    fn bomb(&self, _: &BombInfo) -> bool {
        true
    }
}

struct Renamer;
impl Ask for Renamer {
    fn conflict(&self, _: &Conflict) -> ConflictChoice {
        ConflictChoice { resolution: Resolution::Rename, all: false }
    }
    fn bomb(&self, _: &BombInfo) -> bool {
        false
    }
}

#[test]
fn never_overwrites_without_asking() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("ملف.txt");
    std::fs::write(&f, "new").unwrap();
    let zip = create(&req(CreateFormat::Zip, vec![f.clone()], d.path().join("a.zip"), None, false), &Control::quiet()).unwrap();
    let out = d.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("ملف.txt"), "old").unwrap();
    // NoAsk = skip
    let s = extract(&ExtractRequest::all(&zip.path, &out), &Control::quiet()).unwrap();
    assert_eq!((s.files, s.kept), (0, 1));
    assert_eq!(std::fs::read_to_string(out.join("ملف.txt")).unwrap(), "old");
    // rename
    let s = extract(&ExtractRequest::all(&zip.path, &out), &Control::new(Box::new(Renamer), Box::new(|| {}))).unwrap();
    assert_eq!(s.files, 1);
    assert_eq!(std::fs::read_to_string(out.join("ملف (2).txt")).unwrap(), "new");
    // overwrite
    extract(&ExtractRequest::all(&zip.path, &out), &Control::new(Box::new(Yes), Box::new(|| {}))).unwrap();
    assert_eq!(std::fs::read_to_string(out.join("ملف.txt")).unwrap(), "new");
    // no temporary files left
    assert!(!snapshot(&out).keys().any(|k| k.contains("kinora-part")));
    // creating never replaces an existing archive
    let again = create(&req(CreateFormat::Zip, vec![f.clone()], zip.path.clone(), None, false), &Control::quiet()).unwrap();
    assert_eq!(again.path, d.path().join("a (2).zip"));
}

#[test]
fn selection_base_and_preview() {
    let d = tempfile::tempdir().unwrap();
    let top = make_tree(d.path());
    for fmt in CreateFormat::ALL {
        let a = create(&req(fmt, vec![top.clone()], d.path().join(format!("s{}", fmt.ext())), None, false), &Control::quiet()).unwrap();
        // only one folder, relative to "مشروع"
        let out = tempfile::tempdir().unwrap();
        let mut r = ExtractRequest::all(&a.path, out.path());
        r.selection = vec!["مشروع/صور".into()];
        r.base = "مشروع".into();
        let s = extract(&r, &Control::quiet()).unwrap();
        assert_eq!(s.files, 1, "{fmt:?}");
        assert!(out.path().join("صور").join("رحلة 2024").join("صورة.bin").is_file(), "{fmt:?}");
        assert!(!out.path().join("ملاحظات.txt").exists());
        // preview one text entry without extracting
        let bytes = kinora_archive::preview::read_entry(&a.path, "مشروع/ملاحظات.txt", None, NameEncoding::Auto, 1 << 20).unwrap();
        assert!(kinora_archive::preview::decode_text(&bytes, 100).starts_with("مرحبا بالعالم"), "{fmt:?}");
        std::fs::remove_file(&a.path).unwrap();
    }
}

#[test]
fn explorer_targets() {
    let d = tempfile::tempdir().unwrap();
    let top = make_tree(d.path());
    let a = create(&req(CreateFormat::Zip, vec![top.clone()], d.path().join("مشروع.zip"), None, false), &Control::quiet()).unwrap();
    let l = list(&a.path, None, NameEncoding::Auto).unwrap();
    // the archive holds one folder named like it: no "مشروع\مشروع"
    assert_eq!(kinora_archive::extract::folder_target(&a.path, Some(&l)), d.path().to_path_buf());
    let b = create(&req(CreateFormat::SevenZ, vec![top.join("ملاحظات.txt"), top.join("فارغ.txt")], d.path().join("x.7z"), None, false), &Control::quiet()).unwrap();
    let l = list(&b.path, None, NameEncoding::Auto).unwrap();
    assert_eq!(kinora_archive::extract::folder_target(&b.path, Some(&l)), d.path().join("x"));
    let dd = kinora_archive::create::default_dest(&[top.clone()], CreateFormat::Zip);
    assert_eq!(dd, d.path().join("مشروع (2).zip"), "existing archive name is not reused");
}
