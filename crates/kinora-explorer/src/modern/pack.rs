//! Build and sign the sparse package with Windows' own APIs (no SDK on the user's PC):
//! `IAppxFactory` / `IAppxPackageWriter` (AppxPackaging, SHA-256 block map) and
//! `SignerSignEx2` (mssign32) with the APPX SIP — what `makeappx pack` and `signtool sign /fd
//! SHA256` do.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::Path;

use kinora_shell_core::util;
use windows::core::{Interface, IUnknown, PCSTR, PCWSTR, w};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::Storage::Packaging::Appx::{AppxFactory, IAppxFactory, APPX_COMPRESSION_OPTION_NONE, APPX_PACKAGE_SETTINGS};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CreateUri, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STGM_CREATE, STGM_SHARE_EXCLUSIVE, STGM_WRITE, Uri_CREATE_CANONICALIZE};
use windows::Win32::UI::Shell::{SHCreateMemStream, SHCreateStreamOnFileEx};

use super::cert::Cert;

fn err(what: &str, e: windows::core::Error) -> String {
    format!("{what}: {}", e.message())
}

/// COM for the lifetime of the guard (MTA; harmless when the thread already chose).
struct Com(bool);
impl Com {
    fn enter() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Write the package `out` from the manifest text and the payload files (name in the package,
/// bytes). PNGs are stored uncompressed (they already are).
pub fn pack(out: &Path, manifest: &str, files: &[(&str, &[u8])]) -> Result<(), String> {
    let _com = Com::enter();
    let _ = std::fs::remove_file(out);
    unsafe {
        let factory: IAppxFactory = CoCreateInstance(&AppxFactory, None, CLSCTX_INPROC_SERVER).map_err(|x| err("AppxFactory", x))?;
        let hash = CreateUri(w!("http://www.w3.org/2001/04/xmlenc#sha256"), Uri_CREATE_CANONICALIZE, None).map_err(|x| err("hash", x))?;
        let mut settings = APPX_PACKAGE_SETTINGS { forceZip32: true.into(), hashMethod: ManuallyDrop::new(Some(hash)) };
        let path = util::wide(&out.to_string_lossy());
        let r = (|| {
            let stream = SHCreateStreamOnFileEx(PCWSTR(path.as_ptr()), (STGM_CREATE | STGM_WRITE | STGM_SHARE_EXCLUSIVE).0, FILE_ATTRIBUTE_NORMAL.0, true, None).map_err(|x| err("output file", x))?;
            let writer = factory.CreatePackageWriter(&stream, &settings).map_err(|x| err("package writer", x))?;
            for (name, bytes) in files {
                let s = SHCreateMemStream(Some(bytes)).ok_or("out of memory")?;
                let n = util::wide(name);
                writer.AddPayloadFile(PCWSTR(n.as_ptr()), w!("image/png"), APPX_COMPRESSION_OPTION_NONE, &s).map_err(|x| err(name, x))?;
            }
            let m = SHCreateMemStream(Some(manifest.as_bytes())).ok_or("out of memory")?;
            writer.Close(&m).map_err(|x| err("manifest", x))
        })();
        ManuallyDrop::drop(&mut settings.hashMethod);
        if r.is_err() {
            let _ = std::fs::remove_file(out);
        }
        r
    }
}

/// `SIGNER_SIGN_EX2_PARAMS` (mssign32), not in the `windows` crate.
#[repr(C)]
struct SignerSignEx2Params {
    flags: u32,
    subject_info: *const SIGNER_SUBJECT_INFO,
    signing_cert: *const SIGNER_CERT,
    signature_info: *const SIGNER_SIGNATURE_INFO,
    provider_info: *const SIGNER_PROVIDER_INFO,
    timestamp_flags: u32,
    algorithm_oid: PCSTR,
    timestamp_url: PCWSTR,
    crypt_attrs: *const CRYPT_ATTRIBUTES,
    sip_data: *const c_void,
    signer_context: *mut *mut SIGNER_CONTEXT,
    crypto_policy: *const c_void,
    reserved: *const c_void,
}

/// `APPX_SIP_CLIENT_DATA`: the APPX SIP needs the parameters again and hands back a state
/// object to release.
#[repr(C)]
struct AppxSipClientData {
    signer_params: *const SignerSignEx2Params,
    appx_sip_state: *mut c_void,
}

/// Sign the package in place with `cert` (SHA-256, no time stamp — the certificate is trusted
/// directly, so the signature never needs a time-stamp authority).
pub fn sign(package: &Path, cert: &Cert) -> Result<(), String> {
    let _com = Com::enter();
    let name = util::wide(&package.to_string_lossy());
    let file_info = SIGNER_FILE_INFO { cbSize: std::mem::size_of::<SIGNER_FILE_INFO>() as u32, pwszFileName: PCWSTR(name.as_ptr()), hFile: HANDLE::default() };
    let mut index = 0u32;
    let subject = SIGNER_SUBJECT_INFO {
        cbSize: std::mem::size_of::<SIGNER_SUBJECT_INFO>() as u32,
        pdwIndex: &mut index,
        dwSubjectChoice: SIGNER_SUBJECT_FILE,
        Anonymous: SIGNER_SUBJECT_INFO_0 { pSignerFileInfo: &file_info as *const _ as *mut _ },
    };
    let store_info = SIGNER_CERT_STORE_INFO {
        cbSize: std::mem::size_of::<SIGNER_CERT_STORE_INFO>() as u32,
        pSigningCert: cert.0,
        dwCertPolicy: SIGNER_CERT_POLICY_CHAIN,
        hCertStore: HCERTSTORE::default(),
    };
    let signer_cert = SIGNER_CERT {
        cbSize: std::mem::size_of::<SIGNER_CERT>() as u32,
        dwCertChoice: SIGNER_CERT_STORE,
        Anonymous: SIGNER_CERT_0 { pCertStoreInfo: &store_info as *const _ as *mut _ },
        ..Default::default()
    };
    let signature = SIGNER_SIGNATURE_INFO {
        cbSize: std::mem::size_of::<SIGNER_SIGNATURE_INFO>() as u32,
        algidHash: CALG_SHA_256,
        dwAttrChoice: SIGNER_NO_ATTR,
        ..Default::default()
    };
    let mut context: *mut SIGNER_CONTEXT = std::ptr::null_mut();
    let mut params = SignerSignEx2Params {
        flags: 0,
        subject_info: &subject,
        signing_cert: &signer_cert,
        signature_info: &signature,
        provider_info: std::ptr::null(),
        timestamp_flags: 0,
        algorithm_oid: PCSTR::null(),
        timestamp_url: PCWSTR::null(),
        crypt_attrs: std::ptr::null(),
        sip_data: std::ptr::null(),
        signer_context: &mut context,
        crypto_policy: std::ptr::null(),
        reserved: std::ptr::null(),
    };
    let mut sip = AppxSipClientData { signer_params: &params, appx_sip_state: std::ptr::null_mut() };
    params.sip_data = &mut sip as *mut _ as *const c_void;
    sip.signer_params = &params;
    let r = unsafe {
        SignerSignEx2(
            SIGNER_SIGN_FLAGS(params.flags),
            params.subject_info,
            params.signing_cert,
            params.signature_info,
            None,
            None,
            PCSTR::null(),
            PCWSTR::null(),
            None,
            Some(params.sip_data),
            params.signer_context,
            None,
            None,
        )
    };
    unsafe {
        if !sip.appx_sip_state.is_null() {
            drop(IUnknown::from_raw(sip.appx_sip_state));
        }
        if !context.is_null() {
            let _ = SignerFreeSignerContext(context);
        }
    }
    r.map_err(|e| format!("signing: {}", e.message()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs a package into the temp folder with the OS packaging API (no signing, nothing
    /// registered) and checks the ZIP has the manifest, block map and payload.
    #[test]
    fn pack_writes_a_package() {
        let d = std::env::temp_dir().join(format!("kinora-pack-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let out = d.join("test.msix");
        let manifest = super::super::manifest("0.1.0.0", "x64");
        pack(&out, &manifest, &super::super::assets()).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[..2], b"PK");
        let text = String::from_utf8_lossy(&bytes);
        for name in ["AppxManifest.xml", "AppxBlockMap.xml", "[Content_Types].xml", "Assets/StoreLogo.png"] {
            assert!(text.contains(name), "{name} missing");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
