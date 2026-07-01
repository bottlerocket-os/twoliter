//! Resolves the set of images to publish, either from single-image CLI flags or from the
//! `[aws.ecr]` config in Infra.toml.

use pubsys_config::{EcrConfig, EcrImage};
use snafu::OptionExt;
use std::path::{Path, PathBuf};

/// A validated, ready-to-use image specification.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedImage {
    pub(crate) source: ResolvedSource,
    pub(crate) repository_name: String,
    pub(crate) tag: String,
}

#[derive(Debug, Clone)]
pub(crate) enum ResolvedSource {
    Registry(String),
    OciArchive(PathBuf),
}

/// Resolves the images to publish.
///
/// When `repository_name` is given we're in single-image CLI mode: build one image from the CLI
/// flags and ignore `[aws.ecr]`. Otherwise, resolve every image from `[aws.ecr]`.
pub(crate) fn resolve_images(
    ecr_config: Option<&EcrConfig>,
    source_uri: Option<&str>,
    source_archive: Option<&Path>,
    repository_name: Option<&str>,
    tag: Option<&str>,
) -> Result<Vec<ResolvedImage>> {
    if let Some(repository_name) = repository_name {
        Ok(vec![resolve_cli_image(
            source_uri,
            source_archive,
            repository_name,
            tag,
        )?])
    } else {
        let ecr_config = ecr_config
            .filter(|c| !c.images.is_empty())
            .context(error::EmptyConfigSnafu)?;
        // Sort by repository name so publishing order and output are stable between runs.
        let mut entries: Vec<_> = ecr_config.images.iter().collect();
        entries.sort_by_key(|(repository_name, _)| repository_name.as_str());
        entries
            .into_iter()
            .map(|(repository_name, image)| resolve_config_image(repository_name, image))
            .collect()
    }
}

fn resolve_cli_image(
    source_uri: Option<&str>,
    source_archive: Option<&Path>,
    repository_name: &str,
    tag: Option<&str>,
) -> Result<ResolvedImage> {
    let source = match (source_uri, source_archive) {
        (Some(uri), None) => ResolvedSource::Registry(uri.to_owned()),
        (None, Some(path)) => ResolvedSource::OciArchive(path.to_owned()),
        (Some(_), Some(_)) => return error::AmbiguousSourceSnafu.fail(),
        (None, None) => return error::MissingSourceSnafu.fail(),
    };
    build_image(source, repository_name, tag)
}

fn resolve_config_image(repository_name: &str, image: &EcrImage) -> Result<ResolvedImage> {
    let source = match (&image.source_uri, &image.source_archive) {
        (Some(uri), None) => ResolvedSource::Registry(uri.clone()),
        (None, Some(path)) => ResolvedSource::OciArchive(path.clone()),
        (Some(_), Some(_)) => return error::AmbiguousConfigSourceSnafu { repository_name }.fail(),
        (None, None) => return error::MissingConfigSourceSnafu { repository_name }.fail(),
    };
    build_image(source, repository_name, image.tag.as_deref())
}

/// Builds an image from its source. An explicit tag overrides the source's tag; without one, the
/// tag is inferred from a source URI.
fn build_image(
    source: ResolvedSource,
    repository_name: &str,
    tag: Option<&str>,
) -> Result<ResolvedImage> {
    let tag = match tag {
        Some(t) => t.to_owned(),
        None => infer_tag(&source)?,
    };
    Ok(ResolvedImage {
        source,
        repository_name: repository_name.to_owned(),
        tag,
    })
}

fn infer_tag(source: &ResolvedSource) -> Result<String> {
    match source {
        ResolvedSource::Registry(uri) => {
            if uri.contains('@') {
                return error::CannotInferTagFromDigestSnafu { uri: uri.clone() }.fail();
            }
            let path_part = uri.rsplit('/').next().unwrap_or(uri);
            match path_part.rsplit_once(':') {
                Some((_, tag)) if !tag.is_empty() => Ok(tag.to_owned()),
                _ => error::CannotInferTagSnafu { uri: uri.clone() }.fail(),
            }
        }
        ResolvedSource::OciArchive(path) => {
            error::TagRequiredForOciArchiveSnafu { path: path.clone() }.fail()
        }
    }
}

mod error {
    use snafu::Snafu;
    use std::path::PathBuf;

    #[derive(Debug, Snafu)]
    #[snafu(visibility(pub(super)))]
    pub(crate) enum Error {
        #[snafu(display("Both --source-uri and --source-archive specified"))]
        AmbiguousSource,

        #[snafu(display("Either --source-uri or --source-archive is required"))]
        MissingSource,

        #[snafu(display(
            "Image '{}' sets both source_uri and source_archive; set only one",
            repository_name
        ))]
        AmbiguousConfigSource { repository_name: String },

        #[snafu(display(
            "Image '{}' needs a source; set source_uri or source_archive",
            repository_name
        ))]
        MissingConfigSource { repository_name: String },

        #[snafu(display(
            "No images to publish: add [aws.ecr.image.<repository name>] entries to Infra.toml, \
             or pass --repository-name with a source"
        ))]
        EmptyConfig,

        #[snafu(display(
            "Cannot infer tag from digest reference '{}'; specify a tag explicitly",
            uri
        ))]
        CannotInferTagFromDigest { uri: String },

        #[snafu(display("Cannot infer tag from URI '{}'; specify a tag explicitly", uri))]
        CannotInferTag { uri: String },

        #[snafu(display(
            "A tag is required when the source is an archive '{}'; specify a tag explicitly",
            path.display()
        ))]
        TagRequiredForOciArchive { path: PathBuf },
    }
}

pub(crate) use error::Error;
pub(crate) type Result<T> = std::result::Result<T, error::Error>;

#[cfg(test)]
mod test {
    use super::*;
    use std::collections::HashMap;

    const ADMIN_URI: &str = "public.ecr.aws/bottlerocket/bottlerocket-admin:v0.20.0";

    fn image(
        tag: Option<&str>,
        source_uri: Option<&str>,
        source_archive: Option<&str>,
    ) -> EcrImage {
        EcrImage {
            tag: tag.map(str::to_owned),
            source_uri: source_uri.map(str::to_owned),
            source_archive: source_archive.map(PathBuf::from),
        }
    }

    fn config(images: &[(&str, EcrImage)]) -> EcrConfig {
        EcrConfig {
            images: images
                .iter()
                .map(|(name, image)| (name.to_string(), image.clone()))
                .collect::<HashMap<_, _>>(),
        }
    }

    fn resolve_config(config: &EcrConfig) -> Result<Vec<ResolvedImage>> {
        resolve_images(Some(config), None, None, None, None)
    }

    #[test]
    fn cli_image_infers_tag_from_uri() {
        let images = resolve_images(
            None,
            Some("111222333444.dkr.ecr.us-west-2.amazonaws.com/my-repo:v1.0.0"),
            None,
            Some("my-repo"),
            None,
        )
        .unwrap();
        assert_eq!(images[0].tag, "v1.0.0");
        assert!(matches!(images[0].source, ResolvedSource::Registry(_)));
    }

    #[test]
    fn cli_archive_requires_tag() {
        let result = resolve_images(
            None,
            None,
            Some(Path::new("/tmp/my-image.tar")),
            Some("my-repo"),
            None,
        );
        assert!(result.is_err());
    }

    #[test]
    fn config_infers_tag_from_source_uri() {
        let config = config(&[("bottlerocket-admin", image(None, Some(ADMIN_URI), None))]);
        let images = resolve_config(&config).unwrap();
        assert_eq!(images[0].tag, "v0.20.0");
        assert!(matches!(&images[0].source, ResolvedSource::Registry(uri) if uri == ADMIN_URI));
    }

    #[test]
    fn config_tag_overrides_source_uri_tag() {
        let config = config(&[(
            "bottlerocket-admin",
            image(Some("latest-mirror"), Some(ADMIN_URI), None),
        )]);
        let images = resolve_config(&config).unwrap();
        assert_eq!(images[0].tag, "latest-mirror");
        assert!(matches!(&images[0].source, ResolvedSource::Registry(uri) if uri == ADMIN_URI));
    }

    #[test]
    fn config_digest_source_requires_tag() {
        let digest_uri = "public.ecr.aws/bottlerocket/bottlerocket-admin@sha256:abcd";
        let untagged = config(&[("bottlerocket-admin", image(None, Some(digest_uri), None))]);
        assert!(resolve_config(&untagged).is_err());

        let tagged = config(&[(
            "bottlerocket-admin",
            image(Some("v0.20.0"), Some(digest_uri), None),
        )]);
        assert_eq!(resolve_config(&tagged).unwrap()[0].tag, "v0.20.0");
    }

    #[test]
    fn config_archive_source() {
        let config = config(&[(
            "bottlerocket-control",
            image(Some("v0.6.1"), None, Some("/build/control.tar")),
        )]);
        let images = resolve_config(&config).unwrap();
        assert!(matches!(images[0].source, ResolvedSource::OciArchive(_)));
    }

    #[test]
    fn config_archive_requires_tag() {
        let config = config(&[(
            "bottlerocket-control",
            image(None, None, Some("/build/control.tar")),
        )]);
        assert!(resolve_config(&config).is_err());
    }

    #[test]
    fn config_requires_a_source() {
        let config = config(&[("bottlerocket-admin", image(Some("v0.20.0"), None, None))]);
        assert!(resolve_config(&config).is_err());
    }

    #[test]
    fn config_rejects_both_sources() {
        let config = config(&[(
            "bottlerocket-control",
            image(Some("v0.6.1"), Some(ADMIN_URI), Some("/build/control.tar")),
        )]);
        assert!(resolve_config(&config).is_err());
    }

    #[test]
    fn config_images_resolve_in_name_order() {
        let config = config(&[
            (
                "bottlerocket-control",
                image(Some("v0.6.1"), None, Some("/build/control.tar")),
            ),
            ("bottlerocket-admin", image(None, Some(ADMIN_URI), None)),
        ]);
        let images = resolve_config(&config).unwrap();
        let names: Vec<_> = images.iter().map(|i| i.repository_name.as_str()).collect();
        assert_eq!(names, ["bottlerocket-admin", "bottlerocket-control"]);
    }
}
