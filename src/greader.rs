use rusqlite::{Connection, params};
use serde_json::Value;

use crate::db::is_web;
use crate::web::AGENT;

const READ: &str = "user/-/state/com.google/read";
const STARRED: &str = "user/-/state/com.google/starred";

pub struct Account {
    base: String,
    user: String,
    pass: String,
}

impl Account {
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines().map(str::trim);
        let base = lines.next()?.trim_end_matches('/').to_owned();
        let user = lines.next()?.to_owned();
        let pass = lines.next()?.to_owned();
        (is_web(&base) && !user.is_empty()).then_some(Self { base, user, pass })
    }
}

pub struct Sub {
    url: String,
    title: String,
    folder: Option<String>,
}

pub struct State {
    id: String,
    link: String,
    read: bool,
    starred: bool,
}

pub struct Change {
    item: i64,
    remote: String,
    read: bool,
    starred: bool,
}

pub struct Pull {
    pushed: Vec<Change>,
    subs: Vec<Sub>,
    states: Vec<State>,
}

fn text(res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<String, String> {
    let mut r = res.map_err(|e| e.to_string())?;
    if r.status().as_u16() >= 400 {
        return Err(format!("HTTP Error {}", r.status()));
    }
    r.body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_string()
        .map_err(|e| e.to_string())
}

fn json(body: &str) -> Result<Value, String> {
    serde_json::from_str(body).map_err(|e| e.to_string())
}

fn auth_token(body: &str) -> Option<&str> {
    body.lines().find_map(|l| l.trim().strip_prefix("Auth="))
}

fn subs(list: &Value) -> Vec<Sub> {
    list["subscriptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let url = s["url"]
                .as_str()
                .or_else(|| s["id"].as_str()?.strip_prefix("feed/"))
                .filter(|u| is_web(u))?;
            Some(Sub {
                url: url.to_owned(),
                title: s["title"].as_str().unwrap_or_default().to_owned(),
                folder: s["categories"][0]["label"].as_str().map(String::from),
            })
        })
        .collect()
}

fn states(stream: &Value) -> Vec<State> {
    stream["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let tagged = |tag: &str| {
                i["categories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|c| c.ends_with(tag.trim_start_matches("user/-")))
            };
            Some(State {
                id: i["id"].as_str()?.to_owned(),
                link: i["alternate"][0]["href"]
                    .as_str()
                    .or_else(|| i["canonical"][0]["href"].as_str())?
                    .to_owned(),
                read: tagged(READ),
                starred: tagged(STARRED),
            })
        })
        .collect()
}

pub fn changes(db: &Connection) -> rusqlite::Result<Vec<Change>> {
    db.prepare("select id, remote, read, starred from items where dirty and remote is not null")?
        .query_map([], |r| {
            Ok(Change {
                item: r.get(0)?,
                remote: r.get(1)?,
                read: r.get(2)?,
                starred: r.get(3)?,
            })
        })?
        .collect()
}

fn edits(changes: &[Change]) -> Vec<(&'static str, &'static str, Vec<&str>)> {
    [
        ("a", READ, true),
        ("r", READ, false),
        ("a", STARRED, true),
        ("r", STARRED, false),
    ]
    .into_iter()
    .map(|(op, tag, on)| {
        let ids = changes
            .iter()
            .filter(|c| (if tag == READ { c.read } else { c.starred }) == on)
            .map(|c| c.remote.as_str())
            .collect();
        (op, tag, ids)
    })
    .filter(|(.., ids): &(_, _, Vec<_>)| !ids.is_empty())
    .collect()
}

pub fn sync(account: &Account, pushed: Vec<Change>) -> Result<Pull, String> {
    let login = text(
        AGENT
            .post(format!("{}/accounts/ClientLogin", account.base))
            .send_form([
                ("Email", account.user.as_str()),
                ("Passwd", account.pass.as_str()),
            ]),
    )?;
    let token = auth_token(&login).ok_or("login failed")?;
    let auth = format!("GoogleLogin auth={token}");
    let api = format!("{}/reader/api/0", account.base);
    let get = |path: &str| {
        text(
            AGENT
                .get(format!("{api}/{path}"))
                .header("Authorization", &auth)
                .call(),
        )
    };
    if !pushed.is_empty() {
        let token = get("token")?;
        for (op, tag, ids) in edits(&pushed) {
            let mut form = vec![("T", token.trim()), (op, tag)];
            form.extend(ids.into_iter().map(|i| ("i", i)));
            text(
                AGENT
                    .post(format!("{api}/edit-tag"))
                    .header("Authorization", &auth)
                    .send_form(form),
            )?;
        }
    }
    Ok(Pull {
        pushed,
        subs: subs(&json(&get("subscription/list?output=json")?)?),
        states: states(&json(&get(
            "stream/contents/user/-/state/com.google/reading-list?n=1000&output=json",
        )?)?),
    })
}

pub fn apply(db: &Connection, pull: &Pull) -> rusqlite::Result<usize> {
    let tx = db.unchecked_transaction()?;
    for c in &pull.pushed {
        tx.execute(
            "update items set dirty = 0 where id = ? and read = ? and starred = ?",
            params![c.item, c.read, c.starred],
        )?;
    }
    let mut added = 0;
    for s in &pull.subs {
        added += tx.execute(
            "insert into feeds(url, title, folder) values(?, ?, ?) on conflict(url) do nothing",
            params![s.url, s.title, s.folder],
        )?;
    }
    for s in &pull.states {
        tx.execute(
            "update items set remote = ?1, read = iif(dirty, read, ?3), starred = iif(dirty, starred, ?4)
            where nlink = norm_link(?2)",
            params![s.id, s.link, s.read, s.starred],
        )?;
    }
    tx.commit()?;
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Rules, open_db};
    use serde_json::json;

    #[test]
    fn groups_pushed_changes_by_tag() {
        let change = |remote: &str, read, starred| Change {
            item: 0,
            remote: remote.into(),
            read,
            starred,
        };
        assert_eq!(
            edits(&[change("x", true, false), change("y", true, true)]),
            [
                ("a", READ, vec!["x", "y"]),
                ("a", STARRED, vec!["y"]),
                ("r", STARRED, vec!["x"])
            ]
        );
    }

    #[test]
    fn parses_login_subscriptions_and_states() {
        let a = Account::parse("https://rss.example/api/greader.php/\nme\nsecret\n").unwrap();
        assert_eq!(
            [a.base, a.user, a.pass],
            ["https://rss.example/api/greader.php", "me", "secret"]
        );
        assert!(Account::parse("file:///x\nme\nsecret").is_none());
        assert!(Account::parse("https://rss.example\nme").is_none());
        assert_eq!(auth_token("SID=me/t\nLSID=null\nAuth=me/t\n"), Some("me/t"));
        let s = &subs(&json!({"subscriptions": [
            {"id": "feed/1", "title": "A", "url": "https://a.example/rss", "categories": [{"label": "News"}]},
            {"id": "feed/https://b.example/atom", "title": "B"},
            {"id": "feed/2", "url": "javascript:x"},
        ]}));
        let got: Vec<_> = s
            .iter()
            .map(|s| (s.url.as_str(), s.title.as_str(), s.folder.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("https://a.example/rss", "A", Some("News")),
                ("https://b.example/atom", "B", None)
            ]
        );
        let st = &states(&json!({"items": [
            {"id": "i1", "alternate": [{"href": "https://a.example/1"}],
             "categories": ["user/-/state/com.google/reading-list", "user/1/state/com.google/read"]},
            {"id": "i2", "canonical": [{"href": "https://a.example/2"}],
             "categories": ["user/-/state/com.google/starred"]},
            {"id": "i3"},
        ]}));
        let got: Vec<_> = st
            .iter()
            .map(|s| (s.id.as_str(), s.link.as_str(), s.read, s.starred))
            .collect();
        assert_eq!(
            got,
            [
                ("i1", "https://a.example/1", true, false),
                ("i2", "https://a.example/2", false, true)
            ]
        );
    }

    #[test]
    fn applies_remote_state_without_losing_local_changes() {
        let db = open_db(":memory:", Rules::default()).unwrap();
        db.execute_batch(
            "insert into feeds(id, url) values(1, 'https://a.example/rss');
            insert into items(id, feed_id, guid, link, nlink, read, starred, dirty) values
                (1, 1, 'a', 'https://a.example/1', norm_link('https://a.example/1'), 0, 0, 0),
                (2, 1, 'b', 'https://a.example/2', norm_link('https://a.example/2'), 1, 0, 1),
                (3, 1, 'c', 'https://a.example/3', norm_link('https://a.example/3'), 1, 1, 1);
            update items set remote = 'old' where id = 3;",
        )
        .unwrap();
        assert_eq!(
            changes(&db)
                .unwrap()
                .iter()
                .map(|c| (c.item, c.remote.as_str(), c.read, c.starred))
                .collect::<Vec<_>>(),
            [(3, "old", true, true)]
        );
        let state = |id: &str, link: &str| State {
            id: id.into(),
            link: link.into(),
            read: true,
            starred: true,
        };
        let pull = Pull {
            pushed: vec![Change {
                item: 3,
                remote: "old".into(),
                read: true,
                starred: false,
            }],
            subs: vec![Sub {
                url: "https://b.example/rss".into(),
                title: "B".into(),
                folder: Some("News".into()),
            }],
            states: vec![
                state("r1", "https://a.example/1"),
                state("r2", "http://a.example/2"),
            ],
        };
        assert_eq!(apply(&db, &pull).unwrap(), 1);
        assert_eq!(apply(&db, &pull).unwrap(), 0);
        let dump: String = db
            .query_row(
                "select group_concat(id || remote || read || starred || dirty, ' ')
                    || (select ' ' || folder from feeds where title = 'B') from items",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dump, "1r1110 2r2101 3old111 News");
    }
}
