//! Import the complete, published ARC leaderboard that backs lumahoops.org/arc.
//! Its visible table starts at 100 rows. The advertised total checks the complete JSON file.
use super::{MODEL, Publication, Row, SOURCE, content_hash, install_version, open, season};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use reqwest::{Client, header};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, path::Path};

const SITE: &str = "https://lumahoops.org";
const MANIFEST: &str = "https://lumahoops.org/luma/data/boards/manifest.json";
const LIMIT: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Kit {
    views: Value,
    names: HashMap<String, String>,
    generated: String,
    #[serde(default)]
    rosters: Option<Clubs>,
}

#[derive(Deserialize)]
struct Clubs {
    season: String,
    team: HashMap<String, String>,
}

struct Catalog {
    kit: Kit,
    total: usize,
}

impl Catalog {
    fn parse(html: &str) -> Result<Self> {
        ensure!(
            html.contains(&format!(">{MODEL} ·")),
            "官网 ARC 模型版本已改变"
        );
        let label = html.split_once(">Show all ").context("官网缺少全榜人数")?.1;
        let total: usize = label
            .trim_start_matches("<!-- -->")
            .split('<')
            .next()
            .context("官网缺少全榜人数")?
            .trim()
            .parse()
            .context("无效的官网全榜人数")?;
        ensure!((1..=5000).contains(&total), "无效的官网全榜人数");
        // Next sends its server-rendered page data in JSON string fragments.
        let mut payload = String::new();
        for part in html.split("self.__next_f.push(").skip(1) {
            if let Some((arg, _)) = part.split_once(")</script>")
                && let Ok((1, s)) = serde_json::from_str::<(u8, String)>(arg)
            {
                payload.push_str(&s);
            }
        }
        let raw = payload
            .split_once("\"kit\":")
            .context("官网缺少榜单索引")?
            .1;
        let kit = Kit::deserialize(&mut serde_json::Deserializer::from_str(raw))
            .context("官网榜单或姓名索引格式变化")?;
        Ok(Self { kit, total })
    }

    fn listing(&self, year: i32) -> Result<Listing> {
        listing_for(&self.kit.views, year)
    }
}

fn listing_for(views: &Value, year: i32) -> Result<Listing> {
    let key = year.to_string();
    let snapshots = views["arc_season_live"][&key]["windows"]["2"]["snapshots"].as_array();
    if let Some(entries) = snapshots
        && let Some(last) = entries
            .iter()
            .max_by_key(|e| e["asof"].as_str().unwrap_or_default())
    {
        let date = day(&last["asof"])?;
        let file = format!("arc-season-live/{year}/2y/{date}.json");
        ensure!(
            last["file"].as_str() == Some(&file),
            "官网近两季索引路径不匹配"
        );
        return Ok(Listing {
            file,
            cutoff: Some(date),
            live: true,
        });
    }
    let file = format!("arc-season/{year}-2y.json");
    ensure!(
        views["arc_season"][&key]["windows"]["2"].as_str() == Some(&file),
        "官网缺少 {year} 赛季完整近两季表"
    );
    // A completed season can be dated precisely if the same catalog records the last
    // regular-season ARC checkpoint and its covered game count equals the season total.
    let season = &views["arc_live"][&key];
    let last = season["snapshots"].as_array().and_then(|s| s.last());
    let cutoff = last
        .filter(|s| {
            s["games"]
                .as_u64()
                .is_some_and(|n| Some(n) == season["games_total"].as_u64())
        })
        .map(|s| day(&s["asof"]))
        .transpose()?;
    Ok(Listing {
        file,
        cutoff,
        live: false,
    })
}

fn day(v: &Value) -> Result<NaiveDate> {
    Ok(v.as_str().context("官网缺少比赛数据截止日")?.parse()?)
}

#[derive(PartialEq, Eq)]
struct Listing {
    file: String,
    cutoff: Option<NaiveDate>,
    live: bool,
}

#[derive(Deserialize)]
struct Board {
    #[serde(rename = "_publication")]
    publication: Credit,
    season: i32,
    window: u8,
    view: String,
    asof: Option<String>,
    cols: Vec<String>,
    rows: Vec<Vec<Value>>,
}

#[derive(Deserialize)]
struct Credit {
    credit: Vec<String>,
}

fn decode(board: Board, catalog: &Catalog, listing: &Listing, year: i32) -> Result<Vec<Row>> {
    ensure!(
        board.season == year && board.window == 2,
        "官网赛季或窗口不匹配"
    );
    ensure!(
        board.publication.credit.iter().any(|x| x == SOURCE),
        "官网榜单署名不匹配"
    );
    ensure!(
        board.view
            == if listing.live {
                "arc_season_live"
            } else {
                "arc_season"
            },
        "官网榜单类型不匹配"
    );
    if listing.live {
        ensure!(
            board.asof == listing.cutoff.map(|d| d.to_string()),
            "官网榜单和索引的截至日不一致"
        );
    }
    ensure!(board.rows.len() == catalog.total, "官网全榜人数与页面不符");
    let col = |name: &str| {
        board
            .cols
            .iter()
            .position(|c| c == name)
            .with_context(|| format!("官网缺少 {name} 字段"))
    };
    let [pid, team, net, o, d, poss] = [
        col("pid")?,
        col("team")?,
        col("net")?,
        col("O")?,
        col("D")?,
        col("poss")?,
    ];
    let clubs = catalog
        .kit
        .rosters
        .as_ref()
        .filter(|r| r.season == season_slug(year));
    let mut result = Vec::with_capacity(catalog.total);
    for r in board.rows {
        ensure!(r.len() == board.cols.len(), "官网评分行缺少字段");
        let id = r[pid].as_i64().context("官网榜单缺少球员 ID")?.to_string();
        let name = catalog
            .kit
            .names
            .get(&id)
            .filter(|s| !s.is_empty())
            .context("官网姓名索引缺少球员")?;
        ensure!(
            r[team].as_str().is_some_and(|s| !s.is_empty()),
            "官网缺少球员所属球队"
        );
        let club = clubs
            .and_then(|r| r.team.get(&id))
            .map_or(Value::Null, |c| Value::String(c.clone()));
        result.push(Row::decode(vec![
            r[pid].clone(),
            Value::String(name.clone()),
            r[team].clone(),
            r[net].clone(),
            r[o].clone(),
            r[d].clone(),
            r[poss].clone(),
            club,
        ])?);
    }
    result.sort_by_key(|r| r.pid);
    ensure!(
        result.windows(2).all(|r| r[0].pid != r[1].pid),
        "官网球员 ID 重复"
    );
    Ok(result)
}

fn season_slug(year: i32) -> String {
    format!("{}-{:02}", year - 1, year.rem_euclid(100))
}

struct Body {
    data: Vec<u8>,
    etag: Option<String>,
    modified: Option<i64>,
}

async fn body(client: &Client, url: &str) -> Result<Body> {
    let mut res = client
        .get(url)
        .timeout(std::time::Duration::from_secs(18))
        .send()
        .await?
        .error_for_status()?;
    let modified = res
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| DateTime::parse_from_rfc2822(s).ok())
        .map(|t| t.timestamp());
    let etag = res
        .headers()
        .get(header::ETAG)
        .and_then(|s| s.to_str().ok())
        .map(str::to_owned);
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        ensure!(
            data.len() + chunk.len() <= LIMIT,
            "官网评分数据超出预期大小"
        );
        data.extend_from_slice(&chunk);
    }
    Ok(Body {
        data,
        etag,
        modified,
    })
}

struct CachedSite {
    manifest_tag: String,
    file: String,
    board_tag: String,
    updated: String,
}

fn cached_site(db: &Path, year: i32) -> Result<Option<CachedSite>> {
    Ok(open(db)?.query_row(
        "SELECT w.manifest_etag,w.board_file,w.board_etag,p.website_date FROM arc_web_validators w
         JOIN arc_publications p ON p.snapshot=w.snapshot WHERE w.season=?1",
        [year],|r|Ok(CachedSite{manifest_tag:r.get(0)?,file:r.get(1)?,board_tag:r.get(2)?,updated:r.get(3)?})
    ).optional()?)
}

async fn unchanged(client: &Client, url: &str, etag: &str) -> Result<bool> {
    let status = client
        .head(url)
        .header(header::IF_NONE_MATCH, etag)
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await?
        .status();
    Ok(status == reqwest::StatusCode::NOT_MODIFIED)
}

fn board_url(file: &str) -> String {
    format!("{SITE}/luma/data/boards/{file}")
}

pub(super) async fn refresh(client: &Client, db: &Path, year: i32) -> Result<String> {
    let path = db.to_owned();
    let cached = tokio::task::spawn_blocking(move || cached_site(&path, year)).await??;
    if let Some(cached) = cached {
        let url = board_url(&cached.file);
        let (manifest_ok, board_ok) = tokio::try_join!(
            unchanged(client, MANIFEST, &cached.manifest_tag),
            unchanged(client, &url, &cached.board_tag)
        )?;
        if manifest_ok && board_ok {
            return Ok(format!("官网 {}", cached.updated));
        }
    }
    let url = if year == season(Utc::now()) {
        format!("{SITE}/arc?w=2")
    } else {
        format!("{SITE}/arc/{}?w=2", season_slug(year))
    };
    let (manifest, page) = tokio::try_join!(body(client, MANIFEST), body(client, &url))?;
    let index: Value = serde_json::from_slice(&manifest.data).context("官网总目录格式变化")?;
    ensure!(
        index["model"]["arc"].as_str() == Some("ARC v3.1-Bayes"),
        "官网模型版本变化"
    );
    let catalog = Catalog::parse(std::str::from_utf8(&page.data)?)?;
    drop(page);
    let listing = catalog.listing(year)?;
    ensure!(
        listing == listing_for(&index["views"], year)?
            && Some(catalog.kit.generated.as_str()) == index["generated"].as_str(),
        "官网总目录和排行榜发布版本不同"
    );
    let published = chrono::NaiveDateTime::parse_from_str(&catalog.kit.generated, "%Y-%m-%d %H:%M")
        .context("官网未提供榜单更新时间")?
        .date();
    let board = body(client, &board_url(&listing.file)).await?;
    let received = Utc::now().timestamp();
    let rows = decode(
        serde_json::from_slice(&board.data)?,
        &catalog,
        &listing,
        year,
    )?;
    let version = format!(
        "web-{}-{}-{}",
        published,
        listing.cutoff.map(|d| d.to_string()).unwrap_or_default(),
        content_hash(&rows)?
    );
    let db = db.to_owned();

    // For this exact public file, Last-Modified is a conservative availability bound.
    // A publisher's calendar date without timezone alone cannot prove a tipoff-day release.
    let earliest = listing
        .cutoff
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp());
    let known_by = board
        .modified
        .filter(|t| *t <= received && earliest.is_none_or(|d| *t >= d));
    let info = Publication {
        cutoff: listing.cutoff,
        available_by: known_by,
        website_date: published,
    };
    tokio::task::spawn_blocking(move || {
        let mut conn=open(&db)?;
        install_version(&mut conn,year,&version,received,&rows,Some(&info))?;
        if let (Some(manifest_tag),Some(board_tag))=(manifest.etag,board.etag) {
            conn.execute("INSERT INTO arc_web_validators(season,snapshot,manifest_etag,board_file,board_etag)
                         SELECT ?1,id,?3,?4,?5 FROM arc_snapshots WHERE season=?1 AND warehouse_version=?2
                         ON CONFLICT(season) DO UPDATE SET snapshot=excluded.snapshot,manifest_etag=excluded.manifest_etag,
                           board_file=excluded.board_file,board_etag=excluded.board_etag",
                         params![year,version,manifest_tag,listing.file,board_tag])?;
        }
        Ok::<_,anyhow::Error>(())
    })
    .await??;
    Ok(format!("官网 {published}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verifies_the_full_two_season_published_board_instead_of_the_visible_preview() {
        let kit = json!({"views":{"arc_season_live":{"2027":{"windows":{"2":{"snapshots":[
            {"asof":"2026-11-22","file":"arc-season-live/2027/2y/2026-11-22.json"}
        ]}}}}},"names":{"1":"One","2":"Two"},"generated":"2026-11-23 10:22"});
        let raw = format!("abc {{\"kit\":{kit} }}");
        // Exercise a server payload split into separate script tags.
        let at = raw.find("windows").unwrap();
        let mut html = String::from("<p>ARC v3.1 · LOKI</p><button>Show all <!-- -->2</button>");
        for part in [&raw[..at], &raw[at..]] {
            html.push_str(&format!(
                "<script>self.__next_f.push({})</script>",
                json!([1, part])
            ));
        }
        let catalog = Catalog::parse(&html).unwrap();
        let listing = catalog.listing(2027).unwrap();
        let mut board = json!({"_publication":{"credit":[SOURCE]},"view":"arc_season_live","season":2027,"window":2,
            "asof":"2026-11-22","cols":["team","poss","pid","D","O","net"],
            "rows":[["HOU",0,2,null,1.,2.],["OKC",90,1,0.,1.,1.]]});
        let decode_now = |v: &Value| {
            decode(
                serde_json::from_value(v.clone()).unwrap(),
                &catalog,
                &listing,
                2027,
            )
        };
        let rows = decode_now(&board).unwrap();
        assert_eq!(rows[0].pid, 1);
        assert_eq!(rows[0].name, "One");
        assert_eq!(rows[0].arc, [Some(1.), Some(1.), Some(0.)]);
        assert_eq!(rows[1].arc[2], None);
        board["window"] = json!(1);
        assert!(decode_now(&board).is_err());
        board["window"] = json!(2);
        board["rows"][0][2] = json!(1);
        assert!(decode_now(&board).is_err());
        board["rows"][0][2] = json!(2);
        board["rows"].as_array_mut().unwrap().pop();
        assert!(decode_now(&board).is_err());
    }
}
