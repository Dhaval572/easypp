//! Protocol Buffer and gRPC bindings generated with protoc.

use crate::codegen::{Plan, Role, Step, Tool, arg};
use crate::system::{SysDep, System};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const OUTPUT_DIR: &str = "protobuf";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Backend {
    C,
    Cpp,
}

impl Backend {
    fn header(self) -> &'static str {
        match self {
            Self::C => "pb-c.h",
            Self::Cpp => "pb.h",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::C => "pb-c.c",
            Self::Cpp => "pb.cc",
        }
    }

    fn package(self) -> &'static str {
        match self {
            Self::C => "libprotobuf-c",
            Self::Cpp => "protobuf",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Input {
    pub path: PathBuf,
    root: PathBuf,
    relative: PathBuf,
    backend: Backend,
    grpc: bool,
}

pub fn is_schema(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "proto")
}

pub fn discover(base: &Path, files: &[PathBuf], unresolved: &mut BTreeSet<String>) -> Vec<Input> {
    let schemas: Vec<_> = files
        .iter()
        .filter(|path| path.starts_with(base) && is_schema(path))
        .collect();
    if schemas.is_empty() {
        return Vec::new();
    }
    let proto = base.join("proto");
    let root = if schemas.iter().all(|path| path.starts_with(&proto)) {
        &proto
    } else {
        base
    };
    let relative: Vec<_> = schemas
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok().map(|name| (*path, name)))
        .collect();
    let grpc: BTreeSet<_> = relative
        .iter()
        .filter_map(|(_, name)| {
            let header = name.with_extension("grpc.pb.h");
            unresolved.remove(&include_name(&header)).then_some(*name)
        })
        .collect();
    let mut matching = Vec::new();
    for backend in [Backend::C, Backend::Cpp] {
        let mut matched = backend == Backend::Cpp && !grpc.is_empty();
        for (_, name) in &relative {
            matched |= unresolved.remove(&include_name(&name.with_extension(backend.header())));
        }
        if matched {
            matching.push(backend);
        }
    }
    matching
        .into_iter()
        .flat_map(|backend| {
            let grpc = &grpc;
            relative.iter().map(move |(path, name)| Input {
                path: (*path).clone(),
                root: root.to_path_buf(),
                relative: name.to_path_buf(),
                backend,
                grpc: backend == Backend::Cpp && grpc.contains(name),
            })
        })
        .collect()
}

fn include_name(header: &Path) -> String {
    header.to_string_lossy().replace('\\', "/")
}

/// Protoc writes one prerequisite per continuation line with literal paths.
pub fn depfile_paths(contents: &str) -> Option<impl Iterator<Item = &Path>> {
    let (_, prerequisites) = contents.split_once(": ")?;
    Some(prerequisites.split("\\\n ").map(Path::new))
}

impl Input {
    pub fn headers(&self) -> impl Iterator<Item = PathBuf> {
        std::iter::once(self.relative.with_extension(self.backend.header()))
            .chain(self.grpc.then(|| self.relative.with_extension("grpc.pb.h")))
    }

    pub fn uses_c_plugin(&self) -> bool {
        self.backend == Backend::C
    }

    pub fn is_cpp(&self) -> bool {
        self.backend == Backend::Cpp
    }

    pub fn uses_grpc(&self) -> bool {
        self.grpc
    }

    pub(crate) fn packages(inputs: &[Self], system: &System) -> Result<Vec<SysDep>, String> {
        let packages: BTreeSet<_> = inputs
            .iter()
            .flat_map(|input| {
                std::iter::once(input.backend.package()).chain(input.grpc.then_some("grpc++"))
            })
            .collect();
        packages
            .into_iter()
            .map(|name| {
                system.exact_package(name).ok_or_else(|| {
                    format!(
                        "Protocol Buffer generation needs {name} development files (via pkg-config)"
                    )
                })
            })
            .collect()
    }

    pub fn plan(
        &self,
        plan: &mut Plan,
        dir: &Path,
        tool_path: impl Fn(Tool) -> PathBuf,
        source_path: impl Fn(&Path) -> PathBuf,
    ) {
        let tool = Tool::Protoc.name();
        let input = source_path(&self.path);
        let root = source_path(&self.root);
        let source = dir.join(self.relative.with_extension(self.backend.source()));
        let depfile = source.with_added_extension("d");
        let output = if self.uses_c_plugin() {
            "--c_out"
        } else {
            "--cpp_out"
        };
        let mut step = Step::new(tool, tool_path(Tool::Protoc), input.clone(), source)
            .role(Role::Source)
            .args([
                format!("--proto_path={}", arg(root)),
                format!("{output}={}", arg(dir)),
                format!("--dependency_out={}", arg(&depfile)),
            ]);
        if self.uses_c_plugin() {
            let plugin = tool_path(Tool::ProtocGenC);
            step = step
                .arg(format!("--plugin=protoc-gen-c={}", arg(&plugin)))
                .depends_on(plugin);
        }
        if self.grpc {
            let plugin = tool_path(Tool::GrpcCppPlugin);
            step = step
                .arg(format!("--grpc_out={}", arg(dir)))
                .arg(format!("--plugin=protoc-gen-grpc={}", arg(&plugin)))
                .depends_on(plugin)
                .also_compiles(dir.join(self.relative.with_extension("grpc.pb.cc")));
        }
        for header in self.headers() {
            step = step.also_writes(dir.join(header));
        }
        plan.push(step.arg(input).writes_depfile(depfile));
    }
}
