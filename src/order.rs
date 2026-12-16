//! Fractional order keys: strings that sort lexicographically and always have
//! room for a new key between any two. Moving a transaction writes a new key
//! for that transaction only; neighbours are never renumbered.
//!
//! A key is an integer part (a head letter that encodes its length, then
//! base-62 digits) followed by an optional fraction without trailing zeros.
//! Appending at the end increments the integer, so keys grow only
//! logarithmically; inserting between two keys extends the fraction.
//! This is the scheme described by David Greenspan in "Implementing
//! Fractional Indexing".

use crate::error::{Error, Result};

const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ZERO: u8 = DIGITS[0];
const LAST: u8 = DIGITS[DIGITS.len() - 1];

/// A key strictly between `a` and `b`. `None` means "no bound" on that side.
pub fn key_between(a: Option<&str>, b: Option<&str>) -> Result<String> {
    let a = a.map(str::as_bytes);
    let b = b.map(str::as_bytes);
    if let Some(a) = a {
        validate(a)?;
    }
    if let Some(b) = b {
        validate(b)?;
    }
    if let (Some(a), Some(b)) = (a, b)
        && a >= b
    {
        return Err(invalid("order keys out of order"));
    }
    let key = match (a, b) {
        (None, None) => vec![b'a', ZERO],
        (None, Some(b)) => {
            let ib = integer_part(b)?;
            let fb = &b[ib.len()..];
            if ib == smallest_integer() {
                [ib, &midpoint(&[], Some(fb))].concat()
            } else if ib.len() < b.len() {
                ib.to_vec()
            } else {
                decrement(ib).ok_or_else(|| invalid("cannot order before the first key"))?
            }
        }
        (Some(a), None) => {
            let ia = integer_part(a)?;
            let fa = &a[ia.len()..];
            match increment(ia) {
                Some(next) => next,
                None => [ia, &midpoint(fa, None)].concat(),
            }
        }
        (Some(a), Some(b)) => {
            let ia = integer_part(a)?;
            let fa = &a[ia.len()..];
            let ib = integer_part(b)?;
            let fb = &b[ib.len()..];
            if ia == ib {
                [ia, &midpoint(fa, Some(fb))].concat()
            } else {
                let next = increment(ia).ok_or_else(|| invalid("order key overflow"))?;
                if next.as_slice() < b {
                    next
                } else {
                    [ia, &midpoint(fa, None)].concat()
                }
            }
        }
    };
    Ok(String::from_utf8(key).expect("keys are ASCII"))
}

fn invalid(message: &str) -> Error {
    Error::invalid(message)
}

fn digit(c: u8) -> usize {
    DIGITS
        .iter()
        .position(|d| *d == c)
        .expect("validated base-62 digit")
}

fn smallest_integer() -> Vec<u8> {
    let mut key = vec![b'A'];
    key.extend([ZERO; 26]);
    key
}

fn integer_length(head: u8) -> Result<usize> {
    match head {
        b'a'..=b'z' => Ok(usize::from(head - b'a') + 2),
        b'A'..=b'Z' => Ok(usize::from(b'Z' - head) + 2),
        _ => Err(invalid("invalid order key head")),
    }
}

fn integer_part(key: &[u8]) -> Result<&[u8]> {
    let length = integer_length(*key.first().ok_or_else(|| invalid("empty order key"))?)?;
    key.get(..length)
        .ok_or_else(|| invalid("order key is too short"))
}

fn validate(key: &[u8]) -> Result<()> {
    if key == smallest_integer() {
        return Err(invalid("invalid order key"));
    }
    let integer = integer_part(key)?;
    if !key.iter().skip(1).all(|c| DIGITS.contains(c)) {
        return Err(invalid("invalid order key digit"));
    }
    if key.len() > integer.len() && key.last() == Some(&ZERO) {
        return Err(invalid("order key fraction ends with zero"));
    }
    Ok(())
}

/// A fraction strictly between fractions `a` and `b` (`None` = 1).
fn midpoint(a: &[u8], b: Option<&[u8]>) -> Vec<u8> {
    if let Some(b) = b {
        let mut n = 0;
        while b
            .get(n)
            .is_some_and(|bc| a.get(n).copied().unwrap_or(ZERO) == *bc)
        {
            n += 1;
        }
        if n > 0 {
            let rest = midpoint(a.get(n..).unwrap_or(&[]), Some(&b[n..]));
            return [&b[..n], &rest].concat();
        }
    }
    let digit_a = a.first().map_or(0, |c| digit(*c));
    let digit_b = b.map_or(DIGITS.len(), |b| digit(b[0]));
    if digit_b - digit_a > 1 {
        return vec![DIGITS[(digit_a + digit_b).div_ceil(2)]];
    }
    if let Some(b) = b
        && b.len() > 1
    {
        return vec![b[0]];
    }
    let rest = midpoint(a.get(1..).unwrap_or(&[]), None);
    [&[DIGITS[digit_a]][..], &rest].concat()
}

fn increment(integer: &[u8]) -> Option<Vec<u8>> {
    let head = integer[0];
    let mut digits = integer[1..].to_vec();
    let mut carry = true;
    for slot in digits.iter_mut().rev() {
        let next = digit(*slot) + 1;
        if next == DIGITS.len() {
            *slot = ZERO;
        } else {
            *slot = DIGITS[next];
            carry = false;
            break;
        }
    }
    if !carry {
        return Some([&[head][..], &digits].concat());
    }
    match head {
        b'Z' => Some(vec![b'a', ZERO]),
        b'z' => None,
        _ => {
            let head = head + 1;
            if head > b'a' {
                digits.push(ZERO);
            } else {
                digits.pop();
            }
            Some([&[head][..], &digits].concat())
        }
    }
}

fn decrement(integer: &[u8]) -> Option<Vec<u8>> {
    let head = integer[0];
    let mut digits = integer[1..].to_vec();
    let mut borrow = true;
    for slot in digits.iter_mut().rev() {
        let index = digit(*slot);
        if index == 0 {
            *slot = LAST;
        } else {
            *slot = DIGITS[index - 1];
            borrow = false;
            break;
        }
    }
    if !borrow {
        return Some([&[head][..], &digits].concat());
    }
    match head {
        b'a' => Some(vec![b'Z', LAST]),
        b'A' => None,
        _ => {
            let head = head - 1;
            if head < b'Z' {
                digits.push(LAST);
            } else {
                digits.pop();
            }
            Some([&[head][..], &digits].concat())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn between(a: Option<&str>, b: Option<&str>) -> String {
        let key = key_between(a, b).unwrap();
        if let Some(a) = a {
            assert!(a < key.as_str(), "{a} < {key}");
        }
        if let Some(b) = b {
            assert!(key.as_str() < b, "{key} < {b}");
        }
        key
    }

    #[test]
    fn known_keys_match_the_reference_scheme() {
        assert_eq!(between(None, None), "a0");
        assert_eq!(between(Some("a0"), None), "a1");
        assert_eq!(between(Some("a1"), None), "a2");
        assert_eq!(between(None, Some("a0")), "Zz");
        assert_eq!(between(Some("a0"), Some("a1")), "a0V");
        assert_eq!(between(Some("a0V"), Some("a1")), "a0l");
        assert_eq!(between(Some("Zz"), Some("a0")), "ZzV");
        assert_eq!(between(Some("az"), None), "b00");
        assert_eq!(between(None, Some("b00")), "az");
        assert_eq!(between(Some("Zz"), Some("a1")), "a0");
        assert_eq!(between(None, Some("a0V")), "a0");
        assert_eq!(between(Some("b125"), Some("b129")), "b127");
        assert_eq!(between(None, Some("Y00")), "Xzzz");
        assert_eq!(between(Some("bzz"), None), "c000");
    }

    #[test]
    fn appending_keeps_keys_short() {
        let mut last: Option<String> = None;
        for _ in 0..100_000 {
            last = Some(between(last.as_deref(), None));
        }
        assert!(last.unwrap().len() <= 4);
    }

    #[test]
    fn repeated_inserts_after_one_anchor_stay_ordered() {
        let anchor = between(None, None);
        let end = between(Some(&anchor), None);
        let mut upper = end.clone();
        for _ in 0..500 {
            upper = between(Some(&anchor), Some(&upper));
        }
        let mut lower = anchor.clone();
        for _ in 0..500 {
            lower = between(Some(&lower), Some(&end));
        }
    }

    #[test]
    fn random_inserts_produce_a_sorted_distinct_list() {
        let mut keys = vec![between(None, None)];
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..5_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let slot = (state % (keys.len() as u64 + 1)) as usize;
            let lower = slot.checked_sub(1).map(|i| keys[i].as_str());
            let upper = keys.get(slot).map(String::as_str);
            let key = between(lower, upper);
            keys.insert(slot, key);
        }
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn rejects_malformed_or_reversed_bounds() {
        assert!(key_between(Some("a1"), Some("a0")).is_err());
        assert!(key_between(Some("a0"), Some("a0")).is_err());
        assert!(key_between(Some("a00"), None).is_err());
        assert!(key_between(Some("!"), None).is_err());
        assert!(key_between(Some("b0"), None).is_err());
    }
}
