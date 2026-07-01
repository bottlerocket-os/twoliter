/*!
`pubsys` simplifies the process of publishing Bottlerocket updates.

Currently implemented:
* building repos, whether starting from an existing repo or from scratch
* validating repos by loading them and retrieving their targets
* checking for repository metadata expirations within specified number of days
* refreshing and re-signing repos' non-root metadata files
* registering and copying EC2 AMIs
* Marking EC2 AMIs public (or private again)
* setting SSM parameters based on built AMIs
* promoting SSM parameters from versioned entries to named (e.g. 'latest')
* validating SSM parameters by comparing the returned parameters in a region to a given list of parameters

To be implemented:
* high-level document describing pubsys usage with examples

Configuration comes from:
* command-line parameters, to specify basic options and paths to the below files
* Infra.toml, for repo and AMI configuration
* Release.toml, for migrations
* Policy files for repo metadata expiration and update wave timing
*/

mod aws;
pub mod frompath;
mod kit;
mod repo;
mod vmware;

use bytes::Bytes;
use clap::Parser;
use futures::Stream;
use futures::TryStreamExt;
use semver::Version;
use simplelog::{CombinedLogger, Config as LogConfig, ConfigBuilder, LevelFilter, SimpleLogger};
use snafu::ResultExt;
use std::path::PathBuf;
use std::result::Result as StdResult;
use tough::error::Error as ToughError;

#[tokio::main]
#[snafu::report]
async fn main() -> Result<()> {
    // Parse and store the args passed to the program
    let args = Args::parse();

    // SimpleLogger will send errors to stderr and anything less to stdout.
    // To reduce verbosity of messages related to the AWS SDK for Rust we need
    // to spin up two loggers, setting different levels for each. This allows
    // us to retain the mixed logging of stdout/stderr in simplelog.
    match args.log_level {
        LevelFilter::Info => {
            CombinedLogger::init(vec![
                SimpleLogger::new(
                    LevelFilter::Info,
                    ConfigBuilder::new()
                        .add_filter_ignore_str("aws_config")
                        .add_filter_ignore_str("aws_credential_types")
                        .add_filter_ignore_str("aws_smithy")
                        .add_filter_ignore_str("tracing::span")
                        .build(),
                ),
                SimpleLogger::new(
                    LevelFilter::Warn,
                    ConfigBuilder::new()
                        .add_filter_allow_str("aws_config")
                        .add_filter_allow_str("aws_credential_types")
                        .add_filter_allow_str("aws_smithy")
                        .add_filter_allow_str("tracing::span")
                        .build(),
                ),
            ])
            .context(error::LoggerSnafu)?;
        }
        _ => {
            SimpleLogger::init(args.log_level, LogConfig::default()).context(error::LoggerSnafu)?
        }
    }

    match args.subcommand {
        SubCommands::Repo(ref repo_args) => {
            repo::run(&args, repo_args).await.context(error::RepoSnafu)
        }
        SubCommands::ValidateRepo(ref validate_repo_args) => {
            repo::validate_repo::run(&args, validate_repo_args)
                .await
                .context(error::ValidateRepoSnafu)
        }
        SubCommands::CheckRepoExpirations(ref check_expirations_args) => {
            repo::check_expirations::run(&args, check_expirations_args)
                .await
                .context(error::CheckExpirationsSnafu)
        }
        SubCommands::RefreshRepo(ref refresh_repo_args) => {
            repo::refresh_repo::run(&args, refresh_repo_args)
                .await
                .context(error::RefreshRepoSnafu)
        }
        SubCommands::FetchVariant(ref fetch_variant_args) => {
            repo::fetch_variant::run(&args, fetch_variant_args)
                .await
                .context(error::FetchVariantSnafu)
        }
        SubCommands::Ami(ref ami_args) => aws::ami::run(&args, ami_args)
            .await
            .context(error::AmiSnafu),
        SubCommands::PublishAmi(ref publish_args) => aws::publish_ami::run(&args, publish_args)
            .await
            .context(error::PublishAmiSnafu),
        SubCommands::Ecr(ref ecr_args) => aws::ecr::run(&args, ecr_args)
            .await
            .context(error::EcrSnafu),
        SubCommands::Ssm(ref ssm_args) => aws::ssm::run(&args, ssm_args)
            .await
            .context(error::SsmSnafu),
        SubCommands::PromoteSsm(ref promote_args) => aws::promote_ssm::run(&args, promote_args)
            .await
            .context(error::PromoteSsmSnafu),
        SubCommands::ValidateSsm(ref validate_ssm_args) => {
            aws::validate_ssm::run(&args, validate_ssm_args)
                .await
                .context(error::ValidateSsmSnafu)
        }
        SubCommands::ValidateAmi(ref validate_ami_args) => {
            aws::validate_ami::run(&args, validate_ami_args)
                .await
                .context(error::ValidateAmiSnafu)
        }
        SubCommands::UploadOva(ref upload_args) => vmware::upload_ova::run(&args, upload_args)
            .await
            .context(error::UploadOvaSnafu),
        SubCommands::PublishKit(ref publish_kit_args) => {
            kit::publish_kit::run(&args, publish_kit_args)
                .await
                .context(error::PublishKitSnafu)
        }
    }
}

/// Automates publishing of Bottlerocket updates
#[derive(Debug, Parser)]
pub struct Args {
    #[arg(global = true, long, default_value = "INFO")]
    /// How much detail to log; from least to most: ERROR, WARN, INFO, DEBUG, TRACE
    log_level: LevelFilter,

    #[arg(long)]
    /// Path to Infra.toml (NOTE: must be specified before subcommand)
    infra_config_path: PathBuf,

    #[command(subcommand)]
    subcommand: SubCommands,
}

#[derive(Debug, Parser)]
enum SubCommands {
    Repo(Box<repo::RepoArgs>),
    ValidateRepo(Box<repo::validate_repo::ValidateRepoArgs>),
    CheckRepoExpirations(Box<repo::check_expirations::CheckExpirationsArgs>),
    RefreshRepo(Box<repo::refresh_repo::RefreshRepoArgs>),
    FetchVariant(Box<repo::fetch_variant::FetchVariantArgs>),
    Ami(Box<aws::ami::AmiArgs>),
    PublishAmi(Box<aws::publish_ami::Who>),
    ValidateAmi(Box<aws::validate_ami::ValidateAmiArgs>),

    Ecr(Box<aws::ecr::EcrArgs>),

    Ssm(Box<aws::ssm::SsmArgs>),
    PromoteSsm(Box<aws::promote_ssm::PromoteArgs>),
    ValidateSsm(Box<aws::validate_ssm::ValidateSsmArgs>),

    UploadOva(Box<vmware::upload_ova::UploadArgs>),

    PublishKit(Box<kit::publish_kit::PublishKitArgs>),
}

/// Parses a SemVer, stripping a leading 'v' if present
pub(crate) fn friendly_version(
    mut version_str: &str,
) -> std::result::Result<Version, semver::Error> {
    if version_str.starts_with('v') {
        version_str = &version_str[1..];
    };

    Version::parse(version_str)
}

type BytesResult = StdResult<Bytes, ToughError>;

pub(crate) async fn read_stream(
    stream: impl Stream<Item = BytesResult> + Send,
) -> StdResult<Vec<u8>, Box<ToughError>> {
    stream
        .try_fold(Vec::new(), |mut acc, bytes| {
            acc.extend(bytes.as_ref());
            std::future::ready(Ok(acc))
        })
        .await
        .map_err(Box::new)
}

mod error {
    use snafu::Snafu;

    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub(super)))]
    pub(super) enum Error {
        #[snafu(display("Failed to build AMI: {}", source))]
        Ami { source: crate::aws::ami::Error },

        #[snafu(display("Failed to publish ECR images: {}", source))]
        Ecr { source: crate::aws::ecr::Error },

        #[snafu(display("Failed to fetch variant: {}", source))]
        FetchVariant {
            source: crate::repo::fetch_variant::Error,
        },

        #[snafu(display("Logger setup error: {}", source))]
        Logger { source: log::SetLoggerError },

        #[snafu(display(
            "Error during publish-ami command: {}: {}",
            publish_ami_message(source),
            source
        ))]
        PublishAmi {
            source: crate::aws::publish_ami::Error,
        },

        #[snafu(display("Failed to promote SSM: {}", source))]
        PromoteSsm {
            source: crate::aws::promote_ssm::Error,
        },

        #[snafu(display("Failed to build repo: {}", source))]
        Repo { source: crate::repo::Error },

        #[snafu(display("Failed to validate repository: {}", source))]
        ValidateRepo {
            source: crate::repo::validate_repo::Error,
        },

        #[snafu(display("Check expirations error: {}", source))]
        CheckExpirations {
            source: crate::repo::check_expirations::Error,
        },

        #[snafu(display("Failed to refresh repository metadata: {}", source))]
        RefreshRepo {
            source: crate::repo::refresh_repo::Error,
        },

        #[snafu(display("Failed to update SSM: {}", source))]
        Ssm { source: crate::aws::ssm::Error },

        #[snafu(display("Failed to upload OVA: {}", source))]
        UploadOva {
            source: crate::vmware::upload_ova::Error,
        },

        #[snafu(display("Failed to validate SSM parameters: {}", source))]
        ValidateSsm {
            source: crate::aws::validate_ssm::Error,
        },

        #[snafu(display("Failed to validate EC2 images: {}", source))]
        ValidateAmi {
            source: crate::aws::validate_ami::Error,
        },

        #[snafu(display("Failed to publish kit: {}", source))]
        PublishKit {
            source: crate::kit::publish_kit::Error,
        },
    }

    fn publish_ami_message(error: &crate::aws::publish_ami::Error) -> String {
        match error.amis_affected() {
            0 => String::from("No AMI permissions were updated"),
            1 => String::from("Permissions for 1 AMI were updated, the rest failed"),
            n => format!("Permissions for {n} AMIs were updated, the rest failed"),
        }
    }
}
type Result<T> = std::result::Result<T, error::Error>;
