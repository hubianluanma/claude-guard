/// Rewrite JSON string values only. Keys, numbers, and other structure stay intact; numbers are copied verbatim.
pub fn map_strings(input: &str, mut f: impl FnMut(&str) -> String) -> Result<String, ()> {
    let mut i = 0;
    let mut out = String::with_capacity(input.len());
    skip_ws(input, &mut i);
    parse_value(input, &mut i, &mut out, &mut f, 0)?;
    skip_ws(input, &mut i);
    if i != input.len() {
        return Err(());
    }
    Ok(out)
}

fn parse_value(
    input: &str,
    i: &mut usize,
    out: &mut String,
    f: &mut impl FnMut(&str) -> String,
    depth: usize,
) -> Result<(), ()> {
    if depth > 256 {
        return Err(());
    }
    skip_ws(input, i);
    let bytes = input.as_bytes();
    let lead = *bytes.get(*i).ok_or(())?;
    match lead {
        b'{' => parse_object(input, i, out, f, depth)?,
        b'[' => parse_array(input, i, out, f, depth)?,
        b'"' => {
            let value = parse_string(input, i)?;
            push_json_string(out, &f(&value));
        }
        b't' => consume_literal(input, i, out, "true")?,
        b'f' => consume_literal(input, i, out, "false")?,
        b'n' => consume_literal(input, i, out, "null")?,
        b'-' | b'0'..=b'9' => {
            let number = parse_number(input, i)?;
            out.push_str(number);
        }
        _ => return Err(()),
    }
    Ok(())
}

fn parse_object(
    input: &str,
    i: &mut usize,
    out: &mut String,
    f: &mut impl FnMut(&str) -> String,
    depth: usize,
) -> Result<(), ()> {
    expect(input, i, b'{')?;
    out.push('{');
    skip_ws(input, i);
    if peek(input, i) == Some(b'}') {
        *i += 1;
        out.push('}');
        return Ok(());
    }
    loop {
        skip_ws(input, i);
        let key = parse_string(input, i)?;
        push_json_string(out, &key);
        skip_ws(input, i);
        expect(input, i, b':')?;
        out.push(':');
        parse_value(input, i, out, f, depth + 1)?;
        skip_ws(input, i);
        match peek(input, i) {
            Some(b',') => {
                *i += 1;
                out.push(',');
            }
            Some(b'}') => {
                *i += 1;
                out.push('}');
                return Ok(());
            }
            _ => return Err(()),
        }
    }
}

fn parse_array(
    input: &str,
    i: &mut usize,
    out: &mut String,
    f: &mut impl FnMut(&str) -> String,
    depth: usize,
) -> Result<(), ()> {
    expect(input, i, b'[')?;
    out.push('[');
    skip_ws(input, i);
    if peek(input, i) == Some(b']') {
        *i += 1;
        out.push(']');
        return Ok(());
    }
    loop {
        parse_value(input, i, out, f, depth + 1)?;
        skip_ws(input, i);
        match peek(input, i) {
            Some(b',') => {
                *i += 1;
                out.push(',');
            }
            Some(b']') => {
                *i += 1;
                out.push(']');
                return Ok(());
            }
            _ => return Err(()),
        }
    }
}

fn parse_string(input: &str, i: &mut usize) -> Result<String, ()> {
    expect(input, i, b'"')?;
    let bytes = input.as_bytes();
    let mut out = String::new();
    loop {
        let b = *bytes.get(*i).ok_or(())?;
        match b {
            b'"' => {
                *i += 1;
                return Ok(out);
            }
            b'\\' => {
                *i += 1;
                let esc = *bytes.get(*i).ok_or(())?;
                *i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let cp = read_hex4(input, i)?;
                        if (0xD800..=0xDBFF).contains(&cp) {
                            if !input[*i..].starts_with("\\u") {
                                return Err(());
                            }
                            *i += 2;
                            let low = read_hex4(input, i)?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            let united = 0x10000 + (((cp - 0xD800) << 10) | (low - 0xDC00));
                            out.push(char::from_u32(united).ok_or(())?);
                        } else if (0xDC00..=0xDFFF).contains(&cp) {
                            return Err(());
                        } else {
                            out.push(char::from_u32(cp).ok_or(())?);
                        }
                    }
                    _ => return Err(()),
                }
            }
            0x00..=0x1F => return Err(()),
            _ => {
                let ch = input[*i..].chars().next().ok_or(())?;
                out.push(ch);
                *i += ch.len_utf8();
            }
        }
    }
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn parse_number<'a>(input: &'a str, i: &mut usize) -> Result<&'a str, ()> {
    let start = *i;
    let bytes = input.as_bytes();
    if bytes.get(*i) == Some(&b'-') {
        *i += 1;
    }
    match bytes.get(*i).copied() {
        Some(b'0') => *i += 1,
        Some(b'1'..=b'9') => {
            while bytes.get(*i).copied().is_some_and(|b| b.is_ascii_digit()) {
                *i += 1;
            }
        }
        _ => return Err(()),
    }
    if bytes.get(*i) == Some(&b'.') {
        *i += 1;
        let frac = *i;
        while bytes.get(*i).copied().is_some_and(|b| b.is_ascii_digit()) {
            *i += 1;
        }
        if *i == frac {
            return Err(());
        }
    }
    if matches!(bytes.get(*i), Some(b'e' | b'E')) {
        *i += 1;
        if matches!(bytes.get(*i), Some(b'+' | b'-')) {
            *i += 1;
        }
        let exp = *i;
        while bytes.get(*i).copied().is_some_and(|b| b.is_ascii_digit()) {
            *i += 1;
        }
        if *i == exp {
            return Err(());
        }
    }
    Ok(&input[start..*i])
}

fn consume_literal(input: &str, i: &mut usize, out: &mut String, lit: &str) -> Result<(), ()> {
    if input[*i..].starts_with(lit) {
        *i += lit.len();
        out.push_str(lit);
        Ok(())
    } else {
        Err(())
    }
}

fn read_hex4(input: &str, i: &mut usize) -> Result<u32, ()> {
    let bytes = input.as_bytes();
    if *i + 4 > bytes.len() {
        return Err(());
    }
    let hex = std::str::from_utf8(&bytes[*i..*i + 4]).map_err(|_| ())?;
    *i += 4;
    u32::from_str_radix(hex, 16).map_err(|_| ())
}

fn expect(input: &str, i: &mut usize, byte: u8) -> Result<(), ()> {
    if input.as_bytes().get(*i) == Some(&byte) {
        *i += 1;
        Ok(())
    } else {
        Err(())
    }
}

fn peek(input: &str, i: &usize) -> Option<u8> {
    input.as_bytes().get(*i).copied()
}

fn skip_ws(input: &str, i: &mut usize) {
    let bytes = input.as_bytes();
    while matches!(bytes.get(*i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        *i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_values_keeps_keys_and_numbers() {
        let input = r#"{"cat":"cat","n":9007199254740993,"s":"a\"b","ok":true}"#;
        let out = map_strings(input, |value| {
            if value == "cat" {
                "X".into()
            } else {
                value.to_string()
            }
        })
        .unwrap();
        assert_eq!(
            out,
            r#"{"cat":"X","n":9007199254740993,"s":"a\"b","ok":true}"#
        );
    }

    #[test]
    fn decodes_escapes_before_rewrite() {
        let out = map_strings(r#"{"t":"\u732b"}"#, |value| {
            if value == "猫" {
                "PLACE".into()
            } else {
                value.to_string()
            }
        })
        .unwrap();
        assert_eq!(out, r#"{"t":"PLACE"}"#);
    }

    #[test]
    fn rejects_trailing_junk() {
        assert!(map_strings(r#"{"a":1}{"b":2}"#, |s| s.to_string()).is_err());
    }
}
