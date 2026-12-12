use super::{Plan, QtTools};
use crate::codegen::Step;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(super) struct Input {
    source: PathBuf,
    locale: String,
    catalog: String,
}

impl Input {
    pub(super) fn needs_conversion(&self) -> bool {
        self.source.extension().is_some_and(|ext| ext == "po")
    }
}

pub(super) fn discover(base: &Path, files: &[PathBuf]) -> Result<Vec<Input>, String> {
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

pub(super) struct Bundle {
    pub manifest: PathBuf,
    pub catalogs: Vec<PathBuf>,
}

pub(super) fn plan(tools: &QtTools, inputs: &[Input], gen_dir: &Path, plan: &mut Plan) -> Bundle {
    let s = |path: &Path| path.to_string_lossy().into_owned();
    let lrelease = s(tools
        .lrelease
        .as_ref()
        .expect("validated Qt Linguist tools"));
    let mut domains = BTreeSet::new();
    let mut catalogs = Vec::new();
    let mut contents = String::from("<RCC><qresource prefix=\"/i18n\">\n");
    for input in inputs {
        let relative = format!("{}/{}.qm", input.locale, input.catalog);
        let qm = gen_dir.join("translations").join(&relative);
        let ts = if input.needs_conversion() {
            let ts = qm.with_extension("ts");
            let lconvert = tools
                .lconvert
                .as_ref()
                .expect("validated Qt Linguist tools");
            plan.ui.push(Step {
                tool: "lconvert",
                stdout: false,
                track_auxiliary: false,
                input: input.source.clone(),
                inputs: vec![input.source.clone()],
                output: ts.clone(),
                additional_outputs: vec![],
                cmd: vec![
                    s(lconvert),
                    "-i".into(),
                    s(&input.source),
                    "-o".into(),
                    s(&ts),
                    "-target-language".into(),
                    input.locale.clone(),
                ],
            });
            ts
        } else {
            input.source.clone()
        };
        plan.generate.push(Step {
            tool: "lrelease",
            stdout: false,
            track_auxiliary: false,
            input: input.source.clone(),
            inputs: vec![ts.clone()],
            output: qm.clone(),
            additional_outputs: vec![],
            cmd: vec![
                lrelease.clone(),
                "-silent".into(),
                "-nounfinished".into(),
                "-removeidentical".into(),
                s(&ts),
                "-qm".into(),
                s(&qm),
            ],
        });
        let _ = writeln!(
            contents,
            "  <file alias=\"{relative}\">translations/{relative}</file>"
        );
        catalogs.push(qm);
        domains.insert(&input.catalog);
    }
    contents.push_str("</qresource></RCC>\n");
    let manifest = gen_dir.join("easypp_translations.qrc");
    plan.generated_files.push((manifest.clone(), contents));

    let loader = gen_dir.join("easypp_translation_loader.cpp");
    let domains = domains
        .into_iter()
        .map(|domain| format!("QStringLiteral(\"{domain}\")"))
        .collect::<Vec<_>>()
        .join(", ");
    let source = include_str!("translation_loader.cpp.in").replace("@CATALOGS@", &domains);
    plan.generated_files.push((loader.clone(), source));
    // Startup functions in static archives are otherwise discarded when they
    // do not supply a referenced symbol, just like rcc registration objects.
    plan.resources.push(loader);
    Bundle { manifest, catalogs }
}
