use crate::config::{SearchBackendKind, WebConfig};
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::AUTHORIZATION;
use rs_trafilatura::{extract_with_options, Options};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::time::Duration;

const WEB_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_WEB_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
/// A page title sits in the document head, so a title fetch reads at most
/// this much of the body and parses what it got.
const MAX_TITLE_RESPONSE_BYTES: usize = 1024 * 1024;
/// How far into a document a `<meta charset>` declaration counts, as in
/// the HTML encoding sniffing algorithm.
const CHARSET_SNIFF_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchReport {
    pub backend: String,
    pub query: String,
    pub results: Vec<WebSearchResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebFetchReport {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub mode: String,
    pub content: String,
    /// The page's title for an HTML response, normalized as in
    /// [`html_page_title`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Where [`WebFetchReport::title`] came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<PageTitleSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
}

/// Where a page title came from, in the order they are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageTitleSource {
    /// The document's `<title>` element.
    Title,
    /// `<meta property="og:title">`, for a page without a usable `<title>`.
    OpenGraph,
    /// `<meta name="twitter:title">`, after Open Graph.
    Twitter,
    /// The URL's last path segment, for a response that is not HTML (a PDF
    /// or an image), as Auto Link Title does.
    FileName,
}

/// A normalized page title: whitespace runs (line breaks included) folded
/// to one space, control characters dropped, trimmed, never empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageTitle {
    pub title: String,
    pub source: PageTitleSource,
}

/// Limits for [`fetch_page_title`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageTitleOptions {
    /// The whole request, per hop.
    pub timeout: Duration,
    /// Redirects followed before giving up; each target is checked again.
    pub max_redirects: usize,
}

impl Default for PageTitleOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_redirects: 5,
        }
    }
}

/// What a title fetch found. `title` is `None` for an HTML page without
/// any usable title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageTitleFetch {
    pub url: String,
    /// The URL that answered, after redirects.
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<PageTitle>,
}

/// A failed title fetch. `retryable` marks failures worth another attempt:
/// timeouts, connection errors, HTTP 429, and server errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageTitleError {
    pub message: String,
    pub retryable: bool,
}

impl PageTitleError {
    fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }
}

impl std::fmt::Display for PageTitleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedWebContent {
    pub report: WebFetchReport,
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWebSearchBackend {
    pub kind: SearchBackendKind,
    pub backend: String,
    pub base_url: String,
    api_key: Option<String>,
}

pub fn html_to_markdown(html: &str, url: Option<&str>) -> Result<String, String> {
    extract_markdown(html, url)
}

pub fn prepare_search_backend(
    config: &WebConfig,
    backend_override: Option<SearchBackendKind>,
) -> Result<PreparedWebSearchBackend, String> {
    let effective_kind = backend_override.unwrap_or(config.search.backend);
    if effective_kind == SearchBackendKind::Disabled {
        return Err(
            "web search is disabled; set `[web.search].backend` to another provider or pass `--backend <name>`"
                .to_string(),
        );
    }
    if effective_kind == SearchBackendKind::Auto {
        for kind in [
            SearchBackendKind::Kagi,
            SearchBackendKind::Exa,
            SearchBackendKind::Tavily,
            SearchBackendKind::Brave,
            SearchBackendKind::Ollama,
        ] {
            let Some(api_key_env) = kind.default_api_key_env() else {
                continue;
            };
            let Ok(api_key) = std::env::var(api_key_env) else {
                continue;
            };
            return Ok(PreparedWebSearchBackend {
                kind,
                backend: search_backend_name(kind).to_string(),
                base_url: kind.default_base_url().to_string(),
                api_key: Some(api_key),
            });
        }

        return Ok(PreparedWebSearchBackend {
            kind: SearchBackendKind::Duckduckgo,
            backend: search_backend_name(SearchBackendKind::Duckduckgo).to_string(),
            base_url: config.search.effective_base_url().to_string(),
            api_key: None,
        });
    }

    let api_key = match backend_override {
        Some(_) => effective_kind
            .default_api_key_env()
            .map(load_api_key)
            .transpose()?,
        None => config
            .search
            .effective_api_key_env()
            .map(load_api_key)
            .transpose()?,
    };
    let base_url = if backend_override.is_some() {
        effective_kind.default_base_url().to_string()
    } else {
        config.search.effective_base_url().to_string()
    };

    Ok(PreparedWebSearchBackend {
        kind: effective_kind,
        backend: search_backend_name(effective_kind).to_string(),
        base_url,
        api_key,
    })
}

#[allow(clippy::too_many_lines)]
pub fn search_web(
    user_agent: &str,
    backend: &PreparedWebSearchBackend,
    query: &str,
    limit: usize,
) -> Result<WebSearchReport, String> {
    let client = build_web_client(user_agent)?;
    let results = match backend.kind {
        SearchBackendKind::Disabled => {
            return Err("web search is disabled".to_string());
        }
        SearchBackendKind::Duckduckgo | SearchBackendKind::Auto => {
            let response = client
                .get(&backend.base_url)
                .query(&[("q", query)])
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "DuckDuckGo search failed with status {}",
                    response.status()
                ));
            }
            let html = response.text().map_err(|error| error.to_string())?;
            let results = parse_duckduckgo_search_results(&html, limit.max(1));
            if results.is_empty() {
                return Err("unexpected DuckDuckGo response shape".to_string());
            }
            results
        }
        SearchBackendKind::Kagi => {
            let limit_value = limit.max(1).to_string();
            let response = client
                .get(&backend.base_url)
                .header(
                    AUTHORIZATION,
                    format!("Bot {}", required_api_key(backend, "Kagi")?),
                )
                .query(&[("q", query), ("limit", limit_value.as_str())])
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "web search failed with status {}",
                    response.status()
                ));
            }
            let payload = response
                .json::<serde_json::Value>()
                .map_err(|error| error.to_string())?;
            parse_search_results(&payload).ok_or_else(|| {
                "web search backend returned an unexpected payload shape".to_string()
            })?
        }
        SearchBackendKind::Exa => {
            let response = client
                .post(&backend.base_url)
                .header("x-api-key", required_api_key(backend, "Exa")?)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&serde_json::json!({
                    "query": query,
                    "numResults": limit.max(1),
                    "type": "neural",
                    "useAutoprompt": true,
                    "contents": { "text": { "maxCharacters": 500 } }
                }))
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "Exa search failed with status {}",
                    response.status()
                ));
            }
            let payload = response
                .json::<serde_json::Value>()
                .map_err(|error| error.to_string())?;
            payload
                .get("results")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "unexpected Exa response shape".to_string())?
                .iter()
                .filter_map(|item| {
                    let title = item
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let url = item.get("url").and_then(serde_json::Value::as_str)?;
                    let snippet = item
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| item.get("snippet").and_then(serde_json::Value::as_str))
                        .unwrap_or_default();
                    Some(WebSearchResult {
                        title: title.to_string(),
                        url: url.to_string(),
                        snippet: snippet.to_string(),
                    })
                })
                .collect()
        }
        SearchBackendKind::Tavily => {
            let response = client
                .post(&backend.base_url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&serde_json::json!({
                    "api_key": required_api_key(backend, "Tavily")?,
                    "query": query,
                    "max_results": limit.max(1),
                    "search_depth": "basic"
                }))
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "Tavily search failed with status {}",
                    response.status()
                ));
            }
            let payload = response
                .json::<serde_json::Value>()
                .map_err(|error| error.to_string())?;
            payload
                .get("results")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "unexpected Tavily response shape".to_string())?
                .iter()
                .filter_map(|item| {
                    let title = item
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let url = item.get("url").and_then(serde_json::Value::as_str)?;
                    let snippet = item
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    Some(WebSearchResult {
                        title: title.to_string(),
                        url: url.to_string(),
                        snippet: snippet.to_string(),
                    })
                })
                .collect()
        }
        SearchBackendKind::Brave => {
            let count = limit.clamp(1, 20).to_string();
            let response = client
                .get(&backend.base_url)
                .header("Accept", "application/json")
                .header("Accept-Encoding", "gzip")
                .header("X-Subscription-Token", required_api_key(backend, "Brave")?)
                .query(&[("q", query), ("count", count.as_str())])
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "Brave search failed with status {}",
                    response.status()
                ));
            }
            let payload = response
                .json::<serde_json::Value>()
                .map_err(|error| error.to_string())?;
            payload
                .get("web")
                .and_then(|web| web.get("results"))
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "unexpected Brave response shape".to_string())?
                .iter()
                .filter_map(|item| {
                    let title = item
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let url = item.get("url").and_then(serde_json::Value::as_str)?;
                    let snippet = item
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    Some(WebSearchResult {
                        title: title.to_string(),
                        url: url.to_string(),
                        snippet: snippet.to_string(),
                    })
                })
                .collect()
        }
        SearchBackendKind::Ollama => {
            let response = client
                .post(&backend.base_url)
                .header(
                    AUTHORIZATION,
                    format!("Bearer {}", required_api_key(backend, "Ollama")?),
                )
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&serde_json::json!({
                    "query": query,
                    "max_results": limit.clamp(1, 10),
                }))
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "Ollama search failed with status {}",
                    response.status()
                ));
            }
            let payload = response
                .json::<serde_json::Value>()
                .map_err(|error| error.to_string())?;
            payload
                .get("results")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| "unexpected Ollama response shape".to_string())?
                .iter()
                .filter_map(|item| {
                    let title = item
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let url = item.get("url").and_then(serde_json::Value::as_str)?;
                    let snippet = item
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    Some(WebSearchResult {
                        title: title.to_string(),
                        url: url.to_string(),
                        snippet: snippet.to_string(),
                    })
                })
                .collect()
        }
    };

    Ok(WebSearchReport {
        backend: backend.backend.clone(),
        query: query.to_string(),
        results,
    })
}

pub fn fetch_web(config: &WebConfig, url: &str, mode: &str) -> Result<WebFetchReport, String> {
    fetch_web_content(config, url, mode).map(|fetched| fetched.report)
}

pub fn fetch_web_content(
    config: &WebConfig,
    url: &str,
    mode: &str,
) -> Result<FetchedWebContent, String> {
    let client = build_web_client(&config.user_agent)?;
    if !robots_allow_fetch(&client, url, &config.user_agent) {
        return Err("fetch blocked by robots.txt (best-effort check)".to_string());
    }

    let response = client.get(url).send().map_err(|error| error.to_string())?;
    if response.status().is_redirection() {
        return Err(format!(
            "web fetch refused HTTP redirect with status {}; fetch the redirected URL separately so network permissions can be checked",
            response.status()
        ));
    }
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    if response
        .content_length()
        .is_some_and(|length| length > MAX_WEB_RESPONSE_BYTES as u64)
    {
        return Err(format!(
            "web response exceeds maximum size of {MAX_WEB_RESPONSE_BYTES} bytes"
        ));
    }
    let mut bytes = Vec::new();
    response
        .take((MAX_WEB_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_WEB_RESPONSE_BYTES {
        return Err(format!(
            "web response exceeds maximum size of {MAX_WEB_RESPONSE_BYTES} bytes"
        ));
    }

    let title = is_html(&content_type)
        .then(|| html_page_title(&decode_html(&bytes, &content_type)))
        .flatten();
    Ok(FetchedWebContent {
        report: WebFetchReport {
            url: url.to_string(),
            status,
            content_type: content_type.clone(),
            mode: mode.to_string(),
            content: render_fetched_content(&bytes, &content_type, url, mode)?,
            title_source: title.as_ref().map(|title| title.source),
            title: title.map(|title| title.title),
            saved: None,
        },
        raw_bytes: bytes,
    })
}

/// The title of an HTML document: its `<title>`, else its Open Graph title,
/// else its Twitter card title, each normalized by [`normalize_page_title`].
/// Entities are decoded and markup inside the element is read as text.
#[must_use]
pub fn html_page_title(html: &str) -> Option<PageTitle> {
    let document = dom_query::Document::from(html);
    let element_text = |selector: &str| {
        let selection = document.select(selector).first();
        selection
            .exists()
            .then(|| normalize_page_title(&selection.text()))
            .flatten()
    };
    let meta_content = |selector: &str| {
        document
            .select(selector)
            .first()
            .attr("content")
            .and_then(|content| normalize_page_title(&content))
    };
    // `head > title` leaves out SVG `<title>` elements, which name a
    // drawing, not the page; html5ever moves a stray early `<title>` into
    // the head as browsers do.
    [
        (element_text("head > title"), PageTitleSource::Title),
        (
            meta_content(r#"meta[property="og:title"]"#),
            PageTitleSource::OpenGraph,
        ),
        (
            meta_content(r#"meta[name="twitter:title"]"#),
            PageTitleSource::Twitter,
        ),
    ]
    .into_iter()
    .find_map(|(title, source)| title.map(|title| PageTitle { title, source }))
}

/// Fold whitespace runs (line breaks and no-break spaces included) to one
/// space, drop control characters, and trim; `None` when nothing is left.
#[must_use]
pub fn normalize_page_title(raw: &str) -> Option<String> {
    let mut title = String::with_capacity(raw.len());
    let mut pending_space = false;
    for character in raw.chars() {
        if character.is_whitespace() {
            pending_space = !title.is_empty();
        } else if !character.is_control() {
            if pending_space {
                title.push(' ');
                pending_space = false;
            }
            title.push(character);
        }
    }
    (!title.is_empty()).then_some(title)
}

/// Fetch a page's title. Unlike [`fetch_web_content`], this follows up to
/// `options.max_redirects` redirects, because most link targets redirect
/// somewhere (`http` to `https`, a short link to its page); every URL it
/// requests, the first included, goes through `check_url` (the caller's
/// network permissions) and the robots.txt check first, only `http` and
/// `https` are requested, and a redirect from HTTPS to plain HTTP is
/// refused. The body is read up to a 1 MiB cap and decoded by its declared
/// charset.
///
/// # Errors
///
/// Returns a [`PageTitleError`] for a refused or failed request or a
/// non-success status.
pub fn fetch_page_title(
    config: &WebConfig,
    url: &str,
    options: &PageTitleOptions,
    check_url: &dyn Fn(&str) -> Result<(), String>,
) -> Result<PageTitleFetch, PageTitleError> {
    let client = Client::builder()
        .user_agent(&config.user_agent)
        .timeout(options.timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| PageTitleError::fatal(error.to_string()))?;
    let mut current = reqwest::Url::parse(url)
        .map_err(|error| PageTitleError::fatal(format!("invalid URL: {error}")))?;
    let mut redirects = 0;
    let response = loop {
        if !matches!(current.scheme(), "http" | "https") {
            return Err(PageTitleError::fatal(format!(
                "unsupported URL scheme `{}`",
                current.scheme()
            )));
        }
        check_url(current.as_str()).map_err(PageTitleError::fatal)?;
        if !robots_allow_fetch(&client, current.as_str(), &config.user_agent) {
            return Err(PageTitleError::fatal(
                "fetch blocked by robots.txt (best-effort check)",
            ));
        }
        let response = client
            .get(current.clone())
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1",
            )
            .send()
            .map_err(|error| PageTitleError {
                retryable: error.is_timeout() || error.is_connect(),
                message: error.to_string(),
            })?;
        let status = response.status();
        if !status.is_redirection() {
            break response;
        }
        if redirects == options.max_redirects {
            return Err(PageTitleError::fatal(format!(
                "too many redirects (limit {})",
                options.max_redirects
            )));
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                PageTitleError::fatal(format!("HTTP {status} redirect without a Location"))
            })?;
        let next = current.join(location).map_err(|error| {
            PageTitleError::fatal(format!("invalid redirect Location `{location}`: {error}"))
        })?;
        if current.scheme() == "https" && next.scheme() == "http" {
            return Err(PageTitleError::fatal(format!(
                "refused redirect from HTTPS to plain HTTP ({next})"
            )));
        }
        current = next;
        redirects += 1;
    };

    let status = response.status();
    if !status.is_success() {
        return Err(PageTitleError {
            message: format!("HTTP {status}"),
            retryable: status.as_u16() == 429 || status.is_server_error(),
        });
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let title = if is_html(&content_type) {
        let mut bytes = Vec::new();
        response
            .take(MAX_TITLE_RESPONSE_BYTES as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| PageTitleError {
                message: error.to_string(),
                retryable: true,
            })?;
        html_page_title(&decode_html(&bytes, &content_type))
    } else {
        url_file_name(&current).map(|title| PageTitle {
            title,
            source: PageTitleSource::FileName,
        })
    };
    Ok(PageTitleFetch {
        url: url.to_string(),
        final_url: current.to_string(),
        status: status.as_u16(),
        content_type,
        title,
    })
}

fn is_html(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence == "text/html" || essence == "application/xhtml+xml"
}

/// Decode an HTML body: a byte order mark wins, then the Content-Type
/// charset, then a `<meta charset>` or `http-equiv` declaration in the
/// first 1024 bytes, then UTF-8. Undecodable bytes become U+FFFD.
fn decode_html(bytes: &[u8], content_type: &str) -> String {
    let declared = content_type
        .split(';')
        .skip(1)
        .find_map(|parameter| {
            let (key, value) = parameter.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches(['"', '\'']).to_string())
        })
        .or_else(|| {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(CHARSET_SNIFF_BYTES)]);
            Regex::new(r#"(?i)<meta[^>]*?charset\s*=\s*["']?\s*([A-Za-z0-9_.:-]+)"#)
                .expect("regex should compile")
                .captures(&head)
                .map(|captures| captures[1].to_string())
        });
    let encoding = declared
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(bytes).0.into_owned()
}

/// The last non-empty path segment, percent-decoded.
fn url_file_name(url: &reqwest::Url) -> Option<String> {
    let segment = url
        .path_segments()?
        .rev()
        .find(|segment| !segment.is_empty())?;
    let decoded =
        crate::link_diagnostics::percent_decode(segment).unwrap_or_else(|| segment.to_string());
    normalize_page_title(&decoded)
}

fn extract_markdown(html: &str, url: Option<&str>) -> Result<String, String> {
    let options = Options {
        output_markdown: true,
        include_links: true,
        include_tables: true,
        favor_precision: true,
        url: url.map(ToOwned::to_owned),
        ..Options::default()
    };
    let result = extract_with_options(html, &options).map_err(|error| {
        format!(
            "rs-trafilatura extraction failed: {error}; retry with HTML or raw output if you need the original page"
        )
    })?;
    result
        .content_markdown
        .as_deref()
        .filter(|content| !content.trim().is_empty())
        .map(normalize_markdown)
        .or_else(|| {
            (!result.content_text.trim().is_empty())
                .then(|| normalize_plain_text(&result.content_text))
        })
        .ok_or_else(|| {
            "rs-trafilatura could not extract readable main content from the fetched HTML; retry with HTML or raw output if you need the original page".to_string()
        })
}

fn normalize_markdown(content: &str) -> String {
    Regex::new(r"\n{3,}")
        .expect("regex should compile")
        .replace_all(content.trim(), "\n\n")
        .into_owned()
}

fn normalize_plain_text(content: &str) -> String {
    Regex::new(r"\n{3,}")
        .expect("regex should compile")
        .replace_all(content.trim(), "\n\n")
        .into_owned()
}

fn load_api_key(env_name: &str) -> Result<String, String> {
    std::env::var(env_name).map_err(|_| format!("missing web search API key env var {env_name}"))
}

fn required_api_key<'a>(
    backend: &'a PreparedWebSearchBackend,
    backend_name: &str,
) -> Result<&'a str, String> {
    backend.api_key.as_deref().ok_or_else(|| {
        format!("configured web search backend `{backend_name}` requires an API key env var")
    })
}

fn search_backend_name(kind: SearchBackendKind) -> &'static str {
    match kind {
        SearchBackendKind::Disabled => "disabled",
        SearchBackendKind::Auto => "auto",
        SearchBackendKind::Duckduckgo => "duckduckgo",
        SearchBackendKind::Kagi => "kagi",
        SearchBackendKind::Exa => "exa",
        SearchBackendKind::Tavily => "tavily",
        SearchBackendKind::Brave => "brave",
        SearchBackendKind::Ollama => "ollama",
    }
}

fn build_web_client(user_agent: &str) -> Result<Client, String> {
    Client::builder()
        .user_agent(user_agent)
        .timeout(WEB_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

fn parse_search_results(payload: &serde_json::Value) -> Option<Vec<WebSearchResult>> {
    let results = payload
        .get("data")
        .and_then(serde_json::Value::as_array)
        .or_else(|| payload.get("results").and_then(serde_json::Value::as_array))?;

    Some(
        results
            .iter()
            .filter_map(|item| {
                let title = item
                    .get("title")
                    .or_else(|| item.get("t"))
                    .and_then(serde_json::Value::as_str)?;
                let url = item
                    .get("url")
                    .or_else(|| item.get("u"))
                    .and_then(serde_json::Value::as_str)?;
                let snippet = item
                    .get("snippet")
                    .or_else(|| item.get("desc"))
                    .or_else(|| item.get("body"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                Some(WebSearchResult {
                    title: title.to_string(),
                    url: url.to_string(),
                    snippet: snippet.to_string(),
                })
            })
            .collect(),
    )
}

fn parse_duckduckgo_search_results(html: &str, limit: usize) -> Vec<WebSearchResult> {
    let title_regex = Regex::new(
        r#"(?is)<a[^>]*class="[^"]*\bresult__a\b[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#,
    )
    .expect("regex should compile");
    let snippet_regex = Regex::new(
        r#"(?is)<(?:a|div)[^>]*class="[^"]*\bresult__snippet\b[^"]*"[^>]*>(.*?)</(?:a|div)>"#,
    )
    .expect("regex should compile");
    let snippets = snippet_regex
        .captures_iter(html)
        .filter_map(|captures| {
            captures
                .get(1)
                .map(|value| strip_html_fragment(value.as_str()))
        })
        .collect::<Vec<_>>();

    title_regex
        .captures_iter(html)
        .enumerate()
        .take(limit)
        .filter_map(|(index, captures)| {
            let url = captures.get(1)?.as_str();
            let title = captures.get(2)?.as_str();
            Some(WebSearchResult {
                title: strip_html_fragment(title),
                url: normalize_duckduckgo_result_url(url),
                snippet: snippets.get(index).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

fn strip_html_fragment(fragment: &str) -> String {
    let stripped = Regex::new(r"(?is)<[^>]+>")
        .expect("regex should compile")
        .replace_all(fragment, "")
        .into_owned();
    decode_html_entities(stripped.trim())
}

fn normalize_duckduckgo_result_url(url: &str) -> String {
    if let Ok(parsed) = reqwest::Url::parse(url) {
        if let Some(target) = parsed
            .query_pairs()
            .find_map(|(key, value)| (key == "uddg").then(|| value.into_owned()))
        {
            return target;
        }
    }
    if let Some(url) = url.strip_prefix("//") {
        return format!("https://{url}");
    }
    url.to_string()
}

fn render_fetched_content(
    bytes: &[u8],
    content_type: &str,
    url: &str,
    mode: &str,
) -> Result<String, String> {
    let rendered = String::from_utf8_lossy(bytes).to_string();
    match mode {
        "raw" | "html" => Ok(rendered),
        _ => {
            if content_type.contains("html") {
                html_to_markdown(&rendered, Some(url))
            } else {
                Ok(rendered)
            }
        }
    }
}

fn decode_html_entities(input: &str) -> String {
    [
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
    ]
    .into_iter()
    .fold(input.to_string(), |acc, (from, to)| acc.replace(from, to))
}

fn robots_allow_fetch(client: &Client, url: &str, user_agent: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let authority = parsed
        .port()
        .map_or_else(|| host.to_string(), |port| format!("{host}:{port}"));
    let robots_url = format!("{}://{authority}/robots.txt", parsed.scheme());
    let Ok(response) = client.get(robots_url).send() else {
        return true;
    };
    if !response.status().is_success() {
        return true;
    }
    let Ok(robots) = response.text() else {
        return true;
    };
    robots_allows_path(&robots, parsed.path(), user_agent)
}

fn robots_allows_path(robots: &str, path: &str, user_agent: &str) -> bool {
    let mut applies = false;
    let normalized_agent = user_agent.to_ascii_lowercase();
    for raw_line in robots.lines() {
        let line = raw_line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();

        if key == "user-agent" {
            let value = value.to_ascii_lowercase();
            applies = value == "*" || normalized_agent.starts_with(&value);
        } else if applies && key == "disallow" && !value.is_empty() && path.starts_with(value) {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::{
        decode_html, fetch_page_title, fetch_web_content, html_page_title, html_to_markdown,
        normalize_duckduckgo_result_url, normalize_page_title, prepare_search_backend,
        PageTitleOptions, PageTitleSource, MAX_WEB_RESPONSE_BYTES,
    };
    use crate::config::{SearchBackendKind, WebConfig, WebSearchConfig};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Mutex, OnceLock};
    use std::thread;

    fn with_search_backend_env_cleared<T>(callback: impl FnOnce() -> T) -> T {
        static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _guard = ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .expect("env lock should not be poisoned");
        let vars = [
            "KAGI_API_KEY",
            "EXA_API_KEY",
            "TAVILY_API_KEY",
            "BRAVE_API_KEY",
            "OLLAMA_API_KEY",
        ];
        let saved = vars
            .into_iter()
            .map(|var| (var, std::env::var_os(var)))
            .collect::<Vec<_>>();
        for (var, _) in &saved {
            std::env::remove_var(var);
        }

        let result = callback();

        for (var, value) in saved {
            if let Some(value) = value {
                std::env::set_var(var, value);
            } else {
                std::env::remove_var(var);
            }
        }

        result
    }

    #[test]
    fn extracts_main_content_markdown_for_article_pages() {
        let html = r"<!doctype html><html><body>
<nav>skip me</nav>
<article>
  <h1>Release Summary</h1>
  <p>This is a substantial article paragraph with enough detail to cross the extraction confidence threshold and keep the extraction path focused on the main content instead of the surrounding chrome.</p>
</article>
</body></html>";

        let markdown =
            html_to_markdown(html, Some("https://example.com/release")).expect("should extract");
        assert!(markdown.contains("Release Summary"));
        assert!(markdown.contains("substantial article paragraph"));
        assert!(!markdown.contains("skip me"));
    }

    #[test]
    fn strips_page_chrome_when_extracting_docs_content() {
        let html = r"<!doctype html><html><body>
<nav>Site Nav</nav>
<main><h1>Docs</h1><p>Short</p></main>
</body></html>";

        let markdown =
            html_to_markdown(html, Some("https://example.com/docs")).expect("should extract");
        assert!(!markdown.contains("Site Nav"));
        assert!(markdown.contains("Docs"));
        assert!(markdown.contains("Short"));
    }

    #[test]
    fn errors_when_no_readable_main_content_is_found() {
        let html = "<!doctype html><html><body></body></html>";

        let error = html_to_markdown(html, Some("https://example.com/empty"))
            .expect_err("empty pages should not produce markdown");
        assert!(error.contains("could not extract readable main content"));
    }

    #[test]
    fn auto_search_backend_falls_back_to_configured_duckduckgo_endpoint() {
        with_search_backend_env_cleared(|| {
            let config = WebConfig {
                user_agent: "Vulcan Test".to_string(),
                search: WebSearchConfig {
                    backend: SearchBackendKind::Auto,
                    api_key_env: None,
                    base_url: Some("http://127.0.0.1:3456/search".to_string()),
                },
                ..WebConfig::default()
            };

            let prepared = prepare_search_backend(&config, None).expect("backend should prepare");
            assert_eq!(prepared.kind, SearchBackendKind::Duckduckgo);
            assert_eq!(prepared.backend, "duckduckgo");
            assert_eq!(prepared.base_url, "http://127.0.0.1:3456/search");
        });
    }

    #[test]
    fn auto_search_backend_prefers_ollama_when_api_key_is_available() {
        with_search_backend_env_cleared(|| {
            std::env::set_var("OLLAMA_API_KEY", "test-ollama-key");
            let config = WebConfig {
                user_agent: "Vulcan Test".to_string(),
                search: WebSearchConfig {
                    backend: SearchBackendKind::Auto,
                    api_key_env: None,
                    base_url: None,
                },
                ..WebConfig::default()
            };

            let prepared = prepare_search_backend(&config, None).expect("backend should prepare");
            assert_eq!(prepared.kind, SearchBackendKind::Ollama);
            assert_eq!(prepared.backend, "ollama");
            assert_eq!(prepared.base_url, "https://ollama.com/api/web_search");
        });
    }

    #[test]
    fn disabled_search_backend_rejects_prepare() {
        let config = WebConfig {
            user_agent: "Vulcan Test".to_string(),
            search: WebSearchConfig {
                backend: SearchBackendKind::Disabled,
                api_key_env: None,
                base_url: None,
            },
            ..WebConfig::default()
        };

        let error =
            prepare_search_backend(&config, None).expect_err("disabled backend should fail");
        assert!(error.contains("web search is disabled"));
    }

    #[test]
    fn normalizes_duckduckgo_redirect_urls() {
        let url = "https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs%3Fq%3Dtest";
        assert_eq!(
            normalize_duckduckgo_result_url(url),
            "https://example.com/docs?q=test"
        );
    }

    #[test]
    fn fetch_web_content_preserves_raw_bytes_for_cli_saves() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        let address = listener
            .local_addr()
            .expect("listener should expose a local address");
        let base_url = format!("http://{address}");
        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("connection should be accepted");
                let mut buffer = [0_u8; 2048];
                let read = stream
                    .read(&mut buffer)
                    .expect("request should be readable");
                let request = String::from_utf8_lossy(&buffer[..read]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (content_type, body) = if path == "/robots.txt" {
                    ("text/plain", b"User-agent: *\nAllow: /\n".as_slice())
                } else {
                    ("application/octet-stream", b"raw-body".as_slice())
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("response header should be writable");
                stream
                    .write_all(body)
                    .expect("response body should be writable");
            }
        });

        let config = WebConfig {
            user_agent: "Vulcan Test".to_string(),
            search: WebSearchConfig {
                backend: SearchBackendKind::Duckduckgo,
                api_key_env: None,
                base_url: None,
            },
            ..WebConfig::default()
        };

        let fetched = fetch_web_content(&config, &format!("{base_url}/raw"), "raw")
            .expect("fetch should succeed");
        handle.join().expect("server thread should finish");

        assert_eq!(fetched.report.status, 200);
        assert_eq!(fetched.report.content_type, "application/octet-stream");
        assert_eq!(fetched.report.mode, "raw");
        assert_eq!(fetched.report.content, "raw-body");
        assert_eq!(fetched.raw_bytes, b"raw-body");
    }

    #[test]
    fn fetch_web_content_does_not_follow_redirects() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let handle = thread::spawn(move || {
            for request_index in 0..2 {
                let (mut stream, _) = listener.accept().expect("connection should be accepted");
                let mut buffer = [0_u8; 2048];
                let _read = stream
                    .read(&mut buffer)
                    .expect("request should be readable");
                let response = if request_index == 0 {
                    "HTTP/1.1 200 OK\r\nContent-Length: 23\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nUser-agent: *\nAllow: /\n".to_string()
                } else {
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/denied\r\nContent-Length: 8\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nredirect".to_string()
                };
                stream
                    .write_all(response.as_bytes())
                    .expect("response should be writable");
            }
        });
        let config = WebConfig {
            user_agent: "Vulcan Test".to_string(),
            search: WebSearchConfig::default(),
            ..WebConfig::default()
        };

        let error = fetch_web_content(&config, &format!("http://{address}/start"), "raw")
            .expect_err("redirect response should be rejected without following it");
        handle.join().expect("server thread should finish");

        assert!(error.contains("refused HTTP redirect"));
    }

    #[test]
    fn fetch_web_content_rejects_oversized_content_length_before_reading_body() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let handle = thread::spawn(move || {
            for request_index in 0..2 {
                let (mut stream, _) = listener.accept().expect("connection should be accepted");
                let mut buffer = [0_u8; 2048];
                let _read = stream
                    .read(&mut buffer)
                    .expect("request should be readable");
                let response = if request_index == 0 {
                    "HTTP/1.1 200 OK\r\nContent-Length: 23\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nUser-agent: *\nAllow: /\n".to_string()
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                        MAX_WEB_RESPONSE_BYTES + 1
                    )
                };
                stream
                    .write_all(response.as_bytes())
                    .expect("response should be writable");
            }
        });
        let config = WebConfig {
            user_agent: "Vulcan Test".to_string(),
            search: WebSearchConfig::default(),
            ..WebConfig::default()
        };

        let error = fetch_web_content(&config, &format!("http://{address}/large"), "raw")
            .expect_err("oversized response should fail");
        handle.join().expect("server thread should finish");

        assert!(error.contains("exceeds maximum size"));
    }

    #[test]
    fn page_titles_decode_entities_and_fold_whitespace() {
        let title = html_page_title(
            "<html><head><title>\n  Caf&eacute; &amp; Bar &#8212; &#x1F600;\t<b>x</b>\n</title></head></html>",
        )
        .expect("title");
        assert_eq!(title.title, "Café & Bar — 😀 <b>x</b>");
        assert_eq!(title.source, PageTitleSource::Title);
        assert_eq!(
            normalize_page_title("a\u{a0}\u{a0}b\u{7}\r\nc  "),
            Some("a b c".to_string())
        );
        assert_eq!(normalize_page_title(" \n\t "), None);
    }

    #[test]
    fn page_titles_fall_back_to_open_graph_then_twitter() {
        let og = html_page_title(
            r#"<html><head><title>  </title><meta property="og:title" content="OG &quot;T&quot;"><meta name="twitter:title" content="TW"></head></html>"#,
        )
        .expect("og title");
        assert_eq!(
            (og.title.as_str(), og.source),
            ("OG \"T\"", PageTitleSource::OpenGraph)
        );
        let twitter = html_page_title(
            r#"<html><head><meta name="twitter:title" content="TW"></head></html>"#,
        )
        .expect("twitter title");
        assert_eq!(twitter.source, PageTitleSource::Twitter);
        assert_eq!(
            html_page_title("<html><body><p>none</p></body></html>"),
            None
        );
        assert_eq!(
            html_page_title(
                "<html><head></head><body><svg><title>drawing</title></svg></body></html>"
            ),
            None
        );
    }

    #[test]
    fn html_bodies_decode_by_declared_charset() {
        let latin1 = b"<html><head><title>Caf\xe9</title></head></html>";
        assert_eq!(
            html_page_title(&decode_html(latin1, "text/html; charset=ISO-8859-1"))
                .expect("title")
                .title,
            "Café"
        );
        let sniffed =
            b"<html><head><meta charset=\"windows-1252\"><title>\x93Hi\x94</title></head></html>";
        assert_eq!(
            html_page_title(&decode_html(sniffed, "text/html"))
                .expect("title")
                .title,
            "\u{201c}Hi\u{201d}"
        );
    }

    /// Serves one canned response per path: `(status line, headers, body)`.
    fn serve_routes(
        routes: Vec<(&'static str, &'static str, String, Vec<u8>)>,
        connections: usize,
    ) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let handle = thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..connections {
                let (mut stream, _) = listener.accept().expect("connection should be accepted");
                let mut buffer = [0_u8; 4096];
                let read = stream
                    .read(&mut buffer)
                    .expect("request should be readable");
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, headers, body) = routes
                    .iter()
                    .find(|(route, ..)| *route == path)
                    .map_or_else(
                        || ("404 Not Found", String::new(), Vec::new()),
                        |(_, status, headers, body)| (*status, headers.clone(), body.clone()),
                    );
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).expect("head");
                stream.write_all(&body).expect("body");
                seen.push(path);
            }
            seen
        });
        (base, handle)
    }

    fn html_route(path: &'static str, body: &str) -> (&'static str, &'static str, String, Vec<u8>) {
        (
            path,
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n".to_string(),
            body.as_bytes().to_vec(),
        )
    }

    #[test]
    fn page_title_fetch_follows_checked_redirects() {
        let (base, handle) = serve_routes(
            vec![
                (
                    "/short",
                    "301 Moved Permanently",
                    "Location: /page\r\n".to_string(),
                    Vec::new(),
                ),
                html_route("/page", "<title>Landed</title>"),
            ],
            // robots.txt and the page, for each of two hops
            4,
        );
        let checked = Mutex::new(Vec::new());
        let fetched = fetch_page_title(
            &WebConfig::default(),
            &format!("{base}/short"),
            &PageTitleOptions::default(),
            &|url| {
                checked.lock().unwrap().push(url.to_string());
                Ok(())
            },
        )
        .expect("title fetch");
        let seen = handle.join().expect("server");
        assert_eq!(fetched.final_url, format!("{base}/page"));
        assert_eq!(fetched.title.expect("title").title, "Landed");
        assert_eq!(
            *checked.lock().unwrap(),
            vec![format!("{base}/short"), format!("{base}/page")]
        );
        assert_eq!(seen, ["/robots.txt", "/short", "/robots.txt", "/page"]);
    }

    #[test]
    fn page_title_fetch_stops_at_a_denied_redirect_target() {
        let (base, handle) = serve_routes(
            vec![(
                "/start",
                "302 Found",
                "Location: http://127.0.0.1:9/denied\r\n".to_string(),
                Vec::new(),
            )],
            2,
        );
        let error = fetch_page_title(
            &WebConfig::default(),
            &format!("{base}/start"),
            &PageTitleOptions::default(),
            &|url| {
                if url.contains("/denied") {
                    Err(format!("network access to {url} is not permitted"))
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("denied redirect");
        handle.join().expect("server");
        assert!(error.message.contains("not permitted"), "{error}");
        assert!(!error.retryable);
    }

    #[test]
    fn page_title_fetch_limits_redirects_and_reports_statuses() {
        let (base, handle) = serve_routes(
            vec![(
                "/loop",
                "302 Found",
                "Location: /loop\r\n".to_string(),
                Vec::new(),
            )],
            4,
        );
        let error = fetch_page_title(
            &WebConfig::default(),
            &format!("{base}/loop"),
            &PageTitleOptions {
                max_redirects: 1,
                ..PageTitleOptions::default()
            },
            &|_| Ok(()),
        )
        .expect_err("redirect loop");
        handle.join().expect("server");
        assert!(error.message.contains("too many redirects"), "{error}");

        let (base, handle) = serve_routes(
            vec![(
                "/busy",
                "503 Service Unavailable",
                String::new(),
                Vec::new(),
            )],
            4,
        );
        let busy = fetch_page_title(
            &WebConfig::default(),
            &format!("{base}/busy"),
            &PageTitleOptions::default(),
            &|_| Ok(()),
        )
        .expect_err("server error");
        let missing = fetch_page_title(
            &WebConfig::default(),
            &format!("{base}/gone"),
            &PageTitleOptions::default(),
            &|_| Ok(()),
        )
        .expect_err("not found");
        handle.join().expect("server");
        assert!(busy.retryable && busy.message.contains("503"), "{busy}");
        assert!(
            !missing.retryable && missing.message.contains("404"),
            "{missing}"
        );
    }

    #[test]
    fn page_title_fetch_names_non_html_responses_by_file_name() {
        let (base, handle) = serve_routes(
            vec![(
                "/papers/Final%20Report.pdf",
                "200 OK",
                "Content-Type: application/pdf\r\n".to_string(),
                b"%PDF".to_vec(),
            )],
            2,
        );
        let fetched = fetch_page_title(
            &WebConfig::default(),
            &format!("{base}/papers/Final%20Report.pdf"),
            &PageTitleOptions::default(),
            &|_| Ok(()),
        )
        .expect("title fetch");
        handle.join().expect("server");
        let title = fetched.title.expect("file name");
        assert_eq!(title.title, "Final Report.pdf");
        assert_eq!(title.source, PageTitleSource::FileName);
    }

    #[test]
    fn page_title_fetch_refuses_other_schemes() {
        let error = fetch_page_title(
            &WebConfig::default(),
            "ftp://example.com/file",
            &PageTitleOptions::default(),
            &|_| Ok(()),
        )
        .expect_err("ftp");
        assert!(error.message.contains("unsupported URL scheme"));
    }

    #[test]
    fn web_fetch_reports_the_page_title() {
        let (base, handle) = serve_routes(
            vec![html_route(
                "/article",
                "<html><head><title>Release &amp; Notes</title></head><body><article><h1>Release</h1><p>This is a substantial article paragraph with enough detail to cross the extraction confidence threshold.</p></article></body></html>",
            )],
            2,
        );
        let fetched = fetch_web_content(&WebConfig::default(), &format!("{base}/article"), "html")
            .expect("fetch");
        handle.join().expect("server");
        assert_eq!(fetched.report.title.as_deref(), Some("Release & Notes"));
        assert_eq!(fetched.report.title_source, Some(PageTitleSource::Title));
        let json = serde_json::to_value(&fetched.report).expect("json");
        assert_eq!(json["title_source"], "title");
    }
}
