//! Dependencies whose module names differ from the headers or tools they provide.

use easypp_core::{layout::ExecutableSelection, project_config, source};
use std::path::Path;

pub enum Probe {
    Header(String),
    Executable(&'static str),
}

pub struct Requirement {
    pub probe: Probe,
    /// Explicit provider families, or an empty slice to infer them from the header.
    pub families: &'static [&'static str],
}

impl Requirement {
    pub fn label(&self) -> String {
        match &self.probe {
            Probe::Header(header) => format!("<{header}>"),
            Probe::Executable(tool) => tool.to_string(),
        }
    }
}

pub fn for_project(
    root: &Path,
    executables: &ExecutableSelection,
) -> Result<Vec<Requirement>, String> {
    let config = project_config::read_with_libraries(root, true)?;
    let source::ProjectDependencies {
        mut headers,
        uses_cuda,
    } = source::project_dependencies(root, executables, &config);
    let cuda_headers = headers.remove("cuda_runtime.h") | headers.remove("cuda_runtime_api.h");
    headers.remove("");
    let mut requirements = Vec::new();
    if cuda_headers || uses_cuda {
        requirements.push(Requirement {
            probe: Probe::Executable("nvcc"),
            families: &["CUDA"],
        });
    }
    for header in headers {
        let families: &[_] = match header.as_str() {
            "mpi.h" => &["OpenMPI", "MPICH"],
            _ => &[],
        };
        requirements.push(Requirement {
            probe: Probe::Header(header),
            families,
        });
    }
    Ok(requirements)
}
