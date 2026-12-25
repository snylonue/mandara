//! One search window across the independently paginated Web and Wenku APIs.
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WenkuOutline {
    id: String,
    title: String,
    title_zh: Option<String>,
    cover: Option<String>,
}

impl From<WenkuOutline> for CatalogEntry {
    fn from(n: WenkuOutline) -> Self {
        Self::Series(SeriesEntry {
            id: format!("wenku:{}", n.id),
            title: preferred(&n.title, n.title_zh.as_deref()),
            authors: vec![],
            description: None,
            cover_url: n.cover,
            extra: Some(json!({"original_title": n.title}).to_string()),
        })
    }
}

impl From<WebOutline> for CatalogEntry {
    fn from(n: WebOutline) -> Self {
        Self::Single(BookEntry {
            id: web_id(&n.provider_id, &n.novel_id),
            title: preferred(&n.title_jp, n.title_zh.as_deref()),
            authors: vec![],
            description: None,
            cover_url: None,
            extra: Some(json!({"original_title": n.title_jp}).to_string()),
            series: None,
            volume_no: 0,
        })
    }
}

impl Settings {
    fn search_url(&self, catalog: &str, query: &str, page: u32) -> Option<Url> {
        let mut url = self.url(&["api", catalog])?;
        url.query_pairs_mut()
            .append_pair("page", &page.to_string())
            .append_pair("pageSize", &PAGE_SIZE.to_string())
            .append_pair("query", query)
            .append_pair("level", "0");
        Some(url)
    }

    pub(super) fn search(
        &self,
        state: &State,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> SearchResult {
        // An unavailable catalog (e.g. guest Web search) must not hide the other.
        // Stop the whole search after login failure rather than resubmitting credentials.
        let can_continue = || {
            (self.username.is_empty() && self.password.is_empty())
                || self.cached_token(state).is_some()
        };
        // An exhausted Wenku catalog can shift the Web window within the same page.
        let mut web_pages = std::collections::BTreeMap::<u32, Page<WebOutline>>::new();
        let web = |start| {
            search_pages(start, limit, |page| {
                if let Some(cached) = web_pages.get(&page) {
                    return Some(cached.clone());
                }
                let mut url = self.search_url("novel", query, page)?;
                url.query_pairs_mut()
                    .append_pair("provider", &self.providers.join(","))
                    .append_pair("type", "0")
                    .append_pair("translate", "0")
                    .append_pair("sort", "0");
                let result: Page<WebOutline> = self.get(state, &url)?;
                web_pages.insert(page, result.clone());
                Some(result)
            })
            .or_else(|| can_continue().then(Default::default))
        };
        let wenku = |start| {
            search_pages::<WenkuOutline>(start, limit, |page| {
                self.get(state, &self.search_url("wenku", query, page)?)
            })
            .or_else(|| can_continue().then(Default::default))
        };
        let (total, items) = mixed(offset, limit, web, wenku).unwrap_or_default();
        SearchResult { total, items }
    }
}

// Alternate hits starting with Web. Once a catalog is exhausted, all remaining
// positions belong to the other catalog, including on random-access pages.
pub(super) fn mixed<W: Into<CatalogEntry>, K: Into<CatalogEntry>>(
    offset: u32,
    limit: u32,
    mut web: impl FnMut(u32) -> Option<(u64, Vec<W>)>,
    wenku: impl FnOnce(u32) -> Option<(u64, Vec<K>)>,
) -> Option<(u64, Vec<CatalogEntry>)> {
    if limit == 0 {
        return Some((0, vec![]));
    }
    let web_start = offset.div_ceil(2);
    let (mut web_total, mut books) = web(web_start)?;
    let wenku_start = offset - web_total.min(u64::from(web_start)) as u32;
    let (wenku_total, series) = wenku(wenku_start)?;
    if wenku_total < u64::from(wenku_start) && web_total > u64::from(web_start) {
        (web_total, books) = web(offset - wenku_total as u32)?;
    }
    let mut books = books.into_iter().map(Into::into);
    let mut series = series.into_iter().map(Into::into);
    let items = (0..limit.min(PAGE_SIZE))
        .map_while(|i| {
            if i % 2 == offset % 2 {
                books.next().or_else(|| series.next())
            } else {
                series.next().or_else(|| books.next())
            }
        })
        .collect();
    Some((web_total.saturating_add(wenku_total), items))
}
