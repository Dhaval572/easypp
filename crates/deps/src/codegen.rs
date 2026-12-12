use std::path::PathBuf;

/// One code-generation command.
pub struct Step {
    pub tool: &'static str,
    pub input: PathBuf,
    pub output: PathBuf,
    pub cmd: Vec<String>,
    /// Publish standard output instead of having the command write the file.
    pub stdout: bool,
    /// Track extra files emitted beside the primary output in a private directory.
    pub track_auxiliary: bool,
    /// Files whose change makes the output stale.
    pub inputs: Vec<PathBuf>,
    pub additional_outputs: Vec<PathBuf>,
}
