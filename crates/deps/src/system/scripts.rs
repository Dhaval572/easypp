//! GNU linker scripts can name additional scripts absent from the command line.

use easypp_core::generated;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

pub(super) fn add_inputs(scripts: Vec<PathBuf>, dirs: &[PathBuf], inputs: &mut Vec<PathBuf>) {
    let mut pending = VecDeque::from(scripts);
    let mut seen = BTreeSet::new();
    while let Some(script) = pending.pop_front() {
        let path = resolve(script, dirs, inputs);
        if !seen.insert(path.clone()) {
            continue;
        }
        // Keep missing scripts in the list. The linker will diagnose them,
        // along with cycles and syntax errors, on the next link attempt.
        if let Ok(file) = generated::open_regular(&path)
            && let Ok(text) = std::io::read_to_string(file)
        {
            pending.extend(includes(&text).map(PathBuf::from));
        }
        inputs.push(path);
    }
}

pub(super) fn resolve(script: PathBuf, dirs: &[PathBuf], inputs: &mut Vec<PathBuf>) -> PathBuf {
    if script.is_absolute() || script.is_file() {
        return script;
    }
    for (index, dir) in dirs.iter().enumerate() {
        let candidate = dir.join(&script);
        if candidate.is_file() {
            // Removing an earlier match can select an older file. Watch the
            // directories searched before this one, including the current one.
            for root in
                std::iter::once(Path::new(".")).chain(dirs[..index].iter().map(PathBuf::as_path))
            {
                let other = root.join(&script);
                if let Some(parent) = other.ancestors().skip(1).find(|path| path.is_dir()) {
                    inputs.push(parent.to_owned());
                }
            }
            return candidate;
        }
    }
    script
}

/// Read literal INCLUDE operands, skipping comments and quoted text such as
/// ASSERT messages. Let the linker interpret the rest of the script.
fn includes(mut text: &str) -> impl Iterator<Item = &str> {
    let separator = |c: char| c.is_whitespace() || "{}();,".contains(c);
    let mut operand = false;
    std::iter::from_fn(move || {
        loop {
            text = text.trim_start_matches(separator);
            if text.is_empty() {
                return None;
            }
            if let Some(comment) = text.strip_prefix("/*") {
                text = comment.split_once("*/")?.1;
                continue;
            }
            if text.starts_with('#') {
                text = text.split_once('\n')?.1;
                continue;
            }
            let quoted = text.starts_with('"');
            let word;
            (word, text) = if quoted {
                text[1..].split_once('"')?
            } else {
                text.split_at(text.find(separator).unwrap_or(text.len()))
            };
            if operand {
                operand = false;
                return Some(word);
            }
            operand = !quoted && word == "INCLUDE";
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_literal_includes_supply_paths() {
        let script = r#"
            /* INCLUDE missing */
            ASSERT(1, "INCLUDE ignored")
            INCLUDE /* comment */ "memory map"
            # INCLUDE absent
            SECTIONS { INCLUDE sections.ld; }
        "#;
        assert_eq!(
            includes(script).collect::<Vec<_>>(),
            ["memory map", "sections.ld"]
        );
    }

    #[test]
    fn repeated_and_cyclic_includes_terminate() {
        let sdk = tempfile::tempdir().unwrap();
        let script = sdk.path().join("loop.ld");
        std::fs::write(&script, format!("INCLUDE \"{}\"\n", script.display())).unwrap();
        let mut inputs = Vec::new();
        add_inputs(vec![script.clone(), script.clone()], &[], &mut inputs);
        assert_eq!(inputs, [script]);
    }
}
