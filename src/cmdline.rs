// SPDX-License-Identifier: GPL-3.0-or-later
//! Splitting a command line string into arguments, the way a shell would,
//! but without running a shell: no variables, globs, pipes or redirects.

/// Split `line` into words. Supports 'single quotes', "double quotes"
/// (with \" and \\ escapes inside) and backslash escapes outside quotes.
pub fn split(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("a ' quote is never closed".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err("a \" quote is never closed".into()),
                        },
                        Some(c) => word.push(c),
                        None => return Err("a \" quote is never closed".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(c) => word.push(c),
                    None => return Err("the line ends with a lone backslash".into()),
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn plain() {
        assert_eq!(split("a b  c").unwrap(), ["a", "b", "c"]);
    }

    #[test]
    fn quotes() {
        assert_eq!(
            split(r#"sh -c 'echo "hi there"' "x\"y" a\ b"#).unwrap(),
            ["sh", "-c", "echo \"hi there\"", "x\"y", "a b"]
        );
        assert_eq!(split("''").unwrap(), [""]);
    }

    #[test]
    fn unclosed() {
        assert!(split("echo 'oops").is_err());
    }
}
