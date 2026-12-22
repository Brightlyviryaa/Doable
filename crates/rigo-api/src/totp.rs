//! Codes for signing in: those of an app such as Google Authenticator (RFC 6238
//! with SHA-1, six digits and half a minute), and those to keep for when it is
//! lost.

use aws_lc_rs::{
    digest::{SHA256, digest},
    hmac::{HMAC_SHA1_FOR_LEGACY_USE_ONLY, Key, sign},
};
use reqwest::Url;
use rigo_common::auth::secret_matches;

const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// Without those that look alike.
const RECOVERY: &[u8; 31] = b"abcdefghjkmnpqrstuvwxyz23456789";
/// Seconds that a code is for.
pub const STEP: i64 = 30;

fn random<const N: usize>() -> Result<[u8; N], getrandom::Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)?;
    Ok(bytes)
}

/// A secret for the app, in base32: 5 bits in each letter.
pub fn new_secret() -> Result<String, getrandom::Error> {
    Ok(random::<32>()?.iter().map(|byte| char::from(LETTERS[usize::from(byte % 32)])).collect())
}

fn decode(secret: &str) -> Option<Vec<u8>> {
    let (mut bytes, mut bits, mut value) = (Vec::new(), 0, 0u32);
    for letter in secret.trim_end_matches('=').bytes() {
        let place = LETTERS.iter().position(|known| *known == letter.to_ascii_uppercase())?;
        value = value << 5 | place as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((value >> bits & 0xff) as u8);
        }
    }
    Some(bytes)
}

/// What the app shows at a time.
pub fn code_at(secret: &str, time: i64) -> Option<String> {
    Some(code(&decode(secret)?, time / STEP))
}

fn code(secret: &[u8], step: i64) -> String {
    let sum = sign(&Key::new(HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret), &step.to_be_bytes());
    let sum = sum.as_ref();
    let at = usize::from(sum[sum.len() - 1] & 0xf);
    let number = u32::from_be_bytes([sum[at] & 0x7f, sum[at + 1], sum[at + 2], sum[at + 3]]);
    format!("{:06}", number % 1_000_000)
}

/// Which half minute a code is for, if it is right now. The clock of the phone
/// may be a little off.
pub fn step_of(secret: &str, given: &str, now: i64) -> Option<i64> {
    let secret = decode(secret)?;
    let step = now / STEP;
    // All of them are compared, however soon one is right.
    let steps = [step - 1, step, step + 1];
    let right = steps.map(|step| secret_matches(Some(given.as_bytes()), &code(&secret, step)));
    steps.into_iter().zip(right).find_map(|(step, right)| right.then_some(step))
}

/// For the app, usually as a QR code.
pub fn address(issuer: &str, account: &str, secret: &str) -> Option<String> {
    let mut url = Url::parse("otpauth://totp/").ok()?;
    url.path_segments_mut().ok()?.pop_if_empty().push(&format!("{issuer}:{account}"));
    let step = STEP.to_string();
    let values = [("secret", secret), ("issuer", issuer), ("algorithm", "SHA1"), ("digits", "6"), ("period", &step)];
    url.query_pairs_mut().extend_pairs(values);
    // Some apps show a plus as it is.
    let query = url.query()?.replace('+', "%20");
    url.set_query(Some(&query));
    Some(url.into())
}

/// Ten codes such as `abcde-23456`, each for one use.
pub fn new_recovery_codes() -> Result<Vec<String>, getrandom::Error> {
    let letter = || loop {
        let [byte] = random()?;
        // The last few would make some letters more likely.
        if usize::from(byte) < RECOVERY.len() * 8 {
            return Ok(char::from(RECOVERY[usize::from(byte) % RECOVERY.len()]));
        }
    };
    let half = || (0..5).map(|_| letter()).collect::<Result<String, _>>();
    (0..10).map(|_| Ok(format!("{}-{}", half()?, half()?))).collect()
}

/// How a code to keep is saved, or `None` when it is not one.
pub fn recovery_hash(given: &str) -> Option<String> {
    let given: String = given.chars().filter(|c| *c != '-' && !c.is_whitespace()).collect();
    let given = given.to_ascii_lowercase();
    let is_one = given.len() == 10 && given.bytes().all(|byte| byte.is_ascii_alphanumeric());
    is_one.then(|| hash(&given))
}

/// Of a secret that nobody can guess, for finding it without saving it.
pub fn hash(secret: &str) -> String {
    hex::encode(digest(&SHA256, secret.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `12345678901234567890`, as in the examples of RFC 6238.
    const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn codes_are_those_of_the_standard() {
        for (time, right) in [(59, "287082"), (1_111_111_109, "081804"), (1_234_567_890, "005924")] {
            assert_eq!(step_of(SECRET, right, time), Some(time / STEP));
            assert_eq!(step_of(SECRET, right, time + STEP), Some(time / STEP));
            assert_eq!(step_of(SECRET, right, time + 2 * STEP), None);
        }
        assert_eq!(step_of(SECRET, "", 59), None);
        assert_eq!(step_of("not base32!", "287082", 59), None);
        assert_eq!(decode(&new_secret().unwrap()).unwrap().len(), 20);
    }

    #[test]
    fn apps_can_read_the_address() {
        let address = address("My App", "a+b@example.com", "ABC").unwrap();
        let rest = "?secret=ABC&issuer=My%20App&algorithm=SHA1&digits=6&period=30";
        assert_eq!(address, format!("otpauth://totp/My%20App:a+b@example.com{rest}"));
    }

    #[test]
    fn recovery_codes() {
        let codes = new_recovery_codes().unwrap();
        assert_eq!(codes.len(), 10);
        assert!(codes.iter().all(|code| recovery_hash(code).is_some()));
        assert_eq!(recovery_hash(" ABCDE 23456"), recovery_hash("abcde-23456"));
        assert_eq!(recovery_hash("123456"), None);
    }
}
