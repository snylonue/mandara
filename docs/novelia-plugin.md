# Novelia source plugin

The guest adapts [Novelia](https://n.novelia.cc) as a single searchable source. Web novels provide individual books with lazy chapters. Wenku provides series, published volumes and independently selectable EPUB/TXT uploads. Both deliver Chinese–Japanese parallel text.

## Build and register

```sh
./scripts/build-plugins.sh novelia
cp plugins-built/novelia.wasm data/plugins/
```

Restart the server, then register the component in the admin UI. Nix package discovery includes it as `mandara-plugin-novelia`. One search alternates between web books and Wenku series, starting with web and continuing with the remaining results when one catalog runs out. An unavailable catalog, such as web search for guests, does not hide results from the other. Open a Wenku series to choose individual volumes. You can also attach Wenku files to existing books from other sources.

## Configuration and login

| Configuration | Meaning |
| --- | --- |
| `base-url` | Site root, default `https://n.novelia.cc`; omit `/api`. |
| `providers` | Web-search sources, all enabled by default: syosetu, kakuyomu, hameln, pixiv, alphapolis, novelup. Submitted as configured, including an empty list (`provider=`); upstream determines its meaning. |
| `translation` | `0`: GPT → Sakura → Youdao; `1`: GPT only; `2`: Sakura only; `3`: Youdao only. Legacy index `4` now aliases `0` so existing instances still validate. |
| `username` | Account email or username, default empty. Submitted exactly as configured. |
| `password` | Account password, default empty. Leading/trailing whitespace is preserved. |
| `auth-url` | Authentication service root, default `https://auth.novelia.cc`; omit `/api`. The plugin adds no scheme/host restrictions beyond URL parsing; host fetch policy still applies. |

Both account fields empty means anonymous access. Web search needs login on the live deployment, while public Wenku search, details, downloads and web details/chapters are available anonymously. If either account field is supplied, both values are submitted without trimming or local completeness checks; upstream decides whether they are valid. A failed login makes API calls unavailable rather than silently falling back to guest access.

The plugin posts `{app: "n", username, password}` to the configured authentication service's `/api/v1/auth/login` and uses the successful response body verbatim as the API Bearer token, without checking JWT structure. Login is lazy. Successful tokens are persisted under `auth:v1` in instance state and reused across calls and server restarts. A SHA-256 fingerprint binds the entry to the exact API URL, authentication URL, username and password; changing any of them prevents reuse. No JWT parsing, guest clock or browser refresh cookie is needed: the API determines validity. A cached token rejected with 401 is removed, followed by one new login and a retry of that GET. A freshly issued rejected token, a failed login, and 403 responses never trigger another password submission. Each authenticated request reads the token directly from instance state; no token or failure cache lives in guest settings. State errors degrade to per-request login, while GET retries keep the selected token request-local. Illustration requests receive neither credentials nor the Bearer token.

Only use trusted site and authentication endpoints, preferably HTTPS. Credentials are stored in ordinary instance configuration, and cached Bearer tokens in instance state, **not encrypted by this plugin**; protect administrator access and database backups. The admin form masks password fields visually, which is not a storage security boundary. Real credentials are never supplied as defaults or committed to the repository; login logs omit passwords, tokens and response bodies.

## Book and file selection

A Wenku series accepts a site ID, its `/wenku/` URL or `wenku:<id>`. Its published volumes come from `volumes`, not the upload list. Members use `wenku-asin:<id>:<ASIN>` for metadata lookup and refresh. Missing, malformed or duplicate ASINs are skipped; order affects only the display number. Titles prefer Chinese when present. Series metadata includes authors, introduction, cover, publisher and tags. Volumes add illustrators, publication date, ASIN and edition-specific cover and publisher where available.

A member's content suggestions include only filenames matching that volume's Japanese or Chinese title unambiguously. Matching normalizes width and whitespace and recognizes known author and imprint/publisher suffixes. It never pairs uploads by position. For other filenames, use the series reference and choose explicitly.

Users never need an upload filename, percent encoding, or a constructed content ID. In a content-source picker, enter a Wenku book ID such as `6806f70f2d549f092c9ae862`, or paste `https://n.novelia.cc/wenku/6806f70f2d549f092c9ae862`, then click **列出文件**. Every public Japanese upload appears by its original filename; files without a translation under the current configuration remain visible but disabled. Select one file for a book, or use the listed files for explicit series-volume matching. Neither listing nor selecting a draft downloads files or imports Wenku metadata.

Web novels accept their website URL (`/novel/<providerId>/<novelId>`) or the existing `web:<providerId>:<novelId>` book reference and offer one chapter collection.

The `content-list` capability calls `list-content` through `GET /api/plugins/{id}/content-options?q=...`. Returned IDs are internal selection tokens; the frontend passes the selected token unchanged to acquisition. Wenku tokens use the upstream upload filename scoped by its book ID, preserving exact spelling and stable identity across upload reordering. These `wenku-volume:` content IDs are independent of the published volumes' metadata IDs. Admin-only Chinese uploads (`volumeZh`) are not exposed.

Wenku declares file-mode content and returns a bilingual EPUB/TXT through `get-book-file`. Web novels declare chapter-mode content: TOC headings without chapter IDs are omitted, and each chapter call resolves its index to the upstream chapter ID. Prose is escaped HTML; original `<图片>URL` markers become stored-image figures (failed image downloads retain the HTTP(S) URL).

Both sources deliver Chinese first, then Japanese. Web renders each translation immediately before its original, without duplicating blank or identical lines or illustrations. Automatic mode chooses the first complete translation array, falling back to Japanese. A fixed translator with no complete array returns unavailable; empty chapters remain valid. Wenku requires a positive chapter count for a selected translator. Downloads use `mode=zh-jp&translationsMode=priority` with repeated `translations` parameters. Partial translations remain partial: the upstream exporter retains original EPUB chapters or inserts missing-translation notes in TXT. The plugin never starts translation jobs.

Translation settings are not encoded into content IDs. Changing the translator or upstream file can change the returned bytes without changing the ID; rebuild cached content when necessary. Search totals are estimates until the final upstream page. GET transport/timeouts and 5xx have at most one retry; 401 has only the cached-token recovery described above, while 403/404/429 are final. The host request timeout includes the entire download.

## Upgrade from earlier builds

`catalog`, `access-token` and `volume-files` have been removed. Save the new configuration with username/password if login is needed. `wenku-asin:...` identifies metadata only. Existing `wenku-volume:` file IDs and `web:` book IDs remain valid. Cached chapters and previously downloaded files do not change automatically; fetch the content again to get parallel text.

## Verification

```sh
cargo test -p novelia-plugin
./scripts/build-plugins.sh novelia
cargo test -p mandara-plugin --test novelia compiled_guest -- --ignored
cargo test -p mandara-plugin --test novelia_auth_cache -- --ignored
cargo test -p mandara-plugin --test image_cache compiled_guest_novelia -- --ignored
# Opt-in live validation (downloads one translated EPUB):
cargo test -p mandara-plugin --test novelia live_guest -- --ignored
```

Mock integration tests exercise the actual Wasm component, verbatim account/password JSON, opaque token use, persistent token reuse, bounded 401 recovery, credential/endpoint invalidation, upstream rejection of incomplete credentials, illustration isolation, mixed search, Wenku series and volume lookups, scoped suggestions and bilingual file redirects. A captured upload-list fixture tests exact volumeId addressing independently of metadata.

Set `NOVELIA_TEST_USERNAME` and `NOVELIA_TEST_PASSWORD` in the test process environment to also validate the guest's login and authenticated web search. Never persist real credentials in test fixtures or shell history. Live tests are opt-in because network availability, permissions and upstream catalog data can change.

The upstream contract was inspected at [cbfd3f8](https://github.com/auto-novel/auto-novel/tree/cbfd3f8bf754d848c7401812b3922ad3677cc355): [web API](https://github.com/auto-novel/auto-novel/blob/cbfd3f8bf754d848c7401812b3922ad3677cc355/web/src/api/WebNovelApi.ts) and [Wenku routes](https://github.com/auto-novel/auto-novel/blob/cbfd3f8bf754d848c7401812b3922ad3677cc355/server/src/main/kotlin/api/RouteWenkuNovel.kt). Login uses the [official authentication API](https://github.com/auto-novel/auth/blob/8a7152d1965fa14921941948b918a7a9e7431cd4/apps/api/internal/service/auth/auth.go). Upload fields were checked against [live Wenku data](https://n.novelia.cc/api/wenku/6806f70f2d549f092c9ae862).
