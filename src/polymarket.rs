//! Public full-game NBA moneyline discovery and event-driven best asks.
//! Gamma's market listings omit the hundreds of props attached to each full event.

use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::America::New_York;
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::{sync::watch, time};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::domain::{Match, Quotes, team};

const MARKETS: &str = "https://gamma-api.polymarket.com/markets";
const STREAM: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";
const HEARTBEAT: Duration = Duration::from_secs(10);
const META_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Market {
    Matched(Listing),
    DuplicateFixture,
    Unmatched(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    kickoff: DateTime<Utc>,
    clubs: [&'static str; 2],
    condition: String,
    assets: [String; 2],
    state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Open,
    Paused,
    Closed,
}

impl Market {
    pub fn label(&self) -> &str {
        let listing = match self {
            Self::Matched(listing) => listing,
            Self::DuplicateFixture => return "赛程有歧义",
            Self::Unmatched(reason) => return reason,
        };
        match listing.state {
            State::Open => "已匹配",
            State::Paused => "暂停",
            State::Closed => "已收盘",
        }
    }
}

fn string<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str()
}

fn pair(value: &Value) -> Option<[String; 2]> {
    if let Some(s) = value.as_str() {
        serde_json::from_str(s).ok()
    } else {
        serde_json::from_value(value.clone()).ok()
    }
}

fn kickoff(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .or_else(|_| DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f%#z"))
        .ok()
        .map(|t| t.to_utc())
}

fn event_teams_match(event: &Value, game: &Match) -> bool {
    // Gamma's NBA slugs put the visiting club first. The /markets response
    // usually omits the expanded teams; check their explicit roles when present.
    let mut slug = string(event, "slug").unwrap_or_default().split('-');
    if slug.next() != Some("nba")
        || slug.next().and_then(team).map(|t| t.code) != Some(game.away.code)
        || slug.next().and_then(team).map(|t| t.code) != Some(game.home.code)
    {
        return false;
    }
    if let Some(teams) = event.get("teams").and_then(Value::as_array)
        && !teams.is_empty()
    {
        return [("away", game.away.code), ("home", game.home.code)]
            .iter()
            .all(|&(role, code)| {
                teams.iter().any(|t| {
                    string(t, "ordering") == Some(role)
                        && string(t, "abbreviation")
                            .and_then(team)
                            .is_some_and(|t| t.code == code)
                })
            });
    }
    true
}

fn event_matches(event: &Value, game: &Match) -> bool {
    string(event, "startTime").and_then(kickoff) == Some(game.start)
        && event_teams_match(event, game)
}

fn unmatched_reason(raw: &[Value], game: &Match) -> &'static str {
    let mut found_teams = false;
    let mut found_time = false;
    for market in raw {
        for event in market["events"].as_array().into_iter().flatten() {
            if event_teams_match(event, game) {
                found_teams = true;
                found_time |= event_matches(event, game)
                    && string(market, "gameStartTime").and_then(kickoff) == Some(game.start);
            }
        }
    }
    if !found_teams {
        "无对应比赛"
    } else if !found_time {
        "开赛时间不符"
    } else {
        "全场盘未核实"
    }
}

fn match_market(raw: &Value, game: &Match) -> Option<Listing> {
    let rules = string(raw, "description")?.to_ascii_lowercase();
    if string(raw, "sportsMarketType") != Some("moneyline")
        || !(rules.contains("including any overtime")
            || rules.contains("including overtime")
            || rules.contains("includes overtime")
            || rules.contains("overtime is included"))
        || string(raw, "gameStartTime").and_then(kickoff)? != game.start
    {
        return None;
    }
    let mut events = raw["events"]
        .as_array()?
        .iter()
        .filter(|e| event_matches(e, game));
    let event = events.next()?;
    if events.next().is_some() {
        return None;
    }
    let names = pair(&raw["outcomes"])?;
    let mut assets = match string(raw, "version").or_else(|| string(event, "version")) {
        Some("v1") => pair(&raw["clobTokenIds"])?,
        Some("v2") => pair(&raw["positionIds"])?,
        _ => return None,
    };
    let codes = [team(&names[0])?.code, team(&names[1])?.code];
    if codes == [game.home.code, game.away.code] {
        assets.swap(0, 1);
    } else if codes != [game.away.code, game.home.code] {
        return None;
    }
    if assets[0] == assets[1]
        || assets
            .iter()
            .any(|s| s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let state = if raw["closed"] == true
        || event["closed"] == true
        || raw["archived"] == true
        || event["archived"] == true
    {
        State::Closed
    } else if raw["active"] != true
        || event["active"] == false
        || raw["acceptingOrders"] != true
        || raw["enableOrderBook"] != true
    {
        State::Paused
    } else {
        State::Open
    };
    Some(Listing {
        kickoff: game.start,
        clubs: [game.away.code, game.home.code],
        condition: string(raw, "conditionId")
            .filter(|s| !s.is_empty())?
            .to_owned(),
        assets,
        state,
    })
}

async fn by_time(
    client: &Client,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    closed: bool,
) -> Result<Vec<Value>> {
    let mut markets = Vec::new();
    let start = first.to_rfc3339();
    let end = last.to_rfc3339();
    for page in 0..10 {
        let values: Vec<Value> = client
            .get(MARKETS)
            .query(&[
                ("tag_id", "745"),
                ("sports_market_types", "moneyline"),
                ("closed", if closed { "true" } else { "false" }),
                ("end_date_min", start.as_str()),
                ("end_date_max", end.as_str()),
                ("limit", "100"),
                ("order", "id"),
                ("ascending", "true"),
            ])
            .query(&[("offset", page * 100)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let last_page = values.len() < 100;
        markets.extend(values);
        if last_page {
            return Ok(markets);
        }
    }
    bail!("Gamma 赛程查询超过页数上限")
}

fn duplicate(games: &[Match], game: &Match) -> bool {
    games.iter().any(|g| {
        g.id != game.id
            && g.start == game.start
            && g.away.code == game.away.code
            && g.home.code == game.home.code
    })
}

/// A duplicate Kalshi fixture remains ambiguous even before the Gamma lookup completes.
pub fn selection(games: &[Match], game: &Match, cache: &HashMap<String, Market>) -> Option<Market> {
    if duplicate(games, game) {
        return Some(Market::DuplicateFixture);
    }
    match cache.get(&game.id)? {
        Market::Matched(m)
            if m.kickoff == game.start && m.clubs == [game.away.code, game.home.code] =>
        {
            Some(Market::Matched(m.clone()))
        }
        Market::Unmatched(reason) => Some(Market::Unmatched(reason)),
        _ => None,
    }
}

fn unique_matches(raw: &[Value], games: &[Match]) -> HashMap<String, Market> {
    let mut results = HashMap::new();
    for game in games {
        if duplicate(games, game) {
            results.insert(game.id.clone(), Market::DuplicateFixture);
            continue;
        }
        let mut candidates = raw.iter().filter_map(|m| match_market(m, game));
        if let Some(first) = candidates.next() {
            let entry = if candidates.all(|m| m == first) {
                Market::Matched(first)
            } else {
                Market::Unmatched("多个全场盘")
            };
            results.insert(game.id.clone(), entry);
        }
    }
    results
}

pub async fn discover(client: &Client, games: &[Match]) -> Result<HashMap<String, Market>> {
    let Some(first) = games.iter().map(|g| g.start).min() else {
        return Ok(HashMap::new());
    };
    let last = games.iter().map(|g| g.start).max().unwrap_or(first);
    // endDate is only a search hint. Both sport kickoff timestamps, team
    // ordering, outcomes and settlement rules are checked before acceptance.
    let window = TimeDelta::hours(6);
    let (mut raw, closed) = tokio::try_join!(
        by_time(client, first - window, last + window, false),
        by_time(client, first - window, last + window, true),
    )?;
    raw.extend(closed);
    let found = unique_matches(&raw, games);
    let missing: Vec<_> = games
        .iter()
        .filter(|g| !found.contains_key(&g.id))
        .collect();
    if missing.is_empty() {
        return Ok(found);
    }
    // An event may have an adjusted resolution deadline outside that window.
    for chunk in missing.chunks(100) {
        let mut request = client
            .get(MARKETS)
            .query(&[("closed", "any"), ("limit", "100")]);
        for g in chunk {
            let slug = format!(
                "nba-{}-{}-{}",
                g.away.code.to_ascii_lowercase(),
                g.home.code.to_ascii_lowercase(),
                g.start.with_timezone(&New_York).date_naive()
            );
            request = request.query(&[("slug", slug)]);
        }
        raw.extend(
            request
                .send()
                .await?
                .error_for_status()?
                .json::<Vec<Value>>()
                .await?,
        );
    }
    let mut result = unique_matches(&raw, games);
    for g in games {
        result
            .entry(g.id.clone())
            .or_insert_with(|| Market::Unmatched(unmatched_reason(&raw, g)));
    }
    Ok(result)
}

/// Read decimal probabilities exactly; quoted prices are limited to six
/// fractional digits, except that trailing zeroes represent the same number.
fn probability(v: &Value) -> Option<u32> {
    let value = v.as_str()?;
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !matches!(whole, "" | "0" | "1") || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac = frac.trim_end_matches('0');
    if frac.len() > 6 {
        return None;
    }
    let scaled = frac.bytes().fold(0u32, |v, b| v * 10 + u32::from(b - b'0'))
        * 10u32.pow(6 - frac.len() as u32);
    let n = if whole == "1" {
        1_000_000 + scaled
    } else {
        scaled
    };
    (n <= 1_000_000).then_some(n)
}

fn positive_size(v: &Value) -> Option<bool> {
    let text = v.as_str()?;
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    let digits = || whole.bytes().chain(frac.bytes());
    (digits().next().is_some() && digits().all(|b| b.is_ascii_digit()))
        .then(|| digits().any(|b| b != b'0'))
}

#[derive(Default)]
struct Books {
    asks: [Option<u32>; 2],
    ready: [bool; 2],
    stamps: [Option<u64>; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Frame {
    Ignore,
    Quote,
    Closed,
}

impl Books {
    fn apply(&mut self, event: &Value, m: &Listing) -> Result<Frame> {
        if string(event, "market").is_some_and(|id| id != m.condition) {
            return Ok(Frame::Ignore);
        }
        let kind = string(event, "event_type").unwrap_or_default();
        let stamp = event["timestamp"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| event["timestamp"].as_u64());
        if kind == "market_resolved" {
            let same_market = string(event, "market") == Some(&m.condition)
                || event["assets_ids"].as_array().is_some_and(|ids| {
                    ids.iter()
                        .any(|id| m.assets.iter().any(|a| Some(a.as_str()) == id.as_str()))
                });
            return Ok(if same_market {
                Frame::Closed
            } else {
                Frame::Ignore
            });
        }
        let mut changes = false;
        match kind {
            "price_change" => {
                for entry in event["price_changes"]
                    .as_array()
                    .context("盘口增量格式无效")?
                {
                    changes |= self.level(entry, m, stamp, false)?;
                }
            }
            "best_bid_ask" | "book" => changes = self.level(event, m, stamp, kind == "book")?,
            _ => {}
        }
        Ok(if changes { Frame::Quote } else { Frame::Ignore })
    }

    fn level(&mut self, row: &Value, m: &Listing, stamp: Option<u64>, book: bool) -> Result<bool> {
        let Some(side) = m
            .assets
            .iter()
            .position(|a| Some(a.as_str()) == string(row, "asset_id"))
        else {
            return Ok(false);
        };
        if stamp
            .zip(self.stamps[side])
            .is_some_and(|(new, old)| new < old)
            || !book && !self.ready[side]
        {
            return Ok(false);
        }
        let ask = if book {
            let mut best = None;
            for order in row["asks"].as_array().context("订单簿缺少卖单数组")? {
                if positive_size(&order["size"]).context("无效挂单数量")? {
                    let price = probability(&order["price"]).context("无效挂单价格")?;
                    ensure!((1..1_000_000).contains(&price), "挂单价格超范围");
                    best = Some(best.map_or(price, |previous: u32| previous.min(price)));
                }
            }
            best
        } else {
            let Some(raw) = row.get("best_ask") else {
                return Ok(false);
            };
            if raw.is_null() || raw.as_str() == Some("") {
                None
            } else {
                let price = probability(raw).context("无效最低卖价")?;
                // There are no executable prices at 0 or 1. The stream
                // publishes "1" for an empty ask side after cancellations.
                (1..1_000_000).contains(&price).then_some(price)
            }
        };
        self.ready[side] = true;
        self.asks[side] = ask;
        if stamp.is_some() {
            self.stamps[side] = stamp;
        }
        Ok(true)
    }
}

#[derive(Clone, Copy)]
enum PriorPrices {
    Keep,
    Clear,
}

fn offline(tx: &watch::Sender<Quotes>, status: &str, history: PriorPrices) {
    tx.send_modify(|q| {
        q.connected = false;
        q.status = status.to_owned();
        q.ready = [false; 2];
        if matches!(history, PriorPrices::Clear) {
            q.asks = [None; 2];
            q.received = None;
            q.arrival = None;
        }
    });
}

impl Books {
    fn publish(
        &self,
        tx: &watch::Sender<Quotes>,
        update: bool,
        bytes: u64,
        arrival: std::time::Instant,
    ) {
        let received = Utc::now();
        tx.send_if_modified(|q| {
            q.bytes = bytes;
            if !update {
                return false;
            }
            // Keep a disconnected side's last price visibly stale until its own
            // replacement snapshot confirms a new ask or an empty book.
            let asks = std::array::from_fn(|i| {
                if self.ready[i] {
                    self.asks[i]
                } else {
                    q.asks[i]
                }
            });
            let same_second = q
                .received
                .is_some_and(|t| t.timestamp() == received.timestamp());
            if q.ready == self.ready && q.asks == asks && same_second {
                return false;
            }
            q.asks = asks;
            q.ready = self.ready;
            q.status = if self.ready == [true; 2] {
                "在线"
            } else {
                "等待另一侧快照"
            }
            .into();
            q.connected = true;
            q.received = Some(received);
            q.arrival = Some(arrival);
            q.delivery.record(arrival);
            true
        });
    }
}

async fn quotes(url: &str, m: &Listing, tx: &watch::Sender<Quotes>) -> Result<()> {
    let (mut ws, _) = time::timeout(Duration::from_secs(12), connect_async(url)).await??;
    let request = json!({"type":"market","assets_ids":m.assets,"custom_feature_enabled":true});
    time::timeout(HEARTBEAT, ws.send(Message::text(request.to_string()))).await??;
    let mut books = Books::default();
    let mut bytes = tx.borrow().bytes;
    let mut pending_ping = false;
    let deadline = time::sleep(Duration::from_secs(15));
    tokio::pin!(deadline);
    let mut heartbeat = time::interval_at(time::Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = &mut deadline, if books.ready != [true; 2] => bail!("双边订单簿快照超时"),
            _ = heartbeat.tick() => {
                ensure!(!pending_ping, "行情心跳超时");
                time::timeout(HEARTBEAT, ws.send(Message::text("PING"))).await??;
                pending_ping = true;
            }
            msg = ws.next() => match msg.context("行情连接已断开")?? {
                Message::Text(s) if s.as_str() == "PONG" => pending_ping = false,
                Message::Text(s) => {
                    let arrival = std::time::Instant::now();
                    bytes += s.len() as u64;
                    let value: Value = serde_json::from_str(s.as_str()).context("无效行情消息")?;
                    let events = value.as_array().map(Vec::as_slice)
                        .unwrap_or_else(|| std::slice::from_ref(&value));
                    let mut update = false;
                    for event in events {
                        match books.apply(event, m)? {
                            Frame::Closed => return Ok(()),
                            Frame::Quote => update = true,
                            Frame::Ignore => {}
                        }
                    }
                    books.publish(tx, update, bytes, arrival);
                }
                Message::Ping(data) => time::timeout(HEARTBEAT, ws.send(Message::Pong(data))).await??,
                Message::Close(_) => bail!("服务器关闭行情连接"),
                _ => {}
            }
        }
    }
}

async fn lookup(client: &Client, game: &Match) -> Result<Option<Market>> {
    Ok(discover(client, std::slice::from_ref(game))
        .await?
        .remove(&game.id))
}

async fn metadata_change(client: &Client, game: &Match, market: &Market) -> Result<Option<Market>> {
    let mut failed = false;
    loop {
        time::sleep(META_INTERVAL).await;
        match lookup(client, game).await {
            Ok(m) if m.as_ref() != Some(market) => return Ok(m),
            Ok(_) => failed = false,
            Err(e) if failed => return Err(e),
            Err(_) => failed = true,
        }
    }
}

pub async fn follow(
    client: Client,
    game: Match,
    initial: Option<Market>,
    tx: watch::Sender<Quotes>,
) {
    tokio::select! {
        _ = tx.closed() => {}
        _ = follow_until_closed(&client, &game, initial, &tx) => {}
    }
}

async fn follow_until_closed(
    client: &Client,
    game: &Match,
    mut market: Option<Market>,
    tx: &watch::Sender<Quotes>,
) {
    let mut backoff = Duration::from_secs(1);
    let mut previous_market = None;
    loop {
        let Some(m) = market.take() else {
            match lookup(client, game).await {
                Ok(Some(m)) => {
                    market = Some(m);
                    continue;
                }
                Ok(None) => offline(tx, "盘口待匹配", PriorPrices::Clear),
                Err(_) => offline(tx, "Gamma 暂不可用", PriorPrices::Keep),
            }
            time::sleep(META_INTERVAL).await;
            continue;
        };
        let listing = match &m {
            Market::Matched(listing) => listing,
            Market::DuplicateFixture => {
                offline(tx, "盘口待匹配 · 重复赛程", PriorPrices::Clear);
                return;
            }
            Market::Unmatched(reason) => {
                offline(tx, &format!("待匹配 · {reason}"), PriorPrices::Clear);
                time::sleep(META_INTERVAL).await;
                continue;
            }
        };
        if listing.kickoff != game.start || listing.clubs != [game.away.code, game.home.code] {
            offline(tx, "开赛时间或球队已变更", PriorPrices::Clear);
            continue;
        }
        match listing.state {
            State::Closed => {
                offline(tx, "已收盘", PriorPrices::Clear);
                return;
            }
            State::Paused => {
                offline(tx, "暂停", PriorPrices::Clear);
                time::sleep(META_INTERVAL).await;
                continue;
            }
            State::Open => {}
        }
        let history = if previous_market.as_ref() == Some(&m) {
            PriorPrices::Keep
        } else {
            PriorPrices::Clear
        };
        offline(tx, "连接中", history);
        previous_market = Some(m.clone());
        let began = time::Instant::now();
        tokio::select! {
            meta = metadata_change(client, game, &m) => {
                match meta {
                    Ok(updated) => {
                        offline(tx, "盘口状态更新", PriorPrices::Clear);
                        market = updated;
                    }
                    Err(_) => {
                        offline(tx, "盘口状态待核实", PriorPrices::Keep);
                        time::sleep(backoff).await;
                    }
                }
            }
            ended = quotes(STREAM, listing, tx) => {
                let Err(cause) = ended else {
                    offline(tx, "已收盘", PriorPrices::Clear);
                    return;
                };
                if began.elapsed() > META_INTERVAL {
                    backoff = Duration::from_secs(1);
                }
                let status = if cause.to_string().contains("超时") {
                    "已断线 · 超时重连"
                } else {
                    "已断线 · 重连中"
                };
                offline(tx, status, PriorPrices::Keep);
                tx.send_modify(|q| q.reconnects += 1);
                time::sleep(backoff).await;
                backoff = (backoff * 2).min(META_INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Phase;

    fn game() -> Match {
        Match {
            id: "fixture".into(),
            start: kickoff("2026-11-28T02:00:00Z").unwrap(),
            away: team("DAL").unwrap(),
            home: team("PHX").unwrap(),
            phase: Phase::Live,
            board_available: true,
            team_ids: Default::default(),
            ticker: None,
        }
    }

    fn gamma() -> Value {
        json!({
            "conditionId":"0xabc","sportsMarketType":"moneyline","version":"v1",
            "description":"The result is based on the final score including any overtime periods.",
            "gameStartTime":"2026-11-28 02:00:00+00",
            "events":[{"slug":"nba-dal-phx-2026-11-27","startTime":"2026-11-28T02:00:00Z","active":true}],
            "outcomes":"[\"Suns\",\"Mavericks\"]","clobTokenIds":"[\"20\",\"10\"]","positionIds":["222","111"],
            "active":true,"acceptingOrders":true,"enableOrderBook":true
        })
    }

    #[test]
    fn verifies_roles_time_rules_outcomes_and_version() {
        let g = game();
        let mut raw = gamma();
        let found = match_market(&raw, &g).unwrap();
        assert_eq!(found.assets, ["10", "20"]);
        raw["version"] = json!("v2");
        assert_eq!(match_market(&raw, &g).unwrap().assets, ["111", "222"]);
        raw["acceptingOrders"] = json!(false);
        assert_eq!(
            Market::Matched(match_market(&raw, &g).unwrap()).label(),
            "暂停"
        );
        raw["closed"] = json!(true);
        assert_eq!(match_market(&raw, &g).unwrap().state, State::Closed);
        for (key, value) in [
            ("version", json!("unknown")),
            ("sportsMarketType", json!("first_half_moneyline")),
            ("gameStartTime", json!("2026-11-28 03:00:00+00")),
            ("description", json!("In regulation time.")),
            ("outcomes", json!(["Yes", "No"])),
            (
                "events",
                json!([{"slug":"nba-phx-dal-2026-11-27","startTime":"2026-11-28T02:00:00Z"}]),
            ),
        ] {
            let mut raw = gamma();
            raw[key] = value;
            assert!(match_market(&raw, &g).is_none(), "{key}");
        }
        let mut conflicting = gamma();
        conflicting["conditionId"] = json!("0x123");
        assert_eq!(
            unique_matches(&[gamma(), conflicting], std::slice::from_ref(&g)).get(&g.id),
            Some(&Market::Unmatched("多个全场盘"))
        );
    }

    #[test]
    fn unmatched_market_distinguishes_missing_teams_time_and_contract_details() {
        let g = game();
        assert_eq!(unmatched_reason(&[], &g), "无对应比赛");
        let mut raw = gamma();
        raw["events"][0]["startTime"] = json!("2026-11-28T03:00:00Z");
        assert_eq!(unmatched_reason(&[raw], &g), "开赛时间不符");
        let mut raw = gamma();
        raw["description"] = json!("first half");
        assert!(match_market(&raw, &g).is_none());
        assert_eq!(unmatched_reason(&[raw], &g), "全场盘未核实");
    }

    #[tokio::test]
    async fn changed_fixture_and_duplicate_fixture_never_use_cached_quotes() {
        let mut g = game();
        let cache = unique_matches(&[gamma()], std::slice::from_ref(&g));
        assert!(selection(std::slice::from_ref(&g), &g, &cache).is_some());
        g.start += TimeDelta::minutes(30);
        assert!(selection(std::slice::from_ref(&g), &g, &cache).is_none());
        let mut other = g.clone();
        other.id = "another".into();
        let blocked = selection(&[g.clone(), other], &g, &HashMap::new());
        assert_eq!(blocked, Some(Market::DuplicateFixture));
        let (tx, rx) = watch::channel(Quotes::default());
        time::timeout(
            Duration::from_secs(1),
            follow(Client::new(), g, blocked, tx),
        )
        .await
        .unwrap();
        assert!(!rx.borrow().connected);
        assert!(rx.borrow().status.contains("重复"));
    }

    #[test]
    fn snapshot_then_deltas_per_side_with_empty_orderbook_and_late_messages() {
        let market = match_market(&gamma(), &game()).unwrap();
        let mut b = Books::default();
        let ask = |id: &str, t: u64, price: &str| json!({"event_type":"best_bid_ask","asset_id":id,"timestamp":t,"best_ask":price});
        let book = |id: &str, t: u64, asks: Value| json!({"event_type":"book","asset_id":id,"timestamp":t,"asks":asks});
        assert_eq!(
            b.apply(&ask("10", 12, ".4"), &market).unwrap(),
            Frame::Ignore
        );
        b.apply(&book("10",12,json!([{"price":"0.6","size":"1"},{"price":".55","size":"1"},{"price":".1","size":"0.00"}])),&market).unwrap();
        assert_eq!((b.asks, b.ready), ([Some(550000), None], [true, false]));
        b.apply(&ask("10", 13, "0.499"), &market).unwrap();
        b.apply(&book("10", 12, json!([])), &market).unwrap();
        assert_eq!(b.asks[0], Some(499000));
        b.apply(&book("20", 14, json!([])), &market).unwrap();
        assert_eq!((b.asks, b.ready), ([Some(499000), None], [true, true]));
        b.apply(&json!({"event_type":"price_change","timestamp":"15","price_changes":[{"asset_id":"10","best_ask":"1"},{"asset_id":"20","best_ask":"0.501"}]}),&market).unwrap();
        assert_eq!(b.asks, [None, Some(501000)]);
        assert_eq!(
            b.apply(
                &json!({"market":"other","event_type":"market_resolved"}),
                &market
            )
            .unwrap(),
            Frame::Ignore
        );
        assert!(
            b.apply(
                &book("10", 16, json!([{"price":"oops","size":"x"}])),
                &market
            )
            .is_err()
        );
    }

    #[test]
    fn disconnection_and_reconnection_keep_only_appropriately_labeled_history() {
        let market = match_market(&gamma(), &game()).unwrap();
        let (tx, rx) = watch::channel(Quotes {
            ready: [true; 2],
            asks: [Some(400_000), Some(610_000)],
            connected: true,
            ..Default::default()
        });
        offline(&tx, "已断线", PriorPrices::Keep);
        offline(&tx, "连接中", PriorPrices::Keep);
        assert_eq!(rx.borrow().asks, [Some(400_000), Some(610_000)]);
        assert_eq!(rx.borrow().ready, [false; 2]);
        assert!(!rx.borrow().connected);

        let mut books = Books::default();
        let unconfirmed = json!({"asset_id":"20","event_type":"best_bid_ask","best_ask":".5"});
        assert_eq!(books.apply(&unconfirmed, &market).unwrap(), Frame::Ignore);
        let empty = json!({"asset_id":"10","event_type":"book","asks":[]});
        assert_eq!(books.apply(&empty, &market).unwrap(), Frame::Quote);
        books.publish(&tx, true, 80, std::time::Instant::now());
        assert_eq!(rx.borrow().asks, [None, Some(610_000)]);
        assert_eq!(rx.borrow().ready, [true, false]);
        assert!(rx.borrow().connected);
        let fresh =
            json!({"asset_id":"20","event_type":"book","asks":[{"price":".62","size":"50"}]});
        assert_eq!(books.apply(&fresh, &market).unwrap(), Frame::Quote);
        books.publish(&tx, true, 160, std::time::Instant::now());
        assert_eq!(rx.borrow().asks, [None, Some(620_000)]);
        assert_eq!(rx.borrow().ready, [true; 2]);
        offline(&tx, "盘口状态更新", PriorPrices::Clear);
        assert_eq!(rx.borrow().asks, [None; 2]);
        assert_eq!(rx.borrow().received, None);
    }

    #[tokio::test]
    async fn a_single_subscription_delivers_independent_quotes_and_ends_on_resolution() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio_tungstenite::accept_async(stream).await.unwrap();
            let sub = stream.next().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(sub.to_text().unwrap()).unwrap();
            assert_eq!(value["assets_ids"], json!(["10", "20"]));
            for (i, ask) in [("10", "0.46"), ("20", ".55")].iter() {
                stream.send(Message::text(json!([{"event_type":"book","asset_id":i,"asks":[{"price":ask,"size":"1"}]}]).to_string())).await.unwrap();
            }
            stream
                .send(Message::text(
                    json!({"event_type":"best_bid_ask","asset_id":"20","best_ask":"0.551"})
                        .to_string(),
                ))
                .await
                .unwrap();
            stream
                .send(Message::text(
                    json!({"event_type":"market_resolved","market":"0xabc"}).to_string(),
                ))
                .await
                .unwrap();
        });
        let market = match_market(&gamma(), &game()).unwrap();
        let (tx, rx) = watch::channel(Quotes::default());
        time::timeout(
            Duration::from_secs(2),
            quotes(&format!("ws://{address}"), &market, &tx),
        )
        .await
        .unwrap()
        .unwrap();
        server.await.unwrap();
        assert_eq!(rx.borrow().asks, [Some(460000), Some(551000)]);
        assert!(rx.borrow().bytes > 0);
        offline(&tx, "已收盘", PriorPrices::Clear);
        assert_eq!(rx.borrow().ready, [false, false]);
        assert_eq!(rx.borrow().asks, [None, None]);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod burst;
