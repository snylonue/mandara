//! Published editions and uploaded files are independent upstream lists.
use super::*;
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct WenkuNovel {
    title: String,
    title_zh: Option<String>,
    cover: Option<String>,
    authors: Vec<String>,
    artists: Vec<String>,
    introduction: Option<String>,
    keywords: Vec<String>,
    publisher: Option<String>,
    imprint: Option<String>,
    volumes: Vec<Edition>,
    pub(super) volume_jp: Vec<WenkuVolume>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Edition {
    asin: String,
    title: String,
    title_zh: Option<String>,
    cover: Option<String>,
    cover_hires: Option<String>,
    publisher: Option<String>,
    imprint: Option<String>,
    publish_at: Option<i64>,
}

pub(super) fn valid_asin(asin: &str) -> bool {
    asin.len() == 10
        && asin
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

impl WenkuNovel {
    pub(super) fn upload(&self, volume_id: &str) -> Option<&WenkuVolume> {
        self.volume_jp.iter().find(|v| v.volume_id == volume_id)
    }

    // Never assign a changing position, or reuse an ambiguous ASIN, as an ID.
    fn editions(&self) -> impl Iterator<Item = (usize, &Edition)> {
        let mut counts = BTreeMap::new();
        for v in &self.volumes {
            *counts.entry(&v.asin).or_insert(0) += 1;
        }
        self.volumes.iter().enumerate().filter(move |(_, v)| {
            valid_asin(&v.asin) && counts[&v.asin] == 1 && !v.title.trim().is_empty()
        })
    }

    fn series(&self, id: &str) -> Option<SeriesEntry> {
        let title = preferred(&self.title, self.title_zh.as_deref());
        if title.trim().is_empty() {
            return None;
        }
        Some(SeriesEntry {
            id: format!("wenku:{id}"),
            title,
            authors: self.authors.clone(),
            description: self.introduction.clone(),
            cover_url: self.cover.clone(),
            extra: Some(
                json!({
                    "original_title": self.title, "publisher": self.publisher,
                    "imprint": self.imprint, "tags": self.keywords,
                })
                .to_string(),
            ),
        })
    }

    fn book(&self, id: &str, series: &SeriesEntry, index: usize, edition: &Edition) -> BookEntry {
        // Novelia represents publication dates at midnight UTC+8.
        let date = edition
            .publish_at
            .and_then(|seconds| seconds.checked_add(8 * 3600))
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|dt| dt.date_naive().to_string());
        BookEntry {
            id: format!("wenku-asin:{id}:{}", edition.asin),
            title: preferred(&edition.title, edition.title_zh.as_deref()),
            authors: self.authors.clone(),
            description: self.introduction.clone(),
            cover_url: edition
                .cover_hires
                .as_ref()
                .or(edition.cover.as_ref())
                .or(self.cover.as_ref())
                .cloned(),
            extra: Some(
                json!({
                    "original_title": edition.title, "illustrators": self.artists,
                    "publisher": edition.publisher.as_ref().or(self.publisher.as_ref()),
                    "imprint": edition.imprint.as_ref().or(self.imprint.as_ref()),
                    "pub_date": date, "novelia_asin": edition.asin,
                })
                .to_string(),
            ),
            series: Some(series.clone()),
            volume_no: index as u32 + 1,
        }
    }

    pub(super) fn catalog(&self, id: &str) -> Option<SeriesResult> {
        let series = self.series(id)?;
        let books = self
            .editions()
            .map(|(i, v)| self.book(id, &series, i, v))
            .collect();
        Some(SeriesResult { series, books })
    }

    pub(super) fn lookup(&self, id: &str, asin: &str) -> Option<BookEntry> {
        let (i, v) = self.editions().find(|(_, v)| v.asin == asin)?;
        Some(self.book(id, &self.series(id)?, i, v))
    }

    // Strip only known filename decorations, never arbitrary subtitles or numbers.
    fn matches_upload(&self, edition: &Edition, filename: &str) -> bool {
        let Some(stem) = filename
            .strip_suffix(".epub")
            .or_else(|| filename.strip_suffix(".txt"))
        else {
            return false;
        };
        let normalized: String = stem.nfkc().collect();
        let mut stem = normalized.trim();
        for author in &self.authors {
            let suffix = format!(" - {}", author.nfkc().collect::<String>());
            if let Some(rest) = stem.strip_suffix(&suffix) {
                stem = rest.trim_end();
                break;
            }
        }
        for label in [
            &edition.imprint,
            &self.imprint,
            &edition.publisher,
            &self.publisher,
        ]
        .into_iter()
        .flatten()
        {
            let suffix = format!("({})", label.nfkc().collect::<String>());
            if let Some(rest) = stem.strip_suffix(&suffix) {
                stem = rest.trim_end();
                break;
            }
        }
        let key = |s: &str| s.nfkc().filter(|c| !c.is_whitespace()).collect::<String>();
        let stem = key(stem);
        !stem.is_empty()
            && (key(&edition.title) == stem
                || edition.title_zh.as_deref().is_some_and(|t| key(t) == stem))
    }

    pub(super) fn suggestions(
        &self,
        settings: &Settings,
        id: &str,
        asin: &str,
    ) -> Option<Vec<ContentOption>> {
        let (_, edition) = self.editions().find(|(_, v)| v.asin == asin)?;
        let mut options = content_options(settings, id, self);
        options.retain(|option| {
            self.matches_upload(edition, &option.title)
                && !self
                    .volumes
                    .iter()
                    .any(|v| v.asin != asin && self.matches_upload(v, &option.title))
        });
        Some(options)
    }
}
