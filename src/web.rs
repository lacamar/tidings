use std::collections::HashSet;
use std::io::Read;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use feed_rs::model::Feed;
use kuchikiki::NodeRef;
use kuchikiki::traits::{NodeIterator, TendrilSink};
use regex::Regex;
use ureq::tls::TlsConfig;
use ureq::{Agent, ResponseExt};

use crate::db::Fetch;
use crate::text::{escape, plain, text_html};

pub const UA: &str = "Mozilla/5.0 (X11; Linux) Tidings/0.1";

#[allow(deprecated)]
pub static AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        .user_agent(UA)
        .tls_config(
            TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .build(),
        )
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .build()
        .into()
});

static SANITIZER: LazyLock<ammonia::Builder<'static>> = LazyLock::new(|| {
    let mut b = ammonia::Builder::default();
    b.add_tags(["audio", "video", "source", "picture"])
        .add_tag_attributes("audio", ["src", "controls"])
        .add_tag_attributes("video", ["src", "controls", "poster"])
        .add_tag_attributes("source", ["src", "srcset", "type"])
        .add_tag_attributes("img", ["srcset"]);
    b
});

pub fn sanitize(html: &str) -> String {
    SANITIZER.clean(html).to_string()
}

static HAS_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"</?[a-z][^>]*>").unwrap());

pub fn as_html(body: &str) -> String {
    if HAS_TAG.is_match(body) {
        sanitize(body)
    } else {
        text_html(body)
    }
}

static SENTINEL: LazyLock<Regex> = LazyLock::new(|| Regex::new("\u{E000}(\\d+)\u{E001}").unwrap());

pub type Highlight = (i64, String, i64, Option<String>);

pub fn mark(html: &str, marks: &[Highlight]) -> String {
    if marks.is_empty() {
        return html.to_owned();
    }
    let doc = kuchikiki::parse_html().one(html.replace(['\u{E000}', '\u{E001}', '\u{E002}'], ""));
    let texts: Vec<_> = doc.descendants().text_nodes().collect();
    let (mut flat, mut at) = (Vec::new(), Vec::new());
    for (n, t) in texts.iter().enumerate() {
        for (b, c) in t
            .borrow()
            .char_indices()
            .filter(|(_, c)| !c.is_whitespace())
        {
            flat.push(c);
            at.push((n, b, b + c.len_utf8()));
        }
    }
    let mut taken = vec![false; flat.len()];
    let mut cuts = vec![Vec::new(); texts.len()];
    let mut lost = String::new();
    for (k, (_, quote, start, _)) in marks.iter().enumerate() {
        let q: Vec<char> = quote.chars().filter(|c| !c.is_whitespace()).collect();
        let len = q.len().max(1);
        let Some(i) = flat
            .windows(len)
            .enumerate()
            .filter(|&(i, w)| w == q && !taken[i..i + len].contains(&true))
            .map(|(i, _)| i)
            .min_by_key(|&i| (i as i64).abs_diff(*start))
        else {
            lost += &format!("\u{E000}{k}\u{E001}{}\u{E002}", escape(quote));
            continue;
        };
        taken[i..i + len].fill(true);
        let ((first, s, _), (last, _, e)) = (at[i], at[i + len - 1]);
        (first..=last).for_each(|n| {
            let end = if n == last {
                e
            } else {
                texts[n].borrow().len()
            };
            cuts[n].push((if n == first { s } else { 0 }, end, k));
        });
    }
    for (t, mut cut) in texts.iter().zip(cuts) {
        cut.sort_unstable();
        let mut text = t.borrow_mut();
        let (mut out, mut done) = (String::new(), 0);
        for (s, e, k) in cut
            .into_iter()
            .filter(|&(s, e, _)| !text[s..e].trim().is_empty())
        {
            out += &format!(
                "{}\u{E000}{k}\u{E001}{}\u{E002}",
                &text[done..s],
                &text[s..e]
            );
            done = e;
        }
        if done > 0 {
            *text = out + &text[done..];
        }
    }
    let mut body = doc
        .select_first("body")
        .map(|b| {
            b.as_node()
                .children()
                .map(|c| c.to_string())
                .collect::<String>()
        })
        .unwrap_or_default();
    if !lost.is_empty() {
        body += &format!("<div class=\"lost\">{lost}</div>");
    }
    SENTINEL
        .replace_all(&body, |c: &regex::Captures| {
            let (id, _, _, note) = &marks[c[1].parse::<usize>().unwrap_or(0)];
            let title = note.as_deref().map(|n| format!(" title=\"{}\"", escape(n)));
            format!("<mark data-h=\"{id}\"{}>", title.unwrap_or_default())
        })
        .replace('\u{E002}', "</mark>")
}

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>|[^<\s]+\s*|\s+").unwrap());

pub fn diff(old: &str, new: &str) -> String {
    let tokens = |s| TOKEN.find_iter(s).map(|m| m.as_str()).collect::<Vec<_>>();
    let (old, new) = (as_html(old), as_html(new));
    let (a, b) = (tokens(&old), tokens(&new));
    let same = |x: &str, y: &str| x.trim_end() == y.trim_end();
    let pre = a.iter().zip(&b).take_while(|(x, y)| same(x, y)).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| same(x, y))
        .count();
    let (x, y) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (n, w) = (x.len(), y.len() + 1);
    let mut lcs = vec![0u16; if n * w <= 1 << 23 { (n + 1) * w } else { 0 }];
    if !lcs.is_empty() {
        for i in (0..n).rev() {
            for j in (0..w - 1).rev() {
                lcs[i * w + j] = if same(x[i], y[j]) {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
    }
    let at = |i: usize, j: usize| lcs.get(i * w + j).copied().unwrap_or(0);
    let (mut out, mut run, mut i, mut j) = (b[..pre].concat(), "", 0, 0);
    while i < n || j < w - 1 {
        let (kind, tok) = if i < n && j < w - 1 && same(x[i], y[j]) {
            j += 1;
            i += 1;
            ("", y[j - 1])
        } else if i < n && (j == w - 1 || at(i + 1, j) >= at(i, j + 1)) {
            i += 1;
            ("del", x[i - 1])
        } else {
            j += 1;
            ("ins", y[j - 1])
        };
        let markup = tok.starts_with('<') || tok.trim().is_empty();
        if markup && kind == "del" {
            continue;
        }
        let kind = if markup { "" } else { kind };
        if kind != run {
            if !run.is_empty() {
                out += &format!("</{run}>");
            }
            if !kind.is_empty() {
                out += &format!("<{kind}>");
            }
            run = kind;
        }
        out += tok;
    }
    if !run.is_empty() {
        out += &format!("</{run}>");
    }
    out + &b[b.len() - suf..].concat()
}

pub fn urljoin(base: &str, rel: &str) -> String {
    url::Url::parse(base)
        .and_then(|b| b.join(rel))
        .map_or_else(|_| rel.to_owned(), String::from)
}

pub struct Page {
    pub url: String,
    pub body: Vec<u8>,
    pub charset: Option<String>,
}

const MAX_BODY: u64 = 20_000_000;

fn request(
    url: &str,
    limit: u64,
    headers: &[(&str, &str)],
) -> Result<(u16, Page, Option<String>, Option<String>), String> {
    let mut req = prepare(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut r = req.call().map_err(|e| e.to_string())?;
    let header = |k: &str| {
        r.headers()
            .get(k)
            .and_then(|v| v.to_str().ok())
            .map(String::from)
    };
    let (etag, modified) = (header("etag"), header("last-modified"));
    let status = r.status().as_u16();
    let final_url = r.get_uri().to_string();
    let charset = r.body().charset().map(String::from);
    let mut body = Vec::new();
    r.body_mut()
        .with_config()
        .limit(MAX_BODY)
        .reader()
        .take(limit)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    Ok((
        status,
        Page {
            url: final_url,
            body,
            charset,
        },
        etag,
        modified,
    ))
}

pub fn get(url: &str, limit: u64) -> Result<Page, String> {
    let (status, page, ..) = request(url, limit, &[])?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP Error {status}"));
    }
    Ok(page)
}

fn decode(p: &Page) -> String {
    p.charset
        .as_deref()
        .and_then(|c| encoding_rs::Encoding::for_label(c.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8)
        .decode_without_bom_handling(&p.body)
        .0
        .into_owned()
}

pub fn page(url: &str, limit: u64) -> Result<(String, String), String> {
    let p = get(url, limit)?;
    let text = decode(&p);
    Ok((p.url, text))
}

pub fn parse_feed(data: &[u8], base: Option<&str>) -> Result<Feed, String> {
    feed_rs::parser::Builder::new()
        .base_uri(base)
        .id_generator(|links, title, _| {
            crate::db::link_of(links)
                .map(String::from)
                .or_else(|| title.as_ref().map(|t| t.content.clone()))
                .unwrap_or_default()
        })
        .build()
        .parse(data)
        .map_err(|e| e.to_string())
}

pub fn fetch_feed(url: &str, etag: Option<&str>, modified: Option<&str>) -> Result<Fetch, String> {
    let source = page_source(url);
    let mut headers = Vec::new();
    if source.is_none() {
        headers.push((
            "Accept",
            "application/atom+xml,application/rdf+xml,application/rss+xml,application/xml,text/xml;q=0.9,*/*;q=0.1",
        ));
    }
    headers.extend(etag.map(|e| ("If-None-Match", e)));
    headers.extend(modified.map(|m| ("If-Modified-Since", m)));
    let limit = if source.is_some() {
        2_000_000
    } else {
        u64::MAX
    };
    let (status, page, etag, modified) =
        request(source.as_deref().unwrap_or(url), limit, &headers)?;
    if status == 304 {
        return Ok(Fetch::NotModified);
    }
    if source.is_some() {
        if status >= 400 {
            return Err(format!("HTTP {status}"));
        }
        let feed = scrape(&page.url, &decode(&page)).ok_or(NO_FEED)?;
        return Ok(Fetch::Feed {
            feed: Box::new(feed),
            etag,
            modified,
        });
    }
    match parse_feed(&page.body, Some(&page.url)) {
        Ok(feed) => Ok(Fetch::Feed {
            feed: Box::new(feed),
            etag,
            modified,
        }),
        Err(_) if status >= 400 => Err(format!("HTTP {status}")),
        Err(e) => Err(e),
    }
}

fn fetch_as_feed(url: &str) -> Option<Fetch> {
    fetch_feed(url, None, None)
        .ok()
        .filter(|f| matches!(f, Fetch::Feed { .. }))
}

pub struct Link {
    pub href: String,
    pub rel: Vec<String>,
    pub ty: String,
    pub sizes: String,
}

pub fn links(html: &str) -> Vec<Link> {
    let doc = kuchikiki::parse_html().one(html);
    doc.select("link[href]")
        .unwrap()
        .filter_map(|el| {
            let a = el.attributes.borrow();
            let href = a.get("href").filter(|h| !h.is_empty())?.to_owned();
            let get = |k| a.get(k).unwrap_or("").to_owned();
            Some(Link {
                href,
                rel: get("rel")
                    .to_lowercase()
                    .split_whitespace()
                    .map(String::from)
                    .collect(),
                ty: get("type"),
                sizes: get("sizes"),
            })
        })
        .collect()
}

pub fn find(links: &[Link], rel: &str, ty: Option<&Regex>) -> Vec<String> {
    links
        .iter()
        .filter(|l| l.rel.iter().any(|r| r == rel) && ty.is_none_or(|t| t.is_match(&l.ty)))
        .map(|l| l.href.clone())
        .collect()
}

static FEED_TYPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(rss|atom)\+xml").unwrap());
static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)x").unwrap());

pub const NO_FEED: &str = "no feed found there";

fn host(u: &url::Url) -> &str {
    let h = u.host_str().unwrap_or_default();
    h.strip_prefix("www.").unwrap_or(h)
}

fn prepare(url: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    match url::Url::parse(url) {
        Ok(u) if matches!(host(&u), "youtube.com" | "m.youtube.com") => AGENT
            .get(format!(
                "https://www.youtube.com{}",
                &u[url::Position::BeforePath..]
            ))
            .header("Cookie", "SOCS=CAI"),
        _ => AGENT.get(url),
    }
}

fn site_feed(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let origin = u.origin().ascii_serialization();
    let parts: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    let youtube =
        |key: &str, id: &str| format!("https://www.youtube.com/feeds/videos.xml?{key}={id}");
    Some(match (host(&u), parts.as_slice()) {
        ("youtube.com" | "m.youtube.com", ["channel", id, ..]) => youtube("channel_id", id),
        ("youtube.com" | "m.youtube.com", ["user", name, ..]) => youtube("user", name),
        ("youtube.com" | "m.youtube.com", ["playlist"]) => youtube(
            "playlist_id",
            &u.query_pairs().find(|(k, _)| k == "list")?.1,
        ),
        ("youtube.com" | "m.youtube.com", _) => return None,
        (h, _) if h == "reddit.com" || h.ends_with(".reddit.com") => {
            format!(
                "{origin}{}/.rss{}",
                u.path().trim_end_matches('/'),
                &u[url::Position::AfterPath..url::Position::AfterQuery]
            )
        }
        ("github.com", [user]) => format!("https://github.com/{user}.atom"),
        ("github.com", [owner, repo, ..]) => {
            format!("https://github.com/{owner}/{repo}/releases.atom")
        }
        ("bsky.app", ["profile", who, ..]) => format!("https://bsky.app/profile/{who}/rss"),
        ("medium.com", ["tag", tag, ..]) => format!("https://medium.com/feed/tag/{tag}"),
        ("medium.com", [publication, "tagged", tag, ..]) => {
            format!("https://medium.com/feed/{publication}/tagged/{tag}")
        }
        ("medium.com", [first, ..]) => format!("https://medium.com/feed/{first}"),
        (_, [at]) if at.starts_with('@') => format!("{origin}/{at}.rss"),
        (_, ["tags", tag]) => format!("{origin}/tags/{tag}.rss"),
        (_, ["c", community]) => format!("{origin}/feeds/c/{community}.xml"),
        _ => return None,
    })
}

pub fn discover(url: &str) -> Result<(String, Fetch), String> {
    let url = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    if let Some(f) = fetch_as_feed(&url) {
        return Ok((url, f));
    }
    if let Some(feed) = site_feed(&url)
        && let Some(f) = fetch_as_feed(&feed)
    {
        return Ok((feed, f));
    }
    let (base, text) =
        page(&url, 2_000_000).map_err(|e| format!("Couldn't load that address ({e})"))?;
    let here = base
        .split('?')
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
        .to_owned();
    let mut guesses = find(&links(&text), "alternate", Some(&FEED_TYPE));
    guesses.truncate(1);
    if guesses.is_empty() {
        guesses = [format!("{here}/releases.atom")]
            .into_iter()
            .chain(
                [
                    "/feed",
                    "/rss",
                    "/feed.xml",
                    "/atom.xml",
                    "/rss.xml",
                    "/index.xml",
                ]
                .map(String::from),
            )
            .collect();
    }
    for guess in guesses {
        let url = urljoin(&base, &guess);
        if let Some(f) = fetch_as_feed(&url) {
            return Ok((url, f));
        }
    }
    let feed = scrape(&base, &text).ok_or(NO_FEED)?;
    Ok((
        mark_page(&base),
        Fetch::Feed {
            feed: Box::new(feed),
            etag: None,
            modified: None,
        },
    ))
}

const PAGE_MARK: &str = "tidings-page";
const MIN_TITLE: usize = 20;
const MIN_ENTRIES: usize = 3;

fn mark_page(url: &str) -> String {
    url::Url::parse(url).map_or_else(
        |_| url.to_owned(),
        |mut u| {
            u.set_fragment(Some(PAGE_MARK));
            u.into()
        },
    )
}

fn page_source(url: &str) -> Option<String> {
    let mut u = url::Url::parse(url).ok()?;
    (u.fragment() == Some(PAGE_MARK)).then(|| {
        u.set_fragment(None);
        u.into()
    })
}

pub fn scrape(base: &str, html: &str) -> Option<Feed> {
    let mut here = url::Url::parse(base).ok()?;
    here.set_fragment(None);
    let doc = kuchikiki::parse_html().one(html);
    let title = doc
        .select_first("title")
        .map(|t| t.text_contents().trim().to_owned())
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| host(&here).to_owned());
    for el in doc.select(DROP).unwrap().collect::<Vec<_>>() {
        el.as_node().detach();
    }
    let mut seen = HashSet::new();
    let mut entries: Vec<String> = doc
        .select("a[href]")
        .unwrap()
        .filter_map(|a| {
            let mut link = here.join(a.attributes.borrow().get("href")?).ok()?;
            link.set_fragment(None);
            let text = a
                .text_contents()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let keep = text.chars().count() >= MIN_TITLE
                && matches!(link.scheme(), "http" | "https")
                && host(&link) == host(&here)
                && link != here
                && seen.insert(link.to_string());
            keep.then(|| {
                let link = escape(link.as_str());
                format!(
                    r#"<entry><id>{link}</id><title>{}</title><link href="{link}"/></entry>"#,
                    escape(&text)
                )
            })
        })
        .collect();
    if entries.len() < MIN_ENTRIES {
        return None;
    }
    entries.reverse();
    let atom = format!(
        r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>{}</title><link href="{}"/>{}</feed>"#,
        escape(&title),
        escape(base),
        entries.concat()
    );
    parse_feed(atom.as_bytes(), Some(base)).ok()
}

/// `save` decodes, scales and writes the image; false when it is unusable.
pub fn favicon(site: &str, save: impl Fn(&[u8]) -> bool) -> Result<(), String> {
    let (base, text) = page(site, 1_000_000)?;
    let all = links(&text);
    let size = |l: &Link| {
        SIZE.captures_iter(&l.sizes)
            .filter_map(|c| c[1].parse::<i64>().ok())
            .max()
            .unwrap_or(0)
    };
    let mut sized: Vec<&Link> = all
        .iter()
        .filter(|l| l.rel.iter().any(|r| r == "icon"))
        .collect();
    sized.sort_by_key(|l| -size(l));
    let hrefs = find(&all, "apple-touch-icon", None)
        .into_iter()
        .chain(sized.into_iter().map(|l| l.href.clone()))
        .chain(["/favicon.ico".to_owned()]);
    for href in hrefs {
        if let Ok(img) = get(&urljoin(&base, &href), 2_000_000)
            && save(&img.body)
        {
            return Ok(());
        }
    }
    Err("no icon".into())
}

const DROP: &str = "script, style, noscript, nav, header, footer, aside, form, button, svg";
const LINK_ATTRS: [&str; 4] = ["href", "src", "poster", "cite"];

fn attr(n: &NodeRef, k: &str) -> Option<String> {
    n.as_element()?.attributes.borrow().get(k).map(String::from)
}

pub fn extract_html(base: &str, text: &str) -> (String, Option<String>) {
    let doc = kuchikiki::parse_html().one(text);
    let og = doc
        .select(r#"meta[property="og:image"], meta[name="twitter:image"]"#)
        .unwrap()
        .next()
        .and_then(|m| m.attributes.borrow().get("content").map(String::from))
        .filter(|s| !s.is_empty());
    for el in doc.select(DROP).unwrap().collect::<Vec<_>>() {
        el.as_node().detach();
    }
    for img in doc.select("img").unwrap() {
        let mut a = img.attributes.borrow_mut();
        if a.get("src")
            .is_none_or(|s| s.is_empty() || s.starts_with("data:"))
        {
            let src = a
                .get("data-src")
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| {
                    let set = a
                        .get("srcset")
                        .filter(|s| !s.is_empty())
                        .or_else(|| a.get("data-srcset"))
                        .unwrap_or("");
                    set.split(' ').next().unwrap_or("").to_owned()
                });
            a.insert("src", src);
        }
    }
    for el in doc.descendants().elements() {
        let mut a = el.attributes.borrow_mut();
        for k in LINK_ATTRS {
            if let Some(v) = a.get_mut(k) {
                *v = urljoin(base, v.trim());
            }
        }
    }
    let mut score: Vec<(NodeRef, f64)> = Vec::new();
    let mut add = |el: NodeRef, n: f64| match score.iter_mut().find(|(e, _)| *e == el) {
        Some((_, s)) => *s += n,
        None => score.push((el, n)),
    };
    let element = |n: &NodeRef| n.as_element().is_some();
    let named = |n: &NodeRef, tags: &[&str]| {
        n.as_element()
            .is_some_and(|e| tags.contains(&&*e.name.local))
    };
    let mut blocks: Vec<(NodeRef, f64)> = doc
        .select("p, pre")
        .unwrap()
        .map(|p| {
            let n = p.text_contents().trim().chars().count() as f64;
            (p.as_node().clone(), n)
        })
        .collect();
    blocks.extend(doc.descendants().text_nodes().filter_map(|t| {
        let parent = t.as_node().parent()?;
        let n = t.borrow().trim().chars().count() as f64;
        let br_block = parent.children().any(|c| named(&c, &["br"]));
        (br_block && !named(&parent, &["p", "pre"])).then(|| (t.as_node().clone(), n))
    }));
    for (block, n) in blocks {
        let mut parent = block.parent();
        while let Some(q) = parent.clone().filter(|p| named(p, &["blockquote"])) {
            parent = q.parent();
        }
        if let Some(parent) = parent.filter(element) {
            add(parent.clone(), n);
            if let Some(gp) = parent.parent().filter(element) {
                add(gp, n * 0.5);
            }
        }
    }
    let best = score.iter().fold(None::<&(NodeRef, f64)>, |m, e| match m {
        Some(m) if m.1 >= e.1 => Some(m),
        _ => Some(e),
    });
    let parts: Vec<NodeRef> = match best {
        None => Vec::new(),
        Some((best, top)) => match attr(best, "class").filter(|c| !c.is_empty()) {
            None => vec![best.clone()],
            // articles split into same-class blocks around ads (Ars Technica)
            Some(class) => {
                let tag = best.as_element().unwrap().name.local.to_string();
                doc.select(&tag)
                    .unwrap()
                    .map(|e| e.as_node().clone())
                    .filter(|e| {
                        attr(e, "class").as_deref() == Some(class.as_str())
                            && score.iter().find(|(s, _)| s == e).map_or(0.0, |s| s.1) > top / 5.0
                    })
                    .collect()
            }
        },
    };
    let body = sanitize(&parts.iter().map(NodeRef::to_string).collect::<String>());
    let body = if plain(&body).chars().count() > 300 {
        body
    } else {
        String::new()
    };
    (body, og.map(|og| urljoin(base, &og)))
}

pub struct Later {
    pub link: String,
    pub title: String,
    pub body: String,
    pub image: Option<String>,
}

pub fn later_html(link: &str, base: &str, text: &str) -> Later {
    let title = kuchikiki::parse_html()
        .one(text)
        .select_first("title")
        .map(|t| {
            t.text_contents()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| link.to_owned());
    let (body, image) = extract_html(base, text);
    Later {
        link: link.to_owned(),
        title,
        body,
        image,
    }
}

pub fn later(url: &str) -> Result<Later, String> {
    let link = if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    if !crate::db::is_web(&link) {
        return Err("Only web addresses can be saved".into());
    }
    let (base, text) = page(&link, 4_000_000)?;
    Ok(later_html(&link, &base, &text))
}

pub fn extract(url: &str) -> Result<(String, Option<String>), String> {
    let (base, text) = page(url, 4_000_000)?;
    Ok(extract_html(&base, &text))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn hl(id: i64, quote: &str, start: i64, note: Option<&str>) -> Highlight {
        (id, quote.into(), start, note.map(Into::into))
    }

    #[test]
    fn https_request_starts_tls_handshake() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut record_type = [0];
            listener
                .accept()
                .unwrap()
                .0
                .read_exact(&mut record_type)
                .unwrap();
            record_type[0]
        });
        assert!(
            AGENT
                .get(format!("https://127.0.0.1:{port}/"))
                .call()
                .is_err()
        );
        assert_eq!(server.join().unwrap(), 22);
    }

    #[test]
    fn later_takes_title_and_body_from_page() {
        let text = "x ".repeat(200);
        let html = format!(
            r#"<html><head><title> A
 page </title><meta property="og:image" content="/i.png"></head><body><article><p>{text}</p></article></body></html>"#
        );
        let l = later_html("https://y.org/a", "https://y.org/b", &html);
        assert_eq!(l.link, "https://y.org/a");
        assert_eq!(l.title, "A page");
        assert!(l.body.contains("x x"));
        assert_eq!(l.image.as_deref(), Some("https://y.org/i.png"));
        assert_eq!(
            later_html("https://y.org/a", "https://y.org/a", "").title,
            "https://y.org/a"
        );
        assert!(later("file:///etc/passwd").is_err());
    }

    #[test]
    fn marks_highlight_across_elements() {
        assert_eq!(
            mark(
                "<p>Hello <b>big</b> world</p><p>next</p>",
                &[hl(3, "lo big\nwo", 3, None)]
            ),
            "<p>Hel<mark data-h=\"3\">lo </mark><b><mark data-h=\"3\">big</mark></b><mark data-h=\"3\"> wo</mark>rld</p><p>next</p>"
        );
    }

    #[test]
    fn marks_note_as_escaped_title() {
        assert_eq!(
            mark("<p>a &amp; b</p>", &[hl(1, "a & b", 0, Some("\"x\" <y>"))]),
            "<p><mark data-h=\"1\" title=\"&quot;x&quot; &lt;y&gt;\">a &amp; b</mark></p>"
        );
    }

    #[test]
    fn anchors_repeated_text_at_its_position() {
        let html = "<p>this is it, is it</p>";
        let at = |start| mark(html, &[hl(1, "is", start, None)]);
        assert_eq!(at(4), "<p>this <mark data-h=\"1\">is</mark> it, is it</p>");
        assert_eq!(at(9), "<p>this is it, <mark data-h=\"1\">is</mark> it</p>");
        assert_eq!(at(8), at(9));
        assert_eq!(at(2), "<p>th<mark data-h=\"1\">is</mark> is it, is it</p>");
    }

    #[test]
    fn lists_unanchored_highlights_after_body() {
        let html = "<p>one two</p>";
        assert_eq!(mark(html, &[]), html);
        assert_eq!(
            mark(
                html,
                &[
                    hl(1, "two", 3, None),
                    hl(2, "one two", 0, None),
                    hl(3, "four <5>", 0, Some("n"))
                ]
            ),
            "<p>one <mark data-h=\"1\">two</mark></p><div class=\"lost\"><mark data-h=\"2\">one two</mark><mark data-h=\"3\" title=\"n\">four &lt;5&gt;</mark></div>"
        );
    }

    #[test]
    fn ignores_forged_markers() {
        assert_eq!(
            mark("<p>\u{E000}0\u{E001}x\u{E002}</p>", &[hl(1, "x", 0, None)]),
            "<p>0<mark data-h=\"1\">x</mark></p>"
        );
    }

    #[test]
    fn diffs_words_and_keeps_new_markup() {
        assert_eq!(
            diff("<p>a b c</p>", "<p>a x c</p>"),
            "<p>a <del>b </del><ins>x </ins>c</p>"
        );
        assert_eq!(
            diff("<p>a <b>b</b> c d</p>", "<p>a</p><p>b c d e</p>"),
            "<p>a</p><p>b c d <ins>e</ins></p>"
        );
        assert_eq!(diff("<p>same</p>", "<p>same</p>"), "<p>same</p>");
        assert_eq!(diff("", "<p>new</p>"), "<p><ins>new</ins></p>");
        assert_eq!(diff("<p>gone</p>", ""), "<p><del>gone</del></p>");
        assert_eq!(diff("a\nb", "a\nc"), "<p>a<br><del>b</del><ins>c</ins></p>");
    }

    #[test]
    fn finds_links() {
        let l = links(
            r#"<head><link rel="alternate" type="application/atom+xml" href="/feed"><link rel="Icon" href="/i.png"></head>"#,
        );
        assert_eq!(find(&l, "alternate", Some(&FEED_TYPE)), ["/feed"]);
        assert_eq!(find(&l, "icon", None), ["/i.png"]);
    }

    #[test]
    fn maps_site_pages_to_feeds() {
        let yt = "https://www.youtube.com/feeds/videos.xml";
        for (page, feed) in [
            (
                "https://www.youtube.com/channel/UCabc/videos",
                format!("{yt}?channel_id=UCabc"),
            ),
            ("https://m.youtube.com/user/bob", format!("{yt}?user=bob")),
            (
                "https://youtube.com/playlist?list=PLx&index=2",
                format!("{yt}?playlist_id=PLx"),
            ),
            (
                "https://www.reddit.com/r/rust/",
                "https://www.reddit.com/r/rust/.rss".into(),
            ),
            (
                "https://www.reddit.com/search/?q=rust&sort=new#top",
                "https://www.reddit.com/search/.rss?q=rust&sort=new".into(),
            ),
            (
                "https://old.reddit.com/user/bob",
                "https://old.reddit.com/user/bob/.rss".into(),
            ),
            (
                "https://github.com/torvalds",
                "https://github.com/torvalds.atom".into(),
            ),
            (
                "https://github.com/rust-lang/rust/issues",
                "https://github.com/rust-lang/rust/releases.atom".into(),
            ),
            (
                "https://bsky.app/profile/bsky.app",
                "https://bsky.app/profile/bsky.app/rss".into(),
            ),
            (
                "https://medium.com/@ev/a-post-1",
                "https://medium.com/feed/@ev".into(),
            ),
            (
                "https://medium.com/tag/rust/recommended",
                "https://medium.com/feed/tag/rust".into(),
            ),
            (
                "https://medium.com/better-programming/tagged/rust",
                "https://medium.com/feed/better-programming/tagged/rust".into(),
            ),
            (
                "https://mastodon.social/@Gargron",
                "https://mastodon.social/@Gargron.rss".into(),
            ),
            (
                "https://mastodon.social/tags/rust",
                "https://mastodon.social/tags/rust.rss".into(),
            ),
            (
                "https://lemmy.world/c/linux",
                "https://lemmy.world/feeds/c/linux.xml".into(),
            ),
        ] {
            assert_eq!(site_feed(page), Some(feed), "{page}");
        }
        for page in [
            "https://www.youtube.com/@handle",
            "https://www.youtube.com/c/name",
            "https://youtube.com/playlist",
            "https://notreddit.com/r/rust",
            "https://example.com/blog/post",
        ] {
            assert_eq!(site_feed(page), None, "{page}");
        }
    }

    #[test]
    fn asks_youtube_www_with_consent_cookie() {
        for page in [
            "https://youtube.com/@h?x=1",
            "https://m.youtube.com/@h?x=1",
            "http://www.youtube.com/@h?x=1",
        ] {
            let req = prepare(page);
            assert_eq!(
                req.uri_ref().unwrap(),
                "https://www.youtube.com/@h?x=1",
                "{page}"
            );
            assert_eq!(req.headers_ref().unwrap()["cookie"], "SOCS=CAI", "{page}");
        }
        let req = prepare("https://example.com/youtube.com");
        assert_eq!(req.uri_ref().unwrap(), "https://example.com/youtube.com");
        assert!(req.headers_ref().unwrap().get("cookie").is_none());
    }

    pub(crate) fn serve() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut req = std::io::BufReader::new(&stream);
                let mut head = String::new();
                while std::io::BufRead::read_line(&mut req, &mut head).is_ok_and(|n| n > 2) {}
                let path = head.split(' ').nth(1).unwrap_or_default();
                let status = if path == "/unchanged" {
                    "304 Not Modified"
                } else {
                    "200 OK"
                };
                let body = if path.ends_with(".rss") {
                    r#"<rss version="2.0"><channel><title>t</title></channel></rss>"#
                } else if path == "/list" {
                    LISTING
                } else {
                    "<p>page</p>"
                };
                let padding = " ".repeat(match path {
                    "/large.rss" => 10_000_000,
                    "/huge" | "/huge.rss" => 20_000_000,
                    _ => 0,
                });
                let _ = std::io::Write::write_all(
                    &mut &stream,
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}{padding}",
                        body.len() + padding.len()
                    )
                    .as_bytes(),
                );
            }
        });
        site
    }

    #[test]
    fn get_rejects_non_2xx() {
        let site = serve();
        assert!(get(&format!("{site}/page"), 1000).is_ok());
        assert_eq!(
            get(&format!("{site}/unchanged"), 1000).err().as_deref(),
            Some("HTTP Error 304")
        );
    }

    #[test]
    fn rejects_oversized_feeds_and_cuts_oversized_pages() {
        let site = serve();
        let feed = |path| fetch_feed(&format!("{site}{path}"), None, None);
        assert!(feed("/large.rss").is_ok());
        assert!(feed("/huge.rss").is_err());
        assert_eq!(get(&format!("{site}/huge"), 1000).unwrap().body.len(), 1000);
    }

    const LISTING: &str = r#"<html><head><title>News</title></head><body>
<nav><a href="/about-this-site-and-team">About this site and our team</a></nav>
<main>
<h2><a href="/posts/first-long-headline?x=1&amp;y=2">First long headline of the day</a></h2>
<h2><a href="posts/second#c">Second long headline of the day</a></h2>
<h2><a href="/posts/second">Second long headline of the day</a></h2>
<h2><a href="https://other.org/posts/third">Offsite long headline of the day</a></h2>
<h2><a href="/posts/short">Short</a></h2>
<h2><a href="/list">This listing page itself, again</a></h2>
<h2><a href="/list?id=7">Query routed long headline of the day</a></h2>
<h2><a href="mailto:a@b.org">Mail us about the long headlines</a></h2>
<h2><a href="/posts/fourth">  Fourth   long headline
of the day</a></h2>
</main></body></html>"#;

    fn entries(feed: &Feed) -> Vec<(String, String)> {
        feed.entries
            .iter()
            .map(|e| (e.id.clone(), e.title.as_ref().unwrap().content.clone()))
            .collect()
    }

    #[test]
    fn scrapes_listing_links_as_entries() {
        let feed = scrape("https://x.org/list", LISTING).unwrap();
        assert_eq!(feed.title.as_ref().unwrap().content, "News");
        assert_eq!(crate::db::link_of(&feed.links), Some("https://x.org/list"));
        assert_eq!(
            entries(&feed),
            [
                (
                    "https://x.org/posts/fourth".into(),
                    "Fourth long headline of the day".into()
                ),
                (
                    "https://x.org/list?id=7".into(),
                    "Query routed long headline of the day".into()
                ),
                (
                    "https://x.org/posts/second".into(),
                    "Second long headline of the day".into()
                ),
                (
                    "https://x.org/posts/first-long-headline?x=1&y=2".into(),
                    "First long headline of the day".into()
                ),
            ]
        );
        assert!(scrape("https://x.org/", "<p>nothing</p>").is_none());
    }

    #[test]
    fn subscribes_to_page_without_feed() {
        let site = serve();
        let (url, Fetch::Feed { feed, .. }) = discover(&format!("{site}/list#top")).unwrap() else {
            panic!("not a feed")
        };
        assert_eq!(url, format!("{site}/list#tidings-page"));
        assert_eq!(entries(&feed).len(), 4);
        let Ok(Fetch::Feed { feed: again, .. }) = fetch_feed(&url, None, None) else {
            panic!("refresh failed")
        };
        assert_eq!(entries(&again), entries(&feed));
        assert!(fetch_feed(&format!("{site}/list"), None, None).is_err());
        assert_eq!(
            discover(&format!("{site}/plain")).map(|(u, _)| u),
            Err(NO_FEED.into())
        );
        assert_eq!(
            fetch_feed(&format!("{site}/plain#tidings-page"), None, None).map(|_| ()),
            Err(NO_FEED.into())
        );
    }

    #[test]
    fn tries_pasted_url_before_site_rules() {
        let site = serve();
        let found = |page: &str| discover(&format!("{site}{page}")).map(|(url, _)| url);
        assert_eq!(found("/tags/rust.rss"), Ok(format!("{site}/tags/rust.rss")));
        assert_eq!(found("/tags/rust"), Ok(format!("{site}/tags/rust.rss")));
    }

    #[test]
    fn extracts_split_articles() {
        let split: String = (0..3)
            .map(|i| {
                format!(
                    "<div><div class=\"post\"><p>part{i} {}</p></div><p>ad</p></div>",
                    "word ".repeat(80)
                )
            })
            .collect();
        let (body, _) = extract_html(
            "https://x.org/a",
            &format!("<html><body>{split}</body></html>"),
        );
        assert!((0..3).all(|i| body.contains(&format!("part{i}"))), "{body}");
        assert!(!plain(&body).split(' ').any(|w| w == "ad"));
        assert_eq!(
            extract_html(
                "https://x.org/a",
                "<html><body><p>nothing</p></body></html>"
            )
            .0,
            ""
        );
    }

    #[test]
    fn extracts_br_separated_articles() {
        let text = "word ".repeat(80);
        let html = format!(
            "<html><body><div class=\"content\">{text}<br><br>{text}<br><br>{text}</div><div><p>Author bio {}</p></div></body></html>",
            "bio ".repeat(60)
        );
        let (body, _) = extract_html("https://x.org/a", &html);
        assert!(!body.contains("Author bio"), "{body}");
        assert!(plain(&body).chars().count() > 1000, "{body}");
    }

    #[test]
    fn extracts_article_around_long_quote() {
        let quote = "quote ".repeat(60);
        let html = format!(
            "<html><body><div class=\"content\">Intro text here.<br><br>More intro.<br><blockquote>{quote}<br><br>{quote}<br><br>{quote}</blockquote><br>Outro text.</div></body></html>"
        );
        let (body, _) = extract_html("https://x.org/a", &html);
        assert!(
            body.contains("Intro text") && body.contains("Outro text"),
            "{body}"
        );
    }

    #[test]
    fn extract_resolves_og_and_lazy_images() {
        let html = format!(
            r#"<meta property="og:image" content="/og.png"><article><img data-src="/lazy.png" src="data:x"><p>{}</p></article>"#,
            "word ".repeat(80)
        );
        let (body, og) = extract_html("https://x.org/a/b", &html);
        assert_eq!(og.as_deref(), Some("https://x.org/og.png"));
        assert!(body.contains("https://x.org/lazy.png"), "{body}");
    }
}
