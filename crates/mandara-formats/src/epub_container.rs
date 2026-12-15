//! Exact OCF entry access, separate from URL resolution and dependency recovery.
use std::{
    collections::HashSet,
    io::{Read, Seek},
    path::Path,
};

pub(crate) struct Container<R: Read + Seek> {
    archive: zip::ZipArchive<R>,
    entries: HashSet<String>,
}

impl<R: Read + Seek> Container<R> {
    pub fn new(reader: R) -> std::result::Result<Self, zip::result::ZipError> {
        let archive = zip::ZipArchive::new(reader)?;
        let entries = archive.file_names().map(str::to_owned).collect();
        Ok(Self { archive, entries })
    }
    pub fn contains(&self, path: &Path) -> bool {
        path.to_str().is_some_and(|p| self.entries.contains(p))
    }
    pub fn bytes(&mut self, path: &Path) -> Option<Vec<u8>> {
        let mut file = self.archive.by_name(path.to_str()?).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }
    pub fn text(&mut self, path: &Path) -> Option<String> {
        decode_text(&self.bytes(path)?)
    }
}

/// EPUB XML/CSS resources support UTF-8 and BOM-marked UTF-16. Reject malformed
/// input rather than inserting replacement characters into resource URLs.
pub(crate) fn decode_text(bytes: &[u8]) -> Option<String> {
    let utf16 = bytes
        .strip_prefix(&[0xff, 0xfe])
        .map(|b| (encoding_rs::UTF_16LE, b))
        .or_else(|| {
            bytes
                .strip_prefix(&[0xfe, 0xff])
                .map(|b| (encoding_rs::UTF_16BE, b))
        });
    if let Some((encoding, data)) = utf16 {
        let (text, errors) = encoding.decode_without_bom_handling(data);
        return (!errors).then(|| text.into_owned());
    }
    String::from_utf8(
        bytes
            .strip_prefix(&[0xef, 0xbb, 0xbf])
            .unwrap_or(bytes)
            .to_vec(),
    )
    .ok()
}

#[cfg(test)]
mod tests;
