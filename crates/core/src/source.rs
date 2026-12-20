//! Source classification and lightweight scanning for project conventions.

use crate::cond::Conditions;
use crate::layout::{
    ExecutableSelection, LIBS_DIR, NameFilter, THIRDPARTY_DIR, sorted_entries, walk,
};
use crate::project_config::{Configuration, excluded};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lang {
    C,
    Cpp,
    Cuda,
}

impl Lang {
    /// The language of a translation unit, or `None` if the file is not one.
    pub fn of(path: &Path) -> Option<Lang> {
        match path.extension()?.to_str()? {
            "c" => Some(Lang::C),
            "cu" => Some(Lang::Cuda),
            "cpp" | "cc" | "cxx" | "c++" | "cppm" | "ixx" | "ccm" | "cxxm" => Some(Lang::Cpp),
            _ => None,
        }
    }
}

/// What `includes()` reports for an include operand that needs macro expansion.
pub const MACRO_INCLUDE: &str = "#include macro";

/// What `includes()` reports for a file that defines `main()`.
pub const DEFINES_MAIN: &str = "#defines main";

/// `int main(`, `int main (void)` or GNU style `main (` on its own line.
fn defines_main(line: &str) -> bool {
    let line = line.trim_start();
    let line = line.strip_prefix("int").map_or(line, str::trim_start);
    line.strip_prefix("main")
        .is_some_and(|rest| rest.trim_start().starts_with('('))
}

pub const OPENMP_PRAGMA: &str = "#pragma omp";

/// What `includes()` reports for a file that declares a Qt meta-object.
pub const MOC_MARKER: &str = "#qt moc";
/// Lines that make a file need moc.
pub fn needs_moc(line: &str) -> bool {
    let line = line.trim_start();
    ["Q_OBJECT", "Q_GADGET", "Q_NAMESPACE"]
        .iter()
        .any(|m| line.starts_with(m))
}

fn directive(line: &str) -> Option<&str> {
    line.trim_start().strip_prefix('#').map(str::trim_start)
}

fn after_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    (!rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')).then(|| rest.trim_start())
}

/// Extracts the targets of `#include "..."` and `#include <...>` lines,
/// skipping blocks that are certainly off on this platform (`#ifdef _WIN32`,
/// `#if 0`; see [`crate::cond`]). Also reports, once per file each: a
/// `#pragma omp` line as [`OPENMP_PRAGMA`], a Q_OBJECT-style line as
/// [`MOC_MARKER`], and `#include MACRO` as [`MACRO_INCLUDE`].
pub fn includes(text: &str) -> Vec<String> {
    include_tokens(text)
        .into_iter()
        .map(|token| include_target(&token).0.to_owned())
        .collect()
}

/// Keep the opening delimiter so cached scans retain the include search mode.
pub fn include_tokens(text: &str) -> Vec<String> {
    let spliced;
    let text = if text.contains("\\\n") || text.contains("\\\r\n") {
        spliced = text.replace("\\\r\n", "").replace("\\\n", "");
        spliced.as_str()
    } else {
        text
    };
    let masked;
    let text = if text.contains("/*") || text.contains("R\"") {
        masked = mask_source(text, true);
        masked.as_str()
    } else {
        text
    };
    let mut conditions = Conditions::default();
    let (mut openmp, mut moc, mut macro_include, mut main) = (false, false, false, false);
    let mut out = Vec::new();
    for line in text.lines() {
        let directive = directive(line);
        if let Some(directive) = directive
            && conditions.directive(directive)
        {
            continue;
        }
        if !conditions.active() {
            continue;
        }
        let Some(directive) = directive else {
            moc = moc || needs_moc(line);
            main = main || defines_main(line);
            continue;
        };
        if after_keyword(directive, "pragma")
            .and_then(|pragma| after_keyword(pragma, "omp"))
            .is_some()
        {
            openmp = true;
            continue;
        }
        let Some(rest) = after_keyword(directive, "include") else {
            continue;
        };
        let close = match rest.chars().next() {
            Some('"') => '"',
            Some('<') => '>',
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                macro_include = true;
                continue;
            }
            _ => continue,
        };
        if let Some(end) = rest[1..].find(close) {
            out.push(rest[..end + 1].to_owned());
        }
    }
    if openmp {
        out.push(OPENMP_PRAGMA.into());
    }
    if moc {
        out.push(MOC_MARKER.into());
    }
    if macro_include {
        out.push(MACRO_INCLUDE.into());
    }
    if main {
        out.push(DEFINES_MAIN.into());
    }
    out
}

pub fn include_target(token: &str) -> (&str, bool) {
    if let Some(name) = token.strip_prefix('<') {
        (name, false)
    } else {
        (token.strip_prefix('"').unwrap_or(token), true)
    }
}

pub fn is_header(path: &Path) -> bool {
    Lang::of(path).is_none()
}

/// Whether the file has a C, C++ or CUDA header or include-fragment extension.
pub fn has_header_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "h" | "hh" | "hpp" | "hxx" | "h++" | "cuh" | "inc" | "inl" | "ipp" | "tcc" | "tpp"
            )
        })
}

/// The executable name of a top-level source file or target directory.
pub fn executable_name(entry: &Path) -> Option<String> {
    let name = if entry.is_dir() {
        entry.file_name()
    } else if Lang::of(entry).is_some() {
        entry.file_stem()
    } else {
        None
    }?;
    Some(name.to_string_lossy().into_owned())
}

pub fn target_files(dir: &Path, filter: &NameFilter) -> Vec<PathBuf> {
    if filter == &NameFilter::All {
        return walk(dir);
    }
    sorted_entries(dir)
        .into_iter()
        .filter(|entry| executable_name(entry).is_some_and(|name| filter.matches(&name)))
        .flat_map(|entry| {
            if entry.is_dir() {
                walk(&entry)
            } else {
                vec![entry]
            }
        })
        .collect()
}

/// The files of a third-party folder that belong to the library: those in the
/// folder itself and in its include/, src/ and source/ sub-folders. Examples,
/// tests, platform backends and docs in other sub-folders are left out.
pub fn thirdparty_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = sorted_entries(dir)
        .into_iter()
        .filter(|p| p.is_file())
        .collect();
    for sub in ["include", "src", "source"] {
        files.extend(walk(&dir.join(sub)));
    }
    files
}

/// The folder that users of a third-party library include from: its `include/`
/// sub-folder, or its `src/` sub-folder when only that one holds headers, as
/// in Unity. Otherwise the library folder itself.
pub fn thirdparty_include_root(dir: &Path) -> PathBuf {
    let include = dir.join("include");
    if include.is_dir() {
        return include;
    }
    let has_headers = |dir: &Path| {
        sorted_entries(dir)
            .iter()
            .any(|path| path.is_file() && has_header_extension(path))
    };
    let src = dir.join("src");
    if !has_headers(dir) && has_headers(&src) {
        src
    } else {
        dir.to_path_buf()
    }
}

#[derive(Default)]
pub struct ProjectDependencies {
    pub headers: BTreeSet<String>,
    pub uses_cuda: bool,
}

pub fn project_dependencies(
    root: &Path,
    executables: &ExecutableSelection,
    config: &Configuration,
) -> ProjectDependencies {
    let thirdparty = root.join(THIRDPARTY_DIR);
    let vendors = config.vendors(root);
    let files = walk(&root.join(LIBS_DIR))
        .into_iter()
        .chain(vendors.iter().flat_map(|dir| thirdparty_files(dir)))
        .chain(
            executables
                .directories()
                .flat_map(|dir| target_files(&root.join(dir), &executables.filter)),
        )
        .filter(|file| !excluded(&config.exclude, file.strip_prefix(root).unwrap_or(file)));

    let mut deps = ProjectDependencies::default();
    for file in files {
        deps.uses_cuda |= Lang::of(&file) == Some(Lang::Cuda);
        if let (Ok(text), Some(parent)) = (fs::read_to_string(&file), file.parent()) {
            for token in include_tokens(&text) {
                let (name, quoted) = include_target(&token);
                if !token.starts_with('#') && !(quoted && parent.join(name).is_file()) {
                    deps.headers.insert(name.to_owned());
                }
            }
        }
    }

    // Only quoted includes depend on the including file's directory.
    // Check shared search paths once per distinct remaining header.
    let mut local = vec![root.join(LIBS_DIR), thirdparty];
    local.extend(vendors.iter().map(|dir| thirdparty_include_root(dir)));
    deps.headers
        .retain(|name| !local.iter().any(|dir| dir.join(name).is_file()));
    deps
}

pub const MPI_PACKAGES: &[&str] = &["ompi-c", "ompi", "ompi-cxx", "mpich", "mpi"];

fn include_operand_end(prefix: &str, text: &str) -> Option<usize> {
    let end = match text.as_bytes().first()? {
        b'"' => '"',
        b'<' => '>',
        _ => return None,
    };
    let prefix = directive(prefix.rsplit('\n').next()?)?.trim_end();
    if prefix != "include" {
        return None;
    }
    text.lines().next()?.get(1..)?.find(end).map(|i| i + 2)
}

fn in_number(prefix: &str) -> bool {
    prefix
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '\''))
        .last()
        .is_some_and(|c| c.is_ascii_digit())
}

/// Preserve newlines and quoted import operands while masking other literals.
pub fn mask_comments_and_literals(text: &str) -> String {
    mask_source(text, false)
}

fn mask_source(mut text: &str, keep_includes: bool) -> String {
    let mut output = String::with_capacity(text.len());
    while !text.is_empty() {
        if keep_includes && let Some(end) = include_operand_end(&output, text) {
            output.push_str(&text[..end]);
            text = &text[end..];
            continue;
        }
        let comment = text.starts_with("//") || text.starts_with("/*");
        let end = if text.starts_with("//") {
            text.find('\n').unwrap_or(text.len())
        } else if let Some(rest) = text.strip_prefix("/*") {
            rest.find("*/").map_or(text.len(), |n| n + 4)
        } else if let Some(rest) = text.strip_prefix("R\"")
            && let Some((delimiter, body)) = rest.split_once('(')
            && delimiter.len() <= 16
            && !delimiter.contains(char::is_whitespace)
        {
            let closing = format!("){delimiter}\"");
            body.find(&closing)
                .map_or(text.len(), |i| 3 + delimiter.len() + i + closing.len())
        } else if text.starts_with('"') || (text.starts_with('\'') && !in_number(&output)) {
            let quote = text.as_bytes()[0];
            let mut escaped = false;
            let mut bytes = text.bytes().enumerate().skip(1);
            bytes
                .find_map(|(i, byte)| {
                    let closes = !escaped && byte == quote;
                    escaped = !escaped && byte == b'\\';
                    closes.then_some(i + 1)
                })
                .unwrap_or(text.len())
        } else {
            let ch = text.chars().next().unwrap();
            output.push(ch);
            text = &text[ch.len_utf8()..];
            continue;
        };
        let follows_import = output
            .trim_end()
            .strip_suffix("import")
            .is_some_and(|before| !before.ends_with(|c: char| c.is_alphanumeric() || c == '_'));
        if text.starts_with('"') && follows_import {
            output.push_str(&text[..end]);
        } else {
            output.push(if comment { ' ' } else { '@' });
            output.extend(text[..end].chars().filter(|&c| c == '\n'));
        }
        text = &text[end..];
    }
    output
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn dependency_discovery_resolves_quoted_headers_before_deduplication() {
        let project = tempfile::tempdir().unwrap();
        let libs = project.path().join(LIBS_DIR);
        for dir in ["one", "two"] {
            fs::create_dir_all(libs.join(dir)).unwrap();
            fs::write(
                libs.join(dir).join("main.c"),
                "#include \"local.h\"\n#include <common.h>\n",
            )
            .unwrap();
        }
        fs::write(libs.join("common.h"), "").unwrap();
        fs::write(libs.join("one/local.h"), "").unwrap();
        let scan = || {
            project_dependencies(
                project.path(),
                &ExecutableSelection::ALL,
                &Configuration::default(),
            )
        };
        assert_eq!(scan().headers, BTreeSet::from(["local.h".into()]));
        fs::write(libs.join("two/local.h"), "").unwrap();
        assert!(scan().headers.is_empty());
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn dependency_discovery_uses_the_test_name_filter() {
        let project = tempfile::tempdir().unwrap();
        let tests = project.path().join(crate::layout::TESTS_DIR);
        fs::create_dir_all(tests.join("score_group")).unwrap();
        fs::write(tests.join("score_group/main.c"), "#include <group.h>\n").unwrap();
        fs::write(tests.join("first_score.c"), "#include <first.h>\n").unwrap();
        fs::write(tests.join("other.cu"), "#include <cuda_runtime.h>\n").unwrap();
        let selection = ExecutableSelection {
            tests: true,
            filter: NameFilter::Contains("score".into()),
            ..Default::default()
        };
        let deps = project_dependencies(project.path(), &selection, &Configuration::default());
        assert_eq!(
            deps.headers,
            BTreeSet::from(["first.h".into(), "group.h".into()])
        );
        assert!(!deps.uses_cuda);
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn dependency_discovery_skips_vendored_examples() {
        let project = tempfile::tempdir().unwrap();
        let vendor = project.path().join(THIRDPARTY_DIR).join("vendor");
        fs::create_dir_all(vendor.join("examples")).unwrap();
        fs::write(
            vendor.join("examples/demo.cu"),
            "#include <cuda_runtime.h>\n",
        )
        .unwrap();
        fs::create_dir_all(vendor.join("src")).unwrap();
        fs::write(
            vendor.join("src/vendor.c"),
            "#include <vendor_dependency.h>\n",
        )
        .unwrap();
        let executables = ExecutableSelection::ALL;

        let scan = || project_dependencies(project.path(), &executables, &Configuration::default());
        let deps = scan();
        assert!(!deps.uses_cuda);
        assert_eq!(deps.headers, BTreeSet::from(["vendor_dependency.h".into()]));
        fs::write(vendor.join("src/required.cu"), "").unwrap();
        assert!(scan().uses_cuda);
    }

    use super::*;

    #[test]
    fn parses_include_lines() {
        let text = "#include <vector>\n  #  include \"a/b.hpp\" // x\n#define X\n#include MACRO\n";
        assert_eq!(includes(text), vec!["vector", "a/b.hpp", MACRO_INCLUDE]);
    }

    #[test]
    fn reports_openmp_pragmas() {
        let text =
            "#include <cstdio>\n  #pragma omp parallel for\n#pragma once\n# pragma  omp simd\n";
        assert_eq!(includes(text), vec!["cstdio", OPENMP_PRAGMA]);
        assert!(includes("#pragma once\n").is_empty());
    }

    #[test]
    fn skips_blocks_for_other_platforms() {
        let text = "#ifndef GUARD_H\n#define GUARD_H\n#ifdef _WIN32\n#include <windows.h>\n\
                    #elif defined(__APPLE__)\n#include <mach/mach.h>\n#else\n#include <unistd.h>\n\
                    #endif\n#if 0\n#include \"old.hpp\"\n#endif\n#if defined(HAVE_X)\n#include <x.h>\n\
                    #endif\n#include CONFIG_HEADER\n#endif\n";
        assert_eq!(includes(text), vec!["unistd.h", "x.h", MACRO_INCLUDE]);
    }

    #[test]
    fn ignores_directives_and_entry_points_inside_comments_or_literals() {
        let text = r#"
/*
#include <mpi.h>
#pragma omp parallel
Q_OBJECT
int main() {}
*/
const char* description = R"example(
#include <omp.h>
#if 0
)example";
/* a comment */ #include /* another */ "real.hpp"
#include <dir//nested.hpp>
#if 0 /* an inactive block */
#include "disabled.hpp"
#endif
"#;
        assert_eq!(includes(text), vec!["real.hpp", "dir//nested.hpp"]);
    }

    #[test]
    fn matches_directive_names_as_tokens() {
        let text = "#include_next <vector>\n#pragma ompx parallel\n#include<actual.h>\n";
        assert_eq!(includes(text), vec!["actual.h"]);
    }

    #[test]
    fn splices_continued_includes_and_line_comments() {
        let text = concat!(
            "#include \\\r\n",
            "  \"project.hpp\"\n",
            "// example \\\n",
            "#include <mpi.h>\n",
        );
        assert_eq!(includes(text), ["project.hpp"]);
    }

    #[test]
    fn reports_main() {
        assert_eq!(
            includes("int main(int argc, char** argv)\n{"),
            [DEFINES_MAIN]
        );
        assert_eq!(includes("int main (void) {"), [DEFINES_MAIN]);
        assert_eq!(includes("static int\nmain (int argc)\n"), [DEFINES_MAIN]);
        assert!(includes("int mainloop(void);\n// int main()\n").is_empty());
    }

    #[test]
    fn reports_qt_meta_objects() {
        let text = "#include <QObject>\nclass A : public QObject {\n    Q_OBJECT\n};\n";
        assert_eq!(includes(text), vec!["QObject", MOC_MARKER]);
    }

    #[test]
    fn language_by_extension() {
        assert_eq!(Lang::of(Path::new("a.c")), Some(Lang::C));
        assert_eq!(Lang::of(Path::new("a.cc")), Some(Lang::Cpp));
        assert_eq!(Lang::of(Path::new("a.hpp")), None);
    }

    #[test]
    fn detects_meta_object_macros() {
        assert!(needs_moc("    Q_OBJECT"));
        assert!(needs_moc("Q_GADGET"));
        assert!(needs_moc("  Q_NAMESPACE_EXPORT(X)"));
        assert!(!needs_moc("// Q_OBJECT"));
        assert!(!needs_moc("class A : public QObject {"));
    }
}
