//! The local signing certificate `CN=Kinora Local`.
//!
//! * Created once per user in `CurrentUser\My` (`New-SelfSignedCertificate`, code-signing EKU,
//!   RSA 2048, 10 years; private key not exportable) — no administrator rights.
//! * Its public part goes to `LocalMachine\TrustedPeople` (the elevated helper, one UAC prompt):
//!   that is what makes Windows accept the package signed with it. Nothing else trusts it (it is
//!   not a root CA, so it cannot vouch for websites or other certificates).
//! * Removal deletes it from both stores (and its private key).

use std::ffi::c_void;
use std::path::Path;
use std::time::Duration;

use kinora_shell_core::util;
use windows::Win32::Security::Cryptography::*;

use super::sys::{powershell, ps_quote};
use crate::shellext_ids::{CERT_NAME, PUBLISHER};

const ENCODING: CERT_QUERY_ENCODING_TYPE = CERT_QUERY_ENCODING_TYPE(X509_ASN_ENCODING.0 | PKCS_7_ASN_ENCODING.0);

/// An open system store, closed on drop.
pub struct Store(HCERTSTORE);

impl Store {
    /// Open `name` in the current user's (`machine = false`) or the machine's stores.
    pub fn open(name: &str, machine: bool, write: bool) -> Option<Store> {
        let w = util::wide(name);
        let loc = if machine { CERT_SYSTEM_STORE_LOCAL_MACHINE } else { CERT_SYSTEM_STORE_CURRENT_USER };
        let mut flags = loc | CERT_STORE_OPEN_EXISTING_FLAG.0;
        if !write {
            flags |= CERT_STORE_READONLY_FLAG.0;
        }
        unsafe { CertOpenStore(CERT_STORE_PROV_SYSTEM_W, CERT_QUERY_ENCODING_TYPE(0), None, CERT_OPEN_STORE_FLAGS(flags), Some(w.as_ptr() as *const c_void)) }
            .ok()
            .map(Store)
    }

    /// Every certificate (duplicated contexts).
    pub fn certs(&self) -> Vec<Cert> {
        let mut out = Vec::new();
        let mut prev: *mut CERT_CONTEXT = std::ptr::null_mut();
        loop {
            prev = unsafe { CertEnumCertificatesInStore(self.0, (!prev.is_null()).then_some(prev as *const _)) };
            if prev.is_null() {
                break;
            }
            out.push(Cert(unsafe { CertDuplicateCertificateContext(Some(prev)) }));
        }
        out
    }

    /// Is the same certificate (same encoded bytes) in this store?
    pub fn contains(&self, c: &Cert) -> bool {
        let found = unsafe { CertFindCertificateInStore(self.0, ENCODING, 0, CERT_FIND_EXISTING, Some(c.0 as *const c_void), None) };
        if found.is_null() {
            return false;
        }
        unsafe {
            let _ = CertFreeCertificateContext(Some(found));
        }
        true
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        unsafe {
            let _ = CertCloseStore(Some(self.0), 0);
        }
    }
}

/// A certificate context, freed on drop.
pub struct Cert(pub *mut CERT_CONTEXT);

impl Drop for Cert {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = CertFreeCertificateContext(Some(self.0));
            }
        }
    }
}

impl Cert {
    /// From DER bytes (a `.cer` file).
    pub fn from_der(der: &[u8]) -> Option<Cert> {
        let p = unsafe { CertCreateCertificateContext(X509_ASN_ENCODING, der) };
        (!p.is_null()).then_some(Cert(p))
    }

    fn name(&self, issuer: bool) -> String {
        let flags = if issuer { CERT_NAME_ISSUER_FLAG } else { 0 };
        let mut buf = [0u16; 256];
        let n = unsafe { CertGetNameStringW(self.0, CERT_NAME_SIMPLE_DISPLAY_TYPE, flags, None, Some(&mut buf)) } as usize;
        util::from_wide(&buf[..n.min(buf.len())])
    }

    /// Ours: subject and issuer are both "Kinora Local" (self-signed).
    pub fn is_kinora(&self) -> bool {
        self.name(false) == CERT_NAME && self.name(true) == CERT_NAME
    }

    /// Within its validity period now.
    pub fn time_valid(&self) -> bool {
        unsafe { CertVerifyTimeValidity(None, (*self.0).pCertInfo) == 0 }
    }

    /// Has a private key in this user's key store.
    pub fn has_key(&self) -> bool {
        let mut n = 0u32;
        unsafe { CertGetCertificateContextProperty(self.0, CERT_KEY_PROV_INFO_PROP_ID, None, &mut n) }.is_ok() && n > 0
    }

    /// DER bytes.
    pub fn der(&self) -> Vec<u8> {
        unsafe { std::slice::from_raw_parts((*self.0).pbCertEncoded, (*self.0).cbCertEncoded as usize).to_vec() }
    }

    /// `NotBefore` as a 64-bit FILETIME (to pick the newest).
    fn not_before(&self) -> u64 {
        let ft = unsafe { (*(*self.0).pCertInfo).NotBefore };
        (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64
    }
}

/// The usable signing certificate in `CurrentUser\My` (ours, valid now, with its key; the
/// newest if there are several). The store is returned too: it must stay open while signing.
pub fn find_signing() -> Option<(Store, Cert)> {
    let store = Store::open("My", false, false)?;
    let best = store.certs().into_iter().filter(|c| c.is_kinora() && c.time_valid() && c.has_key()).max_by_key(Cert::not_before)?;
    Some((store, best))
}

/// Create the certificate in `CurrentUser\My` (PowerShell `New-SelfSignedCertificate`).
pub fn create() -> Result<(), String> {
    let script = format!(
        "$c = New-SelfSignedCertificate -Type Custom -Subject {} -FriendlyName {} -KeyUsage DigitalSignature -KeyAlgorithm RSA -KeyLength 2048 \
         -HashAlgorithm SHA256 -KeyExportPolicy NonExportable -CertStoreLocation 'Cert:\\CurrentUser\\My' \
         -TextExtension @('2.5.29.37={{text}}1.3.6.1.5.5.7.3.3', '2.5.29.19={{text}}') -NotAfter (Get-Date).AddYears(10); \
         [Console]::Out.Write($c.Thumbprint)",
        ps_quote(PUBLISHER),
        ps_quote("Kinora Local (File Explorer menu package)"),
    );
    powershell(&script, Duration::from_secs(60)).map(|_| ())
}

/// Is `c` in `LocalMachine\TrustedPeople`? (read-only, no administrator rights)
pub fn trusted(c: &Cert) -> bool {
    Store::open("TrustedPeople", true, false).is_some_and(|s| s.contains(c))
}

/// Is any "Kinora Local" certificate in `LocalMachine\TrustedPeople`?
pub fn any_trusted() -> bool {
    Store::open("TrustedPeople", true, false).is_some_and(|s| s.certs().iter().any(Cert::is_kinora))
}

/// Elevated helper: add the certificate in `cer` to `LocalMachine\TrustedPeople`. Refuses any
/// file outside Kinora's `shellext` folder and any certificate that is not "Kinora Local".
pub fn trust_file(cer: &Path) -> Result<(), String> {
    let inside = cer.parent().zip(cer.file_name()).is_some_and(|(d, n)| {
        d.file_name().is_some_and(|x| x.eq_ignore_ascii_case(super::WORK_DIR)) && n.to_string_lossy().eq_ignore_ascii_case(super::CER_NAME)
    });
    if !inside {
        return Err("refused: not Kinora's certificate file".into());
    }
    let der = std::fs::read(cer).map_err(|e| e.to_string())?;
    let c = Cert::from_der(&der).ok_or("not a certificate")?;
    if !c.is_kinora() {
        return Err("refused: not the Kinora Local certificate".into());
    }
    let store = Store::open("TrustedPeople", true, true).ok_or("cannot open LocalMachine\\TrustedPeople")?;
    unsafe { CertAddCertificateContextToStore(Some(store.0), c.0, CERT_STORE_ADD_REPLACE_EXISTING, None) }.map_err(|e| e.message())
}

/// Elevated helper: remove every "Kinora Local" certificate from `LocalMachine\TrustedPeople`.
/// Returns how many were removed.
pub fn untrust_all() -> Result<usize, String> {
    let store = Store::open("TrustedPeople", true, true).ok_or("cannot open LocalMachine\\TrustedPeople")?;
    let mut n = 0;
    for c in store.certs().into_iter().filter(Cert::is_kinora) {
        // CertDeleteCertificateFromStore frees the context it is given
        let dup = unsafe { CertDuplicateCertificateContext(Some(c.0)) };
        if unsafe { CertDeleteCertificateFromStore(dup) }.is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

/// Remove "Kinora Local" from `CurrentUser\My`, with its private key.
pub fn remove_own() -> Result<(), String> {
    let script = format!(
        "Get-ChildItem 'Cert:\\CurrentUser\\My' | Where-Object {{ $_.Subject -eq {} -and $_.Issuer -eq {} }} | Remove-Item -DeleteKey",
        ps_quote(PUBLISHER),
        ps_quote(PUBLISHER)
    );
    powershell(&script, Duration::from_secs(60)).map(|_| ())
}

/// Is any "Kinora Local" certificate in `CurrentUser\My`?
pub fn any_own() -> bool {
    Store::open("My", false, false).is_some_and(|s| s.certs().iter().any(Cert::is_kinora))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_refuses_foreign_files() {
        // never reaches the store: the path / content checks refuse first
        assert!(trust_file(Path::new(r"C:\Windows\System32\drivers\etc\hosts")).is_err());
        let d = std::env::temp_dir().join(format!("kinora-cert-{}", std::process::id())).join(super::super::WORK_DIR);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join(super::super::CER_NAME);
        std::fs::write(&f, b"not a certificate").unwrap();
        assert_eq!(trust_file(&f), Err("not a certificate".into()));
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn stores_read_only() {
        // reading is harmless and needs no rights
        assert!(Store::open("My", false, false).is_some());
        assert!(Store::open("TrustedPeople", true, false).is_some());
        let _ = any_own();
        let _ = any_trusted();
    }
}
