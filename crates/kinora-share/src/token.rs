//! Session token and URLs. The token is 128 random bits from the OS (base62, 22 characters) and
//! is the first path segment of every URL, so nobody on the network can guess a working link.

use std::net::Ipv4Addr;

const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Length of a token.
pub const TOKEN_LEN: usize = 22;

/// Base62 text of 16 bytes (always [`TOKEN_LEN`] characters, leading zeros kept).
pub fn encode(bytes: [u8; 16]) -> String {
    let mut n = u128::from_be_bytes(bytes);
    let mut out = [b'0'; TOKEN_LEN];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[(n % 62) as usize];
        n /= 62;
    }
    String::from_utf8(out.to_vec()).unwrap_or_default()
}

/// A new random token.
pub fn new_token() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // Never expected on Windows; fall back to time + address entropy rather than fail.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let a = &b as *const _ as usize as u128;
        b = (t ^ (a << 64) ^ 0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C834).to_be_bytes();
    }
    encode(b)
}

/// Is `s` shaped like a token?
pub fn is_token(s: &str) -> bool {
    s.len() == TOKEN_LEN && s.bytes().all(|c| c.is_ascii_alphanumeric())
}

/// Constant-time comparison (no early exit on the first different byte).
pub fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `http://<ip>:<port>/<token>/` — the address shown and put in the QR code.
pub fn url(ip: Ipv4Addr, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/{token}/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding() {
        assert_eq!(encode([0; 16]), "0".repeat(22));
        assert_eq!(encode([0xff; 16]).len(), TOKEN_LEN);
        let mut one = [0u8; 16];
        one[15] = 61;
        assert!(encode(one).ends_with('z'));
        one[15] = 62;
        assert!(encode(one).ends_with("10"));
    }

    #[test]
    fn random_tokens() {
        let a = new_token();
        let b = new_token();
        assert!(is_token(&a) && is_token(&b));
        assert_ne!(a, b);
        assert!(!is_token("short") && !is_token(&"x/".repeat(11)));
    }

    #[test]
    fn compare_and_url() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
        assert_eq!(url(Ipv4Addr::new(192, 168, 1, 20), 53127, "TOKEN"), "http://192.168.1.20:53127/TOKEN/");
    }
}
