//! Dependency paths from Makefile-style compiler depfiles.

use std::io;
use std::path::{Path, PathBuf};

/// A compiler rule must name at least the source file itself.
pub fn read(path: &Path) -> io::Result<Vec<PathBuf>> {
    let inputs = paths(&crate::generated::read_text(path)?);
    if inputs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty dependency list",
        ));
    }
    Ok(inputs)
}

pub fn paths(text: &str) -> Vec<PathBuf> {
    let text = text.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut out = Vec::new();
    for rule in text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
    {
        // The compiler separates its targets and prerequisites with a colon
        // followed by whitespace or the end of the rule. A path can also
        // contain a colon, including on the phony rules produced by -MP.
        let Some((separator, _)) = rule.match_indices(':').find(|(i, _)| {
            rule.as_bytes()
                .get(i + 1)
                .is_none_or(u8::is_ascii_whitespace)
        }) else {
            continue;
        };
        let mut current = String::new();
        let mut chars = rule[separator + 1..].chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if matches!(chars.peek(), Some(' ' | '\t' | '#')) => {
                    current.extend(chars.next());
                }
                '$' if chars.next_if_eq(&'$').is_some() => current.push('$'),
                '#' => break,
                c if c.is_ascii_whitespace() => {
                    if !current.is_empty() {
                        out.push(PathBuf::from(std::mem::take(&mut current)));
                    }
                }
                c => current.push(c),
            }
        }
        if !current.is_empty() {
            out.push(PathBuf::from(current));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_make_escaped_prerequisites() {
        let depfile = concat!(
            "first.o second.o: src/first.cpp one\\ space.h hash\\#.h dollar$$.h \\\r\n",
            " colon:name.h\r\n",
            "one\\ space.h:\r\n",
            "hash\\#.h:\r\n",
            "dollar$$.h:\r\n",
            "colon:name.h:\r\n",
        );
        assert_eq!(
            paths(depfile),
            [
                "src/first.cpp",
                "one space.h",
                "hash#.h",
                "dollar$.h",
                "colon:name.h"
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn ignores_make_comments_and_rules_without_inputs() {
        let depfile = "# generated\nobj.o: src/file.cpp path.h # explanation\npath.h:\n";
        assert_eq!(
            paths(depfile),
            ["src/file.cpp", "path.h"].map(PathBuf::from)
        );
    }
}
