//! Compare RPM packages by header and payload.
//!
//! The zstd cpio payloads are walked in lockstep, the rebuilt one as the reference: every entry
//! header must be equal apart from the file size, and every file's contents too. Header tags must
//! be equal, except the payload digests and sizes, which are recomputed from the published
//! payload; FILECLASS and CLASSDICT, libmagic descriptions that include ELF build IDs, are not
//! compared. The signature header must have the rebuilt one's tags, and its header digests must
//! match.

use crate::error::Result;
use crate::fsfiles::{self, FileReport, Status};
use num_traits::FromPrimitive;
use rpm::{CompressionType, DigestStatus, IndexData, IndexSignatureTag as Sig, IndexTag as Tag};
use serde::Serialize;
use sha2_0_11::{Digest, Sha256};
use snafu::{ensure_whatever, OptionExt, ResultExt};
use std::collections::BTreeMap;
use std::io::Read;

/// Tag values shown longer than this are truncated.
const MAX_SHOWN_VALUE: usize = 512;

type Tags = BTreeMap<u32, IndexData>;

/// The tags of a header without its region tags, failing if one appears twice: only one of them
/// would be compared.
fn header_tags<T: rpm::Tag>(header: &rpm::Header<T>) -> Result<Tags> {
    let entries = header.get_all_entries().whatever_context("bad header")?;
    let count = entries.len();
    let mut tags: Tags = entries.into_iter().collect();
    ensure_whatever!(tags.len() == count, "a header tag appears more than once");
    tags.retain(|tag, _| !(61..=63).contains(tag));
    Ok(tags)
}

/// A parsed package, with its payload decompressed.
struct Package {
    rpm: rpm::Package,
    tags: Tags,
    signature: Tags,
    cpio: Vec<u8>,
}

impl Package {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let rpm = rpm::Package::parse(&mut &bytes[..]).whatever_context("bad package")?;
        let tags = header_tags(&rpm.metadata.header)?;
        // Without it, the `rpm` crate decodes strings that are not UTF-8 lossily.
        ensure_whatever!(
            matches!(tags.get(&(Tag::RPMTAG_ENCODING as u32)), Some(IndexData::StringTag(e)) if e == "utf-8"),
            "header does not declare the utf-8 encoding"
        );
        // The SDK compresses every payload with zstd. Nothing compares the compressed payload, so
        // it may hold nothing but one frame, which the decoder would otherwise skip past.
        let frame = zstd::zstd_safe::find_frame_compressed_size(&rpm.payload).ok();
        ensure_whatever!(
            rpm.metadata.get_payload_compressor().ok() == Some(CompressionType::Zstd)
                && rpm.payload.starts_with(b"\x28\xb5\x2f\xfd")
                && frame == Some(rpm.payload.len()),
            "payload is not a single zstd frame"
        );
        let cpio = zstd::decode_all(rpm.payload.as_slice()).whatever_context("bad zstd payload")?;
        let signature = header_tags(&rpm.metadata.signature)?;
        Ok(Self {
            rpm,
            tags,
            signature,
            cpio,
        })
    }
}

/// The result of comparing a rebuilt package against a published one.
#[derive(Debug, Clone, Serialize)]
pub struct PackageReport {
    pub status: Status,
    pub detail: String,
    /// How the headers differ, after recomputing the tags derived from the payload.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub header: Vec<String>,
    /// Payload entries that differ.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileReport>,
}

impl PackageReport {
    /// A report of a file that is not compared as a package.
    pub fn new(status: Status, detail: String) -> Self {
        let (header, files) = (Vec::new(), Vec::new());
        Self {
            status,
            detail,
            header,
            files,
        }
    }
}

/// What walking the payloads found.
#[derive(Default)]
struct Walk {
    files: Vec<FileReport>,
}

fn sha256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Describe how a rebuilt and a published regular file differ.
fn compare_contents(rebuilt: &[u8], published: &[u8]) -> (Status, String) {
    let digest = |d: &[u8]| format!("{} bytes, sha256 {}", d.len(), sha256(d));
    let detail = format!(
        "contents differ ({} vs {})",
        digest(rebuilt),
        digest(published)
    );
    (Status::Mismatch, detail)
}

/// Walk both cpio archives in lockstep, stopping at the first entry whose header differs.
fn walk(rebuilt: &[u8], published: &[u8]) -> Result<Walk> {
    let mut out = Walk::default();
    let mismatch = |path: &str, detail: String| FileReport {
        path: path.to_string(),
        status: Status::Mismatch,
        detail,
    };
    let (mut r, mut p) = (rebuilt, published);
    loop {
        let mut re = cpio::newc::Reader::new(r).whatever_context("bad rebuilt cpio entry")?;
        let mut pe = cpio::newc::Reader::new(p).whatever_context("bad published cpio entry")?;
        let fields = |e: &cpio::newc::Entry| {
            let ids = [e.ino(), e.mode(), e.uid(), e.gid(), e.nlink(), e.mtime()];
            let devs = [e.dev_major(), e.dev_minor(), e.rdev_major(), e.rdev_minor()];
            (e.name().to_string(), ids, devs)
        };
        let (e, a) = (fields(re.entry()), fields(pe.entry()));
        let path = e.0.strip_prefix('.').unwrap_or(&e.0).to_string();
        if e != a {
            out.files
                .push(mismatch(&path, format!("cpio entry {e:?} vs {a:?}")));
            return Ok(out);
        }
        let trailer = re.entry().is_trailer();
        let mode = e.1[1];
        let (mut rc, mut pc) = (Vec::new(), Vec::new());
        re.read_to_end(&mut rc)
            .and_then(|_| pe.read_to_end(&mut pc))
            .whatever_context("failed to read the payload")?;
        r = re.finish().whatever_context("bad rebuilt cpio entry")?;
        p = pe.finish().whatever_context("bad published cpio entry")?;
        if trailer {
            if r != p {
                let detail = format!("followed by {} vs {} bytes", r.len(), p.len());
                out.files.push(mismatch("cpio trailer", detail));
            }
            return Ok(out);
        }
        let regular = mode & 0o170000 == 0o100000;
        if rc == pc {
            continue;
        }
        let (status, detail) = if regular {
            compare_contents(&rc, &pc)
        } else {
            let detail = format!("{} vs {}", fsfiles::display(&rc), fsfiles::display(&pc));
            (Status::Mismatch, format!("contents differ: {detail}"))
        };
        out.files.push(FileReport {
            path,
            status,
            detail,
        });
    }
}

/// Set element `i` of a numeric tag value to `value`.
fn set_int(data: &mut IndexData, i: usize, value: u64) -> Result<()> {
    let slot = match data {
        IndexData::Int32(v) => u32::try_from(value)
            .ok()
            .zip(v.get_mut(i))
            .map(|(value, n)| *n = value),
        IndexData::Int64(v) => v.get_mut(i).map(|n| *n = value),
        _ => None,
    };
    slot.with_whatever_context(|| format!("a size tag cannot hold {value}"))
}

fn first_int(data: &IndexData) -> Option<u64> {
    match data {
        IndexData::Int32(v) => v.first().map(|n| u64::from(*n)),
        IndexData::Int64(v) => v.first().copied(),
        _ => None,
    }
}

/// The rebuilt header, with the payload digests and sizes recomputed for the published payload.
fn expected_header(rebuilt: &Package, published: &Package) -> Result<Tags> {
    let mut tags = rebuilt.tags.clone();
    let tag = |t: Tag| t as u32;
    let lens = |p: &Package| [p.rpm.payload.len() as u64, p.cpio.len() as u64];
    let (rebuilt_lens, published_lens) = (lens(rebuilt), lens(published));
    for (digest_tag, data) in [
        (Tag::RPMTAG_PAYLOADSHA256, &published.rpm.payload),
        (Tag::RPMTAG_PAYLOADSHA256ALT, &published.cpio),
    ] {
        if let Some(IndexData::StringArray(v)) = tags.get_mut(&tag(digest_tag)) {
            *v = vec![sha256(data)];
        }
    }
    // A payload size tag records the compressed or the decompressed length; which one is seen in
    // the rebuilt header. One that records neither is compared as it is.
    for size_tag in [
        Tag::RPMTAG_ARCHIVESIZE,
        Tag::RPMTAG_LONGARCHIVESIZE,
        Tag::RPMTAG_PAYLOADSIZE,
        Tag::RPMTAG_PAYLOADSIZEALT,
    ] {
        if let Some(data) = tags.get_mut(&tag(size_tag)) {
            let at = first_int(data).and_then(|v| rebuilt_lens.iter().position(|len| *len == v));
            if let Some(at) = at {
                set_int(data, 0, published_lens[at])?;
            }
        }
    }
    Ok(tags)
}

/// How the published signature header is wrong: tags the rebuilt one lacks or has, and header
/// digests that do not match the published header.
fn check_signature(rebuilt: &Package, published: &Package) -> Result<Vec<String>> {
    let name = |t: u32| Sig::from_u32(t).map_or(format!("tag {t}"), |t| t.to_string());
    let mut problems: Vec<String> = fsfiles::union_keys(&rebuilt.signature, &published.signature)
        .into_iter()
        .filter(|t| rebuilt.signature.contains_key(t) != published.signature.contains_key(t))
        .map(|t| {
            let side = if published.signature.contains_key(t) {
                "published"
            } else {
                "rebuilt"
            };
            format!("signature {}: only in the {side} package", name(*t))
        })
        .collect();
    let report = published
        .rpm
        .metadata
        .check_digests()
        .whatever_context("bad header digests")?;
    for (digest, status) in [
        ("SHA1", report.header_sha1),
        ("SHA256", report.header_sha256),
    ] {
        if matches!(status, DigestStatus::Mismatch { .. }) {
            problems.push(format!(
                "signature {digest}: does not match the published header"
            ));
        }
    }
    Ok(problems)
}

/// Describe a tag value, truncated if long.
fn show(value: Option<&IndexData>) -> String {
    let shown = value.map_or("absent".to_string(), |v| format!("{v:?}"));
    match shown.char_indices().nth(MAX_SHOWN_VALUE) {
        Some((end, _)) => format!("{}...", &shown[..end]),
        None => shown,
    }
}

/// Compare a rebuilt package against a published one, failing if either cannot be parsed.
pub fn compare(rebuilt: &[u8], published: &[u8]) -> Result<PackageReport> {
    let rebuilt = Package::parse(rebuilt).whatever_context("rebuilt package")?;
    let published = Package::parse(published).whatever_context("published package")?;
    let walk = walk(&rebuilt.cpio, &published.cpio)?;
    let mut header = check_signature(&rebuilt, &published)?;
    if rebuilt.rpm.metadata.lead != published.rpm.metadata.lead {
        header.push("the leads differ".to_string());
    }
    let expected = expected_header(&rebuilt, &published)?;
    let uncompared = [Tag::RPMTAG_FILECLASS as u32, Tag::RPMTAG_CLASSDICT as u32];
    for t in fsfiles::union_keys(&expected, &published.tags) {
        let (e, a) = (expected.get(t), published.tags.get(t));
        if e != a && !uncompared.contains(t) {
            let name = Tag::from_u32(*t).map_or(format!("tag {t}"), |t| t.to_string());
            let name = name.trim_start_matches("RPMTAG_");
            header.push(format!("{name}: {} vs {}", show(e), show(a)));
        }
    }

    let files = walk.files;
    let mismatches = files
        .iter()
        .filter(|f| f.status == Status::Mismatch)
        .count();
    let (n, tags) = (files.len(), header.len());
    let (status, detail) = if tags > 0 || mismatches > 0 {
        let detail = format!("{tags} header tags and {mismatches} of {n} differing files differ");
        (Status::Mismatch, detail)
    } else if rebuilt.rpm.payload == published.rpm.payload {
        (Status::Match, "identical".to_string())
    } else {
        let detail = "only the compressed payloads differ".to_string();
        (Status::Mismatch, detail)
    };
    Ok(PackageReport {
        status,
        detail,
        header,
        files,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rpm::{HeaderEntry, IndexData::*, Lead, PackageMetadata};

    /// A file in a test package: path, mode and contents.
    pub(crate) type FileSpec<'a> = (&'a str, u32, &'a [u8]);

    fn cpio_entry(out: &mut Vec<u8>, ino: u32, mode: u32, name: &[u8], data: &[u8]) {
        let fields = [ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0];
        out.extend_from_slice(b"070701");
        for f in fields.iter().chain(&[name.len() as u32 + 1, 0]) {
            out.extend_from_slice(format!("{f:08x}").as_bytes());
        }
        for part in [name, b"\0", data] {
            out.extend_from_slice(part);
            // The name ends with its NUL, which is followed by padding.
            if part != name {
                out.resize(out.len().next_multiple_of(4), 0);
            }
        }
    }

    /// A package holding `files`, as rpm builds it. `edit_cpio` changes the payload before it is
    /// compressed, and `edit` the header and signature header before the signature header records
    /// the header's digest.
    pub(crate) fn package_with(
        files: &[FileSpec],
        edit_cpio: impl FnOnce(&mut Vec<u8>),
        edit: impl FnOnce(&mut Tags, &mut Tags),
    ) -> Vec<u8> {
        let mut cpio = Vec::new();
        for (i, (path, mode, data)) in files.iter().enumerate() {
            cpio_entry(
                &mut cpio,
                i as u32 + 1,
                *mode,
                format!(".{path}").as_bytes(),
                data,
            );
        }
        cpio_entry(&mut cpio, 0, 0, b"TRAILER!!!", b"");
        edit_cpio(&mut cpio);
        let payload = zstd::encode_all(&cpio[..], 0).unwrap();
        let regular = |f: &FileSpec| f.1 & 0o170000 == 0o100000;
        let list = |f: fn(&FileSpec) -> String| files.iter().map(f).collect();
        let (dir, base) = (
            |f: &FileSpec| f.0.rsplit_once('/').unwrap().0.to_string() + "/",
            |f: &FileSpec| f.0.rsplit_once('/').unwrap().1.to_string(),
        );
        let mut tags: Tags = [
            (Tag::RPMTAG_NAME, StringTag("test".into())),
            (Tag::RPMTAG_ENCODING, StringTag("utf-8".into())),
            (Tag::RPMTAG_PAYLOADCOMPRESSOR, StringTag("zstd".into())),
            (Tag::RPMTAG_FILEDIGESTALGO, Int32(vec![8])),
            (
                Tag::RPMTAG_SIZE,
                Int32(vec![files.iter().map(|f| f.2.len() as u32).sum()]),
            ),
            (
                Tag::RPMTAG_FILESIZES,
                Int32(files.iter().map(|f| f.2.len() as u32).collect()),
            ),
            (
                Tag::RPMTAG_FILEMODES,
                Int16(files.iter().map(|f| f.1 as u16).collect()),
            ),
            (
                Tag::RPMTAG_FILEDIGESTS,
                StringArray(
                    files
                        .iter()
                        .map(|f| {
                            if regular(f) {
                                sha256(f.2)
                            } else {
                                String::new()
                            }
                        })
                        .collect(),
                ),
            ),
            (
                Tag::RPMTAG_DIRINDEXES,
                Int32((0..files.len() as u32).collect()),
            ),
            (Tag::RPMTAG_DIRNAMES, StringArray(list(dir))),
            (Tag::RPMTAG_BASENAMES, StringArray(list(base))),
            (
                Tag::RPMTAG_PAYLOADSHA256,
                StringArray(vec![sha256(&payload)]),
            ),
            (Tag::RPMTAG_PAYLOADSIZE, Int64(vec![cpio.len() as u64])),
        ]
        .into_iter()
        .map(|(t, d)| (t as u32, d))
        .collect();
        let mut signature = Tags::new();
        edit(&mut tags, &mut signature);
        let write = |signature: Tags| {
            let mut out = Vec::new();
            let header = |tags: Tags| tags.into_iter().map(|(t, d)| HeaderEntry::new(t, d));
            PackageMetadata {
                lead: Lead::new("test"),
                signature: rpm::Header::from_entries(header(signature), Sig::HEADER_SIGNATURES),
                header: rpm::Header::from_entries(
                    header(tags.clone()),
                    Tag::RPMTAG_HEADERIMMUTABLE,
                ),
            }
            .write(&mut out)
            .unwrap();
            out
        };
        let unsigned = write(Tags::new());
        let offsets = PackageMetadata::parse(&mut &unsigned[..])
            .unwrap()
            .get_package_segment_offsets();
        let digest = sha256(&unsigned[offsets.header as usize..]);
        signature
            .entry(Sig::RPMSIGTAG_SHA256 as u32)
            .or_insert(StringTag(digest));
        [write(signature), payload].concat()
    }

    pub(crate) fn package(files: &[FileSpec]) -> Vec<u8> {
        package_with(files, |_| {}, |_, _| {})
    }

    fn compare_files(rebuilt: &[FileSpec], published: &[FileSpec]) -> PackageReport {
        compare(&package(rebuilt), &package(published)).unwrap()
    }

    const TOOL: &str = "/usr/bin/tool";

    #[test]
    fn other_payload_differences_fail() {
        let (a, b): (FileSpec, FileSpec) = (("/a", 0o100644, b"a"), ("/b", 0o100644, b"b"));
        let cases: [(&[FileSpec], &[FileSpec], &str); 5] = [
            (
                &[(TOOL, 0o100755, b"rebuilt")],
                &[(TOOL, 0o100755, b"publish")],
                "contents differ (",
            ),
            (
                &[("/l", 0o120777, b"a")],
                &[("/l", 0o120777, b"b")],
                "contents differ: a vs b",
            ),
            (
                &[(TOOL, 0o100755, b"x")],
                &[(TOOL, 0o104755, b"x")],
                "cpio entry",
            ),
            (&[a, b], &[b, a], "cpio entry"),
            (&[a, b], &[a, ("/c", 0o100644, b"b")], "cpio entry"),
        ];
        for (rebuilt, published, detail) in cases {
            let report = compare_files(rebuilt, published);
            assert_eq!(report.status, Status::Mismatch, "{detail}");
            assert!(report.files[0].detail.starts_with(detail), "{report:?}");
        }
    }
}
