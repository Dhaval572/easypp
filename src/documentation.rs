//! Documentation generators run under the project lock, without provisioning or compilation.
use easypp_core::{
    generated,
    layout::{BIN_DIR, BUILD_DIR, FIRMWARE_DIR, KERNEL_DIR, LIBS_DIR, TESTS_DIR, is_hidden},
    options::Options,
    process, project_config, ui,
};
use std::fs;
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::process::Command;

fn tool(names: &[&str]) -> io::Result<PathBuf> {
    names
        .iter()
        .find_map(|name| process::executable_in_path(name))
        .ok_or_else(|| Error::other(format!("cannot find {} on PATH", names.join(" or "))))
}

fn run(root: &Path, cmd: &mut Command) -> io::Result<()> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    ui::status("Documenting", &name);
    let status = cmd
        .current_dir(root)
        .status()
        .map_err(|e| Error::other(format!("cannot run {name} ({e})")))?;
    if !status.success() {
        return Err(Error::other(format!("{name} exited with {status}")));
    }
    Ok(())
}

// Let Doxygen select file types, but resolve Easypp's patterns with the
// same path and ancestor semantics as a build. Never traverse linked folders.
fn default_inputs(root: &Path, tests: bool) -> io::Result<String> {
    if root.join("src").is_symlink() {
        return Err(Error::other("cannot document a linked src directory"));
    }
    let inputs = [BIN_DIR, LIBS_DIR, TESTS_DIR, KERNEL_DIR, FIRMWARE_DIR]
        .into_iter()
        .filter(|dir| !tests || *dir == TESTS_DIR)
        .filter(|dir| root.join(dir).is_dir() && !root.join(dir).is_symlink())
        .collect::<Vec<_>>();
    if inputs.is_empty() {
        return Err(Error::other(if tests {
            "no src/tests directory to document"
        } else {
            "no project source directories to document"
        }));
    }
    let mut settings = format!("INPUT = {}\n", inputs.join(" "));
    if tests {
        settings
            .push_str("EXTRACT_PRIVATE = YES\nEXTRACT_STATIC = YES\nEXTRACT_ANON_NSPACES = YES\n");
    }
    let rules = project_config::read(root).map_err(Error::other)?.exclude;
    if rules.is_empty() {
        return Ok(settings);
    }
    let mut pending = inputs
        .into_iter()
        .map(|dir| root.join(dir))
        .collect::<Vec<_>>();
    while let Some(path) = pending.pop() {
        let relative = path.strip_prefix(root).unwrap();
        if project_config::excluded(&rules, relative) {
            let name = relative
                .to_str()
                .ok_or_else(|| Error::other("Doxygen paths must be UTF-8"))?;
            if name.contains(['"', '\r', '\n'])
                || name.contains("$(")
                || (cfg!(unix) && name.contains('\\'))
            {
                return Err(Error::other(format!(
                    "cannot encode excluded path {name:?} in a Doxyfile"
                )));
            }
            settings.push_str(&format!("EXCLUDE += \"{}\"\n", name.replace('\\', "/")));
        } else if path.is_dir() {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if !is_hidden(&entry.file_name()) && !entry.file_type()?.is_symlink() {
                    pending.push(entry.path());
                }
            }
        }
    }
    Ok(settings)
}

#[derive(PartialEq)]
enum Output {
    Api,
    Tests,
    Xml,
}

fn doxygen(
    mut cmd: Command,
    root: &Path,
    stage: &Path,
    config: Option<&Path>,
    output: Output,
) -> io::Result<()> {
    let mut settings = if let Some(path) = config {
        cmd.env("EASYPP_DOXYFILE", path);
        "@INCLUDE = \"$(EASYPP_DOXYFILE)\"\n".to_owned()
    } else {
        cmd.env("EASYPP_PROJECT", root.file_name().unwrap_or_default());
        format!(
            "PROJECT_NAME = \"$(EASYPP_PROJECT)\"\n{}\
             RECURSIVE = YES\nEXCLUDE_SYMLINKS = YES\nEXCLUDE_PATTERNS = .*\nEXTRACT_ALL = YES\n\
             FILE_PATTERNS += *.cu *.cuh *.inc *.inl *.ipp *.tcc *.tpp\n\
             EXTENSION_MAPPING += cu=C++ cuh=C++ inc=C++ inl=C++ ipp=C++ tcc=C++ tpp=C++\n\
             QUIET = YES\nHAVE_DOT = NO\nGENERATE_LATEX = NO\n",
            default_inputs(root, output == Output::Tests)?
        )
    };
    // Use a generated, project-relative path so checkout names are never config syntax.
    let directory = stage
        .strip_prefix(root)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    settings.push_str(&format!(
        "OUTPUT_DIRECTORY = {directory}\nGENERATE_XML = YES\nXML_OUTPUT = xml\n\
         GENERATE_HTML = {}\nHTML_OUTPUT = html\n",
        if output == Output::Xml { "NO" } else { "YES" }
    ));
    let file = stage.join("Doxyfile");
    fs::write(&file, settings)?;
    run(root, cmd.arg(&file))?;
    fs::remove_file(file)?;
    // Doxygen can exit successfully and write an empty site for missing inputs.
    let index = generated::read_text(&stage.join("xml/index.xml"))
        .map_err(|e| Error::other(format!("cannot read Doxygen XML index: {e}")))?;
    if !index.contains("<compound ") {
        return Err(Error::other(
            "Doxygen found nothing to document. Check the source files and Doxygen input settings.",
        ));
    }
    Ok(())
}

enum Generator<'a> {
    Doxygen(PathBuf, Option<&'a Path>),
    MrDocs(PathBuf, &'a Path),
    Qdoc(PathBuf, &'a Path),
    Sphinx {
        builder: PathBuf,
        extractor: PathBuf,
        source: &'a Path,
    },
}

fn select(config: Option<&Path>) -> io::Result<Generator<'_>> {
    match config {
        Some(file) if !file.is_file() => Err(Error::other(format!(
            "cannot find documentation configuration {}",
            file.display()
        ))),
        Some(file)
            if matches!(
                file.file_name().and_then(|n| n.to_str()),
                Some("mrdocs.yml" | "mrdocs.yaml")
            ) =>
        {
            Ok(Generator::MrDocs(tool(&["mrdocs"])?, file))
        }
        Some(file) if file.extension().is_some_and(|ext| ext == "qdocconf") => {
            Ok(Generator::Qdoc(tool(&["qdoc6", "qdoc"])?, file))
        }
        Some(file) if file.file_name().is_some_and(|name| name == "conf.py") => {
            Ok(Generator::Sphinx {
                builder: tool(&["sphinx-build"])?,
                extractor: tool(&["doxygen"])?,
                source: file.parent().unwrap(),
            })
        }
        Some(file) if !file.file_name().is_some_and(|name| name == "Doxyfile") => Err(
            Error::other("expected Doxyfile, mrdocs.yml, mrdocs.yaml, *.qdocconf or conf.py"),
        ),
        config => Ok(Generator::Doxygen(tool(&["doxygen"])?, config)),
    }
}

fn is_page(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
}

// Single-page MrDocs writes reference.html. Other generators may use custom names.
fn html_start(html: &Path) -> io::Result<&'static str> {
    if generated::directory_exists(html)? {
        for start in ["index.html", "reference.html"] {
            if is_page(&html.join(start)) {
                return Ok(start);
            }
        }
        for entry in fs::read_dir(html)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "html") && is_page(&path) {
                return Ok("");
            }
        }
    }
    Err(Error::other(
        "no HTML pages generated. Check the documentation inputs and output format",
    ))
}

pub fn generate(opts: &Options, root: &Path, config: Option<&Path>, tests: bool) -> io::Result<()> {
    let config = config.map(std::path::absolute).transpose()?;
    let generator = select(config.as_deref())?;
    let build = root.join(BUILD_DIR);
    generated::ensure_ignored_directory(&build)?;
    let name = if tests { "doc-tests" } else { "doc" };
    let dest = build.join(name);
    let previous = generated::directory_exists(&dest)?;
    if previous && let Some(file) = config.as_deref() {
        let output = dest.canonicalize()?;
        // Replacing the site must preserve both a config symlink and its target.
        if file.parent().unwrap().canonicalize()?.starts_with(&output)
            || file.canonicalize()?.starts_with(&output)
        {
            return Err(Error::other(format!(
                "{} would be removed when replacing {BUILD_DIR}/{name}. Move the documentation configuration outside the output directory.",
                file.display()
            )));
        }
    }
    let scratch = tempfile::tempdir_in(&build)?;
    let stage = scratch.path().join("doc");
    let html = stage.join("html");
    fs::create_dir_all(&html)?;
    match generator {
        Generator::MrDocs(tool, config) => {
            // Keep paths relative to the original config. Reject partial and empty
            // extractions before replacing the previous reference.
            run(
                root,
                opts.build_command(tool)
                    .arg("--config")
                    .arg(config)
                    .args([
                        "--generator=html",
                        "--error-on-empty-corpus",
                        "--ignore-map-errors=false",
                    ])
                    .arg("--output")
                    .arg(&html),
            )?;
        }
        Generator::Qdoc(tool, config) => {
            // QDoc needs both the switch and a limit. Include the project's
            // config last to preserve relative paths and explicit overrides.
            let wrapper = scratch.path().join("easypp.qdocconf");
            fs::write(&wrapper, "warninglimit = 0\ninclude($EASYPP_QDOCCONF)\n")?;
            run(
                root,
                opts.build_command(tool)
                    .env("QDOC_ENABLE_WARNINGLIMIT", "1")
                    .env("EASYPP_QDOCCONF", config)
                    .arg("--outputdir")
                    .arg(&html)
                    .arg(wrapper),
            )?;
        }
        Generator::Sphinx {
            builder,
            extractor,
            source,
        } => {
            doxygen(
                opts.build_command(extractor),
                root,
                &stage,
                None,
                Output::Xml,
            )?;
            run(
                root,
                opts.build_command(builder)
                    .env("EASYPP_DOXYGEN_XML", stage.join("xml"))
                    // Breathe reports missing C++ declarations as Sphinx warnings.
                    .args(["-W", "-b", "html", "-d"])
                    .arg(scratch.path().join("doctrees"))
                    .arg(source)
                    .arg(&html),
            )?;
        }
        Generator::Doxygen(tool, config) => {
            let output = if tests { Output::Tests } else { Output::Api };
            doxygen(opts.build_command(tool), root, &stage, config, output)?
        }
    }
    let start = html_start(&html)?;
    let files = config.is_none() && is_page(&html.join("files.html"));
    // A failed generator must leave the last successful site intact.
    let backup = scratch.path().join("previous");
    if previous {
        fs::rename(&dest, &backup)?;
    }
    if let Err(e) = fs::rename(stage, &dest) {
        if previous && fs::rename(&backup, &dest).is_err() {
            let saved = scratch.keep();
            return Err(Error::other(format!(
                "{e}. Previous docs saved in {}",
                saved.display()
            )));
        }
        return Err(e);
    }
    let site = format!("{BUILD_DIR}/{name}/html");
    ui::status("Generated", &format!("{site}/{start}"));
    if files {
        ui::status("Files", &format!("{site}/files.html"));
    }
    Ok(())
}
