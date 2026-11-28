//! Kalshi's public basketball feeds. Only the selected game polls at game speed.
mod score;
mod stats;

use crate::domain::{Court, LineupStatus, Match, Phase, Team, team};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, SecondsFormat, TimeZone, Utc};
use chrono_tz::America::New_York;
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

const API: &str = "https://external-api.kalshi.com/trade-api/v2";
const KEEP: usize = 100;

pub async fn get_match(client: &Client, id: &str) -> Result<Match> {
    #[derive(Deserialize)]
    struct Single {
        milestone: Milestone,
    }
    let result = read::<Single>(client.get(format!("{API}/milestones/{id}"))).await?;
    if result.data.milestone.id != id {
        bail!("错场赛程");
    }
    Ok(result.data.milestone.into_match())
}

pub async fn schedule(client: &Client, day: NaiveDate) -> Result<Vec<Match>> {
    let today = Utc::now().with_timezone(&New_York).date_naive() == day;
    let first = if today {
        day.pred_opt().context("日期越界")?
    } else {
        day
    };
    let start = New_York
        .from_local_datetime(&first.and_hms_opt(0, 0, 0).context("日期越界")?)
        .single()
        .context("美东午夜无效")?
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let mut cursor = String::new();
    let mut cursors = HashSet::new();
    let mut matches = HashMap::new();
    loop {
        let mut request = client.get(format!("{API}/milestones")).query(&[
            ("competition", "NBA"),
            ("type", "basketball_game"),
            ("minimum_start_date", start.as_str()),
            ("limit", "100"),
        ]);
        if !cursor.is_empty() {
            request = request.query(&[("cursor", &cursor)]);
        }
        let page: Page = read(request).await?.data;
        // The listing is ordered by start_date. Check the ordering before skipping later pages.
        let past_window = page
            .milestones
            .windows(2)
            .all(|p| p[0].start_date <= p[1].start_date)
            && page
                .milestones
                .last()
                .is_some_and(|m| m.start_date.with_timezone(&New_York).date_naive() > day);
        for item in page.milestones {
            let on = item.start_date.with_timezone(&New_York).date_naive();
            if (first..=day).contains(&on) {
                let game = item.into_match();
                matches.insert(game.id.clone(), game);
            }
        }
        cursor = page.cursor;
        if past_window || cursor.is_empty() {
            break;
        }
        if !cursors.insert(cursor.clone()) {
            bail!("Kalshi 的赛程分页游标重复");
        }
    }

    // Milestone status is cached separately and can still say 'live' after the game ends.
    let ids: Vec<_> = matches.keys().cloned().collect();
    for chunk in ids.chunks(100) {
        let params: Vec<_> = chunk.iter().map(|id| ("milestone_ids", id)).collect();
        if let Ok(batch) =
            read::<Batch>(client.get(format!("{API}/live_data/batch")).query(&params)).await
        {
            for item in batch.data.live_datas {
                if let Some(game) = matches.get_mut(&item.milestone_id) {
                    let updated = classify(&item.details.status, &item.details.widget_status);
                    if updated != Phase::Unknown {
                        game.phase = updated;
                        game.board_available = true;
                    }
                }
            }
        }
    }
    let mut result: Vec<_> = matches
        .into_values()
        .filter(|m| m.start.with_timezone(&New_York).date_naive() == day || m.phase == Phase::Live)
        .collect();
    result.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
    Ok(result)
}

#[derive(Deserialize)]
struct Page {
    milestones: Vec<Milestone>,
    #[serde(default)]
    cursor: String,
}

#[derive(Deserialize)]
struct Milestone {
    id: String,
    start_date: DateTime<Utc>,
    title: String,
    #[serde(default)]
    primary_event_tickers: Vec<String>,
    #[serde(default)]
    related_event_tickers: Vec<String>,
    details: MilestoneDetails,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MilestoneDetails {
    away_team_id: Option<String>,
    home_team_id: Option<String>,
    main_game_event_ticker: Option<String>,
    status: Option<String>,
}

impl Milestone {
    fn into_match(self) -> Match {
        let ticker = self
            .details
            .main_game_event_ticker
            .into_iter()
            .chain(self.primary_event_tickers)
            .chain(self.related_event_tickers)
            .find(|s| s.starts_with("KXNBAGAME-"));
        let (away, home) = ticker
            .as_deref()
            .and_then(ticker_teams)
            .unwrap_or_else(|| title_teams(&self.title));
        Match {
            board_available: false,
            id: self.id,
            start: self.start_date,
            away,
            home,
            phase: classify(self.details.status.as_deref().unwrap_or_default(), ""),
            team_ids: [
                self.details.away_team_id.unwrap_or_default(),
                self.details.home_team_id.unwrap_or_default(),
            ],
            ticker,
        }
    }
}

fn ticker_teams(ticker: &str) -> Option<(Team, Team)> {
    let s = ticker.strip_prefix("KXNBAGAME-")?.get(7..)?;
    (2..=3).find_map(|i| Some((team(s.get(..i)?)?, team(s.get(i..)?)?)))
}

fn title_teams(title: &str) -> (Team, Team) {
    const UNKNOWN: Team = Team {
        code: "TBD",
        name: "待定球队",
    };
    let Some((a, b)) = [" at ", " vs ", " vs. ", " @ "]
        .into_iter()
        .find_map(|sep| title.split_once(sep))
    else {
        return (UNKNOWN, UNKNOWN);
    };
    fn parse(s: &str) -> Option<Team> {
        team(s).or_else(|| s.split_once(' ').and_then(|(_, mascot)| team(mascot)))
    }
    (parse(a).unwrap_or(UNKNOWN), parse(b).unwrap_or(UNKNOWN))
}

fn classify(s: &str, widget: &str) -> Phase {
    match s.to_ascii_lowercase().as_str() {
        "cancelled" | "canceled" | "abandoned" => Phase::Cancelled,
        "postponed" | "rescheduled" | "suspended" => Phase::Postponed,
        "scheduled" | "created" | "pregame" | "delayed" | "notstarted" | "time-tbd" => {
            Phase::Pregame
        }
        "live" | "inprogress" | "in_progress" | "halftime" | "intermission" | "break"
        | "inplay" => Phase::Live,
        "closed" | "complete" | "completed" | "ended" | "final" | "finished" => Phase::Final,
        _ => match widget {
            "finished" => Phase::Final,
            "live" => Phase::Live,
            _ => Phase::Unknown,
        },
    }
}

#[derive(Deserialize)]
struct Batch {
    live_datas: Vec<BoardRow>,
}

#[derive(Deserialize)]
struct BoardRow {
    milestone_id: String,
    details: score::Board,
}

#[derive(Deserialize)]
struct BoardReply {
    live_data: Box<BoardRow>,
}

struct Read<T> {
    data: T,
    ms: u64,
    bytes: u64,
    received: DateTime<Utc>,
    arrival: std::time::Instant,
}

#[derive(Debug)]
struct Failure {
    label: String,
    retry: Duration,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}
impl std::error::Error for Failure {}

async fn read<T: DeserializeOwned>(request: RequestBuilder) -> Result<Read<T>> {
    let started = Instant::now();
    let res = request.timeout(Duration::from_secs(12)).send().await?;
    let status = res.status();
    if !status.is_success() {
        let retry = res
            .headers()
            .get("retry-after")
            .and_then(|s| s.to_str().ok())
            .and_then(|s| {
                s.parse().ok().or_else(|| {
                    DateTime::parse_from_rfc2822(s)
                        .ok()
                        .map(|d| (d.with_timezone(&Utc) - Utc::now()).num_seconds().max(1) as u64)
                })
            })
            .unwrap_or(if status.as_u16() == 429 { 5 } else { 1 });
        return Err(anyhow!(Failure {
            label: format!("HTTP {}", status.as_u16()),
            retry: Duration::from_secs(retry.clamp(1, 3600))
        }));
    }
    let body = res.bytes().await?;
    let arrival = std::time::Instant::now();
    let ms = started.elapsed().as_millis() as u64;
    let received = Utc::now();
    Ok(Read {
        data: serde_json::from_slice(&body)?,
        bytes: body.len() as u64,
        ms,
        received,
        arrival,
    })
}

fn reason(err: &anyhow::Error) -> String {
    if let Some(f) = err.downcast_ref::<Failure>() {
        f.label.clone()
    } else if let Some(e) = err.downcast_ref::<reqwest::Error>() {
        if e.is_timeout() {
            "超时".into()
        } else {
            "连接失败".into()
        }
    } else {
        "响应无效".into()
    }
}

fn backoff(err: &anyhow::Error, failures: u32) -> Duration {
    let exponential = Duration::from_secs(1u64 << failures.saturating_sub(1).min(5));
    exponential.max(
        err.downcast_ref::<Failure>()
            .map_or(Duration::ZERO, |f| f.retry),
    )
}

async fn due(at: Option<Instant>) {
    match at {
        Some(when) => tokio::time::sleep_until(when).await,
        None => std::future::pending::<()>().await,
    }
}

fn board_interval(phase: Phase, start: DateTime<Utc>) -> Option<Duration> {
    match phase {
        Phase::Final => None,
        Phase::Cancelled | Phase::Postponed => Some(Duration::from_secs(60)),
        Phase::Pregame if start - Utc::now() > chrono::Duration::minutes(5) => {
            Some(Duration::from_secs(30))
        }
        Phase::Live | Phase::Pregame => Some(Duration::from_secs(1)),
        Phase::Unknown => Some(Duration::from_secs(5)),
    }
}

fn has_game_data(phase: Phase) -> bool {
    matches!(phase, Phase::Live | Phase::Final)
}

/// Owns both request futures. Returning or dropping this task cancels outstanding requests.
pub async fn follow(client: Client, game: Match, tx: watch::Sender<Court>) {
    let base = format!("{API}/live_data/milestone/{}", game.id);
    follow_game(client, game, tx, base).await;
}

async fn follow_game(client: Client, game: Match, tx: watch::Sender<Court>, base: String) {
    let detail = format!("{base}/game_stats");
    let mut state = Court {
        phase: game.phase,
        board_status: "连接中".into(),
        pbp_status: if has_game_data(game.phase) {
            "读取中"
        } else {
            "等候开赛"
        }
        .into(),
        ..Court::default()
    };
    let mut snapshot = stats::Snapshot::default();
    let mut timeline = score::Timeline::default();
    let mut board_state = score::BoardState::new(game.phase);
    let mut board_bad = 0u32;
    let mut stats_bad = 0u32;
    let mut stats_issue = None;
    let mut board_request = None;
    let mut stats_request = None;
    let mut board_due = Some(Instant::now());
    let mut stats_due = has_game_data(game.phase).then(Instant::now);
    let mut stats_again = false;
    let mut check_initial_summary = false;
    let mut stats_retry_floor = Instant::now();
    let mut board_started = Instant::now();
    let mut recovery_pending = false;
    let mut recovery_snapshot = false;
    tx.send_replace(state.clone());
    enum Next {
        StartBoard,
        StartStats,
        Board(Result<Read<BoardReply>>),
        Stats(Result<Read<stats::Reply>>),
    }
    loop {
        let next = tokio::select! {
            _ = tx.closed() => return,
            _ = due(board_due), if board_request.is_none() => Next::StartBoard,
            _ = due(stats_due), if stats_request.is_none() => Next::StartStats,
            r = async { board_request.as_mut().expect("active board").await }, if board_request.is_some() => Next::Board(r),
            r = async { stats_request.as_mut().expect("active stats").await }, if stats_request.is_some() => Next::Stats(r),
        };
        match next {
            Next::StartBoard => {
                board_due = None;
                board_started = Instant::now();
                board_request = Some(Box::pin(read::<BoardReply>(client.get(&base))));
                continue;
            }
            Next::StartStats => {
                stats_due = None;
                recovery_snapshot = recovery_pending && board_bad == 0;
                stats_request = Some(Box::pin(read::<stats::Reply>(client.get(&detail))));
                stats_again = false;
                check_initial_summary = false;
                continue;
            }
            Next::Board(result) => {
                board_request = None;
                let result = result.and_then(|r| {
                    if r.data.live_data.milestone_id == game.id {
                        Ok(r)
                    } else {
                        bail!("错场记分板")
                    }
                });
                match result {
                    Ok(response) => {
                        let recovered = board_bad > 0;
                        if recovered {
                            state.reconnects += 1;
                        }
                        board_bad = 0;
                        let previous = state.phase;
                        let board = response.data.live_data.details;
                        let accepted = board_state.apply(&board, &mut state, &snapshot);
                        let changed = accepted && timeline.observe(&board);
                        if has_game_data(state.phase) {
                            let pending = timeline.publish(
                                &mut state,
                                &snapshot,
                                stats_issue
                                    .or(recovery_pending.then_some(LineupStatus::Rechecking)),
                            );
                            let first_board = state.board_ms.is_none();
                            let needs_snapshot = (changed && (!first_board || pending))
                                || recovered
                                || state.phase != previous
                                || state.pbp_ms.is_none()
                                    && stats_due.is_none()
                                    && stats_request.is_none();
                            if needs_snapshot {
                                if stats_request.is_some() {
                                    if first_board && !recovered && state.phase == previous {
                                        check_initial_summary = true;
                                    } else {
                                        stats_again = true;
                                    }
                                } else {
                                    stats_due = Some(Instant::now().max(stats_retry_floor));
                                }
                            }
                            if stats_bad == 0 && pending {
                                state.pbp_status = "摘要先到".into();
                            }
                        } else {
                            state.lineups = [None, None];
                            state.lineup_status.fill(LineupStatus::Loading);
                            state.lineup_change_at = [None, None];
                            state.lineup_asof = [None, None];
                            state.pbp_status = match state.phase {
                                Phase::Pregame => "等候开赛",
                                Phase::Postponed => "延期",
                                Phase::Cancelled => "取消",
                                _ => "状态待确认",
                            }
                            .into();
                            stats_due = None;
                            stats_request = None;
                            stats_again = false;
                        }
                        state.received = Some(response.received);
                        state.bytes += response.bytes;
                        state.arrival = Some(response.arrival);
                        state.board_ms = Some(response.ms);
                        state.delivery.record(response.arrival);
                        board_due = board_interval(state.phase, game.start).map(|interval| {
                            let elapsed = board_started.elapsed();
                            // Keep the 1 Hz cadence and skip ticks that elapsed in flight.
                            let wait = interval.saturating_sub(Duration::from_nanos(
                                (elapsed.as_nanos() % interval.as_nanos()) as u64,
                            ));
                            Instant::now() + wait
                        });
                    }
                    Err(err) => {
                        board_bad = board_bad.saturating_add(1);
                        recovery_pending = true;
                        recovery_snapshot = false;
                        state.board_status = format!("失联 · {}", reason(&err));
                        state.lineups = [None, None];
                        state.lineup_status.fill(LineupStatus::Disconnected);
                        state.lineup_asof = [None, None];
                        state.arrival = None;
                        board_due = Some(Instant::now() + backoff(&err, board_bad));
                    }
                }
            }
            Next::Stats(result) => {
                stats_request = None;
                let result = result.and_then(|response| {
                    state.received = Some(response.received);
                    state.bytes += response.bytes;
                    state.arrival = Some(response.arrival);
                    state.pbp_ms = Some(response.ms);
                    if response
                        .data
                        .pbp
                        .as_ref()
                        .is_none_or(|p| p.periods.iter().all(|p| p.events.is_empty()))
                    {
                        bail!("比赛明细暂缺")
                    }
                    Ok(response)
                });
                match result {
                    Ok(response) => {
                        if stats_bad > 0 {
                            state.reconnects += 1;
                        }
                        stats_bad = 0;
                        stats_issue = None;
                        snapshot = response.data.snapshot(&game.team_ids);
                        state.delivery.record(response.arrival);
                        board_state.display(&mut state, &snapshot);
                        if recovery_snapshot && board_bad == 0 {
                            recovery_pending = false;
                        }
                        let pending = timeline.publish(
                            &mut state,
                            &snapshot,
                            if board_bad > 0 {
                                Some(LineupStatus::Disconnected)
                            } else {
                                recovery_pending.then_some(LineupStatus::Rechecking)
                            },
                        );
                        state.pbp_status = if pending { "摘要先到" } else { "在线" }.into();
                        stats_retry_floor = Instant::now();
                        stats_due = if stats_again || check_initial_summary && pending {
                            Some(Instant::now())
                        } else if state.phase == Phase::Live || pending {
                            Some(Instant::now() + Duration::from_secs(30))
                        } else {
                            None
                        };
                    }
                    Err(err) => {
                        stats_bad = stats_bad.saturating_add(1);
                        let missing = err.to_string() == "比赛明细暂缺"
                            || err
                                .downcast_ref::<Failure>()
                                .is_some_and(|f| f.label == "HTTP 404");
                        state.pbp_status = if missing {
                            "明细暂缺".into()
                        } else {
                            format!("失联 · {}", reason(&err))
                        };
                        state.lineups = [None, None];
                        let issue = if missing {
                            LineupStatus::Unavailable
                        } else {
                            LineupStatus::Disconnected
                        };
                        stats_issue = Some(issue);
                        state.lineup_status.fill(issue);
                        state.lineup_asof = [None, None];
                        state.arrival = None;
                        let delay = backoff(&err, stats_bad).max(if missing {
                            Duration::from_secs(10)
                        } else {
                            Duration::ZERO
                        });
                        stats_retry_floor = Instant::now() + delay;
                        stats_due = Some(stats_retry_floor);
                    }
                }
            }
        }
        tx.send_replace(state.clone());
    }
}

#[cfg(test)]
mod tests;
