//! Standard base64 (RFC 4648, padded) and `data:` URLs of images, as sent by the extension
//! (`canvas.toDataURL`, `FileReader.readAsDataURL`).

/// Image types the bridge accepts in a `data:` URL.
pub const IMAGE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp"];

fn val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Is `s` well-formed padded base64 (alphabet, length, padding only at the end)?
pub fn is_valid(s: &str) -> bool {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(4) {
        return false;
    }
    let pad = b.iter().rev().take_while(|&&c| c == b'=').count();
    if pad > 2 {
        return false;
    }
    b[..b.len() - pad].iter().all(|&c| val(c).is_some())
}

/// Decode padded base64 (None when malformed).
pub fn decode(s: &str) -> Option<Vec<u8>> {
    if !is_valid(s) {
        return None;
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    for chunk in b.chunks(4) {
        let mut n = 0u32;
        let mut pad = 0;
        for &c in chunk {
            n <<= 6;
            if c == b'=' {
                pad += 1;
            } else {
                n |= val(c)? as u32;
            }
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// Encode as padded base64.
pub fn encode(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(A[(n >> 18) as usize & 63] as char);
        s.push(A[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    s
}

/// Split `data:<mime>;base64,<payload>` into (lower-case mime, payload) when the mime is one of
/// `allowed` and the payload is well-formed base64. Nothing is decoded.
pub fn split_data_url<'a>(url: &'a str, allowed: &[&str]) -> Option<(String, &'a str)> {
    let rest = url.get(..5).filter(|p| p.eq_ignore_ascii_case("data:")).map(|_| &url[5..])?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64").or_else(|| meta.strip_suffix(";BASE64"))?.to_ascii_lowercase();
    if !allowed.contains(&mime.as_str()) || payload.is_empty() || !is_valid(payload) {
        return None;
    }
    Some((mime, payload))
}

/// Decode an image `data:` URL into (mime, bytes).
pub fn decode_data_url(url: &str, allowed: &[&str]) -> Option<(String, Vec<u8>)> {
    let (mime, payload) = split_data_url(url, allowed)?;
    Some((mime, decode(payload)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors() {
        for (plain, enc) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(encode(plain.as_bytes()), enc);
            assert_eq!(decode(enc).unwrap(), plain.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&all)).unwrap(), all);
    }

    #[test]
    fn malformed() {
        for bad in ["Zg=", "Zg===", "Z===", "Zm9v!A==", "Zm=v", "Zm9v\n", "=Zm9"] {
            assert!(decode(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn data_urls() {
        assert_eq!(decode_data_url("data:image/png;base64,Zm9v", IMAGE_MIMES), Some(("image/png".into(), b"foo".to_vec())));
        assert_eq!(decode_data_url("DATA:Image/JPEG;base64,Zm9v", IMAGE_MIMES).map(|x| x.0), Some("image/jpeg".into()));
        assert!(split_data_url("data:image/svg+xml;base64,Zm9v", IMAGE_MIMES).is_none(), "svg is not accepted");
        assert!(split_data_url("data:text/html;base64,Zm9v", IMAGE_MIMES).is_none());
        assert!(split_data_url("data:image/png,rawtext", IMAGE_MIMES).is_none(), "base64 only");
        assert!(split_data_url("data:image/png;base64,", IMAGE_MIMES).is_none());
        assert!(split_data_url("data:image/png;base64,Zm9v<", IMAGE_MIMES).is_none());
        assert!(split_data_url("http://x/y.png", IMAGE_MIMES).is_none());
        assert!(split_data_url("da", IMAGE_MIMES).is_none());
    }
}
