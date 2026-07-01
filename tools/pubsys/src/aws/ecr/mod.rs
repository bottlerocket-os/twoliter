//! The ecr module owns the 'ecr' subcommand and controls the process of copying
//! multi-arch container images to private ECR across configured regions.

pub(crate) mod resolve;

use self::resolve::{ResolvedImage, ResolvedSource};
use crate::aws::client::build_client_config;
use crate::aws::region_from_string;
use crate::Args;
use aws_config::SdkConfig;
use aws_credential_types::provider::ProvideCredentials;
use aws_credential_types::Credentials;
use aws_sdk_sts::operation::get_caller_identity::GetCallerIdentityError;
use aws_sdk_sts::Client as StsClient;
use clap::{ArgGroup, Parser};
use error_utils::AwsSdkError;
use indicatif::{ProgressBar, ProgressStyle};
use log::{debug, error, info, trace};
use oci_cli_wrapper::ImageTool;
use pubsys_config::InfraConfig;
use snafu::{ensure, OptionExt, ResultExt};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_retry::strategy::{jitter, ExponentialBackoff};
use tokio_retry::RetryIf;

const MAX_ATTEMPTS: usize = 3;
const INITIAL_BACKOFF_MS: u64 = 5_000;
const MAX_BACKOFF_MS: u64 = 30_000;

/// Copies container images to ECR across configured regions.
///
/// With no image flags, publishes every image in `[aws.ecr]` from Infra.toml. The single-image
/// flags below (`--repository-name` plus a source) instead publish one image and ignore
/// `[aws.ecr]`.
#[derive(Debug, Parser)]
#[command(group(
    ArgGroup::new("cli_source").args(["source_uri", "source_archive"])
))]
pub(crate) struct EcrArgs {
    /// Source image URI in a remote registry (single-image mode)
    #[arg(long, conflicts_with = "source_archive", requires = "repository_name")]
    source_uri: Option<String>,

    /// Path to a local OCI archive tarball to push (single-image mode)
    #[arg(long, requires = "repository_name")]
    source_archive: Option<PathBuf>,

    /// ECR repository name for a single image; requires a source (single-image mode)
    #[arg(long, requires = "cli_source")]
    repository_name: Option<String>,

    /// Tag for a single image; if omitted it is inferred from the source URI
    #[arg(long, requires = "repository_name")]
    tag: Option<String>,

    /// Regions where you want containers published
    #[arg(long, value_delimiter = ',')]
    regions: Vec<String>,

    /// Enables dry-run mode (displays what would be published without pushing)
    #[arg(long)]
    dry_run: bool,

    /// Don't display progress bars
    #[arg(long)]
    no_progress: bool,
}

fn job_label(region: &str, image: &ResolvedImage) -> String {
    format!("{}/{}:{}", region, image.repository_name, image.tag)
}

fn retry_strategy() -> impl Iterator<Item = Duration> {
    ExponentialBackoff::from_millis(INITIAL_BACKOFF_MS)
        .max_delay(Duration::from_millis(MAX_BACKOFF_MS))
        .map(jitter)
        .enumerate()
        .map(|(attempt, d)| {
            if attempt > 0 {
                error!("Retrying: attempt = {}", attempt + 1);
            }
            d
        })
        .take(MAX_ATTEMPTS - 1)
}

/// Returns the partition (e.g. `aws`, `aws-cn`) from an ARN.
fn arn_partition(arn: &str) -> Option<&str> {
    arn.split(':').nth(1).filter(|p| !p.is_empty())
}

fn ecr_registry(region: &str, account_id: &str, partition: &str) -> String {
    let suffix = match partition {
        "aws-cn" => "amazonaws.com.cn",
        "aws-iso" => "c2s.ic.gov",
        "aws-iso-b" => "sc2s.sgov.gov",
        _ => "amazonaws.com",
    };
    format!("{account_id}.dkr.ecr.{region}.{suffix}")
}

/// Common entrypoint from main()
pub(crate) async fn run(args: &Args, ecr_args: &EcrArgs) -> Result<()> {
    let infra_config = InfraConfig::from_path_or_lock(&args.infra_config_path, false)
        .context(error::ConfigSnafu)?;
    trace!("Parsed infra config: {infra_config:#?}");

    let aws = infra_config.aws.unwrap_or_default();

    // If the user gave single-image flags, use those, otherwise use what's in [aws.ecr].
    let images = resolve::resolve_images(
        aws.ecr.as_ref(),
        ecr_args.source_uri.as_deref(),
        ecr_args.source_archive.as_deref(),
        ecr_args.repository_name.as_deref(),
        ecr_args.tag.as_deref(),
    )
    .context(error::ResolveSnafu)?;

    let image_tool = ImageTool::from_builtin_krane();

    // If the user gave an override list of regions, use that, otherwise use what's in the config.
    let regions: Vec<String> = if !ecr_args.regions.is_empty() {
        ecr_args.regions.clone()
    } else {
        aws.regions.clone().into()
    };
    ensure!(
        !regions.is_empty(),
        error::MissingConfigSnafu {
            missing: "aws.regions"
        }
    );
    let base_region = region_from_string(&regions[0]);

    let total = regions.len() * images.len();

    let progress_bar = ProgressBar::new(total as u64);
    if ecr_args.no_progress {
        progress_bar.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    progress_bar.set_style(
        ProgressStyle::default_bar()
            .template("  {spinner} Publishing [{bar:40.green/black}] {pos}/{len} [{elapsed}] {msg}")
            .expect("valid template")
            .progress_chars("=> "),
    );
    // Keep redrawing so the spinner and elapsed time show progress during a long, quiet push.
    progress_bar.enable_steady_tick(Duration::from_millis(200));

    let mut failures: Vec<String> = Vec::new();

    if ecr_args.dry_run {
        info!("Dry-run mode enabled, no images will be published.");
    }

    // Pull each registry-sourced image once up front and reuse the local copy for every region.
    // The temp dir must outlive the region loop below.
    let pull_dir = tempfile::TempDir::new().context(error::PullTempDirSnafu)?;
    let mut local_layouts: HashMap<usize, PathBuf> = HashMap::new();
    if !ecr_args.dry_run {
        for (index, image) in images.iter().enumerate() {
            if let ResolvedSource::Registry(source_uri) = &image.source {
                let layout_path = pull_dir.path().join(format!("image-{index}"));
                progress_bar.set_message(format!("pulling {source_uri}"));
                pull_image(&image_tool, source_uri, &layout_path).await?;
                progress_bar.println(format!("Pulled {source_uri}"));
                local_layouts.insert(index, layout_path);
            }
        }
        progress_bar.set_message(String::new());
    }

    for region in &regions {
        progress_bar.set_message(format!("{region}: authenticating"));
        let target_region = region_from_string(region);
        let sdk_config = build_client_config(&target_region, &base_region, &aws).await;

        // A region we can't authenticate to fails only its own targets; the remaining regions
        // still publish, and every failure is reported at the end.
        let (account_id, registry) = match region_registry(region, &sdk_config).await {
            Ok(found) => found,
            Err(e) => {
                fail_region(&progress_bar, &mut failures, region, &images, &e);
                continue;
            }
        };

        if ecr_args.dry_run {
            info!("[dry-run] {region} ({account_id}):");
            for image in &images {
                let destination_uri = format!("{registry}/{}:{}", image.repository_name, image.tag);
                match &image.source {
                    ResolvedSource::Registry(source_uri) => {
                        info!("[dry-run]   {source_uri} -> {destination_uri}");
                    }
                    ResolvedSource::OciArchive(path) => {
                        info!("[dry-run]   {} -> {destination_uri}", path.display());
                    }
                }
            }
            continue;
        }

        let credentials = match region_credentials(region, &sdk_config).await {
            Ok(credentials) => credentials,
            Err(e) => {
                fail_region(&progress_bar, &mut failures, region, &images, &e);
                continue;
            }
        };

        let mut env = HashMap::new();
        env.insert("AWS_ACCESS_KEY_ID", credentials.access_key_id());
        env.insert("AWS_SECRET_ACCESS_KEY", credentials.secret_access_key());
        if let Some(token) = credentials.session_token() {
            env.insert("AWS_SESSION_TOKEN", token);
        }

        progress_bar.println(format!("Publishing to {region} ({account_id})"));

        for (index, image) in images.iter().enumerate() {
            let label = job_label(region, image);
            progress_bar.set_message(label.clone());

            let result = publish_image(
                &image_tool,
                image,
                local_layouts.get(&index).map(PathBuf::as_path),
                &registry,
                &env,
            )
            .await;

            match &result {
                Ok(()) => progress_bar.println(format!("  Published {label}")),
                Err(e) => {
                    progress_bar.println(format!("  FAILED {label} - {e}"));
                    failures.push(label);
                }
            }
            progress_bar.inc(1);
            progress_bar.set_message(String::new());
        }
    }

    progress_bar.finish_and_clear();

    if !failures.is_empty() {
        return error::PublishFailedSnafu {
            count: failures.len(),
            targets: failures.join(", "),
        }
        .fail();
    }

    info!("All {} targets succeeded", total);
    Ok(())
}

/// Asks STS who we are in `region`, as `ami` does, rather than trusting the configured role ARN.
/// This exercises the region's credentials (including in dry-run mode) and returns the account ID
/// and ECR registry hostname of the identity that will actually push.
async fn region_registry(region: &str, sdk_config: &SdkConfig) -> Result<(String, String)> {
    let identity = StsClient::new(sdk_config)
        .get_caller_identity()
        .send()
        .await
        .map_err(AwsSdkError::from)
        .context(error::GetCallerIdentitySnafu { region })?;
    let account_id = identity
        .account()
        .context(error::MissingInResponseSnafu {
            request_type: "GetCallerIdentity",
            missing: "account",
        })?
        .to_owned();
    let partition =
        identity
            .arn()
            .and_then(arn_partition)
            .context(error::MissingInResponseSnafu {
                request_type: "GetCallerIdentity",
                missing: "arn partition",
            })?;
    let registry = ecr_registry(region, &account_id, partition);
    Ok((account_id, registry))
}

/// Fetches fresh credentials for `region` to hand to the image tool.
async fn region_credentials(region: &str, sdk_config: &SdkConfig) -> Result<Credentials> {
    sdk_config
        .credentials_provider()
        .context(error::MissingCredentialsProviderSnafu { region })?
        .provide_credentials()
        .await
        .context(error::CredentialsSnafu { region })
}

/// Records every image in `region` as failed because the region itself could not be used.
fn fail_region(
    progress_bar: &ProgressBar,
    failures: &mut Vec<String>,
    region: &str,
    images: &[ResolvedImage],
    error: &error::Error,
) {
    progress_bar.println(format!("FAILED {region} - {error}"));
    failures.extend(images.iter().map(|image| job_label(region, image)));
    progress_bar.inc(images.len() as u64);
}

async fn pull_image(image_tool: &ImageTool, source_uri: &str, layout_path: &Path) -> Result<()> {
    debug!("Pulling {source_uri}");
    RetryIf::start(
        retry_strategy(),
        || async { image_tool.pull_oci_image(layout_path, source_uri).await },
        |e: &oci_cli_wrapper::error::Error| {
            error!("Failed to pull {source_uri}: {e}");
            true
        },
    )
    .await
    .context(error::PullSnafu { uri: source_uri })
}

/// Pushes one image to `registry`. Registry-sourced images must already have been pulled to
/// `local_layout`.
async fn publish_image(
    image_tool: &ImageTool,
    image: &ResolvedImage,
    local_layout: Option<&Path>,
    registry: &str,
    credentials: &HashMap<&str, &str>,
) -> Result<()> {
    let destination_uri = format!("{registry}/{}:{}", image.repository_name, image.tag);

    match &image.source {
        ResolvedSource::Registry(source_uri) => {
            let layout_path = local_layout.context(error::MissingPulledImageSnafu {
                uri: source_uri.clone(),
            })?;
            debug!("Pushing {source_uri} -> {destination_uri}");
            RetryIf::start(
                retry_strategy(),
                || async {
                    image_tool
                        .push_oci_layout(layout_path, &destination_uri, Some(credentials))
                        .await
                },
                |e: &oci_cli_wrapper::error::Error| {
                    error!("Failed to push to {registry}: {e}");
                    true
                },
            )
            .await
            .context(error::PushSnafu { registry })?;
        }
        ResolvedSource::OciArchive(path) => {
            debug!("Pushing {} -> {destination_uri}", path.display());
            RetryIf::start(
                retry_strategy(),
                || async {
                    image_tool
                        .push_oci_archive(path, &destination_uri, Some(credentials))
                        .await
                },
                |e: &oci_cli_wrapper::error::Error| {
                    error!("Failed to push to {registry}: {e}");
                    true
                },
            )
            .await
            .context(error::PushSnafu { registry })?;
        }
    }

    Ok(())
}

mod error {
    use snafu::Snafu;

    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub(super)))]
    pub(crate) enum Error {
        #[snafu(display("Error reading config: {}", source))]
        Config { source: pubsys_config::Error },

        #[snafu(display("Failed to resolve images: {}", source))]
        Resolve { source: super::resolve::Error },

        #[snafu(display("Failed to obtain credentials for {}: {}", region, source))]
        Credentials {
            region: String,
            source: aws_credential_types::provider::error::CredentialsError,
        },

        #[snafu(display("Failed to create temp directory for pulled images: {}", source))]
        PullTempDir { source: std::io::Error },

        #[snafu(display("Failed to pull {}: {}", uri, source))]
        Pull {
            uri: String,
            source: oci_cli_wrapper::error::Error,
        },

        #[snafu(display("No pulled copy of {} is available to push", uri))]
        MissingPulledImage { uri: String },

        #[snafu(display("Failed to push to {}: {}", registry, source))]
        Push {
            registry: String,
            source: oci_cli_wrapper::error::Error,
        },

        #[snafu(display("Error getting account ID in {}: {}", region, source))]
        GetCallerIdentity {
            region: String,
            #[snafu(source(from(super::AwsSdkError<super::GetCallerIdentityError>, Box::new)))]
            source: Box<super::AwsSdkError<super::GetCallerIdentityError>>,
        },

        #[snafu(display("Response to {} was missing {}", request_type, missing))]
        MissingInResponse {
            request_type: String,
            missing: String,
        },

        #[snafu(display("Infra.toml is missing {}", missing))]
        MissingConfig { missing: String },

        #[snafu(display("No credentials provider available for {}", region))]
        MissingCredentialsProvider { region: String },

        #[snafu(display("Publish failed for {} target(s): {}", count, targets))]
        PublishFailed { count: usize, targets: String },
    }
}

pub(crate) use error::Error;
type Result<T> = std::result::Result<T, error::Error>;

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn ecr_registry_aws() {
        let result = ecr_registry("us-west-2", "111222333444", "aws");
        assert_eq!(result, "111222333444.dkr.ecr.us-west-2.amazonaws.com");
    }

    #[test]
    fn ecr_registry_aws_cn() {
        let result = ecr_registry("cn-north-1", "555666777888", "aws-cn");
        assert_eq!(result, "555666777888.dkr.ecr.cn-north-1.amazonaws.com.cn");
    }

    #[test]
    fn arn_partition_from_caller_arn() {
        let arn = "arn:aws-cn:sts::555666777888:assumed-role/TestRole/session";
        assert_eq!(arn_partition(arn), Some("aws-cn"));
        assert_eq!(arn_partition("not-an-arn"), None);
    }
}
