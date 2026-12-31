//! The text form of a key file (`docs/BRIDGE.md`, section 4.1): one
//! `PRIVATE KEY` block and one `CERTIFICATE` block. The TLS crates are built
//! without their PEM code (section 5.7), so it is here. It reads the files
//! that `cq-bridge` writes, and not every PEM file.

const KEY: &str = "PRIVATE KEY";
const CERTIFICATE: &str = "CERTIFICATE";
const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const LINE: usize = 64;

/// The text for a key in PKCS#8 form and its certificate, both as DER.
pub fn write(key: &[u8], certificate: &[u8]) -> String {
    let mut out = String::new();
    for (label, der) in [(KEY, key), (CERTIFICATE, certificate)] {
        out.push_str(&format!("-----BEGIN {label}-----\n"));
        for line in to_base64(der).as_bytes().chunks(LINE) {
            out.extend(line.iter().map(|&c| char::from(c)));
            out.push('\n');
        }
        out.push_str(&format!("-----END {label}-----\n"));
    }
    out
}

/// The key and the certificate in `text`, which has nothing else. The error
/// has nothing of the content.
pub fn read(text: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut lines = text.lines();
    let key = block(&mut lines, KEY)?;
    let certificate = block(&mut lines, CERTIFICATE)?;
    if lines.next().is_some() {
        return Err(format!("has text after its {CERTIFICATE} block"));
    }
    Ok((key, certificate))
}

fn block<'a>(lines: &mut impl Iterator<Item = &'a str>, label: &str) -> Result<Vec<u8>, String> {
    if lines.next() != Some(&format!("-----BEGIN {label}-----")) {
        return Err(format!("has no {label} block in its place"));
    }
    let end = format!("-----END {label}-----");
    let mut base64 = String::new();
    loop {
        match lines.next() {
            Some(line) if line == end => break,
            Some(line) => base64.push_str(line),
            None => return Err(format!("has no end of its {label} block")),
        }
    }
    from_base64(&base64)
        .filter(|der| !der.is_empty())
        .ok_or_else(|| format!("has a {label} block that is not base64"))
}

fn to_base64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for group in bytes.chunks(3) {
        let mut bits = [0; 3];
        bits[..group.len()].copy_from_slice(group);
        let bits = u32::from_be_bytes([0, bits[0], bits[1], bits[2]]);
        for i in 0..4 {
            out.push(if i <= group.len() {
                char::from(DIGITS[(bits >> (18 - 6 * i)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

/// `None` for anything that `to_base64` does not write.
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for group in text.as_bytes().chunks(4) {
        let digits = group.iter().take_while(|&&c| c != b'=');
        let mut bits = 0;
        let mut count = 0;
        for c in digits {
            let digit = DIGITS.iter().position(|d| d == c)?;
            bits |= (digit as u32) << (18 - 6 * count);
            count += 1;
        }
        let bytes = bits.to_be_bytes();
        out.extend_from_slice(bytes.get(1..count.max(1))?);
    }
    // Also refuses a wrong length, `=` in the middle and unused bits.
    (to_base64(&out) == text).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test values of RFC 4648, section 10.
    #[test]
    fn base64_as_in_its_rfc() {
        for (bytes, text) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(to_base64(bytes.as_bytes()), text);
            assert_eq!(from_base64(text).unwrap(), bytes.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(from_base64(&to_base64(&all)).unwrap(), all);
        for wrong in [
            "Z",
            "Zg",
            "Zg=",
            "Zg===",
            "=",
            "====",
            "Zh==",
            "Zm9=",
            "Zg==Zg==",
            "Zm 9",
            "Zm-v",
            "Zm9v\n",
            "Zm\u{e9}v",
        ] {
            assert_eq!(from_base64(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_file_has_the_two_blocks_and_nothing_else() {
        let (key, certificate) = (vec![1; 48], vec![2; 100]);
        let text = write(&key, &certificate);
        assert!(text.lines().all(|l| l.len() <= LINE));
        let both = (key, certificate);
        assert_eq!(read(&text).unwrap(), both);
        assert_eq!(read(&text.replace('\n', "\r\n")).unwrap(), both);

        let cut = text.find("-----BEGIN CERT").unwrap();
        let (first, second) = text.split_at(cut);
        for (wrong, why) in [
            (String::new(), "has no PRIVATE KEY block in its place"),
            (first.to_owned(), "has no CERTIFICATE block in its place"),
            (
                format!("{second}{first}"),
                "has no PRIVATE KEY block in its place",
            ),
            (
                format!("{text}{second}"),
                "has text after its CERTIFICATE block",
            ),
            (format!("{text}\n"), "has text after its CERTIFICATE block"),
            (format!("\n{text}"), "has no PRIVATE KEY block in its place"),
            (
                text.replace("-----END CERT", "END CERT"),
                "has no end of its CERTIFICATE block",
            ),
            (
                text.replacen("AQ", "A*", 1),
                "has a PRIVATE KEY block that is not base64",
            ),
        ] {
            assert_eq!(read(&wrong).unwrap_err(), why);
        }
    }
}
