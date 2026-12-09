//! The command line in a UKI's `.cmdline` section.

use crate::bootconfig::Bootconfig;
use crate::cmdline::Cmdline;
use crate::error::{self, Result};
use snafu::{ensure, ResultExt};
use std::fmt;

/// The command line in a UKI's `.cmdline` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UkiCmdline(Cmdline);

impl UkiCmdline {
    /// Compose the command line to embed: the `bootconfig` parameters ahead of the image's base
    /// `kernel_args` and `init_args`, as the kernel would add them at boot.
    pub fn compose(bootconfig: &Bootconfig, kernel_args: &str, init_args: &str) -> Result<Self> {
        bootconfig.0.composed(kernel_args, init_args).map(Self)
    }

    /// Decode the command line a built UKI carries in its `.cmdline` section.
    pub fn decode(section: &[u8]) -> Result<Self> {
        // Sections are NUL-padded
        let end = section
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(section.len());
        let (text, padding) = section.split_at(end);
        ensure!(
            padding.iter().all(|byte| *byte == 0),
            error::DataAfterNulSnafu
        );
        let text = std::str::from_utf8(text).context(error::InvalidUtf8Snafu {
            input: "UKI command line",
        })?;
        let cmdline = Cmdline::parse(text);
        // Parsing collapses whitespace outside quotes, which systemd-stub passes on as written.
        ensure!(
            cmdline.to_string() == text,
            error::UncollapsedWhitespaceSnafu
        );
        cmdline.checked().map(Self)
    }

    /// The kernel's EFI LoadOptions as systemd-stub sets them: UTF-16LE with a terminating NUL.
    pub fn load_options(&self) -> Vec<u8> {
        self.to_string()
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }
}

impl fmt::Display for UkiCmdline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
