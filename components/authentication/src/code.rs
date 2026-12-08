//! The one-time code a person is mailed: derived from the key, the time window and the address,
//! so nothing is stored.
//!
//! A code is 16 decimal digits, about 53 bits: with no attempt stored, its length is what keeps it
//! from being guessed. It is accepted in the window it was made in and the one after.

use std::time::Duration;

/// The length of a window.
pub(crate) const WINDOW: Duration = Duration::from_mins(10);

/// The BLAKE3 `derive_key` context of the key codes are made with.
const CONTEXT: &str = "locket 2026-12-08 authentication code";

/// The number of digits of a code.
const DIGITS: usize = 16;

/// Returns the code of `address` at `now`, in seconds since the Unix epoch, made with `key`: its
/// digits in groups of four.
pub(crate) fn code(key: &[u8; 32], address: &str, now: u64) -> String {
    let digits = format!("{:0DIGITS$}", value(key, address, now / WINDOW.as_secs()));
    let groups: Vec<&str> = digits
        .as_bytes()
        .chunks(4)
        .map(|group| std::str::from_utf8(group).expect("digits are ASCII"))
        .collect();
    groups.join(" ")
}

/// Returns whether `entered` is the code of `address` at `now`, or in the window before, made
/// with `key`. Spaces and hyphens in `entered` are ignored.
pub(crate) fn accepts(key: &[u8; 32], address: &str, entered: &str, now: u64) -> bool {
    let digits: String = entered
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if digits.len() != DIGITS || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Ok(entered) = digits.parse::<u64>() else {
        return false;
    };
    let window = now / WINDOW.as_secs();
    [Some(window), window.checked_sub(1)]
        .into_iter()
        .flatten()
        .any(|window| value(key, address, window) == entered)
}

/// Returns the code of `address` in `window` as a number below 10¹⁶: BLAKE3 keyed by a key
/// derived from `key`, of the window and the address.
fn value(key: &[u8; 32], address: &str, window: u64) -> u64 {
    let mut hasher = blake3::Hasher::new_keyed(&blake3::derive_key(CONTEXT, key));
    hasher
        .update(&window.to_le_bytes())
        .update(address.as_bytes());
    let hash = hasher.finalize();
    let (first, _) = hash
        .as_bytes()
        .split_first_chunk::<8>()
        .expect("a hash is 32 bytes");
    u64::from_le_bytes(*first) % 10u64.pow(DIGITS as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];
    const NOW: u64 = 1_767_225_600;

    #[test]
    fn is_sixteen_digits_in_groups() {
        let code = code(&KEY, "alice@example.org", NOW);
        assert_eq!(code.len(), 19);
        assert_eq!(code.split(' ').count(), 4);
        assert!(code.split(' ').all(|group| group.len() == 4));
    }

    #[test]
    fn accepts_its_window_and_the_next() {
        let code = code(&KEY, "alice@example.org", NOW);
        let window = WINDOW.as_secs();
        assert!(accepts(&KEY, "alice@example.org", &code, NOW));
        assert!(accepts(&KEY, "alice@example.org", &code, NOW + window));
        assert!(!accepts(&KEY, "alice@example.org", &code, NOW + 2 * window));
        assert!(!accepts(&KEY, "alice@example.org", &code, NOW - window));
    }

    #[test]
    fn ignores_spaces_and_hyphens() {
        let code = code(&KEY, "alice@example.org", NOW);
        assert!(accepts(
            &KEY,
            "alice@example.org",
            &code.replace(' ', "-"),
            NOW
        ));
        assert!(accepts(
            &KEY,
            "alice@example.org",
            &code.replace(' ', ""),
            NOW
        ));
    }

    #[test]
    fn is_of_the_address_and_the_key() {
        let code = code(&KEY, "alice@example.org", NOW);
        assert!(!accepts(&KEY, "bob@example.org", &code, NOW));
        assert!(!accepts(&[8; 32], "alice@example.org", &code, NOW));
    }

    #[test]
    fn refuses_what_is_not_a_code() {
        assert!(!accepts(&KEY, "alice@example.org", "", NOW));
        assert!(!accepts(&KEY, "alice@example.org", "1234", NOW));
        assert!(!accepts(
            &KEY,
            "alice@example.org",
            "+234 5678 9012 3456",
            NOW
        ));
    }
}
