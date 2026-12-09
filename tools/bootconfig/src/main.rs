//! bootconfig: merges the bootconfig drop-ins a Bottlerocket image's packages contribute, and
//! composes the kernel command line an image boots with, for either boot path.

use bootconfig::{Bootconfig, GrubCmdline, UkiCmdline};
use clap::{Parser, Subcommand, ValueEnum};
use snafu::{ResultExt, Whatever};
use std::path::{Path, PathBuf};

/// Result type for bootconfig CLI-level operations.
type Result<T> = std::result::Result<T, Whatever>;

/// Command-line arguments for bootconfig.
#[derive(Parser)]
#[command(
    version,
    about = "Bootconfig drop-in merging and kernel command-line composition for Bottlerocket images"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

/// Subcommands for bootconfig drop-in merging and command-line composition.
#[derive(Subcommand)]
enum Command {
    /// Merge the bootconfig drop-ins, keeping the last assignment of each key.
    MergeBootconfig {
        /// Concatenated bootconfig drop-ins to merge.
        #[arg(long)]
        input: PathBuf,
        /// File the merged drop-ins are written to.
        #[arg(long)]
        output: PathBuf,
    },
    /// Compose a kernel command-line file from generated binary bootconfig.
    Cmdline {
        /// Boot path the command line is composed for.
        #[arg(long)]
        boot_path: BootPath,
        /// Binary bootconfig the parameters are read from.
        #[arg(long)]
        bootconfig: PathBuf,
        /// Base kernel arguments, with literal kernel quoting.
        #[arg(long, allow_hyphen_values = true)]
        kernel_args: String,
        /// Base init arguments (after the separator).
        #[arg(long, allow_hyphen_values = true)]
        init_args: String,
        /// File the composed command line is written to.
        #[arg(long)]
        output: PathBuf,
    },
}

/// The boot path a command line is composed for.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum BootPath {
    /// The command line embedded in a UKI's `.cmdline` section.
    Uki,
    /// The command line written onto a grub.cfg boot line.
    Grub,
}

#[snafu::report]
fn main() -> Result<()> {
    let args = Args::parse();
    match &args.command {
        Command::MergeBootconfig { input, output } => merge_bootconfig(input, output),
        Command::Cmdline {
            boot_path,
            bootconfig,
            kernel_args,
            init_args,
            output,
        } => cmdline(*boot_path, bootconfig, kernel_args, init_args, output),
    }
}

/// Merge the drop-in contributions in the bootconfig input text.
fn merge_bootconfig(input: &Path, output: &Path) -> Result<()> {
    let text = std::fs::read_to_string(input).with_whatever_context(|_| {
        format!(
            "Failed to read collected bootconfig drop-ins '{}'",
            input.display()
        )
    })?;
    let merged = bootconfig::merge_parameters(&text).with_whatever_context(|_| {
        format!("Failed to merge bootconfig drop-ins '{}'", input.display())
    })?;
    std::fs::write(output, merged)
        .with_whatever_context(|_| format!("Couldn't write file '{}'", output.display()))
}

/// Compose the command line `boot_path` boots with, from the generated binary bootconfig and the
/// image's base arguments.
fn cmdline(
    boot_path: BootPath,
    bootconfig: &Path,
    kernel_args: &str,
    init_args: &str,
    output: &Path,
) -> Result<()> {
    let data = std::fs::read(bootconfig).with_whatever_context(|_| {
        format!("Failed to read bootconfig '{}'", bootconfig.display())
    })?;
    let parameters = Bootconfig::decode(&data).with_whatever_context(|_| {
        format!("Failed to decode bootconfig '{}'", bootconfig.display())
    })?;
    let composed = match boot_path {
        BootPath::Uki => UkiCmdline::compose(&parameters, kernel_args, init_args)
            .whatever_context("Failed to construct UKI command line")?
            .to_string(),
        BootPath::Grub => GrubCmdline::compose(&parameters, kernel_args, init_args)
            .whatever_context("Failed to construct GRUB command line")?
            .to_string(),
    };
    std::fs::write(output, composed)
        .with_whatever_context(|_| format!("Couldn't write file '{}'", output.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    // Encoded bootconfig generated as output of `bootconfig -a`
    fn encoded_bootconfig_data(bootconfig: &str) -> Vec<u8> {
        let mut data = bootconfig.as_bytes().to_vec();
        data.push(0);
        data.resize(data.len().next_multiple_of(4), 0);
        let size = u32::try_from(data.len()).expect("bootconfig fits in u32");
        let checksum = data.iter().map(|&byte| u32::from(byte)).sum::<u32>();
        data.extend(size.to_le_bytes());
        data.extend(checksum.to_le_bytes());
        data.extend(b"#BOOTCONFIG\n");
        data
    }

    #[test_case(BootPath::Uki ; "for_a_uki")]
    #[test_case(BootPath::Grub ; "for_a_grub_image")]
    fn cmdline_joins_bootconfig_with_image_builder_arguments(boot_path: BootPath) {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("bootconfig.data");
        let output = dir.path().join("cmdline");
        std::fs::write(&input, encoded_bootconfig_data("kernel.fips = 1\n")).unwrap();
        cmdline(boot_path, &input, "root=/dev/dm-0", "quiet", &output).unwrap();
        assert_eq!(
            std::fs::read_to_string(output).unwrap(),
            "fips=1 root=/dev/dm-0 -- quiet"
        );
    }

    #[test_case(BootPath::Uki ; "for_a_uki")]
    #[test_case(BootPath::Grub ; "for_a_grub_image")]
    fn invalid_input_does_not_publish_cmdline_output(boot_path: BootPath) {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("bad.data");
        let output = dir.path().join("cmdline");
        std::fs::write(&input, b"not a bootconfig").unwrap();
        assert!(cmdline(boot_path, &input, "", "", &output).is_err());
        assert!(!output.exists());
    }

    #[test]
    fn merge_bootconfig_rewrites_dropins_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("bootconfig.in");
        std::fs::write(&input, "kernel.fips = 1\nkernel.fips = 0\n").unwrap();
        merge_bootconfig(&input, &input).unwrap();
        assert_eq!(
            std::fs::read_to_string(&input).unwrap(),
            "kernel.fips = 0\n"
        );
    }
}
