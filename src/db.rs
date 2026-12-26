use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, RwLock};

use feed_rs::model::{Entry, Feed};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, functions::FunctionFlags, params};

use crate::text::{norm_link, plain};
use crate::web::{Later, as_html, sanitize, urljoin};

pub const KEEP_DAYS: i64 = 60;

pub struct Rule {
    pub feed: Option<i64>,
    pub title_only: bool,
    pub rx: Regex,
}

pub type Rules = Arc<RwLock<Vec<Rule>>>;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn muted(rules: &[Rule], fid: i64, title: &str, content: &str) -> bool {
    rules.iter().any(|r| {
        r.feed.is_none_or(|f| f == fid)
            && (r.rx.is_match(title) || !r.title_only && r.rx.is_match(content))
    })
}

pub fn mute_rule(text: &str) -> Option<Regex> {
    let words: Vec<String> = text
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(regex::escape)
        .collect();
    Regex::new(&format!(r"(?i)(?:^|\W)(?:{})(?:\W|$)", words.join("|"))).ok()
}

pub fn set_mute_fn(db: &Connection, rules: Rules) -> rusqlite::Result<()> {
    db.create_scalar_function("muted", 3, FunctionFlags::SQLITE_UTF8, move |ctx| {
        let fid = ctx.get::<Option<i64>>(0)?.unwrap_or(0);
        let title = ctx.get::<Option<String>>(1)?.unwrap_or_default();
        let content = ctx.get::<Option<String>>(2)?.unwrap_or_default();
        Ok(i64::from(muted(
            &rules.read().unwrap(),
            fid,
            &title,
            &content,
        )))
    })
}

pub fn open_db(path: &str, rules: Rules) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(
        "pragma foreign_keys = on;
        create table if not exists feeds(id integer primary key, url text unique, title text, etag text,
            modified text, fetched integer, web integer default 0);
        create table if not exists items(id integer primary key, feed_id integer references feeds on delete cascade,
            guid text, title text, link text, author text, published integer, content text, image text,
            read integer default 0, unique(feed_id, guid));
        create index if not exists items_published on items(published);
        create table if not exists mutes(id integer primary key, text text, feed_id integer references feeds on delete cascade,
            title_only integer, expires integer);
        create table if not exists highlights(id integer primary key, item_id integer references items on delete cascade,
            quote text, note text);",
    )?;
    for (table, col) in [
        ("feeds", "site text"),
        ("feeds", "icon text"),
        ("feeds", "name text"),
        ("feeds", "error text"),
        ("feeds", "notify integer default 1"),
        ("items", "full text"),
        ("items", "starred integer default 0"),
        ("items", "media text"),
        ("items", "media_type text"),
        ("feeds", "folder text"),
        ("items", "pos real"),
        ("feeds", "fulltext integer default 0"),
        ("items", "nlink text"),
        ("items", "dup integer"),
        ("items", "muted integer default 0"),
        ("highlights", "start integer"),
        ("items", "prev text"),
        ("items", "remote text"),
        ("items", "dirty integer default 0"),
        ("feeds", "listed integer"),
        ("items", "listed integer"),
    ] {
        let _ = db.execute(&format!("alter table {table} add column {col}"), []);
    }
    db.execute("create index if not exists items_nlink on items(nlink)", [])?;
    db.execute("update items set title = '' where title = 'Untitled'", [])?;
    set_mute_fn(&db, rules)?;
    db.create_scalar_function(
        "norm_link",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.as_deref().and_then(norm_link)),
    )?;
    db.create_scalar_function(
        "plain",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(plain(&ctx.get::<Option<String>>(0)?.unwrap_or_default())),
    )?;
    db.create_scalar_function(
        "web",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(is_web(&ctx.get::<String>(0)?)),
    )?;
    db.execute(
        "update items set nlink = norm_link(link) where nlink is null and link is not null",
        [],
    )?;
    db.execute_batch(
        "update items set link = null where link is not null and not web(link);
        update items set image = null where image is not null and not web(image);
        update items set media = null, media_type = null where media is not null and not web(media);
        update feeds set site = null where site is not null and not web(site);",
    )?;
    db.execute(
        "update items set dup = null where dup in (select d.id from items d where d.feed_id = items.feed_id)",
        [],
    )?;
    Ok(db)
}

pub fn prune(db: &Connection, before: i64) -> rusqlite::Result<usize> {
    db.execute(
        "delete from items where read and not starred and published < ?1 and id not in (select item_id from highlights)
         and (feed_id is null or coalesce(listed, 0) < (select f.listed from feeds f where f.id = items.feed_id) - ?2)",
        [before, KEEP_DAYS * 86400],
    )
}

pub fn unread_counts(db: &Connection) -> rusqlite::Result<HashMap<i64, i64>> {
    db.prepare(
        "select coalesce(feed_id, 0), count(*) from items where not read and dup is null and not muted group by feed_id",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}

pub fn save_later(db: &Connection, later: &Later) -> rusqlite::Result<i64> {
    let nl = norm_link(&later.link);
    let found: Option<i64> = db
        .query_row(
            "select id from items where nlink = ?2 or (feed_id is null and link = ?1)
             order by feed_id is null, id limit 1",
            params![later.link, nl],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = found {
        db.execute("update items set starred = 1, dirty = 1 where id = ?", [id])?;
        return Ok(id);
    }
    db.execute(
        "insert into items(guid, title, link, nlink, published, content, full, image, starred, dirty)
         values(?1, ?2, ?1, ?3, ?4, '', ?5, ?6, 1, 1)",
        params![
            later.link,
            later.title,
            nl,
            now(),
            later.body,
            later.image.as_deref().filter(|i| is_web(i))
        ],
    )?;
    Ok(db.last_insert_rowid())
}

pub struct Health {
    pub id: i64,
    pub title: String,
    pub error: Option<String>,
    pub checked: Option<i64>,
    pub latest: Option<i64>,
}

pub fn health(db: &Connection) -> rusqlite::Result<Vec<Health>> {
    db.prepare(
        "select f.id, coalesce(f.name, f.title, f.url), nullif(f.error, ''), nullif(f.fetched, 0), max(i.published)
         from feeds f left join items i on i.feed_id = f.id group by f.id
         order by f.error is null or f.error = '', max(i.published) is not null, max(i.published), 2 collate nocase",
    )?
    .query_map([], |r| {
        Ok(Health {
            id: r.get(0)?,
            title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            error: r.get(2)?,
            checked: r.get(3)?,
            latest: r.get(4)?,
        })
    })?
    .collect()
}

pub enum Fetch {
    NotModified,
    Feed {
        feed: Box<Feed>,
        etag: Option<String>,
        modified: Option<String>,
    },
}

pub fn link_of(links: &[feed_rs::model::Link]) -> Option<&str> {
    links
        .iter()
        .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
        .map(|l| l.href.as_str())
        .filter(|u| is_web(u))
}

pub fn is_web(u: &str) -> bool {
    url::Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

static IMG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<img[^>]+src=["']([^"']+)"#).unwrap());

pub fn image_of(e: &Entry, content: &str) -> Option<String> {
    let thumbs = e
        .media
        .iter()
        .flat_map(|m| m.thumbnails.iter().map(|t| t.image.uri.clone()));
    let images = e.media.iter().flat_map(|m| &m.content).filter_map(|c| {
        c.content_type
            .as_ref()
            .filter(|t| t.ty().as_str() == "image")
            .and(c.url.as_ref())
            .map(|u| u.to_string())
    });
    if let Some(u) = thumbs.chain(images).find(|u| is_web(u)) {
        return Some(u);
    }
    IMG.captures(content)
        .map(|m| urljoin(link_of(&e.links).unwrap_or(""), &htmlize::unescape(&m[1])))
        .filter(|u| is_web(u))
}

pub fn media_of(e: &Entry) -> (Option<String>, Option<String>) {
    if let Some(id) = e.id.strip_prefix("yt:video:") {
        return (
            Some(format!("https://www.youtube-nocookie.com/embed/{id}")),
            Some("youtube".into()),
        );
    }
    e.media
        .iter()
        .flat_map(|m| &m.content)
        .find_map(|c| {
            let ty = c.content_type.as_ref()?.ty().as_str().to_owned();
            matches!(ty.as_str(), "audio" | "video").then_some((
                Some(c.url.as_ref().filter(|u| is_web(u.as_str()))?.to_string()),
                Some(ty),
            ))
        })
        .unwrap_or((None, None))
}

fn is_html(subtype: &str) -> bool {
    matches!(subtype, "html" | "xhtml+xml" | "xhtml")
}

fn content_of(e: &Entry) -> String {
    if let Some(c) = &e.content
        && let Some(body) = &c.body
    {
        return if is_html(c.content_type.subty().as_str()) {
            sanitize(body)
        } else {
            as_html(body)
        };
    }
    e.summary
        .as_ref()
        .map(|s| {
            if is_html(s.content_type.subty().as_str()) {
                sanitize(&s.content)
            } else {
                as_html(&s.content)
            }
        })
        .unwrap_or_default()
}

pub fn store(db: &Connection, feed_id: i64, fetch: &Fetch) -> rusqlite::Result<Vec<i64>> {
    let Fetch::Feed {
        feed,
        etag,
        modified,
    } = fetch
    else {
        db.execute(
            "update feeds set fetched = ? where id = ? and fetched",
            params![now(), feed_id],
        )?;
        return Ok(Vec::new());
    };
    let seen = db
        .query_row("select fetched from feeds where id = ?", [feed_id], |r| {
            r.get::<_, Option<i64>>(0)
        })?
        .is_some_and(|f| f != 0);
    let now = now();
    let cutoff = now - KEEP_DAYS * 86400;
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "update feeds set title = coalesce(?, title), site = coalesce(?, site), etag = ?, modified = ?, fetched = ?, listed = ? where id = ?",
        params![feed.title.as_ref().map(|t| &t.content), link_of(&feed.links), etag, modified, now, now, feed_id],
    )?;
    let mut new = Vec::new();
    let mut guids = HashSet::new();
    for (n, e) in feed.entries.iter().enumerate() {
        let content = content_of(e);
        let t = e.published.or(e.updated).map(|t| t.timestamp());
        if t.is_some_and(|t| t < cutoff) && (seen || n >= 10) {
            continue;
        }
        let link = link_of(&e.links);
        let title = e
            .title
            .as_ref()
            .map(|t| t.content.as_str())
            .filter(|t| !t.is_empty());
        let guid = Some(e.id.as_str())
            .filter(|s| !s.is_empty())
            .or(link)
            .or(title)
            .unwrap_or(&content);
        if !guids.insert(guid.to_owned()) {
            continue;
        }
        let pub_ = t.unwrap_or(now);
        let (media, media_type) = media_of(e);
        let inserted = tx.execute(
            "insert or ignore into items(feed_id, guid, title, link, author, published, content, image, media, media_type)
             values(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                feed_id,
                guid,
                title.unwrap_or(""),
                link,
                e.authors.first().map(|a| &a.name),
                pub_,
                content,
                image_of(e, &content),
                media,
                media_type
            ],
        )?;
        if t.is_none() {
            tx.execute(
                "update items set listed = ? where feed_id = ? and guid = ?",
                params![now, feed_id, guid],
            )?;
        }
        if inserted == 0 {
            tx.execute(
                "update items set prev = coalesce(prev, content), content = ?3, title = ?4,
                 full = case when full = '' or starred or id in (select item_id from highlights) then full end,
                 muted = muted(feed_id, ?4, ?3)
                 where feed_id = ?1 and guid = ?2 and plain(content) != plain(?3)",
                params![feed_id, guid, content, title.unwrap_or("")],
            )?;
            continue;
        }
        let i = tx.last_insert_rowid();
        let nl = link.and_then(norm_link);
        let title = title.unwrap_or("");
        let dup: Option<i64> = tx
            .query_row(
                "select id from items where feed_id != ? and (nlink = ? or (? and title = ? collate nocase and abs(published - ?) < 259200))
                 order by id limit 1",
                params![feed_id, nl, title.split_whitespace().count() >= 4, title, pub_],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute(
            "update items set nlink = ?, dup = ?, muted = muted(feed_id, title, content) where id = ?",
            params![nl, dup, i],
        )?;
        new.push(i);
    }
    tx.commit()?;
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::parse_feed;

    const RSS: &str = r#"<?xml version="1.0"?><rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel><title>T</title>
<item><guid>a</guid><title>One</title><link>https://x.org/1</link><description>&lt;p&gt;Hi &lt;img src="/i.png"&gt;&lt;/p&gt;</description></item>
<item><guid>b</guid><title>Two</title><link>https://x.org/2</link><media:thumbnail url="https://x.org/t.jpg"/></item>
</channel></rss>"#;

    fn feed(xml: &str) -> Fetch {
        Fetch::Feed {
            feed: Box::new(parse_feed(xml.as_bytes(), None).unwrap()),
            etag: None,
            modified: None,
        }
    }

    fn mem() -> Connection {
        open_db(":memory:", Rules::default()).unwrap()
    }

    fn add(db: &Connection, url: &str, fetched: Option<i64>) -> i64 {
        db.execute(
            "insert into feeds(url, fetched) values(?, ?)",
            params![url, fetched],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn pass_days(db: &Connection, days: i64) {
        db.execute_batch(&format!(
            "update items set published = published - {days} * 86400, listed = listed - {days} * 86400;
            update feeds set fetched = fetched - {days} * 86400, listed = listed - {days} * 86400;"
        ))
        .unwrap();
    }

    fn refresh(db: &Connection, fid: i64, fetch: &Fetch) -> usize {
        let new = store(db, fid, fetch).unwrap().len();
        prune(db, now() - KEEP_DAYS * 86400).unwrap();
        new
    }

    fn read_all(db: &Connection) {
        db.execute("update items set read = 1", []).unwrap();
    }

    fn guids(db: &Connection) -> Vec<String> {
        db.prepare("select guid from items order by guid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn stored_content(xml: &str) -> String {
        let db = mem();
        let fid = add(&db, "u", None);
        store(&db, fid, &feed(xml)).unwrap();
        db.query_row("select content from items", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn escapes_tagless_plain_text_content() {
        let atom = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><title>T</title>
<entry><id>a</id><title>A</title><content type="text">a &amp; b
x</content></entry></feed>"#;
        assert_eq!(stored_content(atom), "<p>a &amp; b<br>x</p>");
    }

    #[test]
    fn sanitizes_tagged_plain_text_content() {
        let atom = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><title>T</title>
<entry><id>a</id><title>A</title><content type="text">&lt;script&gt;alert(1)&lt;/script&gt;&lt;b&gt;x&lt;/b&gt;</content></entry></feed>"#;
        assert_eq!(stored_content(atom), "<b>x</b>");
    }

    #[test]
    fn sanitizes_xhtml_content() {
        let atom = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><title>T</title>
<entry><id>a</id><title>A</title><content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml"><b>x</b><script>alert(1)</script></div></content></entry></feed>"#;
        assert_eq!(stored_content(atom), "<div><b>x</b></div>");
    }

    #[test]
    fn keeps_rss1_html_description() {
        let rdf = r#"<?xml version="1.0"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/">
<channel rdf:about="http://x.y/"><title>T</title><link>http://x.y/</link><description>d</description></channel>
<item rdf:about="http://x.y/a"><title>A</title><link>http://x.y/a</link>
<description>&lt;p&gt;hi &lt;img src="http://x.y/i.png"&gt;&lt;script&gt;alert(1)&lt;/script&gt;&lt;/p&gt;</description></item>
</rdf:RDF>"#;
        assert_eq!(
            stored_content(rdf),
            "<p>hi <img src=\"http://x.y/i.png\"></p>"
        );
    }

    #[test]
    fn stores_scraped_page_items_once() {
        let db = mem();
        let fid = add(&db, "https://x.org/#tidings-page", None);
        let page = |n: usize| {
            let links: String = (0..n)
                .map(|i| format!(r#"<a href="/p/{i}">Headline number {i} of the listing</a>"#))
                .collect();
            Fetch::Feed {
                feed: Box::new(crate::web::scrape("https://x.org/", &links).unwrap()),
                etag: None,
                modified: None,
            }
        };
        assert_eq!(store(&db, fid, &page(3)).unwrap().len(), 3);
        assert!(store(&db, fid, &page(3)).unwrap().is_empty());
        assert_eq!(store(&db, fid, &page(4)).unwrap().len(), 1);
        read_all(&db);
        pass_days(&db, KEEP_DAYS + 1);
        assert_eq!(refresh(&db, fid, &page(4)), 0);
        assert_eq!(refresh(&db, fid, &page(4)), 0);
        let title: String = db
            .query_row("select title from feeds", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "x.org");
    }

    #[test]
    fn read_undated_items_do_not_return_as_new_while_listed() {
        let db = mem();
        let fid = add(&db, "u", None);
        assert_eq!(refresh(&db, fid, &feed(RSS)), 2);
        read_all(&db);
        pass_days(&db, KEEP_DAYS + 1);
        assert_eq!(refresh(&db, fid, &feed(RSS)), 0);
        assert_eq!(refresh(&db, fid, &feed(RSS)), 0);
        assert!(unread_counts(&db).unwrap().is_empty());
    }

    #[test]
    fn not_modified_feed_keeps_undated_items() {
        let db = mem();
        let fid = add(&db, "u", None);
        refresh(&db, fid, &feed(RSS));
        read_all(&db);
        pass_days(&db, KEEP_DAYS + 1);
        refresh(&db, fid, &Fetch::NotModified);
        assert_eq!(refresh(&db, fid, &feed(RSS)), 0);
    }

    #[test]
    fn undated_items_are_pruned_long_after_they_leave_the_feed() {
        let db = mem();
        let fid = add(&db, "u", None);
        let only_b: String = RSS.lines().filter(|l| !l.contains("<guid>a<")).collect();
        refresh(&db, fid, &feed(RSS));
        read_all(&db);
        pass_days(&db, KEEP_DAYS - 1);
        refresh(&db, fid, &feed(RSS));
        pass_days(&db, KEEP_DAYS - 1);
        refresh(&db, fid, &feed(&only_b));
        assert_eq!(guids(&db), ["a", "b"]);
        pass_days(&db, 2);
        refresh(&db, fid, &feed(&only_b));
        assert_eq!(guids(&db), ["b"]);
    }

    #[test]
    fn items_from_older_database_wait_for_a_listing_before_prune() {
        let db = mem();
        let fid = add(&db, "u", None);
        store(&db, fid, &feed(RSS)).unwrap();
        db.execute_batch(
            "update items set read = 1, listed = null; update feeds set listed = null;",
        )
        .unwrap();
        pass_days(&db, KEEP_DAYS + 1);
        refresh(&db, fid, &Fetch::NotModified);
        assert_eq!(refresh(&db, fid, &feed(RSS)), 0);
        assert_eq!(guids(&db), ["a", "b"]);
    }

    #[test]
    fn stores_new_items_once() {
        let db = mem();
        let fid = add(&db, "u", None);
        assert_eq!(store(&db, fid, &feed(RSS)).unwrap().len(), 2);
        assert!(store(&db, fid, &feed(RSS)).unwrap().is_empty());
        let title: String = db
            .query_row("select title from feeds", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "T");
        let mut imgs: Vec<(String, String)> = db
            .prepare("select guid, image from items order by guid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        imgs.sort();
        assert_eq!(
            imgs,
            [
                ("a".into(), "https://x.org/i.png".into()),
                ("b".into(), "https://x.org/t.jpg".into())
            ]
        );

        let old = RSS.replace(
            "<guid>b</guid>",
            "<guid>c</guid><pubDate>Mon, 01 Jan 2001 00:00:00 GMT</pubDate>",
        );
        assert!(store(&db, fid, &feed(&old)).unwrap().is_empty());
    }

    #[test]
    fn keeps_first_version_of_updated_items() {
        let db = mem();
        let fid = add(&db, "u", None);
        store(&db, fid, &feed(RSS)).unwrap();
        db.execute(
            "update items set full = case guid when 'a' then 'x' else '' end",
            [],
        )
        .unwrap();
        let row = |guid: &str| -> (String, String, Option<String>, Option<String>) {
            db.query_row(
                "select title, content, prev, full from items where guid = ?",
                [guid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };
        let markup = RSS.replace("&lt;p&gt;Hi", "&lt;p&gt;  Hi");
        assert!(store(&db, fid, &feed(&markup)).unwrap().is_empty());
        assert_eq!(row("a").2, None);
        let v2 = RSS
            .replace("<title>One</title>", "<title>One v2</title>")
            .replace("Hi ", "Hello ")
            .replace(
                "<media:thumbnail",
                "<description>new</description><media:thumbnail",
            );
        assert!(store(&db, fid, &feed(&v2)).unwrap().is_empty());
        let first = "<p>Hi <img src=\"/i.png\"></p>".to_owned();
        assert_eq!(
            row("a"),
            (
                "One v2".into(),
                "<p>Hello <img src=\"/i.png\"></p>".into(),
                Some(first.clone()),
                None
            )
        );
        assert_eq!(
            row("b"),
            (
                "Two".into(),
                "new".into(),
                Some(String::new()),
                Some(String::new())
            )
        );
        db.execute("update items set full = 'x'", []).unwrap();
        db.execute("update items set starred = 1 where guid = 'a'", [])
            .unwrap();
        db.execute(
            "insert into highlights(item_id, quote) select id, 'n' from items where guid = 'b'",
            [],
        )
        .unwrap();
        let v3 = v2.replace("Hello ", "Hey ").replace(">new<", ">newer<");
        store(&db, fid, &feed(&v3)).unwrap();
        assert_eq!((row("a").2, row("a").3), (Some(first), Some("x".into())));
        assert_eq!(row("b").3, Some("x".into()));
    }

    #[test]
    fn repeated_guid_in_one_fetch_is_not_an_update() {
        let db = mem();
        let fid = add(&db, "u", None);
        let twice = RSS.replace("<guid>b</guid>", "<guid>a</guid>");
        store(&db, fid, &feed(&twice)).unwrap();
        store(&db, fid, &feed(&twice)).unwrap();
        let rows: Vec<(String, Option<String>)> = db
            .prepare("select title, prev from items")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec![("One".into(), None)]);
    }

    #[test]
    fn new_feed_gets_ten_old_items() {
        let db = mem();
        let fid = add(&db, "v", None);
        let items: String = (0..15)
            .map(|i| {
                format!(
                    "<item><guid>{i}</guid><pubDate>Mon, 01 Jan 2001 00:00:00 GMT</pubDate></item>"
                )
            })
            .collect();
        let backlog = RSS.replace("</channel>", &(items + "</channel>"));
        assert_eq!(store(&db, fid, &feed(&backlog)).unwrap().len(), 10);
    }

    #[test]
    fn stores_only_web_urls() {
        let db = mem();
        let fid = add(&db, "u", None);
        let xml = r#"<?xml version="1.0"?><rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel><title>T</title><link>smb://evil/share</link>
<item><guid>a</guid><title>A</title><link>file:///etc/passwd</link><media:thumbnail url="file:///x.png"/><enclosure url="smb://evil/a.mp3" type="audio/mpeg" length="1"/></item>
<item><guid>b</guid><title>B</title><link>HTTPS://x.org/b</link><description>&lt;img src="javascript:alert(1)"&gt;</description></item>
</channel></rss>"#;
        store(&db, fid, &feed(xml)).unwrap();
        let rows: Vec<[Option<String>; 3]> = db
            .prepare("select link, image, media from items order by guid")
            .unwrap()
            .query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                [None, None, None],
                [Some("https://x.org/b".into()), None, None]
            ]
        );
        let site: Option<String> = db
            .query_row("select site from feeds", [], |r| r.get(0))
            .unwrap();
        assert_eq!(site, None);
    }

    #[test]
    fn open_clears_stored_non_web_urls() {
        let path = std::env::temp_dir().join(format!("tidings-web-{}.db", std::process::id()));
        let path = path.to_str().unwrap();
        let db = open_db(path, Rules::default()).unwrap();
        let fid = add(&db, "u", None);
        db.execute("update feeds set site = 'file:///'", [])
            .unwrap();
        db.execute(
            "insert into items(feed_id, guid, link, image, media, media_type) values(?, 'g', 'smb://a', 'https://x.org/i.png', 'file:///a', 'audio')",
            [fid],
        )
        .unwrap();
        drop(db);
        let db = open_db(path, Rules::default()).unwrap();
        let row: [Option<String>; 5] = db
            .query_row("select link, image, media, media_type, site from items join feeds on feeds.id = feed_id", [], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])
            })
            .unwrap();
        drop(db);
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            row,
            [None, Some("https://x.org/i.png".into()), None, None, None]
        );
    }

    #[test]
    fn media() {
        let yt = feed(
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><id>yt:video:abc</id><title>v</title></entry></feed>"#,
        );
        let Fetch::Feed { feed: yt, .. } = yt else {
            unreachable!()
        };
        assert_eq!(
            media_of(&yt.entries[0]),
            (
                Some("https://www.youtube-nocookie.com/embed/abc".into()),
                Some("youtube".into())
            )
        );
        let pod = feed(
            r#"<rss version="2.0"><channel><item><title>p</title><enclosure url="https://x.org/a.mp3" type="audio/mpeg" length="1"/></item></channel></rss>"#,
        );
        let Fetch::Feed { feed: pod, .. } = pod else {
            unreachable!()
        };
        assert_eq!(
            media_of(&pod.entries[0]),
            (Some("https://x.org/a.mp3".into()), Some("audio".into()))
        );
    }

    #[test]
    fn dups_and_mutes() {
        let db = mem();
        let rules = Rules::default();
        rules.write().unwrap().push(Rule {
            feed: None,
            title_only: true,
            rx: mute_rule("giveaway").unwrap(),
        });
        set_mute_fn(&db, rules).unwrap();
        let items = |e: &[(&str, &str, &str)]| {
            let i: String = e
                .iter()
                .map(|(g, t, u)| {
                    format!("<item><guid>{g}</guid><title>{t}</title><link>{u}</link></item>")
                })
                .collect();
            feed(&format!(
                "<rss version=\"2.0\"><channel><title>x</title>{i}</channel></rss>"
            ))
        };
        let (a, b) = (add(&db, "a", Some(1)), add(&db, "b", Some(1)));
        store(
            &db,
            a,
            &items(&[
                (
                    "1",
                    "Big news about the thing",
                    "https://www.ex.com/news/1?utm_source=a",
                ),
                ("2", "Weekly giveaway", "https://ex.com/g"),
            ]),
        )
        .unwrap();
        store(
            &db,
            b,
            &items(&[
                ("9", "Other title", "https://ex.com/news/1/"),
                ("8", "big news about the thing", "https://other.org/x"),
                ("7", "Fresh", "https://ex.com/f"),
                ("6", "Episode one", "https://pod.org/"),
                ("5", "Episode two", "https://pod.org/"),
            ]),
        )
        .unwrap();
        let mut got: Vec<(String, bool, i64)> = db
            .prepare("select title, dup is not null, muted from items")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        got.sort();
        let want = [
            ("Big news about the thing", false, 0),
            ("Episode one", false, 0),
            ("Episode two", false, 0),
            ("Fresh", false, 0),
            ("Other title", true, 0),
            ("Weekly giveaway", false, 1),
            ("big news about the thing", true, 0),
        ];
        assert_eq!(got, want.map(|(t, d, m)| (t.to_owned(), d, m)));
    }

    #[test]
    fn open_clears_same_feed_dups() {
        let path = std::env::temp_dir().join(format!("tidings-dup-{}.db", std::process::id()));
        let path = path.to_str().unwrap();
        let db = open_db(path, Rules::default()).unwrap();
        let (a, b) = (add(&db, "a", Some(1)), add(&db, "b", Some(1)));
        db.execute(
            "insert into items(id, feed_id, guid, title, published) values(1, ?1, 'x', 'x', 0), (2, ?1, 'y', 'y', 0), (3, ?2, 'z', 'z', 0)",
            params![a, b],
        )
        .unwrap();
        db.execute("update items set dup = 1 where id in (2, 3)", [])
            .unwrap();
        drop(db);
        let db = open_db(path, Rules::default()).unwrap();
        let dups: Vec<i64> = db
            .prepare("select id from items where dup is not null")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        std::fs::remove_file(path).unwrap();
        assert_eq!(dups, [3]);
    }

    #[test]
    fn prune_keeps_highlighted_items() {
        let db = mem();
        let fid = add(&db, "u", None);
        let dated = RSS.replace(
            "<guid>",
            "<pubDate>Mon, 01 Jan 2001 00:00:00 GMT</pubDate><guid>",
        );
        store(&db, fid, &feed(&dated)).unwrap();
        read_all(&db);
        db.execute(
            "insert into highlights(item_id, quote) select id, 'x' from items where guid = 'a'",
            [],
        )
        .unwrap();
        assert_eq!(refresh(&db, fid, &feed(&dated)), 0);
        assert_eq!(guids(&db), ["a"]);
        db.execute("delete from items", []).unwrap();
        let notes: i64 = db
            .query_row("select count(*) from highlights", [], |r| r.get(0))
            .unwrap();
        assert_eq!(notes, 0);
    }

    fn later(link: &str) -> Later {
        Later {
            link: link.into(),
            title: "Saved page".into(),
            body: "<p>body</p>".into(),
            image: Some("javascript:x".into()),
        }
    }

    #[test]
    fn save_later_queues_each_link_once() {
        let db = mem();
        let id = save_later(&db, &later("https://y.org/post")).unwrap();
        assert_eq!(save_later(&db, &later("https://y.org/post")).unwrap(), id);
        let home = save_later(&db, &later("https://y.org/")).unwrap();
        assert_eq!(save_later(&db, &later("https://y.org/")).unwrap(), home);
        let row: (Option<i64>, String, String, i64, i64, i64, Option<String>) = db
            .query_row(
                "select feed_id, title, full, starred, dirty, read, image from items where id = ?",
                [id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                None,
                "Saved page".into(),
                "<p>body</p>".into(),
                1,
                1,
                0,
                None
            )
        );
        db.execute("update items set read = 1, published = 0", [])
            .unwrap();
        assert_eq!(prune(&db, 1).unwrap(), 0);
        let n: i64 = db
            .query_row("select count(*) from items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
        db.execute("update items set starred = 0", []).unwrap();
        assert_eq!(prune(&db, 1).unwrap(), 2);
    }

    #[test]
    fn unread_counts_put_saved_links_under_zero() {
        let db = mem();
        let fid = add(&db, "u", None);
        store(&db, fid, &feed(RSS)).unwrap();
        save_later(&db, &later("https://y.org/post")).unwrap();
        assert_eq!(
            unread_counts(&db).unwrap(),
            HashMap::from([(fid, 2), (0, 1)])
        );
    }

    #[test]
    fn save_later_stars_feed_item_with_same_link() {
        let db = mem();
        let fid = add(&db, "u", None);
        store(&db, fid, &feed(RSS)).unwrap();
        let id = save_later(&db, &later("http://www.x.org/1/")).unwrap();
        let (guid, starred): (String, i64) = db
            .query_row("select guid, starred from items where id = ?", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((guid.as_str(), starred), ("a", 1));
        let n: i64 = db
            .query_row("select count(*) from items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn mute_rule_matches_words() {
        let rx = mute_rule(" foo , #bar,").unwrap();
        assert!(rx.is_match("a FOO b") && rx.is_match("x #bar") && rx.is_match("##bar"));
        assert!(rx.is_match("foo") && rx.is_match("(foo)") && !rx.is_match("éfoo!"));
        assert!(!rx.is_match("food") && !rx.is_match("a#barb") && !rx.is_match("x#bar"));
    }

    #[test]
    fn health_lists_failing_then_silent_then_stalest_feeds_first() {
        let db = mem();
        let recent = add(&db, "recent", Some(5));
        let old = add(&db, "old", None);
        let empty = add(&db, "empty", Some(0));
        let broken = add(&db, "broken", Some(7));
        db.execute("update feeds set error = 'HTTP 404' where id = ?", [broken])
            .unwrap();
        for (fid, published) in [(recent, 300), (recent, 200), (old, 100), (broken, 400)] {
            db.execute(
                "insert into items(feed_id, guid, published) values(?, ?, ?)",
                params![fid, published.to_string(), published],
            )
            .unwrap();
        }
        let rows = health(&db).unwrap();
        let order: Vec<i64> = rows.iter().map(|h| h.id).collect();
        assert_eq!(order, [broken, empty, old, recent]);
        assert_eq!(rows[0].error.as_deref(), Some("HTTP 404"));
        assert_eq!(rows[1].checked, None);
        assert_eq!(rows[1].latest, None);
        assert_eq!(rows[3].checked, Some(5));
        assert_eq!(rows[3].latest, Some(300));
        assert_eq!(rows[2].title, "old");
    }

    #[test]
    fn not_modified_stamps_check_time_of_fetched_feed() {
        let db = mem();
        let seen = add(&db, "seen", Some(5));
        let fresh = add(&db, "fresh", None);
        store(&db, seen, &Fetch::NotModified).unwrap();
        store(&db, fresh, &Fetch::NotModified).unwrap();
        let fetched = |fid| {
            db.query_row("select fetched from feeds where id = ?", [fid], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .unwrap()
        };
        assert!(fetched(seen).unwrap() > 5);
        assert_eq!(fetched(fresh), None);
    }
}
