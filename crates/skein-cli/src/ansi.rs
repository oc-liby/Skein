//! Small ANSI/VT escape-sequence stripper for `session read --strip-ansi`.

pub fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']') => skip_osc(&mut chars),
                Some('P' | 'X' | '^' | '_') => skip_string_terminated(&mut chars),
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                Some(_) | None => {}
            }
        } else if ch == '\u{9b}' {
            skip_csi(&mut chars);
        } else if ch == '\u{9d}' {
            skip_string_terminated(&mut chars);
        } else {
            output.push(ch);
        }
    }
    output
}

fn skip_csi(chars: &mut impl Iterator<Item = char>) {
    for ch in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&ch) {
            break;
        }
    }
}

fn skip_osc(chars: &mut impl Iterator<Item = char>) {
    while let Some(ch) = chars.next() {
        if ch == '\u{07}' || ch == '\u{9c}' {
            break;
        }
        if ch == '\u{1b}' && chars.next() == Some('\\') {
            break;
        }
    }
}

fn skip_string_terminated(chars: &mut impl Iterator<Item = char>) {
    while let Some(ch) = chars.next() {
        if ch == '\u{9c}' {
            break;
        }
        if ch == '\u{1b}' && chars.next() == Some('\\') {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::strip_ansi;

    #[test]
    fn strips_csi_and_private_modes() {
        assert_eq!(
            strip_ansi("\u{1b}[?1034h\u{1b}[31mred\u{1b}[0m plain"),
            "red plain"
        );
    }

    #[test]
    fn strips_osc_hyperlinks_dcs_and_c1_csi() {
        assert_eq!(
            strip_ansi("a\u{1b}]8;;https://example.com\u{7}link\u{1b}]8;;\u{7}b"),
            "alinkb"
        );
        assert_eq!(strip_ansi("a\u{1b}Ppayload\u{1b}\\b"), "ab");
        assert_eq!(strip_ansi("a\u{9b}32mgreen\u{9b}0m"), "agreen");
    }

    #[test]
    fn preserves_unicode_and_line_controls() {
        assert_eq!(
            strip_ansi("中文\r\n\t\u{1b}[1m粗体\u{1b}[0m"),
            "中文\r\n\t粗体"
        );
    }
}
