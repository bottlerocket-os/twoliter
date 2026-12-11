use std::path::PathBuf;

use snafu::Snafu;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub(crate) enum Error {
    #[snafu(display("Failed to start command: {}", source))]
    CommandStart { source: std::io::Error },

    #[snafu(display("Failed to execute {} script. 'args: {}'", tool, args))]
    DockerExecution { tool: String, args: String },

    #[snafu(display("Input url is required"))]
    InputFile,

    #[snafu(display("Input file {} must be a file", path.display()))]
    InputFileBad { path: PathBuf },

    #[snafu(display(
        "Bundle patch '{}' must be a file in the package directory",
        path.display()
    ))]
    BundlePatch { path: PathBuf },

    #[snafu(display("Bad file url '{}': {}", url, source))]
    InputUrl {
        url: String,
        source: url::ParseError,
    },

    #[snafu(display("Missing environment variable '{}'", var))]
    Environment {
        var: String,
        source: std::env::VarError,
    },

    #[snafu(display("Failed to create '{}': {}", path.display(), source))]
    CreateFile {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("Failed to set permissions on '{}': {}", path.display(), source))]
    SetFilePermissions {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("Failed to set modification time for file '{}': {}", path.display(), source))]
    SetMtime {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("Failed to write contents to '{}': {}", path.display(), source))]
    WriteFile {
        path: PathBuf,
        source: std::io::Error,
    },

    #[snafu(display("Failed to remove '{}': {}", path.display(), source))]
    RemoveFile {
        path: PathBuf,
        source: std::io::Error,
    },
}

pub(crate) type Result<T> = std::result::Result<T, Error>;
