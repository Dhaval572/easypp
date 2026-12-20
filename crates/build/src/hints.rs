//! Plain-language help for the compiler and linker errors beginners meet most.
//!
//! The compiler's message stays as it is; these are extra `help:` lines
//! computed from what easypp knows about the project.

use crate::project::{BuildInputs, Project};
use easypp_core::{
    layout::{BIN_DIR, LIBS_DIR, TESTS_DIR, THIRDPARTY_DIR, walk_all},
    source::is_header,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Help for `fatal error: 'x' file not found`.
pub fn compile(project: &Project, output: &str) -> Vec<String> {
    let missing: BTreeSet<String> = output
        .lines()
        .filter_map(|line| {
            let line = without_color(line);
            let (_, rest) = line.split_once("fatal error: ")?;
            let name = if let Some((name, _)) = rest.split_once(": No such file or directory") {
                name
            } else {
                rest.strip_prefix('\'')?.split_once("' file not found")?.0
            };
            Some(name.to_string())
        })
        .collect();
    missing
        .iter()
        .map(|name| missing_header(project, name))
        .collect()
}

fn without_color(line: &str) -> String {
    let mut parts = line.split('\x1b');
    let mut clean = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let text = part
            .strip_prefix('[')
            .and_then(|code| code.split_once('m'))
            .filter(|(code, _)| {
                code.bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b';')
            })
            .map_or(part, |(_, text)| text);
        clean.push_str(text);
    }
    clean
}

fn missing_header(project: &Project, name: &str) -> String {
    if let Some(lib) = project.libs.values().find(|l| l.dir.join(name).is_file()) {
        return format!(
            "'{name}' is in library '{}'; include it with its folder: #include \"{}/{name}\"",
            lib.name, lib.name
        );
    }
    // A bare class header can live under any Qt 5 module.
    let qt = Path::new("/usr/include/qt");
    if qt.join(name).exists()
        || fs::read_dir(qt).is_ok_and(|mut entries| {
            entries.any(|e| e.is_ok_and(|module| module.path().join(name).exists()))
        })
    {
        return format!("'{name}' is a Qt 5 header; easypp supports Qt 6 only");
    }
    // Distributions rarely package Unity, so a package search finds nothing.
    if name == crate::unity::HEADER {
        return "'unity.h' is the Unity test framework, which distributions rarely package. \
                Declare it in easypp.conf under [dependencies] as \
                `unity = { git = \"https://github.com/ThrowTheSwitch/Unity.git\", tag = \"v2.7.0\", files = [\"src\", \"LICENSE.txt\"] }`, \
                or write #include <unity/unity.h> if Unity is installed from source."
            .into();
    }
    format!(
        "'{name}' is not part of the project. If it belongs to a library, install its \
         development package{}. Run `easypp info --check` to check project dependencies.",
        package_search(name)
    )
}

/// How to find the package that ships a file, on this distribution.
fn package_search(name: &str) -> String {
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/_.+-".contains(&byte))
        || name.starts_with('-')
    {
        return String::new();
    }
    let os = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let ids: Vec<&str> = os
        .lines()
        .filter_map(|l| l.strip_prefix("ID=").or_else(|| l.strip_prefix("ID_LIKE=")))
        .flat_map(|v| v.trim_matches('"').split_whitespace())
        .collect();
    let file = name.rsplit('/').next().unwrap_or(name);
    let command = if ids.contains(&"arch") {
        format!("pacman -F {file}")
    } else if ids.iter().any(|id| *id == "debian" || *id == "ubuntu") {
        format!("apt-file search {name}")
    } else if ids.iter().any(|id| *id == "fedora" || *id == "rhel") {
        format!("dnf provides '*/{name}'")
    } else if ids.iter().any(|id| id.contains("suse")) {
        format!("zypper search --provides --file-list {file}")
    } else {
        return String::new();
    };
    format!(". To find the package, try `{command}`")
}

/// Help for `undefined reference to ...` (GNU ld) and `undefined symbol: ...` (lld).
pub fn link(project: &Project, build: &BuildInputs, output: &str, verbose: bool) -> Vec<String> {
    let symbols: BTreeSet<String> = output
        .lines()
        .filter_map(|line| {
            let line = without_color(line);
            if let Some((_, rest)) = line.split_once("undefined reference to `") {
                return rest.rsplit_once('\'').map(|(name, _)| name.to_owned());
            }
            line.split_once("undefined symbol: ")
                .map(|(_, name)| name.trim().to_owned())
        })
        .collect();
    if symbols.is_empty() {
        return Vec::new();
    }
    let sources = project_files(project);
    let mut hints: Vec<_> = symbols
        .iter()
        .take(5)
        .map(|symbol| undefined(symbol, &sources))
        .collect();
    let mut inferred = BTreeSet::new();
    let mut without_library = BTreeSet::new();
    for (header, dependency) in project
        .linked_inputs(build)
        .flat_map(|inputs| &inputs.header_libraries)
    {
        if let Some(dependency) = dependency {
            inferred.insert(format!("<{header}> → {}", dependency.label()));
        } else {
            without_library.insert(format!("<{header}>"));
        }
    }
    let summary = |items: BTreeSet<String>| {
        let suffix = if items.len() > 6 { ", …" } else { "" };
        items.into_iter().take(6).collect::<Vec<_>>().join(", ") + suffix
    };
    if inferred.is_empty() {
        hints.push("easypp inferred no system libraries from this target's headers.".into());
    } else {
        hints.push(format!(
            "System libraries inferred for this target: {}.",
            summary(inferred)
        ));
    }
    if !without_library.is_empty() {
        hints.push(format!("Headers found without an inferred library: {}. These may be header-only or supplied by the compiler runtime.", summary(without_library)));
    }
    if !build.libs.is_empty() {
        hints.push(format!(
            "Project libraries selected for this target: {}.",
            build.libs.join(", ")
        ));
    }
    if !verbose {
        hints.push("Rerun the same command with `--verbose` to see the linker command.".into());
    }
    hints
}

fn undefined(symbol: &str, files: &[(PathBuf, String)]) -> String {
    if symbol == "main" {
        return "there is no main() function: every file in src/bin/ and src/tests/ \
                (or every folder there) is a program and needs one"
            .into();
    }
    if let Some(class) = symbol
        .strip_prefix("vtable for ")
        .or_else(|| symbol.strip_prefix("typeinfo for "))
    {
        return format!(
            "'{class}' has a virtual function that is declared but never defined; \
             define it (often the first one declared in the class) in a .cpp file"
        );
    }

    let name = base_name(symbol);

    // C++ looking for a C function: the C++ name has parameter types, the C
    // definition does not. Classic when a C header lacks extern "C".
    if symbol.contains('(')
        && let Some((file, _)) = files
            .iter()
            .find(|(p, text)| p.extension().is_some_and(|e| e == "c") && defines(text, &name))
    {
        return format!(
            "`{name}` is defined in C ({}), but C++ code calls it as a C++ function: \
             wrap its declaration in the header in `extern \"C\" {{ ... }}` \
             (inside `#ifdef __cplusplus`)",
            file.display()
        );
    }

    // A member of a class declared in the project (in a header or a .cpp).
    if let Some(class) = class_name(symbol)
        && let Some((file, _)) = files.iter().find(|(_, text)| declares_class(text, class))
    {
        let file = file.display();
        let defined = files
            .iter()
            .any(|(p, text)| !is_header(p) && text.contains(&format!("{class}::{name}")));
        return if name.starts_with('~') {
            format!(
                "the destructor of '{class}' (declared in {file}) is never defined: \
                     write `{class}::{name}() {{ }}` in a .cpp file, or declare it \
                     `= default` in the class"
            )
        } else if defined {
            format!(
                "`{symbol}` is needed, and a .cpp file defines {class}::{name}, but not \
                     with exactly these parameter types or qualifiers (const, ...); make the \
                     definition match the declaration in {file}"
            )
        } else {
            format!(
                "`{symbol}` is declared in class '{class}' ({file}) but never defined: \
                     write `{class}::{name}(...) {{ ... }}` in a .cpp file"
            )
        };
    }

    let declared: Vec<&Path> = files
        .iter()
        .filter(|(p, text)| is_header(p) && mentions(text, &name))
        .map(|(p, _)| p.as_path())
        .collect();
    let defined: Vec<&Path> = files
        .iter()
        .filter(|(p, text)| !is_header(p) && defines(text, &name))
        .map(|(p, _)| p.as_path())
        .collect();
    let list = |paths: &[&Path]| {
        paths
            .iter()
            .take(2)
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };

    match (declared.is_empty(), defined.is_empty()) {
        (false, true) => format!(
            "`{symbol}` is declared in {} but no .cpp file defines it: write its body \
             in a .cpp file of the same library",
            list(&declared)
        ),
        (_, false) => format!(
            "`{symbol}` is needed, and {} defines something called '{name}', but not with \
             exactly this name, namespace and parameter types; make the definition match \
             the declaration",
            list(&defined)
        ),
        (true, true) => format!(
            "`{symbol}` has no matching declaration or definition in the project sources. \
             If it belongs to a library, include that library's header and check the \
             libraries selected for this target"
        ),
    }
}

/// `ns::Class::method(int, int) const` -> `method`; `operator<<` stays as is.
fn base_name(symbol: &str) -> String {
    let without_args = symbol.split('(').next().unwrap_or(symbol);
    if without_args.contains("operator") {
        return without_args
            .rsplit("::")
            .next()
            .unwrap_or(without_args)
            .trim()
            .to_string();
    }
    // Drop template arguments, which may themselves contain `::`.
    let mut plain = String::new();
    let mut depth = 0;
    for c in without_args.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    plain
        .rsplit("::")
        .next()
        .unwrap_or(&plain)
        .trim()
        .to_string()
}

/// `ns::Shape::area() const` -> `Shape`; `twice(int)` -> None.
fn class_name(symbol: &str) -> Option<&str> {
    let owner = symbol.split('(').next()?.rsplit("::").nth(1)?;
    let class = owner.trim().split('<').next()?;
    (!class.is_empty()).then_some(class)
}

/// `class Shape` or `struct Shape` followed by a body or a base list.
fn declares_class(text: &str, class: &str) -> bool {
    ["class ", "struct "].iter().any(|keyword| {
        text.match_indices(&format!("{keyword}{class}"))
            .any(|(i, m)| {
                let after = text[i + m.len()..].trim_start();
                after.starts_with('{') || after.starts_with(':') || after.starts_with("final")
            })
    })
}

fn parameter_lists<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    text.match_indices(name).filter_map(move |(i, _)| {
        if text[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
            return None;
        }
        text[i + name.len()..].trim_start().strip_prefix('(')
    })
}

fn mentions(text: &str, name: &str) -> bool {
    parameter_lists(text, name).next().is_some()
}

/// `name(...) {` somewhere: a definition rather than a call.
fn defines(text: &str, name: &str) -> bool {
    parameter_lists(text, name).any(|open| {
        let Some((_, tail)) = open.split_once(')') else {
            return false;
        };
        let tail = tail.trim_start();
        ["{", "const", "noexcept", "override", ":"]
            .iter()
            .any(|prefix| tail.starts_with(prefix))
    })
}

/// The project's files, third-party included, with their text.
fn project_files(project: &Project) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    for dir in [LIBS_DIR, BIN_DIR, TESTS_DIR, THIRDPARTY_DIR] {
        walk_all(&project.root.join(dir), |path, _| {
            if let Ok(text) = fs::read_to_string(&path) {
                let shown = path
                    .strip_prefix(&project.root)
                    .unwrap_or(&path)
                    .to_path_buf();
                out.push((shown, text));
            }
        });
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_missing_unity_at_a_source_dependency() {
        let help = missing_header(&Project::default(), "unity.h");
        assert!(help.contains("ThrowTheSwitch/Unity.git"), "{help}");
        assert!(help.contains("<unity/unity.h>"), "{help}");
    }

    #[test]
    fn extracts_base_names() {
        assert_eq!(base_name("blockfall::line_score(int, int)"), "line_score");
        assert_eq!(base_name("Foo::bar() const"), "bar");
        assert_eq!(base_name("std::vector<int>::size()"), "size");
        assert_eq!(base_name("twice"), "twice");
        assert_eq!(base_name("ns::Box<std::pair<int, int>>::get()"), "get");
    }

    #[test]
    fn tells_declarations_from_definitions() {
        let header = "int twice(int x);\n";
        let source = "int twice(long x)\n{\n    return 2 * x;\n}\n";
        let call = "int y = twice(3);\n";
        assert!(mentions(header, "twice"));
        assert!(!defines(header, "twice"));
        assert!(defines(source, "twice"));
        assert!(!defines(call, "twice"));
        assert!(!mentions("int thrice(int);", "twice"));
    }

    #[test]
    fn explains_undefined_symbols() {
        let files = vec![
            (
                PathBuf::from("src/libs/m/m.hpp"),
                "int twice(int);\nint half(int);\n".to_string(),
            ),
            (
                PathBuf::from("src/libs/m/m.cpp"),
                "int half(long x) { return x / 2; }\n".to_string(),
            ),
        ];
        assert!(undefined("twice(int)", &files).contains("no .cpp file defines it"));
        assert!(undefined("half(int)", &files).contains("not with exactly this name"));
        assert!(undefined("compress2", &files).contains("no matching declaration or definition"));
        assert!(undefined("main", &files).contains("no main() function"));
        let c_files = vec![(
            PathBuf::from("src/thirdparty/z/z.c"),
            "int zsum(int a)\n{ return a; }\n".to_string(),
        )];
        assert!(undefined("zsum(int)", &c_files).contains("extern \"C\""));
        assert!(undefined("vtable for Shape", &files).contains("virtual function"));

        let classes = vec![(
            PathBuf::from("src/bin/shapes.cpp"),
            "struct Shape {\n    virtual ~Shape();\n    double area() const;\n};\n".to_string(),
        )];
        assert!(undefined("Shape::~Shape()", &classes).contains("destructor of 'Shape'"));
        assert!(undefined("Shape::area() const", &classes).contains("declared in class 'Shape'"));
        assert_eq!(class_name("ns::Shape::area() const"), Some("Shape"));
        assert_eq!(class_name("twice(int)"), None);
    }
}
