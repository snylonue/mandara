//! Explicit, bounded recovery for producer-relative references after standard resolution.
use crate::{
    epub_container::Container,
    epub_render::Diagnostic,
    epub_uri::{Reference, resolve},
};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Seek},
    path::{Path, PathBuf},
};

pub(crate) struct ReferenceResolver {
    package: PathBuf,
    declared: HashSet<String>,
    conflicts: HashSet<String>,
    compatible: bool,
}
impl ReferenceResolver {
    pub fn new(
        package: PathBuf,
        resources: impl Iterator<Item = (String, String)>,
        compatible: bool,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Self {
        let mut media = HashMap::new();
        let mut conflicts = HashSet::new();
        let mut duplicates = HashSet::new();
        for (path, mime) in resources {
            if let Some(previous) = media.insert(path.clone(), mime.clone()) {
                if previous != mime {
                    conflicts.insert(path.clone());
                }
                duplicates.insert(path);
            }
        }
        let mut duplicates: Vec<_> = duplicates.into_iter().collect();
        duplicates.sort();
        for path in duplicates {
            note(diagnostics, &package, &path, "duplicate-manifest-resource");
        }
        Self {
            package,
            declared: media.into_keys().collect(),
            conflicts,
            compatible,
        }
    }
    pub fn allows_undeclared_raster_images(&self) -> bool {
        self.compatible
    }

    pub fn resolve<R: Read + Seek>(
        &self,
        container: &Container<R>,
        base: &Path,
        href: &str,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<Reference> {
        let standard = resolve(base, href)?;
        if self.conflicts.contains(&standard.path) {
            note(diagnostics, base, href, "conflicting-manifest-media-types");
            return None;
        }
        let exists = |r: &Reference| {
            self.declared.contains(&r.path)
                && !self.conflicts.contains(&r.path)
                && container.contains(Path::new(&r.path))
        };
        // An exact ZIP entry must not be replaced by an unrelated declared
        // alternative. Resource policy decides whether undeclared bytes are usable.
        if container.contains(Path::new(&standard.path)) || !self.compatible {
            return Some(standard);
        }
        // Do not reinterpret absolute URLs, fragment-only references or active
        // schemes. There is no basename search, remote fetch or ZIP-wide guess.
        let href = href.trim();
        if href.starts_with(['/', '#', '?']) || href.is_empty() {
            return Some(standard);
        }
        let mut candidates = Vec::new();
        if let Some(r) = resolve(&self.package, href).filter(exists) {
            candidates.push(r);
        }
        let mut stripped = href;
        for _ in 0..8 {
            if let Some(s) = stripped
                .strip_prefix("../")
                .or_else(|| stripped.strip_prefix("./"))
            {
                stripped = s;
            } else {
                break;
            }
        }
        if stripped != href
            && let Some(r) = resolve(&self.package, stripped).filter(exists)
        {
            candidates.push(r);
        }
        candidates.sort_by(|a, b| a.path.cmp(&b.path));
        candidates.dedup_by(|a, b| a.path == b.path);
        match candidates.len() {
            1 => {
                note(
                    diagnostics,
                    base,
                    href,
                    "compatibility-opf-relative-reference",
                );
                candidates.pop()
            }
            0 => Some(standard),
            _ => {
                note(diagnostics, base, href, "ambiguous-compatibility-reference");
                Some(standard)
            }
        }
    }
}
fn note(diagnostics: &mut Vec<Diagnostic>, base: &Path, href: &str, reason: &'static str) {
    let document = base.to_string_lossy();
    if !diagnostics.iter().any(|d| {
        d.document == document && d.reference.as_deref() == Some(href) && d.reason == reason
    }) {
        diagnostics.push(Diagnostic {
            document: document.into_owned(),
            reference: Some(href.to_owned()),
            reason,
        });
    }
}

#[cfg(test)]
mod tests;
