use crate::codegen::{Plan, Role, Stage, Step, Tool};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Input {
    source: PathBuf,
    locale: String,
    catalog: String,
}

impl Input {
    pub(crate) fn needs_conversion(&self) -> bool {
        self.source.extension().is_some_and(|ext| ext == "po")
    }

    pub fn source(&self) -> &Path {
        &self.source
    }
}

pub(crate) fn discover(base: &Path, files: &[PathBuf]) -> Result<Vec<Input>, String> {
    let dir = base.join("i18n");
    let mut inputs = Vec::new();
    let mut seen = BTreeSet::new();
    for source in files {
        if !matches!(
            source.extension().and_then(|ext| ext.to_str()),
            Some("po" | "ts")
        ) {
            continue;
        }
        let Ok(path) = source.strip_prefix(&dir) else {
            continue;
        };
        let mut parts = path.components();
        let (Some(locale), Some(_), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!(
                "{} should be in i18n/<locale>/<catalog>.po or .ts",
                source.display()
            ));
        };
        let locale = locale.as_os_str().to_string_lossy().replace('-', "_");
        let catalog = path.file_stem().unwrap().to_string_lossy();
        let valid = |name: &str| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'@'))
        };
        if !valid(&locale) || !valid(&catalog) {
            return Err(format!(
                "{} has an invalid Qt catalog or locale name",
                source.display()
            ));
        }
        if !seen.insert((locale.clone(), catalog.to_string())) {
            return Err(format!(
                "{} duplicates Qt catalog {catalog} for {locale}",
                source.display()
            ));
        }
        inputs.push(Input {
            source: source.clone(),
            locale,
            catalog: catalog.into_owned(),
        });
    }
    Ok(inputs)
}

/// Compile catalogs, and write the resource manifest that embeds them and the
/// startup code that loads them.
pub fn plan<P: AsRef<Path>>(
    plan: &mut Plan,
    inputs: &[Input],
    output: &Path,
    name: String,
    tool_path: impl Fn(Tool) -> P,
    source_path: impl Fn(&Path) -> PathBuf,
) {
    let gen_dir = output.parent().unwrap();
    let mut domains = BTreeSet::new();
    let mut catalogs = Vec::new();
    let mut contents = String::from("<RCC><qresource prefix=\"/i18n\">\n");
    for input in inputs {
        let source = source_path(&input.source);
        let relative = format!("{}/{}.qm", input.locale, input.catalog);
        let qm = gen_dir.join("translations").join(&relative);
        let ts = if input.needs_conversion() {
            let ts = qm.with_extension("ts");
            plan.push(
                Step::new("lconvert", tool_path(Tool::LConvert).as_ref(), &source, &ts)
                    .arg("-i")
                    .arg(&source)
                    .arg("-o")
                    .arg(&ts)
                    .arg("-target-language")
                    .arg(&input.locale),
            );
            ts
        } else {
            source.clone()
        };
        plan.push(
            Step::new("lrelease", tool_path(Tool::LRelease).as_ref(), &source, &qm)
                .stage(Stage::Generate)
                .dependencies([ts.clone()])
                .args(["-silent", "-nounfinished", "-removeidentical"])
                .arg(&ts)
                .arg("-qm")
                .arg(&qm),
        );
        let _ = writeln!(
            contents,
            "  <file alias=\"{relative}\">translations/{relative}</file>"
        );
        catalogs.push(qm);
        domains.insert(&input.catalog);
    }
    contents.push_str("</qresource></RCC>\n");
    let manifest = gen_dir.join("easypp_translations.qrc");
    plan.write(manifest.clone(), contents, Role::Other);

    let loader = gen_dir.join("easypp_translation_loader.cpp");
    let domains = domains
        .into_iter()
        .map(|domain| format!("QStringLiteral(\"{domain}\")"))
        .collect::<Vec<_>>()
        .join(", ");
    let source = include_str!("translation_loader.cpp.in").replace("@CATALOGS@", &domains);
    // Startup functions in static archives are otherwise discarded when they
    // do not supply a referenced symbol, just like rcc registration objects.
    plan.write(loader, source, Role::Resource);
    plan.push(
        super::rcc_step(
            tool_path(Tool::Rcc).as_ref(),
            "rcc (translations)",
            name,
            &manifest,
            output,
            catalogs,
        )
        .stage(Stage::Bundle),
    );
}
