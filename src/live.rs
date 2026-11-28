use crate::{
    domain::{Athlete, Court, Match, Phase, Quotes},
    kalshi,
    metrics::Metrics,
    polymarket::{self, Market},
    ratings::{self, Bound},
    schedule, ui,
    view::{Game, Player, Rosters},
};
use anyhow::{Context, Result};
use chrono::{Local, NaiveDate, Utc};
use chrono_tz::America::New_York;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use reqwest::Client;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::JoinSet, time::sleep};

type Terminal = ratatui::DefaultTerminal;
type Refresh = Option<Result<String, String>>;
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(12);

pub async fn run(terminal: &mut Terminal, initial: Option<NaiveDate>) -> Result<()> {
    let today = Utc::now().with_timezone(&New_York).date_naive();
    let mut day = initial.unwrap_or(today);
    let mut follow_today = initial.is_none();
    let client = Client::builder()
        .user_agent("nba-helper/0.2")
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .tcp_nodelay(true)
        .build()?;
    let db = PathBuf::from(
        std::env::var_os("NBA_HELPER_DB").unwrap_or_else(|| "data/ratings.sqlite3".into()),
    );
    let (refresh_tx, refresh_rx) = watch::channel(None);
    let mut background = JoinSet::new();
    let (db_file, http) = (db.clone(), client.clone());
    let season = ratings::season(day.and_hms_opt(16, 0, 0).unwrap().and_utc());
    background.spawn(async move {
        let result = ratings::refresh(&http, &db_file, season)
            .await
            .map_err(|e| format!("{e:#}"));
        refresh_tx.send_replace(Some(result));
    });
    let sources = Sources {
        client,
        db,
        refresh: refresh_rx,
    };
    let mut input = EventStream::new();
    let mut cache = DayData::default();
    let mut index = 0;
    let mut metrics = Metrics::open()?;
    loop {
        let choice = lobby(
            terminal,
            &mut input,
            &sources.client,
            day,
            follow_today,
            &mut index,
            &mut cache,
        )
        .await?;
        match choice {
            Choice::Quit => return Ok(()),
            Choice::Day(next, automatic) => {
                follow_today = automatic;
                day = next;
                index = 0;
                cache = DayData::default();
            }
            Choice::Open(mut game) => loop {
                let market = polymarket::selection(&cache.games, &game, &cache.markets);
                match detail(terminal, &mut input, &sources, game, market, &mut metrics).await? {
                    DetailExit::Schedule => break,
                    DetailExit::Quit => return Ok(()),
                    DetailExit::Rescheduled(updated) => {
                        cache.markets.remove(&updated.id);
                        if let Some(row) = cache.games.iter_mut().find(|g| g.id == updated.id) {
                            row.clone_from(&updated);
                        }
                        game = updated;
                    }
                }
            },
        }
    }
}

#[derive(Clone, Default)]
struct DayData {
    games: Vec<Match>,
    markets: HashMap<String, Market>,
    message: String,
}

async fn fetch_day(http: Client, day: NaiveDate, tx: watch::Sender<DayData>, mut data: DayData) {
    loop {
        match kalshi::schedule(&http, day).await {
            Ok(games) => {
                data.games = games;
                data.message = if data.games.is_empty() {
                    String::new()
                } else {
                    "匹配盘口…".into()
                };
                tx.send_replace(data.clone());
                if !data.games.is_empty() {
                    match polymarket::discover(&http, &data.games).await {
                        Ok(markets) => {
                            data.markets = markets;
                            data.message.clear();
                        }
                        Err(e) => data.message = format!("盘口匹配暂缺 · {e}"),
                    }
                    tx.send_replace(data.clone());
                }
            }
            Err(e) => {
                data.message = format!("赛程读取失败 · {e}");
                tx.send_replace(data.clone());
            }
        }
        sleep(Duration::from_secs(if data.message.contains("失败") {
            10
        } else {
            60
        }))
        .await;
    }
}

enum Choice {
    Quit,
    Day(NaiveDate, bool),
    Open(Match),
}

async fn lobby(
    terminal: &mut Terminal,
    input: &mut EventStream,
    client: &Client,
    day: NaiveDate,
    follow_today: bool,
    selected: &mut usize,
    cache: &mut DayData,
) -> Result<Choice> {
    let (tx, mut updates) = watch::channel(cache.clone());
    let mut jobs = JoinSet::new();
    if cache.games.is_empty() {
        cache.message = "正在读取 Kalshi 赛程…".into();
    }
    jobs.spawn(fetch_day(client.clone(), day, tx, cache.clone()));
    let date = day.to_string();
    loop {
        let eastern_today = Utc::now().with_timezone(&New_York).date_naive();
        if follow_today && day != eastern_today {
            return Ok(Choice::Day(eastern_today, true));
        }
        let rows: Vec<_> = cache
            .games
            .iter()
            .map(|g| schedule::Row {
                time: g
                    .start
                    .with_timezone(&Local)
                    .format("%m-%d %H:%M")
                    .to_string(),
                away: g.away,
                home: g.home,
                phase: g.phase,
                board_available: g.board_available,
                market: cache
                    .markets
                    .get(&g.id)
                    .map_or("待匹配", |m| m.label())
                    .to_owned(),
            })
            .collect();
        terminal
            .draw(|f| schedule::draw_schedule(f, &date, *selected, &rows, false, &cache.message))?;
        tokio::select! {
            update = updates.changed() => {
                update.context("赛程读取任务已结束")?;
                let id = cache.games.get(*selected).map(|g| g.id.clone());
                *cache = updates.borrow_and_update().clone();
                let same = id.and_then(|id| cache.games.iter().position(|g| g.id == id));
                *selected = same.unwrap_or_else(|| (*selected).min(cache.games.len().saturating_sub(1)));
            }
            event = input.next() => {
                let choice = match key(event)? {
                    Some(KeyCode::Char('q' | 'Q')) => Some(Choice::Quit),
                    Some(KeyCode::Left) => day.pred_opt().map(|d|Choice::Day(d,false)),
                    Some(KeyCode::Right) => day.succ_opt().map(|d|Choice::Day(d,false)),
                    Some(KeyCode::Enter) => cache.games.get(*selected).cloned().map(Choice::Open),
                    Some(KeyCode::Up | KeyCode::Char('k')) => {
                        *selected = selected.saturating_sub(1);
                        None
                    }
                    Some(KeyCode::Down | KeyCode::Char('j')) => {
                        *selected = (*selected + 1).min(rows.len().saturating_sub(1));
                        None
                    }
                    _ => None,
                };
                if let Some(choice) = choice { return Ok(choice); }
            }
        }
    }
}

fn key(event: Option<std::io::Result<Event>>) -> Result<Option<KeyCode>> {
    Ok(match event.transpose()? {
        None => Some(KeyCode::Char('q')),
        Some(Event::Key(k)) if matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                Some(KeyCode::Char('q'))
            } else {
                Some(k.code)
            }
        }
        _ => None,
    })
}

#[derive(Clone, Default)]
struct RatingState {
    bound: Option<Arc<Bound>>,
    label: String,
}

async fn bind_ratings(
    path: PathBuf,
    game: Match,
    mut refresh: watch::Receiver<Refresh>,
    tx: watch::Sender<RatingState>,
) {
    loop {
        let status = refresh.borrow_and_update().clone();
        let (db, game) = (path.clone(), game.clone());
        let result = tokio::task::spawn_blocking(move || ratings::bind(&db, &game)).await;
        let bound = match result {
            Ok(Ok(bound)) => bound.map(Arc::new),
            Ok(Err(e)) => {
                tx.send_replace(RatingState {
                    label: format!("评分库 · {e}"),
                    ..Default::default()
                });
                return;
            }
            Err(_) => return,
        };
        let label = match (&bound, &status) {
            (Some(v), Some(Err(_))) => format!("{} · 更新失败", v.label()),
            (Some(v), _) => v.label(),
            (None, Some(Err(e))) => format!("更新失败 · {e}"),
            (None, Some(Ok(_))) => "本赛季无本地评分".into(),
            (None, None) => "近两季 · 正在更新".into(),
        };
        tx.send_replace(RatingState { bound, label });
        if status.is_some() || refresh.changed().await.is_err() {
            return;
        }
    }
}

fn resolve(game: &Match, lineups: &[Option<[Athlete; 5]>; 2], data: &RatingState) -> Rosters {
    Rosters(std::array::from_fn(|side| {
        lineups[side].as_ref().map(|players| {
            let team = [game.away, game.home][side];
            let scores = players
                .each_ref()
                .map(|p| data.bound.as_ref().and_then(|b| b.resolve(team, p)));
            std::array::from_fn(|i| {
                let s = scores[i]
                    .filter(|x| scores.iter().flatten().filter(|y| y.pid == x.pid).count() == 1);
                Player {
                    name: players[i].name.clone(),
                    arc: s.map(|p| p.arc),
                    possessions: s.map(|p| p.poss),
                }
            })
        })
    }))
}

struct Sources {
    client: Client,
    db: PathBuf,
    refresh: watch::Receiver<Refresh>,
}

enum DetailExit {
    Schedule,
    Quit,
    Rescheduled(Match),
}

fn halted(phase: Phase) -> bool {
    matches!(phase, Phase::Postponed | Phase::Cancelled)
}

fn mapping_changed(old: &Match, new: &Match) -> bool {
    old.id == new.id
        && (old.start != new.start
            || old.away != new.away
            || old.home != new.home
            || old.team_ids != new.team_ids
            || (new.phase != Phase::Unknown
                && new.phase != old.phase
                && (halted(new.phase) || halted(old.phase))))
}

// Gamma may still have a book for the old tipoff after Kalshi changes its fixture.
async fn wait_reschedule(client: &Client, game: &Match) -> Match {
    loop {
        sleep(Duration::from_secs(60)).await;
        if let Ok(latest) = kalshi::get_match(client, &game.id).await
            && mapping_changed(game, &latest)
        {
            return latest;
        }
    }
}

async fn follow_market(
    client: Client,
    game: Match,
    mut initial: Option<Market>,
    tx: watch::Sender<Quotes>,
) {
    if matches!(initial, Some(Market::DuplicateFixture)) {
        tx.send_modify(|q| {
            q.connected = false;
            q.asks = [None; 2];
            q.ready = [false; 2];
            q.status = "盘口待匹配 · 重复赛程".into();
        });
        // A one-game Gamma lookup cannot resolve two identical Kalshi fixtures.
        let day = game.start.with_timezone(&New_York).date_naive();
        loop {
            sleep(Duration::from_secs(60)).await;
            let Ok(slate) = kalshi::schedule(&client, day).await else {
                continue;
            };
            if slate
                .iter()
                .any(|row| row.id == game.id && !mapping_changed(&game, row))
                && polymarket::selection(&slate, &game, &HashMap::new()).is_none()
            {
                initial = None;
                break;
            }
        }
    }
    polymarket::follow(client, game, initial, tx).await;
}

async fn market_for_court(
    client: Client,
    game: Match,
    mut first: Option<Market>,
    mut court: watch::Receiver<Court>,
    tx: watch::Sender<Quotes>,
) {
    let check_duplicates = matches!(first, Some(Market::DuplicateFixture));
    loop {
        if halted(game.phase) || halted(court.borrow().phase) {
            tx.send_modify(|q| {
                q.status = "赛程变更 · 暂停报价".into();
                q.connected = false;
                q.asks = [None; 2];
                q.ready = [false; 2];
            });
            // The owner reopens this session when the fixture itself is rescheduled.
            if halted(game.phase) || court.wait_for(|c| !halted(c.phase)).await.is_err() {
                return;
            }
        }
        let initial = if check_duplicates {
            Some(Market::DuplicateFixture)
        } else {
            first.take()
        };
        tokio::select! {
            _ = follow_market(client.clone(),game.clone(),initial,tx.clone()) => return,
            ended = court.wait_for(|c|halted(c.phase)) => if ended.is_err() { return; }
        }
    }
}

async fn detail(
    terminal: &mut Terminal,
    input: &mut EventStream,
    sources: &Sources,
    game: Match,
    market: Option<Market>,
    metrics: &mut Metrics,
) -> Result<DetailExit> {
    let initial = Court {
        phase: game.phase,
        board_status: "连接中".into(),
        pbp_status: "读取中".into(),
        ..Default::default()
    };
    let (raw_tx, raw_rx) = watch::channel(initial.clone());
    let (ctx, mut court) = watch::channel(initial);
    let (qtx, mut quotes) = watch::channel(Quotes {
        status: "匹配中".into(),
        ..Default::default()
    });
    let (rtx, mut ratings) = watch::channel(RatingState {
        label: "读取评分库".into(),
        ..Default::default()
    });
    let mut jobs = JoinSet::new();
    jobs.spawn(kalshi::follow(sources.client.clone(), game.clone(), raw_tx));
    jobs.spawn(crate::lineup::follow(
        sources.client.clone(),
        game.clone(),
        raw_rx,
        ctx,
    ));
    jobs.spawn(market_for_court(
        sources.client.clone(),
        game.clone(),
        market,
        court.clone(),
        qtx,
    ));
    jobs.spawn(bind_ratings(
        sources.db.clone(),
        game.clone(),
        sources.refresh.clone(),
        rtx,
    ));
    let mut listening = [true; 3];
    let mut dirty = true;
    let mut lineup = false;
    let mut displayed_court = court.borrow_and_update().clone();
    let mut displayed_quotes = quotes.borrow_and_update().clone();
    let mut displayed_ratings = ratings.borrow_and_update().clone();
    let rescheduled = wait_reschedule(&sources.client, &game);
    tokio::pin!(rescheduled);
    let mut last_roster = [None, None];
    let mut rosters = Rosters::default();
    let mut rating_change = true;
    let mut next_draw = Instant::now();
    let local_time = game
        .start
        .with_timezone(&Local)
        .format("%m-%d %H:%M")
        .to_string();
    metrics.start(&game)?;
    let quit = loop {
        if dirty && Instant::now() >= next_draw {
            // Never hold a feed's watch lock across terminal writes or diagnostics I/O.
            let court = &displayed_court;
            let quotes = &displayed_quotes;
            let ratings = &displayed_ratings;
            if rating_change || last_roster != court.lineups {
                rosters = resolve(&game, &court.lineups, ratings);
                last_roster.clone_from(&court.lineups);
                rating_change = false;
            }
            let g = Game {
                teams: [game.away, game.home],
                local_time: local_time.clone(),
                court,
                quotes,
                rosters: &rosters,
                arc: &ratings.label,
                playback: None,
            };
            terminal.draw(|f| ui::draw_game(f, &g, lineup))?;
            let now = Instant::now();
            metrics.frame(now, court, quotes)?;
            next_draw = now + FRAME_INTERVAL;
            dirty = false;
        }
        tokio::select! {
            changed = court.changed(), if listening[0] => {
                listening[0] = changed.is_ok();
                displayed_court.clone_from(&court.borrow_and_update());
                dirty = true;
            }
            changed = quotes.changed(), if listening[1] => {
                listening[1] = changed.is_ok();
                displayed_quotes.clone_from(&quotes.borrow_and_update());
                dirty = true;
            }
            changed = ratings.changed(), if listening[2] => {
                listening[2] = changed.is_ok();
                displayed_ratings.clone_from(&ratings.borrow_and_update());
                rating_change = true;
                dirty = true;
            }
            next = &mut rescheduled => break DetailExit::Rescheduled(next),
            _ = tokio::time::sleep_until(next_draw.into()), if dirty => {}
            event = input.next() => {
                match key(event)? {
                    Some(KeyCode::Char('q' | 'Q')) => break DetailExit::Quit,
                    Some(KeyCode::Esc) if !lineup => break DetailExit::Schedule,
                    Some(KeyCode::Esc) => lineup = false,
                    Some(KeyCode::Char('l' | 'L')) => lineup = !lineup,
                    _ => {}
                }
                dirty = true;
            }
        }
    };
    metrics.finish(&displayed_court, &displayed_quotes)?;
    Ok(quit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(phase: Phase) -> Match {
        Match {
            id: "fixture".into(),
            start: Utc::now(),
            away: crate::domain::team("NYK").unwrap(),
            home: crate::domain::team("BOS").unwrap(),
            phase,
            board_available: true,
            team_ids: ["away".into(), "home".into()],
            ticker: None,
        }
    }

    #[test]
    fn only_mapping_and_schedule_interruptions_reopen_the_game() {
        let original = game(Phase::Live);
        let mut change = original.clone();
        change.phase = Phase::Unknown;
        assert!(!mapping_changed(&original, &change));
        change.start += chrono::Duration::minutes(10);
        assert!(mapping_changed(&original, &change));
        change.start = original.start;
        change.phase = Phase::Postponed;
        assert!(mapping_changed(&original, &change));
        assert!(mapping_changed(&change, &original));
        change.id = "other-game".into();
        assert!(!mapping_changed(&original, &change));
    }

    #[tokio::test]
    async fn halted_court_removes_previous_asks_then_revalidates_market() {
        let (courts, rx) = watch::channel(Court {
            phase: Phase::Postponed,
            ..Default::default()
        });
        let (tx, mut quotes) = watch::channel(Quotes {
            asks: [Some(415000), Some(600000)],
            ready: [true; 2],
            connected: true,
            ..Default::default()
        });
        let worker = tokio::spawn(market_for_court(
            Client::new(),
            game(Phase::Live),
            Some(Market::DuplicateFixture),
            rx,
            tx,
        ));
        quotes.changed().await.unwrap();
        {
            let q = quotes.borrow_and_update();
            assert_eq!(q.asks, [None, None]);
            assert!(!q.connected && q.status.contains("暂停"));
        }
        courts.send_modify(|c| c.phase = Phase::Live);
        tokio::time::timeout(
            Duration::from_secs(1),
            quotes.wait_for(|q| q.status.contains("重复赛程")),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!quotes.borrow().connected);
        worker.abort();
    }
}
