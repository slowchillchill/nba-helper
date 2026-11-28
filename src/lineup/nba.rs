//! The public NBA live box score includes explicit per-player on-court flags.
//! Match dates are NBA business dates in America/New_York throughout discovery.
use super::Sample;
use crate::domain::{Athlete, Match, Phase, Team, team};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::America::New_York;
use reqwest::{Client, header};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const SCOREBOARD: &str =
    "https://cdn.nba.com/static/json/liveData/scoreboard/todaysScoreboard_00.json";
const SCHEDULE: &str = "https://cdn.nba.com/static/json/staticData/scheduleLeagueV2_1.json";
const BOX: &str = "https://cdn.nba.com/static/json/liveData/boxscore/boxscore_";
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

async fn read<T: DeserializeOwned>(
    client: &Client,
    url: &str,
    limit: usize,
) -> Result<(T, Option<u64>)> {
    let mut response = client
        .get(url)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    let age = response
        .headers()
        .get(header::AGE)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.parse().ok());
    ensure!(
        response.content_length().is_none_or(|n| n <= limit as u64),
        "NBA 响应过大"
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len().saturating_add(chunk.len()) <= limit,
            "NBA 响应过大"
        );
        body.extend_from_slice(&chunk);
    }
    Ok((
        serde_json::from_slice(&body).context("NBA 响应缺少可识别的比赛数据")?,
        age,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Club {
    team_tricode: Option<String>,
}

fn fixture_code(club: Option<&Club>) -> &str {
    club.and_then(|c| c.team_tricode.as_deref())
        .unwrap_or_default()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    game_id: String,
    // An NBA Cup bracket can contain fixtures without a tipoff or either team.
    #[serde(rename = "gameTimeUTC")]
    game_time: Option<String>,
    #[serde(rename = "gameDateTimeUTC")]
    game_date_time: Option<String>,
    away_team: Option<Club>,
    home_team: Option<Club>,
}

fn same_teams(away: &str, home: &str, expected: &Match) -> bool {
    let right = |code: &str, t: Team| team(code).is_some_and(|v| v == t);
    right(away, expected.away) && right(home, expected.home)
}

fn valid_id(s: &str) -> bool {
    s.len() == 10 && s.bytes().all(|c| c.is_ascii_digit())
}
fn eastern(t: DateTime<Utc>) -> NaiveDate {
    t.with_timezone(&New_York).date_naive()
}

fn unique<'a>(fixtures: impl Iterator<Item = &'a Fixture>, expected: &Match) -> Result<String> {
    let day = eastern(expected.start);
    let mut ids = HashSet::new();
    for g in fixtures {
        if !same_teams(
            fixture_code(g.away_team.as_ref()),
            fixture_code(g.home_team.as_ref()),
            expected,
        ) {
            continue;
        }
        let time = [g.game_date_time.as_deref(), g.game_time.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|s| DateTime::parse_from_rfc3339(s).ok());
        if time.is_some_and(|t| eastern(t.to_utc()) == day) {
            ensure!(valid_id(&g.game_id), "NBA 比赛编号格式无效");
            ids.insert(g.game_id.as_str());
        }
    }
    ensure!(ids.len() == 1, "NBA 当日主客队匹配数量为 {}", ids.len());
    Ok(ids.into_iter().next().expect("one NBA game").to_owned())
}

#[derive(Deserialize)]
struct Daily {
    scoreboard: DailyGames,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DailyGames {
    game_date: NaiveDate,
    games: Vec<Fixture>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    league_schedule: Calendar,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Calendar {
    game_dates: Vec<Games>,
}
#[derive(Deserialize)]
struct Games {
    games: Vec<Fixture>,
}

static SEASON: OnceLock<Mutex<Option<(Instant, Calendar)>>> = OnceLock::new();

pub(super) async fn discover(client: &Client, expected: &Match) -> Result<String> {
    let day = eastern(expected.start);
    let today = eastern(Utc::now());
    if (day == today || Some(day) == today.pred_opt())
        && let Ok((daily, _)) = read::<Daily>(client, SCOREBOARD, 768 * 1024).await
        && daily.scoreboard.game_date == day
    {
        return unique(daily.scoreboard.games.iter(), expected);
    }
    // The league schedule is large. Cache only typed identity fields, not the raw response.
    let mut cache = SEASON.get_or_init(|| Mutex::new(None)).lock().await;
    if cache
        .as_ref()
        .is_none_or(|(stamp, _)| stamp.elapsed() >= Duration::from_secs(1800))
    {
        let (season, _) = read::<Season>(client, SCHEDULE, 12 * 1024 * 1024).await?;
        *cache = Some((Instant::now(), season.league_schedule));
    }
    let (_, calendar) = cache.as_ref().context("NBA 赛程未就绪")?;
    unique(calendar.game_dates.iter().flat_map(|d| &d.games), expected)
}

#[derive(Deserialize)]
struct BoxScore {
    game: GameBox,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameBox {
    game_id: String,
    #[serde(rename = "gameTimeUTC")]
    tipoff: DateTime<Utc>,
    game_status: u8,
    #[serde(default)]
    period: u8,
    #[serde(default)]
    game_clock: String,
    away_team: BoxTeam,
    home_team: BoxTeam,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoxTeam {
    team_tricode: String,
    #[serde(default)]
    players: Vec<Player>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    person_id: Option<i64>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    oncourt: Value,
}

fn on_court(flag: &Value) -> Option<bool> {
    match flag {
        Value::Bool(v) => Some(*v),
        Value::String(s) if s == "1" => Some(true),
        Value::String(s) if s == "0" => Some(false),
        Value::Number(n) if n.as_u64() == Some(1) => Some(true),
        Value::Number(n) if n.as_u64() == Some(0) => Some(false),
        _ => None,
    }
}

fn five(club: BoxTeam) -> Option<[Athlete; 5]> {
    let mut players = Vec::with_capacity(5);
    let mut ids = HashSet::new();
    for p in club.players {
        if !on_court(&p.oncourt)? {
            continue;
        }
        let id = p.person_id.filter(|v| *v > 0)?;
        if players.len() == 5 || p.name.trim().is_empty() || !ids.insert(id) {
            return None;
        }
        players.push(Athlete {
            nba_id: Some(id),
            name: p.name,
        });
    }
    players.try_into().ok()
}

fn clock(raw: &str) -> Option<f32> {
    let value = raw.strip_prefix("PT")?.strip_suffix('S')?;
    let (minutes, seconds) = match value.split_once('M') {
        Some((m, s)) => (m.parse::<u16>().ok()? as f32, s),
        None => (0., value),
    };
    let seconds = seconds.parse::<f32>().ok()?;
    let remaining = minutes * 60. + seconds;
    ((0.0..60.).contains(&seconds) && remaining <= 720.).then_some(remaining)
}

fn parse_box(b: GameBox, id: &str, expected: &Match, age: Option<u64>) -> Result<Sample> {
    ensure!(
        b.game_id == id
            && same_teams(
                &b.away_team.team_tricode,
                &b.home_team.team_tricode,
                expected
            )
            && eastern(b.tipoff) == eastern(expected.start),
        "NBA 技术统计与所选比赛不符"
    );
    let phase = match b.game_status {
        1 => Phase::Pregame,
        2 => Phase::Live,
        3 => Phase::Final,
        _ => Phase::Unknown,
    };
    let clock = clock(&b.game_clock);
    let mut sides = [None, None];
    // Current flags after the horn have no documented meaning for the closing five.
    if phase == Phase::Live && b.period > 0 && clock.is_some() {
        ensure!(
            age.is_none_or(|seconds| seconds <= 30),
            "NBA 阵容缓存已过期"
        );
        sides = [five(b.away_team), five(b.home_team)];
        if let [Some(a), Some(h)] = &sides
            && a.iter().any(|p| h.iter().any(|q| q.nba_id == p.nba_id))
        {
            bail!("NBA 两队阵容含同一球员");
        }
    }
    Ok(Sample {
        phase,
        period: b.period,
        clock,
        sides,
    })
}

pub(super) async fn fetch(client: &Client, id: &str, expected: &Match) -> Result<Sample> {
    ensure!(valid_id(id), "NBA 比赛编号格式无效");
    let (data, age) = read::<BoxScore>(client, &format!("{BOX}{id}.json"), 768 * 1024).await?;
    parse_box(data.game, id, expected, age)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn expected() -> Match {
        Match {
            id: "kalshi-id".into(),
            start: Utc.with_ymd_and_hms(2026, 11, 28, 2, 30, 0).unwrap(),
            away: team("LAL").unwrap(),
            home: team("SAS").unwrap(),
            phase: Phase::Live,
            board_available: true,
            team_ids: ["lal".into(), "sas".into()],
            ticker: None,
        }
    }
    fn raw(id: &str) -> Value {
        let side = |label: &str, base: i64| {
            let players: Vec<_> = (1..=7)
                .map(|n| {
                    json!({
                        "personId": base + n,
                        "name": format!("Player {n}"),
                        "starter": if n < 6 {"1"} else {"0"},
                        "oncourt": if n > 2 {"1"} else {"0"}
                    })
                })
                .collect();
            json!({"teamTricode": label, "players": players})
        };
        json!({
            "gameId": id,
            "gameTimeUTC": "2026-11-28T02:30:00Z",
            "gameStatus": 2,
            "gameClock": "PT00M36.20S",
            "period": 4,
            "awayTeam": side("LAL",100),
            "homeTeam": side("SAS",200)
        })
    }
    #[test]
    fn matches_date_and_sides_and_rejects_ambiguous_games() {
        let entry = |id: &str, tipoff: &str, away: &str, home: &str| {
            serde_json::from_value::<Fixture>(json!({
                "gameId": id,
                "gameDateTimeUTC": tipoff,
                "gameTimeUTC": "1900-01-01T02:30:00Z",
                "awayTeam": {"teamTricode":away},
                "homeTeam": {"teamTricode":home}
            }))
            .unwrap()
        };
        let mut games = vec![
            entry("0022600070", "2026-11-28T02:30:00Z", "SAS", "LAL"),
            entry("0022600071", "2026-11-28T02:30:00Z", "LAL", "SAS"),
            entry("0022600001", "2026-11-27T01:30:00Z", "LAL", "SAS"),
        ];
        assert_eq!(unique(games.iter(), &expected()).unwrap(), "0022600071");
        games.push(entry("0022600072", "2026-11-28T02:30:00Z", "LAL", "SAS"));
        assert!(unique(games.iter(), &expected()).is_err());
    }
    #[test]
    fn only_explicit_onsite_fives_with_verified_nba_ids() {
        let id = "0022600071";
        let mut input = raw(id);
        let parse =
            |r: Value, age| parse_box(serde_json::from_value(r).unwrap(), id, &expected(), age);
        let s = parse(input.clone(), Some(4)).unwrap();
        assert_eq!(s.phase, Phase::Live);
        assert_eq!(s.period, 4);
        assert_eq!(s.clock, Some(36.2));
        assert_eq!(s.sides[0].as_ref().unwrap()[0].nba_id, Some(103));
        assert!(parse(input.clone(), Some(31)).is_err());
        input["awayTeam"]["players"][2]["oncourt"] = Value::Null;
        let partial = parse(input.clone(), None).unwrap();
        assert!(partial.sides[0].is_none() && partial.sides[1].is_some());
        input["gameStatus"] = json!(3);
        assert!(
            parse(input, None)
                .unwrap()
                .sides
                .iter()
                .all(Option::is_none)
        );
        let mut duplicate = raw(id);
        duplicate["homeTeam"]["players"][2]["personId"] = json!(103);
        assert!(parse(duplicate, None).is_err());
        let mut wrong = raw(id);
        wrong["gameTimeUTC"] = json!("2026-11-26T02:30:00Z");
        assert!(parse(wrong, None).is_err());
    }
}
