//! ESPN's box score and substitution log can advance independently at a stoppage.
use super::{Sample, seconds};
use crate::domain::{Athlete, Match, Phase, team};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDateTime};
use chrono_tz::America::New_York;
use reqwest::Client;
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;

const API: &str = "https://site.api.espn.com/apis/site/v2/sports/basketball/nba";

async fn read<T: DeserializeOwned>(
    client: &Client,
    path: &str,
    query: (&str, &str),
) -> Result<(T, Option<u64>)> {
    let mut response = client
        .get(format!("{API}/{path}"))
        .query(&[query])
        .timeout(Duration::from_secs(6))
        .send()
        .await?
        .error_for_status()?;
    let age = response
        .headers()
        .get(reqwest::header::AGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= 4 * 1024 * 1024,
            "ESPN 响应过大"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok((serde_json::from_slice(&bytes)?, age))
}

#[derive(Deserialize)]
struct Club {
    id: String,
    abbreviation: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Competitor {
    home_away: String,
    team: Club,
}
#[derive(Deserialize)]
struct Competition {
    id: String,
    date: String,
    competitors: Vec<Competitor>,
    status: Status,
}
#[derive(Deserialize)]
struct Event {
    id: String,
    competitions: Vec<Competition>,
}
#[derive(Deserialize)]
struct Scoreboard {
    events: Vec<Event>,
}

impl Competition {
    fn teams(&self, game: &Match) -> Option<[&Club; 2]> {
        let start = DateTime::parse_from_rfc3339(&self.date)
            .map(|t| t.to_utc())
            .or_else(|_| {
                NaiveDateTime::parse_from_str(&self.date, "%Y-%m-%dT%H:%MZ").map(|t| t.and_utc())
            })
            .ok()?;
        if start.with_timezone(&New_York).date_naive()
            != game.start.with_timezone(&New_York).date_naive()
            || (start - game.start).abs() > chrono::Duration::hours(3)
            || self.competitors.len() != 2
        {
            return None;
        }
        let club = |role, expected| {
            self.competitors
                .iter()
                .find(|t| t.home_away == role && team(&t.team.abbreviation) == Some(expected))
                .map(|r| &r.team)
        };
        Some([club("away", game.away)?, club("home", game.home)?])
    }
}

pub(super) async fn discover(client: &Client, game: &Match) -> Result<String> {
    let day = game
        .start
        .with_timezone(&New_York)
        .format("%Y%m%d")
        .to_string();
    let (board, _) = read::<Scoreboard>(client, "scoreboard", ("dates", &day)).await?;
    let mut matches = board.events.into_iter().filter(|event| {
        event
            .competitions
            .iter()
            .any(|c| c.id == event.id && c.teams(game).is_some())
    });
    let event = matches.next().context("ESPN 当日赛程没有对应场次")?;
    ensure!(
        matches.next().is_none()
            && !event.id.is_empty()
            && event.id.bytes().all(|b| b.is_ascii_digit()),
        "ESPN 场次编号有歧义"
    );
    Ok(event.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    // ESPN removes both display fields when the final box score is archived.
    #[serde(default)]
    period: u8,
    #[serde(default)]
    display_clock: String,
    #[serde(rename = "type")]
    kind: StatusType,
}
#[derive(Deserialize)]
struct StatusType {
    name: String,
    state: String,
}
impl Status {
    fn phase(&self) -> Phase {
        match (self.kind.name.as_str(), self.kind.state.as_str()) {
            ("STATUS_CANCELED" | "STATUS_CANCELLED", _) => Phase::Cancelled,
            ("STATUS_POSTPONED" | "STATUS_SUSPENDED", _) => Phase::Postponed,
            ("STATUS_FINAL", _) | (_, "post") => Phase::Final,
            (_, "in") => Phase::Live,
            (_, "pre") => Phase::Pregame,
            _ => Phase::Unknown,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerIdentity {
    id: String,
    display_name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    athlete: PlayerIdentity,
    #[serde(default)]
    starter: bool,
    active: Option<bool>,
    #[serde(default)]
    did_not_play: bool,
    #[serde(default)]
    ejected: bool,
}
#[derive(Deserialize)]
struct Stats {
    #[serde(default)]
    athletes: Vec<Player>,
}
#[derive(Deserialize)]
struct Group {
    team: Club,
    statistics: Vec<Stats>,
}
#[derive(Default, Deserialize)]
struct BoxScore {
    #[serde(default)]
    players: Vec<Group>,
}
#[derive(Deserialize)]
struct Id {
    id: String,
}
#[derive(Deserialize)]
struct Kind {
    id: String,
    text: String,
}
#[derive(Deserialize)]
struct Participant {
    athlete: Option<Id>,
}
#[derive(Deserialize)]
struct Period {
    number: u8,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Clock {
    display_value: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Play {
    #[serde(rename = "type")]
    kind: Kind,
    period: Period,
    clock: Clock,
    team: Option<Id>,
    #[serde(default)]
    participants: Vec<Participant>,
    #[serde(default)]
    shooting_play: bool,
    valid: Option<bool>,
}
impl Play {
    fn substitution(&self) -> bool {
        self.kind.id == "584" || self.kind.text == "Substitution"
    }
    fn end_game(&self) -> bool {
        matches!(self.kind.text.as_str(), "End Game" | "End of Game")
    }
    fn end_period(&self) -> bool {
        matches!(
            self.kind.text.as_str(),
            "End Period" | "End of Game" | "End Game"
        )
    }
}
#[derive(Deserialize)]
struct Summary {
    header: Event,
    #[serde(default)]
    boxscore: BoxScore,
    #[serde(default)]
    plays: Vec<Play>,
}

// ESPN inserts late corrections in game-clock order, including sequence numbers
// larger than subsequent plays. Preserve feed order for same-clock substitutions.
fn timeline(plays: &[Play], status: &Status) -> Option<(u8, f32, bool)> {
    let mut valid = plays.iter().filter(|p| p.valid != Some(false));
    let first = valid.next()?;
    if first.period.number != 1 || seconds(&first.clock.display_value)? != 720. {
        return None;
    }
    let mut last = first;
    let mut clock = 720.;
    for play in valid {
        let value = seconds(&play.clock.display_value)?;
        if play.period.number == last.period.number {
            if value > clock {
                return None;
            }
        } else if play.period.number != last.period.number.checked_add(1)? || !last.end_period() {
            return None;
        }
        last = play;
        clock = value;
    }
    let archived = status.period == 0 && status.phase() == Phase::Final && last.end_game();
    if (!archived && last.period.number != status.period)
        || (status.phase() == Phase::Final && !(last.end_period() && clock == 0.))
    {
        return None;
    }
    Some((last.period.number, clock, last.end_game()))
}

fn replay(group: &Group, plays: &[Play], final_game: bool) -> Option<([Athlete; 5], bool)> {
    // Every player must have one row in the same team's box score.
    let mut groups = group.statistics.iter().filter(|g| !g.athletes.is_empty());
    let players = &groups.next()?.athletes;
    if groups.next().is_some()
        || players.iter().enumerate().any(|(i, p)| {
            p.athlete.id.is_empty() || players[..i].iter().any(|a| a.athlete.id == p.athlete.id)
        })
    {
        return None;
    }
    let mut court: [&Player; 5] = players
        .iter()
        .filter(|p| p.starter)
        .collect::<Vec<_>>()
        .try_into()
        .ok()?;
    for play in plays.iter().filter(|p| p.valid != Some(false)) {
        let participant = |i: usize| {
            play.participants
                .get(i)?
                .athlete
                .as_ref()
                .map(|a| a.id.as_str())
        };
        if play.substitution() {
            if play.team.as_ref()?.id != group.team.id {
                continue;
            }
            let [incoming, outgoing] = [participant(0)?, participant(1)?];
            if play.participants.len() != 2 || court.iter().any(|p| p.athlete.id == incoming) {
                return None;
            }
            let seat = court.iter_mut().find(|p| p.athlete.id == outgoing)?;
            *seat = players.iter().find(|p| p.athlete.id == incoming)?;
        } else if play.shooting_play || play.kind.text.ends_with("Rebound") {
            // Shooters, assistants, blockers and rebounders participate on court.
            // A technical/bench foul can name someone on the bench.
            for actor in play.participants.iter().filter_map(|p| p.athlete.as_ref()) {
                if players.iter().any(|p| p.athlete.id == actor.id)
                    && !court.iter().any(|p| p.athlete.id == actor.id)
                {
                    return None;
                }
            }
        }
    }
    if court
        .iter()
        .any(|p| p.did_not_play || p.ejected || p.athlete.display_name.trim().is_empty())
    {
        return None;
    }
    let active = players.iter().filter(|p| p.active == Some(true)).count();
    let agree = active == 5 && court.iter().all(|p| p.active == Some(true));
    // A live conflict has occurred in both directions. The box score can change
    // before its substitution arrives in plays. At final the closed log is authoritative.
    if !final_game && active > 0 && !agree {
        return None;
    }
    Some((
        court.map(|p| Athlete {
            name: p.athlete.display_name.clone(),
            nba_id: None,
        }),
        agree,
    ))
}

fn sample(data: &Summary, id: &str, game: &Match) -> Result<Sample> {
    ensure!(data.header.id == id, "ESPN 比赛编号不匹配");
    let [comp] = data.header.competitions.as_slice() else {
        anyhow::bail!("ESPN 比赛场次有歧义");
    };
    ensure!(comp.id == id, "ESPN 比赛编号不匹配");
    let clubs = comp.teams(game).context("ESPN 主客队或开赛时间不匹配")?;
    let phase = comp.status.phase();
    let mut clock = seconds(&comp.status.display_clock);
    let mut period = comp.status.period;
    let mut sides = [None, None];
    if matches!(phase, Phase::Live | Phase::Final)
        && let Some((last_period, last, game_ended)) = timeline(&data.plays, &comp.status)
    {
        period = last_period;
        // The play feed occasionally publishes a substitution before the header
        // clock catches up. Never give that lineup an earlier game timestamp.
        clock = Some(clock.map_or(last, |header| header.min(last)));
        for (i, club) in clubs.iter().enumerate() {
            let mut groups = data.boxscore.players.iter().filter(|g| {
                g.team.id == club.id && team(&g.team.abbreviation) == team(&club.abbreviation)
            });
            if let Some(group) = groups.next()
                && groups.next().is_none()
                && let Some((five, corroborated)) =
                    replay(group, &data.plays, phase == Phase::Final && game_ended)
                && (phase != Phase::Final || game_ended || corroborated)
            {
                sides[i] = Some(five);
                if !corroborated || phase == Phase::Final {
                    clock = Some(last);
                }
            }
        }
    }
    Ok(Sample {
        phase,
        period,
        clock,
        sides,
    })
}

pub(super) async fn fetch(client: &Client, id: &str, game: &Match) -> Result<Sample> {
    let (data, age) = read::<Summary>(client, "summary", ("event", id)).await?;
    let lineup = sample(&data, id, game)?;
    ensure!(
        lineup.phase != Phase::Live || age.is_none_or(|seconds| seconds <= 30),
        "ESPN 阵容缓存已过期"
    );
    Ok(lineup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const ID: &str = "401909333";
    const LAL: [&str; 7] = [
        "Jake LaRavia",
        "Walker Kessler",
        "Matisse Thybulle",
        "Luka Doncic",
        "Austin Reaves",
        "Quentin Grimes",
        "Jarred Vanderbilt",
    ];
    const SAS: [&str; 6] = [
        "Julian Champagnie",
        "Victor Wembanyama",
        "De'Aaron Fox",
        "Devin Vassell",
        "Stephon Castle",
        "Dylan Harper",
    ];

    fn game() -> Match {
        Match {
            id: "kalshi".into(),
            start: "2026-11-28T02:30:00Z".parse().unwrap(),
            away: team("LAL").unwrap(),
            home: team("SAS").unwrap(),
            phase: Phase::Live,
            board_available: true,
            team_ids: Default::default(),
            ticker: None,
        }
    }

    fn play(period: u8, clock: &str, kind: &str, side: &str, actors: &[&str]) -> Play {
        serde_json::from_value(
            json!({"type":{"id": if kind=="Substitution" {"584"} else {"0"}, "text":kind},
            "period":{"number":period},"clock":{"displayValue":clock},"team":{"id":side},
            "participants":actors.iter().map(|p|json!({"athlete":{"id":p}})).collect::<Vec<_>>() }),
        )
        .unwrap()
    }

    fn group(id: &str, club: &str, names: &[&str], active: &[usize]) -> Value {
        let rows: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                json!({
                    "athlete":{"id":n,"displayName":n},"starter":i<5,"active":active.contains(&i)
                })
            })
            .collect();
        json!({"team":{"id":id,"abbreviation":club},"statistics":[{"athletes":rows}]})
    }

    // Reduced 2026-11-27 LAL@SA snapshot. The header/active flags at 9.9
    // preceded publication of the next substitution at 14.3.
    fn late_fourth() -> Summary {
        let clubs = [("13", "LAL", "away"), ("24", "SA", "home")]
            .map(|(id, t, r)| json!({"homeAway":r,"team":{"id":id,"abbreviation":t}}));
        let status = json!({"period":4,"displayClock":"9.9","type":{"name":"STATUS_IN_PROGRESS","state":"in"}});
        let c = json!({"id":ID,"date":"2026-11-28T02:30Z","competitors":clubs,"status":status});
        let mut data:Summary = serde_json::from_value(json!({"header":{"id":ID,"competitions":[c]},
            "boxscore":{"players":[group("13","LAL",&LAL,&[0,2,3,4,5]),group("24","SA",&SAS,&[1,2,3,4,5])]}})).unwrap();
        data.plays.push(play(1, "12:00", "Jumpball", "24", &[]));
        data.plays
            .push(play(1, "7:00", "Substitution", "13", &[LAL[5], LAL[2]]));
        data.plays
            .push(play(1, "7:00", "Substitution", "24", &[SAS[5], SAS[0]]));
        for quarter in 1..=3 {
            data.plays.push(play(quarter, "0.0", "End Period", "", &[]));
        }
        data.plays.extend([
            play(4, "37.3", "Substitution", "13", &[LAL[2], LAL[1]]),
            play(4, "37.3", "Substitution", "13", &[LAL[6], LAL[5]]),
            play(4, "36.2", "Substitution", "13", &[LAL[1], LAL[2]]),
            play(4, "36.2", "Substitution", "13", &[LAL[5], LAL[6]]),
            play(4, "14.3", "Double Dribble Turnover", "24", &[SAS[2]]),
        ]);
        data
    }

    #[test]
    fn late_fourth_withholds_only_conflicting_team_until_substitution_arrives() {
        let mut data = late_fourth();
        let before = sample(&data, ID, &game()).unwrap();
        assert!(before.sides[0].is_none());
        assert!(before.sides[1].is_some());
        data.plays
            .push(play(4, "14.3", "Substitution", "13", &[LAL[2], LAL[1]]));
        let after = sample(&data, ID, &game()).unwrap();
        let away = after.sides[0].as_ref().unwrap();
        assert!(away.iter().any(|p| p.name == "Matisse Thybulle"));
        assert!(!away.iter().any(|p| p.name == "Walker Kessler"));
        assert!(away.iter().all(|p| p.nba_id.is_none()));
        data.header.competitions[0].status.display_clock = "37.0".into();
        assert_eq!(sample(&data, ID, &game()).unwrap().clock, Some(14.3));
    }

    #[test]
    fn complete_chain_without_flags_uses_last_published_clock_and_requires_terminal_play() {
        let mut data = late_fourth();
        for p in &mut data.boxscore.players[0].statistics[0].athletes {
            p.active = None;
        }
        let replayed = sample(&data, ID, &game()).unwrap();
        assert_eq!(replayed.clock, Some(14.3));
        assert!(
            replayed.sides[0]
                .as_ref()
                .unwrap()
                .iter()
                .any(|p| p.name == LAL[1])
        );
        data.header.competitions[0].status.kind.name = "STATUS_FINAL".into();
        assert_eq!(sample(&data, ID, &game()).unwrap().sides, [None, None]);
        data.plays.push(play(4, "0.0", "End Period", "", &[]));
        let early_final = sample(&data, ID, &game()).unwrap();
        assert!(early_final.sides[0].is_none());
        assert!(early_final.sides[1].is_some());
        data.plays.push(play(4, "0.0", "End Game", "", &[]));
        let closed = sample(&data, ID, &game()).unwrap();
        assert_eq!(closed.clock, Some(0.));
        assert!(closed.sides.iter().all(Option::is_some));
        data.header.competitions[0].status =
            serde_json::from_value(json!({"type":{"state":"post","name":"STATUS_FINAL"}})).unwrap();
        let archive = sample(&data, ID, &game()).unwrap();
        assert_eq!(archive.period, 4);
        assert_eq!(archive.sides, closed.sides);
    }

    #[test]
    fn rejects_truncated_replay_wrong_period_and_impossible_swaps() {
        let mut data = late_fourth();
        data.plays.remove(0);
        assert_eq!(sample(&data, ID, &game()).unwrap().sides, [None, None]);
        let mut data = late_fourth();
        data.header.competitions[0].status.period = 5;
        assert_eq!(sample(&data, ID, &game()).unwrap().sides, [None, None]);
        let mut data = late_fourth();
        data.plays
            .push(play(4, "9.9", "Substitution", "24", &[SAS[5], SAS[0]]));
        assert!(sample(&data, ID, &game()).unwrap().sides[1].is_none());
        data.plays.last_mut().unwrap().valid = Some(false);
        assert!(sample(&data, ID, &game()).unwrap().sides[1].is_some());
    }

    #[test]
    fn eastern_date_away_home_and_event_id_must_match() {
        let data = late_fourth();
        assert!(sample(&data, "different", &game()).is_err());
        let mut reversed = game();
        std::mem::swap(&mut reversed.home, &mut reversed.away);
        assert!(sample(&data, ID, &reversed).is_err());
        let mut other = game();
        other.start += chrono::Duration::days(1);
        assert!(sample(&data, ID, &other).is_err());
    }
}
