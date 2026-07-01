//! The config module owns the definition and loading process for our configuration sources.
pub mod vmware;

use crate::vmware::VmwareConfig;
use jiff::SignedDuration;
use log::info;
use parse_datetime::parse_offset;
use serde::{Deserialize, Deserializer, Serialize};
use snafu::{OptionExt, ResultExt};
use std::collections::{HashMap, VecDeque};
use std::convert::TryFrom;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use url::Url;

/// Configuration needed to load and create repos
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InfraConfig {
    // Repo subcommand config
    pub repo: Option<HashMap<String, RepoConfig>>,

    // Config for AWS specific subcommands
    pub aws: Option<AwsConfig>,

    // Config for VMware specific subcommands
    pub vmware: Option<VmwareConfig>,

    // Config for container registries
    pub vendor: Option<HashMap<String, Vendor>>,

    // EIF (Nitro Enclave Image Format) signing config
    pub eif: Option<EifConfig>,
}

impl InfraConfig {
    /// Deserializes an InfraConfig from a given path
    pub fn from_path<P>(path: P) -> Result<Self>
    where
        P: AsRef<Path>,
    {
        let path = path.as_ref();
        let infra_config_str = fs::read_to_string(path).context(error::FileSnafu { path })?;
        toml::from_str(&infra_config_str).context(error::InvalidTomlSnafu { path })
    }

    /// Deserializes an InfraConfig from a Infra.lock file at a given path
    pub fn from_lock_path<P>(path: P) -> Result<Self>
    where
        P: AsRef<Path>,
    {
        let path = path.as_ref();
        let infra_config_str = fs::read_to_string(path).context(error::FileSnafu { path })?;
        serde_yaml::from_str(&infra_config_str).context(error::InvalidLockSnafu { path })
    }

    /// Deserializes an InfraConfig from a given path, if it exists, otherwise builds a default
    /// config
    pub fn from_path_or_default<P>(path: P) -> Result<Self>
    where
        P: AsRef<Path>,
    {
        if path.as_ref().exists() {
            Self::from_path(path)
        } else {
            Ok(Self::default())
        }
    }

    /// Deserializes an InfraConfig from Infra.lock, if it exists, otherwise uses Infra.toml
    /// If the default flag is true, will create a default config if Infra.toml doesn't exist
    pub fn from_path_or_lock(path: &Path, default: bool) -> Result<Self> {
        let lock_path = Self::compute_lock_path(path)?;
        if lock_path.exists() {
            info!("Found infra config at path: {}", lock_path.display());
            Self::from_lock_path(lock_path)
        } else if default {
            Self::from_path_or_default(path)
        } else {
            info!("Found infra config at path: {}", path.display());
            Self::from_path(path)
        }
    }

    /// Looks for a file named `Infra.lock` in the same directory as the file named by
    /// `infra_config_path`. Returns true if the `Infra.lock` file exists, or if `infra_config_path`
    /// exists. Returns an error if the directory of `infra_config_path` cannot be found.
    pub fn lock_or_infra_config_exists<P>(infra_config_path: P) -> Result<bool>
    where
        P: AsRef<Path>,
    {
        let lock_path = Self::compute_lock_path(&infra_config_path)?;
        Ok(lock_path.exists() || infra_config_path.as_ref().exists())
    }

    /// Returns the file path to a file named `Infra.lock` in the same directory as the file named
    /// by `infra_config_path`.
    pub fn compute_lock_path<P>(infra_config_path: P) -> Result<PathBuf>
    where
        P: AsRef<Path>,
    {
        Ok(infra_config_path
            .as_ref()
            .parent()
            .context(error::ParentSnafu {
                path: infra_config_path.as_ref(),
            })?
            .join("Infra.lock"))
    }
}

/// Container registry vendor
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone)]
pub struct Vendor {
    pub registry: String,
}

/// S3-specific TUF infrastructure configuration
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone)]
pub struct S3Config {
    pub region: Option<String>,
    #[serde(default)]
    pub s3_prefix: String,
    pub vpc_endpoint_id: Option<String>,
    pub stack_arn: Option<String>,
    pub bucket_name: Option<String>,
}

/// AWS-specific infrastructure configuration
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct AwsConfig {
    #[serde(default)]
    pub regions: VecDeque<String>,
    pub role: Option<String>,
    pub profile: Option<String>,
    #[serde(default)]
    pub region: HashMap<String, AwsRegionConfig>,
    pub ssm_prefix: Option<String>,
    pub s3: Option<HashMap<String, S3Config>>,
    pub ecr: Option<EcrConfig>,
}

/// AWS region-specific configuration
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct AwsRegionConfig {
    pub role: Option<String>,
}

/// Container images published by the `ecr` subcommand
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct EcrConfig {
    // Images to publish, keyed by ECR repository name.
    #[serde(default, rename = "image")]
    pub images: HashMap<String, EcrImage>,
}

/// A single container image to publish
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct EcrImage {
    // Overrides the tag of a `source_uri`; if omitted, the tag is taken from the `source_uri`.
    // Required with `source_archive`.
    pub tag: Option<String>,
    // Exactly one of `source_uri` and `source_archive` must be set (enforced when images are
    // resolved).
    pub source_uri: Option<String>,
    // Relative paths are resolved against the current working directory.
    pub source_archive: Option<PathBuf>,
}

/// Location of signing keys
// These variant names are lowercase because they have to match the text in Infra.toml, and it's
// more common for TOML config to be lowercase.
#[allow(non_camel_case_types)]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub enum SigningKeyConfig {
    file {
        path: PathBuf,
    },
    kms {
        key_id: Option<String>,
        #[serde(flatten)]
        config: Option<KMSKeyConfig>,
    },
    ssm {
        parameter: String,
    },
    env {
        var_name: String,
    },
}

/// AWS region-specific configuration
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
//#[serde(deny_unknown_fields)]
pub struct KMSKeyConfig {
    #[serde(default)]
    pub available_keys: HashMap<String, String>,
    pub key_alias: Option<String>,
    #[serde(default)]
    pub regions: VecDeque<String>,
    #[serde(default)]
    pub key_stack_arns: HashMap<String, String>,
}

impl TryFrom<SigningKeyConfig> for Url {
    type Error = ();
    fn try_from(key: SigningKeyConfig) -> std::result::Result<Self, Self::Error> {
        match key {
            SigningKeyConfig::file { path } => Url::from_file_path(path),
            // We don't support passing profiles to tough in the name of the key/parameter, so for
            // KMS and SSM we prepend a slash if there isn't one present.
            SigningKeyConfig::kms { key_id, .. } => {
                let mut key_id = key_id.unwrap_or_default();
                key_id = if key_id.starts_with('/') {
                    key_id.to_string()
                } else {
                    format!("/{key_id}")
                };
                Url::parse(&format!("aws-kms://{key_id}")).map_err(|_| ())
            }
            SigningKeyConfig::ssm { parameter } => {
                let parameter = if parameter.starts_with('/') {
                    parameter
                } else {
                    format!("/{parameter}")
                };
                Url::parse(&format!("aws-ssm://{parameter}")).map_err(|_| ())
            }
            SigningKeyConfig::env { var_name } => {
                Url::parse(&format!("env://{var_name}")).map_err(|_| ())
            }
        }
    }
}

/// EIF (Nitro Enclave Image Format) signing configuration.
///
/// Signs an EIF's PCR0 with a dedicated cert/key pair. Independent of
/// `signing_keys` (TUF metadata) and `sbkeys` (UEFI Secure Boot).
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct EifConfig {
    /// PEM-encoded X.509 cert whose public key matches `signing_key`.
    /// Embedded in the EIF's COSE_Sign1 signature section.
    pub signing_cert: PathBuf,
    /// Signing key backend: local PEM file or AWS KMS.
    pub signing_key: EifSigningKey,
}

/// Backend for the EIF signing key. Only `file` and `kms` are supported;
/// these map to `eif-builder`'s `--signing-key` and `--kms-key-id` flags.
///
/// The `kms` variant is validated on deserialization: when `key_id` is not
/// a full KMS ARN (which carries a region), `region` must be set explicitly.
/// Bare key IDs and `alias/...` names have no embedded region, and the
/// BuildKit sandbox used by `buildsys` has no ambient AWS region source,
/// so we reject the config here rather than fail deep inside a KMS call.
#[allow(non_camel_case_types)]
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub enum EifSigningKey {
    file {
        path: PathBuf,
    },
    kms {
        key_id: String,
        /// AWS region for the KMS `Sign` call. Required unless `key_id` is
        /// a full ARN (`arn:<partition>:kms:<region>:...`), in which case
        /// the region is taken from the ARN.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<String>,
    },
}

impl Default for EifSigningKey {
    // Placeholder to satisfy `EifConfig: Default`; never observed via serde.
    fn default() -> Self {
        EifSigningKey::file {
            path: PathBuf::new(),
        }
    }
}

impl<'de> Deserialize<'de> for EifSigningKey {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // Mirror of `EifSigningKey` used solely to derive the raw parse; the
        // outer impl then runs semantic validation before returning.
        #[allow(non_camel_case_types)]
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        enum Raw {
            file {
                path: PathBuf,
            },
            kms {
                key_id: String,
                #[serde(default)]
                region: Option<String>,
            },
        }

        match Raw::deserialize(deserializer)? {
            Raw::file { path } => Ok(EifSigningKey::file { path }),
            Raw::kms { key_id, region } => {
                if region.is_none() && !key_id_has_embedded_region(&key_id) {
                    return Err(serde::de::Error::custom(format!(
                        "EIF signing key `kms.key_id = {key_id:?}` has no embedded region \
                         and no `region` was set. `region` is required unless `key_id` is \
                         a full KMS ARN (`arn:<partition>:kms:<region>:...`), because the \
                         BuildKit sandbox used to sign EIFs has no ambient AWS region \
                         source (no AWS_REGION, AWS_DEFAULT_REGION, or AWS config file)."
                    )));
                }
                Ok(EifSigningKey::kms { key_id, region })
            }
        }
    }
}

/// True when `key_id` is a full KMS ARN with a non-empty region field
/// (`arn:<partition>:kms:<region>:...`). Bare key IDs, UUIDs, and
/// `alias/...` names return `false`.
///
/// Kept in sync with `eif-builder`'s `region_from_kms_arn`; the two must
/// agree on what counts as "carries its own region".
fn key_id_has_embedded_region(key_id: &str) -> bool {
    let mut parts = key_id.splitn(6, ':');
    if parts.next() != Some("arn") {
        return false;
    }
    // partition (e.g. `aws`, `aws-us-gov`, `aws-cn`)
    if parts.next().is_none() {
        return false;
    }
    if parts.next() != Some("kms") {
        return false;
    }
    matches!(parts.next(), Some(region) if !region.is_empty())
}

/// Represents a Bottlerocket repo's location and the metadata needed to update the repo
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    pub root_role_url: Option<Url>,
    pub root_role_sha512: Option<String>,
    pub signing_keys: Option<SigningKeyConfig>,
    pub root_keys: Option<SigningKeyConfig>,
    pub metadata_base_url: Option<Url>,
    pub targets_url: Option<Url>,
    pub file_hosting_config_name: Option<String>,
    pub root_key_threshold: Option<NonZeroUsize>,
    pub pub_key_threshold: Option<NonZeroUsize>,
}

/// How long it takes for each metadata type to expire
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoExpirationPolicy {
    #[serde(deserialize_with = "deserialize_offset")]
    pub snapshot_expiration: SignedDuration,
    #[serde(deserialize_with = "deserialize_offset")]
    pub targets_expiration: SignedDuration,
    #[serde(deserialize_with = "deserialize_offset")]
    pub timestamp_expiration: SignedDuration,
}

impl RepoExpirationPolicy {
    /// Deserializes a RepoExpirationPolicy from a given path
    pub fn from_path<P>(path: P) -> Result<RepoExpirationPolicy>
    where
        P: AsRef<Path>,
    {
        let path = path.as_ref();
        let expiration_str = fs::read_to_string(path).context(error::FileSnafu { path })?;
        toml::from_str(&expiration_str).context(error::InvalidTomlSnafu { path })
    }
}

/// Deserializes a Duration in the form of "in X hours/days/weeks"
fn deserialize_offset<'de, D>(deserializer: D) -> std::result::Result<SignedDuration, D::Error>
where
    D: Deserializer<'de>,
{
    let s: String = Deserialize::deserialize(deserializer)?;
    parse_offset(&s).map_err(serde::de::Error::custom)
}

mod error {
    use snafu::Snafu;
    use std::io;
    use std::path::PathBuf;

    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub(super)))]
    pub enum Error {
        #[snafu(display("Failed to read '{}': {}", path.display(), source))]
        File { path: PathBuf, source: io::Error },

        #[snafu(display("Invalid config file at '{}': {}", path.display(), source))]
        InvalidToml {
            path: PathBuf,
            source: toml::de::Error,
        },

        #[snafu(display("Invalid lock file at '{}': {}", path.display(), source))]
        InvalidLock {
            path: PathBuf,
            source: serde_yaml::Error,
        },

        #[snafu(display("Missing config: {}", what))]
        MissingConfig { what: String },

        #[snafu(display("Failed to get parent of path: {}", path.display()))]
        Parent { path: PathBuf },
    }
}
pub use error::Error;
pub type Result<T> = std::result::Result<T, error::Error>;

#[test]
fn eif_config_file_backend_parses() {
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { file = { path = "/opt/eif/signing.key" } }
"#;
    let cfg: InfraConfig = toml::from_str(toml_str).unwrap();
    let eif = cfg.eif.expect("eif section missing");
    assert_eq!(eif.signing_cert, PathBuf::from("/opt/eif/signing.crt"));
    match eif.signing_key {
        EifSigningKey::file { path } => {
            assert_eq!(path, PathBuf::from("/opt/eif/signing.key"))
        }
        _ => panic!("expected file backend"),
    }
}

#[test]
fn eif_config_kms_alias_with_region_parses() {
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { kms = { key_id = "alias/my-eif-key", region = "us-west-2" } }
"#;
    let cfg: InfraConfig = toml::from_str(toml_str).unwrap();
    let eif = cfg.eif.expect("eif section missing");
    match eif.signing_key {
        EifSigningKey::kms { key_id, region } => {
            assert_eq!(key_id, "alias/my-eif-key");
            assert_eq!(region.as_deref(), Some("us-west-2"));
        }
        _ => panic!("expected kms backend"),
    }
}

#[test]
fn eif_config_kms_full_arn_without_region_parses() {
    // A full KMS ARN carries its own region; no explicit `region` needed.
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { kms = { key_id = "arn:aws:kms:us-east-1:123456789012:key/abcdef01-2345-6789-abcd-ef0123456789" } }
"#;
    let cfg: InfraConfig = toml::from_str(toml_str).unwrap();
    let eif = cfg.eif.expect("eif section missing");
    match eif.signing_key {
        EifSigningKey::kms { key_id, region } => {
            assert!(key_id.starts_with("arn:aws:kms:us-east-1:"));
            assert_eq!(region, None);
        }
        _ => panic!("expected kms backend"),
    }
}

#[test]
fn eif_config_kms_alias_without_region_is_rejected() {
    // Bare alias with no region must be rejected: the BuildKit sandbox
    // has no ambient region source, so this would fail at KMS-call time.
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { kms = { key_id = "alias/my-eif-key" } }
"#;
    let err = toml::from_str::<InfraConfig>(toml_str)
        .expect_err("kms alias without region must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("region"),
        "error should mention the missing region, got: {msg}"
    );
}

#[test]
fn eif_config_kms_bare_key_id_without_region_is_rejected() {
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { kms = { key_id = "abcdef01-2345-6789-abcd-ef0123456789" } }
"#;
    let err = toml::from_str::<InfraConfig>(toml_str)
        .expect_err("bare kms key id without region must be rejected");
    assert!(err.to_string().contains("region"));
}

#[test]
fn eif_config_kms_arn_with_empty_region_is_rejected() {
    // `arn:aws:kms::...` has no region field; treated the same as an alias.
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { kms = { key_id = "arn:aws:kms::123456789012:key/abcdef01" } }
"#;
    let err = toml::from_str::<InfraConfig>(toml_str)
        .expect_err("arn with empty region field must be rejected");
    assert!(err.to_string().contains("region"));
}

#[test]
fn eif_config_kms_partitioned_arn_without_region_parses() {
    // Non-`aws` partitions (gov, cn) also carry a region in the ARN.
    let toml_str = r#"
[eif]
signing_cert = "/opt/eif/signing.crt"
signing_key = { kms = { key_id = "arn:aws-us-gov:kms:us-gov-west-1:123456789012:alias/eif" } }
"#;
    let cfg: InfraConfig = toml::from_str(toml_str).unwrap();
    let eif = cfg.eif.expect("eif section missing");
    match eif.signing_key {
        EifSigningKey::kms { key_id, region } => {
            assert!(key_id.contains(":us-gov-west-1:"));
            assert_eq!(region, None);
        }
        _ => panic!("expected kms backend"),
    }
}

#[test]
fn key_id_has_embedded_region_classifier() {
    // Positive cases: full ARNs across partitions and resource shapes.
    assert!(key_id_has_embedded_region(
        "arn:aws:kms:us-east-1:123456789012:key/abcdef01-2345-6789-abcd-ef0123456789"
    ));
    assert!(key_id_has_embedded_region(
        "arn:aws:kms:eu-west-2:123456789012:alias/eif-signing-key"
    ));
    assert!(key_id_has_embedded_region(
        "arn:aws-us-gov:kms:us-gov-west-1:123456789012:key/abcdef01"
    ));
    assert!(key_id_has_embedded_region(
        "arn:aws-cn:kms:cn-north-1:123456789012:key/abcdef01"
    ));

    // Negative cases: bare IDs, aliases, non-KMS ARNs, empty region.
    assert!(!key_id_has_embedded_region("alias/eif-signing-key"));
    assert!(!key_id_has_embedded_region(
        "abcdef01-2345-6789-abcd-ef0123456789"
    ));
    assert!(!key_id_has_embedded_region(
        "arn:aws:iam::123456789012:role/example"
    ));
    assert!(!key_id_has_embedded_region("arn:aws:s3:::my-bucket"));
    assert!(!key_id_has_embedded_region(
        "arn:aws:kms::123456789012:key/abcdef01"
    ));
    assert!(!key_id_has_embedded_region(""));
}

#[test]
fn eif_config_absent_is_ok() {
    // An Infra.toml with no [eif] must still parse (unsigned-EIF path).
    let toml_str = r#"
[aws]
regions = ["us-west-2"]
"#;
    let cfg: InfraConfig = toml::from_str(toml_str).unwrap();
    assert!(cfg.eif.is_none());
}

#[test]
fn repo_expiration_deserialization_test() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("pubsys")
        .join("policies")
        .join("repo-expiration")
        .join("2w-2w-1w.toml");
    let _ = RepoExpirationPolicy::from_path(path).unwrap();
}

#[test]
fn ecr_config_source_deserialization_test() {
    let config: EcrConfig = toml::from_str(
        r#"
[image.bottlerocket-admin]
source_uri = "public.ecr.aws/bottlerocket/bottlerocket-admin:v0.20.0"

[image.bottlerocket-control]
tag = "v0.6.1"
source_archive = "build/control.tar"
"#,
    )
    .unwrap();
    assert_eq!(config.images.len(), 2);
    let admin = &config.images["bottlerocket-admin"];
    assert_eq!(admin.tag, None);
    assert_eq!(
        admin.source_uri.as_deref(),
        Some("public.ecr.aws/bottlerocket/bottlerocket-admin:v0.20.0")
    );
    assert_eq!(
        config.images["bottlerocket-control"].source_archive,
        Some(PathBuf::from("build/control.tar"))
    );
}

#[test]
fn ecr_config_rejects_unknown_image_fields() {
    // An unknown key, such as a kebab-case source-archive, must be rejected rather than ignored.
    let result = toml::from_str::<EcrConfig>(
        r#"
[image.bottlerocket-control]
tag = "v0.6.1"
source-archive = "build/control.tar"
"#,
    );
    assert!(result.is_err());
}
