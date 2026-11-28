//! LUMA Basketball Research · ARC v3.1, two seasons. Each game keeps one SQLite snapshot.
use std::{collections::HashMap, fs, path::Path, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::America::New_York;
use reqwest::Client;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::domain::{self, Athlete, Match, Team};

mod website;

struct Publication {
    cutoff: Option<NaiveDate>,
    available_by: Option<i64>,
    website_date: NaiveDate,
}

const URL: &str = "https://lumahoops.org/api/luma/q";
const PAGE_SIZE: usize = 200;
const MODEL: &str = "ARC v3.1";
const SOURCE: &str = "LUMA Basketball Research";

pub fn season(start: DateTime<Utc>) -> i32 {
    let eastern = start.with_timezone(&New_York);
    eastern.year() + i32::from(eastern.month() >= 7)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerScore {
    pub pid: i64,
    pub arc: [f64; 3],
    pub poss: i64,
}

pub struct Bound {
    label: String,
    // Only the two clubs' entries are loaded; substitutions never touch the database.
    teams: HashMap<String, Roster>,
}

#[derive(Default)]
struct Roster {
    players: HashMap<i64, PlayerScore>,
    // None means that different players on the same team share this alias.
    aliases: HashMap<String, Option<i64>>,
}

impl Bound {
    pub fn label(&self) -> String {
        self.label.clone()
    }

    pub fn resolve(&self, team: Team, person: &Athlete) -> Option<PlayerScore> {
        let roster = self.teams.get(team.code)?;
        let name_match = roster.aliases.get(&normalized(&person.name));
        let pid = match (person.nba_id, name_match) {
            (Some(id), Some(Some(named))) if id != *named => return None,
            (Some(id), _) => id,
            (None, Some(Some(id))) => *id,
            _ => return None,
        };
        roster.players.get(&pid).copied()
    }
}

fn normalized(name: &str) -> String {
    name.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .map(|c| match c {
            'đ' | 'ð' => 'd',
            'ø' => 'o',
            'ł' => 'l',
            c => c,
        })
        .collect()
}

fn aliases(name: &str) -> Vec<String> {
    let entire = normalized(name);
    let mut names = vec![entire];
    if let Some((base, suffix)) = name.trim().rsplit_once(' ')
        && matches!(
            normalized(suffix).as_str(),
            "jr" | "sr" | "ii" | "iii" | "iv"
        )
    {
        names.push(normalized(base));
    }
    names
}

fn open(db: &Path) -> Result<Connection> {
    if let Some(parent) = db.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).context("无法创建评分库目录")?;
    }
    let conn = Connection::open(db).context("无法打开评分库")?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS arc_snapshots (
             id INTEGER PRIMARY KEY, source TEXT NOT NULL, model TEXT NOT NULL,
             season INTEGER NOT NULL, window INTEGER NOT NULL, warehouse_version TEXT NOT NULL,
             first_seen INTEGER NOT NULL, data_asof TEXT, sha256 TEXT NOT NULL,
             player_count INTEGER NOT NULL CHECK(player_count>0),
             UNIQUE(source, model, season, window, warehouse_version)
         );
         CREATE TABLE IF NOT EXISTS arc_publications (
             snapshot INTEGER PRIMARY KEY REFERENCES arc_snapshots(id), available_by INTEGER,
             website_date TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS arc_web_validators (
             season INTEGER PRIMARY KEY, snapshot INTEGER NOT NULL REFERENCES arc_snapshots(id),
             manifest_etag TEXT NOT NULL, board_file TEXT NOT NULL, board_etag TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS arc_players (
             snapshot INTEGER NOT NULL REFERENCES arc_snapshots(id), pid INTEGER NOT NULL,
             name TEXT NOT NULL, team TEXT NOT NULL, net REAL, offense REAL,
             defense REAL, poss INTEGER CHECK(poss >= 0),
             PRIMARY KEY(snapshot, pid)
         );
         CREATE TABLE IF NOT EXISTS arc_aliases (
             snapshot INTEGER NOT NULL, team TEXT NOT NULL, alias TEXT NOT NULL, pid INTEGER NOT NULL,
             PRIMARY KEY(snapshot, team, alias, pid),
             FOREIGN KEY(snapshot, pid) REFERENCES arc_players(snapshot, pid)
         );
         CREATE TABLE IF NOT EXISTS arc_game_versions (
             game_id TEXT PRIMARY KEY, snapshot INTEGER NOT NULL REFERENCES arc_snapshots(id)
         );",
    )?;
    Ok(conn)
}

#[derive(Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    warehouse_version: String,
    #[serde(default)]
    attribution: String,
    #[serde(default)]
    truncated: Option<bool>,
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    rows: Vec<Vec<Value>>,
}

async fn query(client: &Client, url: &str, sql: String, columns: &[&str]) -> Result<Reply> {
    let mut req = client
        .post(url)
        .timeout(Duration::from_secs(15))
        .json(&serde_json::json!({"tool":"sql","args":{"query":sql}}));
    if url == URL
        && let Ok(key) = std::env::var("LUMA_KEY")
        && !key.is_empty()
    {
        let mut value = reqwest::header::HeaderValue::from_str(&key)
            .map_err(|_| anyhow!("LUMA_KEY 含有无效字符"))?;
        value.set_sensitive(true);
        req = req.header("x-luma-key", value);
    }
    let res = req.send().await.context("无法连接 LUMA")?;
    if res.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let header_delay = res
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let body_delay = res
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| v.get("retry_after_s").and_then(Value::as_u64));
        if let Some(seconds) = body_delay.or(header_delay) {
            bail!("LUMA 限流（429），{seconds} 秒后可再启动更新");
        }
        bail!("LUMA 查询额度或频率受限（429）");
    }
    let reply: Reply = res
        .error_for_status()?
        .json()
        .await
        .context("LUMA 返回无效的评分响应")?;
    ensure!(
        reply.ok,
        "LUMA SQL 请求失败 {}",
        reply
            .error
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_default()
    );
    ensure!(
        !reply.warehouse_version.trim().is_empty() && reply.attribution.contains(MODEL),
        "LUMA 未确认仓库或模型版本"
    );
    ensure!(
        reply.truncated == Some(false) && reply.columns == columns,
        "LUMA 响应被截断或字段已变化"
    );
    Ok(reply)
}

#[derive(Debug, serde::Serialize)]
struct Row {
    pid: i64,
    name: String,
    team: String,
    arc: [Option<f64>; 3],
    poss: Option<i64>,
    clubs: String,
}

impl Row {
    fn decode(values: Vec<Value>) -> Result<Self> {
        type Columns = (
            i64,
            Option<String>,
            Option<String>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<i64>,
            Option<String>,
        );
        let (pid, name, team, net, offense, defense, poss, clubs): Columns =
            serde_json::from_value(Value::Array(values))
                .context("LUMA 评分行字段类型或数量异常")?;
        ensure!(pid > 0, "无效球员 ID");
        ensure!(poss.is_none_or(|n| n >= 0), "无效回合样本");
        Ok(Self {
            pid,
            name: name.unwrap_or_default(),
            team: team.unwrap_or_default(),
            arc: [net, offense, defense],
            poss,
            clubs: clubs.unwrap_or_default(),
        })
    }
}

fn content_hash(rows: &[Row]) -> Result<String> {
    let mut hash = Sha256::new();
    // A serialized array preserves PID order and distinguishes a missing rating from zero.
    serde_json::to_writer(&mut hash, rows)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn cached(conn: &Connection, year: i32, version: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT player_count FROM arc_snapshots WHERE source=?1 AND model=?2 AND season=?3
         AND window=2 AND warehouse_version=?4",
            params![SOURCE, MODEL, year, version],
            |row| row.get(0),
        )
        .optional()?)
}

fn install_version(
    conn: &mut Connection,
    year: i32,
    version: &str,
    seen: i64,
    rows: &[Row],
    publication: Option<&Publication>,
) -> Result<()> {
    let hash = content_hash(rows)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "INSERT INTO arc_snapshots(source,model,season,window,warehouse_version,first_seen,sha256,player_count)
         VALUES (?1,?2,?3,2,?4,?5,?6,?7)
         ON CONFLICT(source,model,season,window,warehouse_version) DO NOTHING",
        params![SOURCE, MODEL, year, version, seen, hash, rows.len() as i64],
    )?;
    if inserted == 0 {
        let existing: String = tx.query_row(
            "SELECT sha256 FROM arc_snapshots WHERE source=?1 AND model=?2 AND season=?3
             AND window=2 AND warehouse_version=?4",
            params![SOURCE, MODEL, year, version],
            |r| r.get(0),
        )?;
        ensure!(existing == hash, "同一 LUMA 仓库版本返回不同的评分内容");
        return Ok(());
    }
    let sid = tx.last_insert_rowid();
    if let Some(info) = publication {
        tx.execute(
            "INSERT INTO arc_publications(snapshot,available_by,website_date) VALUES (?1,?2,?3)",
            params![sid, info.available_by, info.website_date.to_string()],
        )?;
        tx.execute(
            "UPDATE arc_snapshots SET data_asof=?2 WHERE id=?1",
            params![sid, info.cutoff.map(|d| d.to_string())],
        )?;
    }
    {
        let mut insert = tx.prepare("INSERT INTO arc_players VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?;
        let mut alias = tx.prepare("INSERT OR IGNORE INTO arc_aliases VALUES (?1,?2,?3,?4)")?;
        for row in rows {
            let pid = row.pid;
            let [n, o, d] = row.arc;
            insert.execute(params![sid, pid, row.name, row.team, n, o, d, row.poss])?;
            // box_season includes each actual club of a traded player; ignore its TOT summary.
            for club in std::iter::once(row.team.as_str())
                .chain(row.clubs.split(','))
                .filter(|s| !s.is_empty() && *s != "TOT")
            {
                let code = domain::team(club).map_or(club, |t| t.code);
                for name in aliases(&row.name) {
                    alias.execute(params![sid, code, name, pid])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Run once at program startup. The official public board and SQL warehouse share one cache.
/// Only complete versions enter SQLite. Local reads and imports run off the async executor.
pub async fn refresh(client: &Client, db: &Path, year: i32) -> Result<String> {
    let keyed = std::env::var("LUMA_KEY").is_ok_and(|s| !s.is_empty());
    let (first, second) = if keyed {
        match refresh_from(client, URL, db, year).await {
            Ok(v) => return Ok(v),
            Err(sql) => (sql, website::refresh(client, db, year).await),
        }
    } else {
        match website::refresh(client, db, year).await {
            Ok(v) => return Ok(v),
            Err(web) => (web, refresh_from(client, URL, db, year).await),
        }
    };
    second.map_err(|other| anyhow!("LUMA 更新失败（{first:#}；{other:#}）"))
}

async fn refresh_from(client: &Client, url: &str, db: &Path, year: i32) -> Result<String> {
    let filter = format!("a.season={year} AND a.\"window\"=2");
    let meta = query(
        client,
        url,
        format!("SELECT count(*) AS n FROM arc_season a WHERE {filter}"),
        &["n"],
    )
    .await?;
    let count = match meta.rows.as_slice() {
        [row] if row.len() == 1 => row[0].as_u64().context("无效的 LUMA 球员数")? as usize,
        _ => bail!("无法核实 LUMA 球员数"),
    };
    ensure!(
        count > 0 && count <= 5000,
        "LUMA 未提供可用的 {year} 赛季近两季评分（{count} 人）"
    );
    let version = meta.warehouse_version;
    let path = db.to_owned();
    let check_version = version.clone();
    let prior =
        tokio::task::spawn_blocking(move || cached(&open(&path)?, year, &check_version)).await??;
    if let Some(existing) = prior {
        ensure!(
            existing == count as i64,
            "同一 LUMA 仓库版本的球员数发生变化"
        );
        return Ok(version);
    }
    let mut rows = Vec::with_capacity(count);
    let mut last_pid = 0;
    for offset in (0..count).step_by(PAGE_SIZE) {
        let sql = format!(
            "SELECT a.pid,p.name,a.team,a.net,a.\"O\",a.\"D\",a.poss,
             (SELECT string_agg(DISTINCT b.team, ',' ORDER BY b.team) FROM box_season b
              WHERE b.season=a.season AND b.pid=a.pid AND b.team <> 'TOT') AS clubs
             FROM arc_season a LEFT JOIN players p ON p.pid=a.pid WHERE {filter}
             ORDER BY a.pid LIMIT {PAGE_SIZE} OFFSET {offset}"
        );
        let page = query(
            client,
            url,
            sql,
            &["pid", "name", "team", "net", "O", "D", "poss", "clubs"],
        )
        .await?;
        ensure!(
            page.warehouse_version == version,
            "下载期间 LUMA 仓库版本已变化"
        );
        ensure!(
            page.rows.len() == (count - offset).min(PAGE_SIZE),
            "LUMA 分页数量不完整"
        );
        for values in page.rows {
            let row = Row::decode(values)?;
            ensure!(row.pid > last_pid, "LUMA 返回重复或乱序的球员 ID");
            last_pid = row.pid;
            rows.push(row);
        }
    }
    let path = db.to_owned();
    let import_version = version.clone();
    // Data exist no later than completion of the last response. A request spanning tipoff
    // must not certify a pregame snapshot on the strength of its start time.
    let received = Utc::now().timestamp();
    tokio::task::spawn_blocking(move || {
        install_version(
            &mut open(&path)?,
            year,
            &import_version,
            received,
            &rows,
            None,
        )
    })
    .await??;
    Ok(version)
}

pub fn bind(db: &Path, game: &Match) -> Result<Option<Bound>> {
    let mut conn = open(db)?;
    load_game(
        &mut conn,
        &game.id,
        season(game.start),
        game.start.timestamp(),
        [game.away.code, game.home.code],
    )
}

fn load_game(
    conn: &mut Connection,
    game_id: &str,
    year: i32,
    start: i64,
    teams: [&str; 2],
) -> Result<Option<Bound>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let game_date = DateTime::<Utc>::from_timestamp(start, 0)
        .context("比赛开始时间无效")?
        .with_timezone(&New_York)
        .date_naive();
    // A reschedule can cross a season boundary while retaining the original milestone ID.
    tx.execute(
        "DELETE FROM arc_game_versions WHERE game_id=?1 AND snapshot IN
        (SELECT id FROM arc_snapshots WHERE season!=?2)",
        params![game_id, year],
    )?;
    tx.execute(
        "INSERT INTO arc_game_versions(game_id,snapshot)
         SELECT ?1,id FROM (
             SELECT s.id,s.data_asof,MIN(s.first_seen,COALESCE(p.available_by,s.first_seen)) AS known
             FROM arc_snapshots s LEFT JOIN arc_publications p ON p.snapshot=s.id
             WHERE s.source=?2 AND s.model=?3 AND s.season=?4 AND s.window=2)
         WHERE 1
         ORDER BY CASE WHEN data_asof>?6 THEN 2 WHEN known<?5 THEN 0 ELSE 1 END,
           CASE WHEN known<?5 THEN known END DESC, known ASC, id DESC LIMIT 1
         ON CONFLICT(game_id) DO NOTHING",
        params![game_id, SOURCE, MODEL, year, start,game_date.to_string()],
    )?;
    let snapshot = tx
        .query_row(
            "SELECT s.id,s.warehouse_version,MIN(s.first_seen,COALESCE(p.available_by,s.first_seen)),
                     s.data_asof,p.website_date FROM arc_game_versions b
             JOIN arc_snapshots s ON s.id=b.snapshot LEFT JOIN arc_publications p ON p.snapshot=s.id
             WHERE b.game_id=?1 AND s.season=?2",
            params![game_id,year],
            |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,
                     r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?)),
        ).optional()?;
    let Some((sid, version, known, cutoff, web_date)) = snapshot else {
        tx.commit()?;
        return Ok(None);
    };
    let mut label = web_date.map_or(version, |date| format!("官网 {date}"));
    if let Some(date) = &cutoff {
        label.push_str(&format!(" · 数据截至 {date}"));
    }
    if cutoff.as_ref().is_some_and(|d| d > &game_date.to_string()) {
        label.push_str(" · 赛后评分 · 仅供回看");
    } else if known >= start {
        label.push_str(" · 赛前版本待确认");
    }
    let mut bound = Bound {
        label,
        teams: HashMap::new(),
    };
    {
        let mut stmt = tx.prepare(
            "SELECT a.team,a.alias,p.pid,p.net,p.offense,p.defense,p.poss FROM arc_aliases a
             JOIN arc_players p ON (a.snapshot,a.pid)=(p.snapshot,p.pid)
             WHERE a.snapshot=?1 AND a.team IN (?2,?3)",
        )?;
        let mut input = stmt.query(params![sid, teams[0], teams[1]])?;
        while let Some(r) = input.next()? {
            let roster = bound.teams.entry(r.get(0)?).or_default();
            let pid = r.get(2)?;
            if let (Some(n), Some(o), Some(d), Some(poss)) =
                (r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)
            {
                roster.players.insert(
                    pid,
                    PlayerScore {
                        pid,
                        arc: [n, o, d],
                        poss,
                    },
                );
            }
            // An unrated namesake still makes a name ambiguous.
            let alias: String = r.get(1)?;
            if alias.is_empty() {
                continue;
            }
            roster
                .aliases
                .entry(alias)
                .and_modify(|entry| {
                    if *entry != Some(pid) {
                        *entry = None;
                    }
                })
                .or_insert(Some(pid));
        }
    }
    tx.commit()?;
    Ok(Some(bound))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(
        conn: &mut Connection,
        year: i32,
        version: &str,
        seen: i64,
        rows: &[Row],
    ) -> Result<()> {
        install_version(conn, year, version, seen, rows, None)
    }

    fn row(id: i64, name: &str, club: &str) -> Row {
        Row {
            pid: id,
            arc: [Some(1.5), Some(2.5), Some(-1.0)],
            poss: Some(17),
            name: name.to_owned(),
            team: club.to_owned(),
            clubs: String::new(),
        }
    }
    fn person(name: &str, nba_id: Option<i64>) -> Athlete {
        Athlete {
            name: name.to_string(),
            nba_id,
        }
    }

    #[test]
    fn resolves_within_team_handles_accents_trades_and_ambiguous_aliases() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let mut traded = row(3, "Alperen Şengün", "PHX");
        traded.clubs = "PHX,HOU".into();
        let rows = [
            row(1, "Tom Smith Jr.", "HOU"),
            row(2, "Tom Smith Sr.", "HOU"),
            traded,
            row(4, "Outside Roster", "BOS"),
        ];
        install(&mut db, 2027, "v1", 8, &rows).unwrap();
        let bound = load_game(&mut db, "game", 2027, 9, ["HOU", "OKC"])
            .unwrap()
            .unwrap();
        let hou = domain::team("HOU").unwrap();
        assert_eq!(
            bound.resolve(hou, &person("Alperen Sengun", None)),
            Some(PlayerScore {
                pid: 3,
                arc: [1.5, 2.5, -1.0],
                poss: 17
            })
        );
        assert_eq!(bound.resolve(hou, &person("Tom Smith", None)), None);
        assert_eq!(bound.resolve(hou, &person("Tom Smith Jr.", Some(2))), None);
        assert_eq!(
            bound.resolve(hou, &person("Tom Smith", Some(2))),
            Some(PlayerScore {
                pid: 2,
                arc: [1.5, 2.5, -1.0],
                poss: 17
            })
        );
        assert_eq!(bound.resolve(hou, &person("Outside Roster", Some(4))), None);
        assert_eq!(
            bound.resolve(
                domain::team("OKC").unwrap(),
                &person("Alperen Şengün", Some(3))
            ),
            None
        );
    }

    #[test]
    fn empty_db_later_binds_pre_tip_version_and_preserves_it_through_corrections() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let teams = ["HOU", "OKC"];
        assert!(load_game(&mut db, "a", 2027, 100, teams).unwrap().is_none());
        let rows = [row(1, "Player One", "HOU")];
        install(&mut db, 2027, "v1", 10, &rows).unwrap();
        install(&mut db, 2027, "v2", 90, &rows).unwrap();
        install(&mut db, 2027, "v3", 120, &rows).unwrap();
        assert_eq!(
            load_game(&mut db, "a", 2027, 100, teams)
                .unwrap()
                .unwrap()
                .label(),
            "v2"
        );
        install(&mut db, 2027, "v4", 95, &rows).unwrap();
        assert_eq!(
            load_game(&mut db, "a", 2027, 100, teams)
                .unwrap()
                .unwrap()
                .label(),
            "v2"
        );
        assert_eq!(
            load_game(&mut db, "b", 2027, 100, teams)
                .unwrap()
                .unwrap()
                .label(),
            "v4"
        );
        assert_eq!(
            load_game(&mut db, "c", 2027, 1, teams)
                .unwrap()
                .unwrap()
                .label(),
            "v1 · 赛前版本待确认"
        );
        assert!(load_game(&mut db, "d", 2026, 100, teams).unwrap().is_none());
    }

    #[test]
    fn invalid_import_rolls_back_and_cannot_replace_an_existing_version() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let rows = [row(1, "Player One", "HOU")];
        install(&mut db, 2027, "stable", 1, &rows).unwrap();
        install(&mut db, 2027, "stable", 2, &rows).unwrap();
        assert!(install(&mut db, 2027, "stable", 3, &[row(5, "Different", "HOU")]).is_err());
        let broken = [row(1, "One", "HOU"), row(1, "Duplicate", "OKC")];
        assert!(install(&mut db, 2027, "broken", 4, &broken).is_err());
        assert_eq!(cached(&db, 2027, "broken").unwrap(), None);
        assert_eq!(cached(&db, 2027, "stable").unwrap(), Some(1));
        assert_eq!(
            load_game(&mut db, "a", 2027, 20, ["HOU", "OKC"])
                .unwrap()
                .unwrap()
                .label(),
            "stable"
        );
    }

    #[test]
    fn an_unrated_player_remains_missing_without_disabling_the_other_ratings() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let values = serde_json::json!([1, "Rookie", "HOU", null, 0.0, null, 1, null]);
        let rookie = Row::decode(values.as_array().unwrap().clone()).unwrap();
        install(&mut db, 2027, "v", 1, &[rookie, row(2, "Veteran", "HOU")]).unwrap();
        let bound = load_game(&mut db, "game", 2027, 2, ["OKC", "HOU"])
            .unwrap()
            .unwrap();
        let hou = domain::team("HOU").unwrap();
        assert!(bound.resolve(hou, &person("Rookie", Some(1))).is_none());
        assert_eq!(bound.resolve(hou, &person("Veteran", None)).unwrap().pid, 2);
    }

    #[test]
    fn classifies_date_using_eastern_league_year() {
        let start = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().to_utc();
        assert_eq!(season(start("2026-07-01T03:50:00Z")), 2026);
        assert_eq!(season(start("2026-07-01T04:00:00Z")), 2027);
    }

    #[test]
    fn rescheduled_game_can_only_keep_a_binding_from_its_new_season() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let rosters = ["HOU", "OKC"];
        let rows = [row(1, "One", "HOU")];
        install(&mut db, 2026, "2026-sql", 8, &rows).unwrap();
        assert_eq!(
            load_game(&mut db, "same-id", 2026, 20, rosters)
                .unwrap()
                .unwrap()
                .label(),
            "2026-sql"
        );
        assert!(
            load_game(&mut db, "same-id", 2027, 20, rosters)
                .unwrap()
                .is_none()
        );
        let remaining: i64 = db
            .query_row("SELECT COUNT(*) FROM arc_game_versions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
        install(&mut db, 2027, "2027-sql", 10, &rows).unwrap();
        assert_eq!(
            load_game(&mut db, "same-id", 2027, 20, rosters)
                .unwrap()
                .unwrap()
                .label(),
            "2027-sql"
        );
    }

    #[test]
    fn separates_website_and_sql_versions_and_dates_historical_ratings() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let rosters = ["HOU", "OKC"];
        let rows = [row(1, "One", "HOU")];
        let ts = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().timestamp();
        let start = ts("2026-11-27T23:30:00Z");
        let received = ts("2026-11-28T05:00:00Z");
        let info = Publication {
            cutoff: Some("2026-11-22".parse().unwrap()),
            available_by: Some(ts("2026-11-25T01:10:00Z")),
            website_date: "2026-11-23".parse().unwrap(),
        };
        install_version(
            &mut db,
            2027,
            "web-nov23-hash",
            received,
            &rows,
            Some(&info),
        )
        .unwrap();
        install(&mut db, 2027, "v2-20261123", received, &rows).unwrap();
        assert_eq!(
            load_game(&mut db, "pregame-known", 2027, start, rosters)
                .unwrap()
                .unwrap()
                .label(),
            "官网 2026-11-23 · 数据截至 2026-11-22"
        );
        // An unverified SQL publication outranks a table known to include later games.
        assert!(
            load_game(
                &mut db,
                "archive",
                2027,
                ts("2026-11-01T23:30:00Z"),
                rosters
            )
            .unwrap()
            .unwrap()
            .label()
            .contains("赛前版本待确认")
        );
        // A previously bound, rescheduled game must be relabelled against its new tip time.
        assert!(
            load_game(
                &mut db,
                "pregame-known",
                2027,
                ts("2026-11-01T23:30:00Z"),
                rosters
            )
            .unwrap()
            .unwrap()
            .label()
            .contains("赛后评分")
        );
    }

    #[tokio::test]
    async fn complete_paged_snapshot_is_cached_and_a_failed_refresh_keeps_it() {
        use serde_json::json;
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };
        let metadata = |version: &str| {
            json!({
                "ok":true,"warehouse_version":version,"attribution":"LUMA Basketball Research (ARC v3.1)",
                "truncated":false,"columns":["n"],"rows":[[201]]
            })
        };
        let page = |version: &str, ids: std::ops::RangeInclusive<i64>| {
            json!({
                "ok":true,"warehouse_version":version,"attribution":"LUMA Basketball Research (ARC v3.1)",
                "truncated":false,"columns":["pid","name","team","net","O","D","poss","clubs"],
                "rows":ids.map(|id| json!([id,format!("Player {id}"),"HOU",3.0,1.5,1.5,1,"HOU"])).collect::<Vec<_>>()
            })
        };
        let replies = [
            metadata("v1"),
            page("v1", 1..=200),
            page("v1", 201..=201),
            metadata("v1"),
            metadata("v2"),
            page("v2", 1..=200),
            page("v3", 201..=201),
        ];
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", socket.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for reply in replies {
                let (mut stream, _) = socket.accept().await.unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, val)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        size = val.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0u8; size];
                reader.read_exact(&mut body).await.unwrap();
                let request: Value = serde_json::from_slice(&body).unwrap();
                let sql = request["args"]["query"].as_str().unwrap();
                assert!(sql.contains("a.season=2027") && sql.contains("a.\"window\"=2"));
                if let Some(first) = reply["rows"][0][1].as_str() {
                    let offset = if first == "Player 1" { 0 } else { 200 };
                    assert!(sql.ends_with(&format!("OFFSET {offset}")));
                }
                let body = reply.to_string();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
        });
        let db = std::env::temp_dir().join(format!(
            "nba-arc-test-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let client = Client::new();
        assert_eq!(refresh_from(&client, &url, &db, 2027).await.unwrap(), "v1");
        assert_eq!(refresh_from(&client, &url, &db, 2027).await.unwrap(), "v1");
        assert!(refresh_from(&client, &url, &db, 2027).await.is_err());
        server.await.unwrap();
        let mut conn = open(&db).unwrap();
        let bound = load_game(
            &mut conn,
            "game",
            2027,
            Utc::now().timestamp() + 20,
            ["HOU", "OKC"],
        )
        .unwrap()
        .unwrap();
        assert_eq!(bound.label(), "v1");
        let hou = domain::team("HOU").unwrap();
        assert_eq!(
            bound.resolve(hou, &person("Player 201", None)).unwrap().pid,
            201
        );
        assert_eq!(cached(&conn, 2027, "v2").unwrap(), None);
        drop(conn);
        fs::remove_file(db).unwrap();
    }
}
