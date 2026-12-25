//! A validator applies to one representation of one sparse resource.
//! The fragment and ETag remain ordinary files. Their binding is a cache
//! consistency check, not a trust boundary against a malicious local writer.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub(crate) struct SparseCache<'a> {
    path: PathBuf,
    url: &'a str,
}

pub(crate) struct Snapshot {
    pub(crate) etag: String,
    pub(crate) content: String,
}

impl<'a> SparseCache<'a> {
    pub(crate) fn new(directory: &Path, index_path: &str, url: &'a str) -> Self {
        Self {
            path: directory.join(index_path),
            url,
        }
    }

    fn binding(&self, etag: &str, content: &str) -> [u8; 32] {
        let mut digest = Sha256::new();
        for part in [self.url, etag, content] {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }
        digest.finalize().into()
    }

    /// Keep these exact bytes until the response arrives. Another request
    /// can replace the files between sending If-None-Match and receiving 304.
    pub(crate) fn load(&self) -> Option<Snapshot> {
        let binding = fs::read(self.path.with_extension("etag.sha256")).ok()?;
        let etag = fs::read_to_string(self.path.with_extension("etag")).ok()?;
        let content = fs::read_to_string(&self.path).ok()?;
        (is_entity_tag(&etag) && binding == self.binding(&etag, &content))
            .then_some(Snapshot { etag, content })
    }

    /// Cache writes are best effort. A missing, legacy or torn binding
    /// forces an unconditional request on the next read.
    pub(crate) fn store(&self, content: &str, etag: Option<&str>) {
        let binding = self.path.with_extension("etag.sha256");
        let validator = self.path.with_extension("etag");
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(&binding);
        if fs::write(&self.path, content).is_err() {
            return;
        }
        let Some(etag) = etag.filter(|value| is_entity_tag(value)) else {
            let _ = fs::remove_file(validator);
            return;
        };
        if fs::write(validator, etag).is_ok() {
            let _ = fs::write(binding, self.binding(etag, content));
        }
    }
}

// If-None-Match accepts wildcards and lists, but neither identifies the
// single cached response. Only replay an individual strong or weak ETag.
fn is_entity_tag(value: &str) -> bool {
    value
        .strip_prefix("W/")
        .unwrap_or(value)
        .strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .is_some_and(|opaque| opaque.bytes().all(|b| b.is_ascii_graphic() && b != b'"'))
}
