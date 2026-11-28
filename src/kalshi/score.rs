use super::stats::{Row, Snapshot, period_number};
use crate::domain::{Court, LineupStatus, LivePlay, Phase, period_label};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashSet, VecDeque};

fn default_on_null<'de, T: Deserialize<'de> + Default, D: Deserializer<'de>>(
    d: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Board {
    #[serde(deserialize_with = "default_on_null")]
    pub status: String,
    #[serde(deserialize_with = "default_on_null")]
    pub widget_status: String,
    period: Option<u8>,
    #[serde(deserialize_with = "default_on_null")]
    period_type: String,
    #[serde(deserialize_with = "default_on_null")]
    period_remaining_time: String,
    away_points: Option<u16>,
    home_points: Option<u16>,
    #[serde(deserialize_with = "default_on_null")]
    last_play: String,
    last_event_created_ts: Option<i64>,
    last_updated_ts: Option<i64>,
    last_event_is_timeout: Option<bool>,
    live_data_delayed: Option<bool>,
    txodds_last_play_id: Option<Value>,
    statsperform_play_cursor: Option<Value>,
    last_play_id: Option<Value>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Stamp {
    pub id: Option<String>,
    pub ts: Option<i64>,
    pub period: u8,
    pub clock: String,
}

fn numeric_id(id: &str) -> Option<(&str, u64)> {
    let (provider, id) = id.rsplit_once(':')?;
    Some((provider, id.parse().ok()?))
}

impl Stamp {
    fn id_order(&self, other: &Self) -> Option<Ordering> {
        let (a, x) = numeric_id(self.id.as_deref()?)?;
        let (b, y) = numeric_id(other.id.as_deref()?)?;
        (a == b).then(|| x.cmp(&y))
    }
    fn same_id(&self, other: &Self) -> bool {
        self.id.is_some() && self.id == other.id
    }
    // Sort independent API streams only on evidence supplied by the feeds.
    fn order(&self, other: &Self) -> Option<Ordering> {
        if self.period != 0 && other.period != 0 && self.period != other.period {
            return Some(self.period.cmp(&other.period));
        }
        if let Some(ord) = self.id_order(other) {
            return Some(ord);
        }
        if let Some((a, b)) = self.ts.zip(other.ts)
            && a != b
        {
            return Some(a.cmp(&b));
        }
        fn seconds(s: &str) -> Option<u32> {
            let (minute, second) = s.split_once(':')?;
            let (whole, fraction) = second.split_once('.').unwrap_or((second, ""));
            let millis = fraction
                .chars()
                .chain(std::iter::repeat('0'))
                .take(3)
                .try_fold(0, |acc, c| Some(acc * 10 + c.to_digit(10)?))?;
            minute
                .parse::<u32>()
                .ok()?
                .checked_mul(60)?
                .checked_add(whole.parse().ok()?)?
                .checked_mul(1000)?
                .checked_add(millis)
        }
        Some(seconds(&other.clock)?.cmp(&seconds(&self.clock)?))
    }
}

fn select_latest<'a>(current: &mut Option<&'a Stamp>, candidate: &'a Stamp) {
    if current.is_none_or(|prior| match candidate.order(prior) {
        Some(order) => order == Ordering::Greater,
        // Without a reliable ordering, a missing clock prevents same-period clearance.
        None => candidate.clock.is_empty(),
    }) {
        *current = Some(candidate);
    }
}

#[derive(Clone, Debug)]
struct Summary {
    stamp: Stamp,
    text: String,
    score: Option<[u16; 2]>,
}

fn value_id(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

impl Board {
    fn period(&self) -> Option<u8> {
        self.period
            .filter(|n| *n > 0)
            .map(|n| period_number(n, &self.period_type))
    }
    fn stamp(&self) -> Stamp {
        let id = value_id(self.last_play_id.as_ref())
            .or_else(|| {
                value_id(self.txodds_last_play_id.as_ref())
                    .filter(|s| s != "0")
                    .map(|s| format!("txodds:{s}"))
            })
            .or_else(|| {
                value_id(self.statsperform_play_cursor.as_ref())
                    .filter(|s| s != "0")
                    .map(|s| format!("statsperform:{s}"))
            });
        Stamp {
            id,
            ts: self.last_event_created_ts,
            period: self.period().unwrap_or_default(),
            clock: self.period_remaining_time.clone(),
        }
    }
    fn score(&self) -> Option<[u16; 2]> {
        self.away_points.zip(self.home_points).map(|(a, h)| [a, h])
    }
}

#[derive(Default)]
pub(super) struct BoardState {
    phase: Phase,
    score: Option<[u16; 2]>,
    period: Option<u8>,
    clock: String,
    source_ts: Option<i64>,
    event: Stamp,
    suppress_through: Option<Stamp>,
    freeze: bool,
}

impl BoardState {
    pub fn new(phase: Phase) -> Self {
        Self {
            phase,
            ..Self::default()
        }
    }
    /// Preserve trusted fields when a partial response or an older cached board arrives.
    pub fn apply(&mut self, board: &Board, state: &mut Court, snapshot: &Snapshot) -> bool {
        if self
            .source_ts
            .zip(board.last_updated_ts)
            .is_some_and(|(prev, ts)| ts < prev)
        {
            state.board_status = "源缓存滞后".into();
            return false;
        }
        let phase = super::classify(&board.status, &board.widget_status);
        if phase != Phase::Unknown {
            self.phase = phase;
        }
        let stamp = board.stamp();
        let same_event =
            stamp.same_id(&self.event) || stamp.ts.is_some() && stamp.ts == self.event.ts;
        let changed_clock = !stamp.clock.is_empty() && stamp.clock != self.clock;
        let changed_score = board.score().zip(self.score).is_some_and(|(a, b)| a != b);
        if same_event && (changed_clock || changed_score) {
            self.suppress_through = snapshot.rows.back().map(|r| r.stamp.clone());
        }
        if stamp.id.is_some() || stamp.ts.is_some() {
            self.event = stamp.clone();
        }
        if let Some(n) = board.period()
            && (self.period.is_none() || !stamp.clock.is_empty() || self.period == Some(n))
        {
            self.period = Some(n);
        }
        if !stamp.clock.is_empty() {
            self.clock = stamp.clock;
        }
        if let Some(score) = board.score() {
            self.score = Some(score);
        }
        if let Some(ts) = board
            .last_updated_ts
            .and_then(|n| DateTime::<Utc>::from_timestamp(n, 0))
        {
            self.source_ts = Some(ts.timestamp());
            state.source_time = Some(ts.to_rfc3339());
        }
        let partial = board.status.is_empty()
            || phase == Phase::Unknown
            || (super::has_game_data(self.phase)
                && (board.period().is_none()
                    || board.period_remaining_time.is_empty()
                    || board.score().is_none()
                    || board.last_updated_ts.is_none()));
        if matches!(board.status.as_str(), "halftime" | "intermission" | "break") {
            self.freeze = true;
        } else if let Some(timeout) = board.last_event_is_timeout {
            self.freeze = timeout;
        } else if phase != Phase::Unknown && phase != Phase::Live {
            self.freeze = false;
        }
        let label = if board.live_data_delayed == Some(true) {
            "源数据延迟"
        } else if board.status == "halftime" {
            "中场"
        } else if matches!(board.status.as_str(), "intermission" | "break") {
            "节间"
        } else if board.status == "delayed" {
            "开赛延迟"
        } else if self.freeze && self.phase == Phase::Live {
            "暂停"
        } else {
            "在线"
        };
        state.board_status = if partial {
            format!("{label} · 字段暂缺")
        } else {
            label.into()
        };
        self.display(state, snapshot);
        true
    }
    pub fn display(&self, state: &mut Court, snapshot: &Snapshot) {
        if state.board_status == "明细先到" {
            state.board_status = "在线".into();
        }
        state.phase = self.phase;
        state.score = self.score;
        state.period = self.period;
        state.clock.clone_from(&self.clock);
        if matches!(
            self.phase,
            Phase::Pregame | Phase::Postponed | Phase::Cancelled
        ) {
            state.score = None;
        }
        let Some(row) = snapshot.rows.back() else {
            return;
        };
        if self.phase != Phase::Live
            || self.freeze
            || self.period.is_some_and(|n| row.stamp.period < n)
        {
            return;
        }
        let stamp = &row.stamp;
        let ids = stamp.id_order(&self.event);
        let time = stamp
            .ts
            .zip(self.source_ts.or(self.event.ts))
            .map(|(a, b)| a.cmp(&b));
        // A newer scoreboard timestamp (including clock/score corrections at the same event)
        // takes priority over an old play, even if the vendor reused its last-play ID.
        if ids.is_some_and(|o| o != Ordering::Greater)
            || time.is_some_and(|o| o != Ordering::Greater)
            || !(ids == Some(Ordering::Greater) || time == Some(Ordering::Greater))
            || self
                .suppress_through
                .as_ref()
                .is_some_and(|barrier| stamp.order(barrier) != Some(Ordering::Greater))
        {
            return;
        }
        if state.board_status == "在线" {
            state.board_status = "明细先到".into();
        }
        if let Some(score) = row.play.score {
            state.score = Some(score);
        }
        if !row.play.clock.is_empty() {
            state.period = Some(stamp.period);
            state.clock.clone_from(&row.play.clock);
        }
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    last: Option<Summary>,
    pending: VecDeque<Summary>,
    // Reserve a matched occurrence across refreshes when either feed omitted its play ID.
    claimed: VecDeque<Summary>,
    // A score/rebound after an unconfirmed substitution cannot establish the five on court.
    lineup_barriers: [Option<Summary>; 2],
}

fn substitution(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("lineup change")
        || t.contains("substitution")
        || t.contains("enters the game")
        || t.contains("subbed in")
}

impl Summary {
    fn matches(&self, row: &Row) -> bool {
        if self.stamp.id.is_some() && row.stamp.id.is_some() {
            return self.stamp.same_id(&row.stamp);
        }
        self.stamp.period == row.stamp.period
            && self.text == row.play.text
            && self.score.zip(row.play.score).is_none_or(|(a, b)| a == b)
            && match self.stamp.ts.zip(row.stamp.ts) {
                Some((a, b)) => a == b,
                None => !self.stamp.clock.is_empty() && self.stamp.clock == row.stamp.clock,
            }
    }
    fn play(&self) -> LivePlay {
        LivePlay {
            period: self.stamp.period,
            clock: self.stamp.clock.clone(),
            side: None,
            text: self.text.clone(),
            kind: "最新".into(),
            score: self.score,
        }
    }
}

impl Timeline {
    pub fn observe(&mut self, board: &Board) -> bool {
        if board.last_play.trim().is_empty() {
            return false;
        }
        let stamp = board.stamp();
        if stamp.period == 0 {
            return false;
        }
        let item = Summary {
            stamp,
            text: board.last_play.clone(),
            score: board.score(),
        };
        if self.last.as_ref().is_some_and(|p| {
            p.stamp.id == item.stamp.id
                && p.stamp.ts == item.stamp.ts
                && p.stamp.period == item.stamp.period
                && p.text == item.text
                && p.score.zip(item.score).is_none_or(|(a, b)| a == b)
        }) {
            return false;
        }
        self.last = Some(item.clone());
        if let Some(i) = self
            .pending
            .iter()
            .position(|p| p.stamp.same_id(&item.stamp))
        {
            self.pending.remove(i);
        }
        if let Some(removed) = (self.pending.len() == super::KEEP)
            .then(|| self.pending.pop_front())
            .flatten()
            && substitution(&removed.text)
        {
            self.lineup_barriers = [Some(removed.clone()), Some(removed)];
        }
        self.pending.push_back(item);
        true
    }

    pub fn publish(
        &mut self,
        state: &mut Court,
        snapshot: &Snapshot,
        issue: Option<LineupStatus>,
    ) -> bool {
        let mut matched = HashSet::new();
        let mut reserve = |s: &Summary| {
            let (idx, row) = snapshot
                .rows
                .iter()
                .enumerate()
                .find(|(i, row)| !matched.contains(i) && s.matches(row))?;
            matched.insert(idx);
            Some(row)
        };
        self.claimed.retain(|s| reserve(s).is_some());
        self.pending.retain(|s| {
            let Some(row) = reserve(s) else {
                return true;
            };
            if s.stamp.id.is_none() || row.stamp.id.is_none() {
                if self.claimed.len() == super::KEEP {
                    self.claimed.pop_front();
                }
                self.claimed.push_back(s.clone());
            }
            false
        });
        state.lineups = snapshot.lineups.clone();
        state.lineup_status = snapshot.lineup_status;
        // One marker per side. A later complete five resolves it. A failed request cannot.
        let mut changes = std::array::from_fn::<_, 2, _>(|side| {
            snapshot.lineup_stamps[side]
                .as_ref()
                .filter(|_| snapshot.lineup_status[side] == LineupStatus::ChangePending)
        });
        let current_period = state.period.or(snapshot.period);
        for (side, team) in state.lineups.iter_mut().enumerate() {
            if team.is_some()
                && snapshot.lineup_stamps[side].as_ref().is_some_and(|s| {
                    current_period.is_some_and(|n| n != s.period)
                        || snapshot.period.is_some_and(|n| n > s.period)
                })
            {
                *team = None;
                state.lineup_status[side] = LineupStatus::Rechecking;
            }
        }
        for (side, guard) in self.lineup_barriers.iter_mut().enumerate() {
            if guard.as_ref().is_some_and(|s| {
                snapshot.rows.iter().any(|r| s.matches(r))
                    || snapshot.lineup_stamps[side]
                        .as_ref()
                        .is_some_and(|stamp| stamp.order(&s.stamp) == Some(Ordering::Greater))
            }) {
                *guard = None;
            } else if let Some(s) = guard.as_ref() {
                state.lineups[side] = None;
                state.lineup_status[side] = LineupStatus::Rechecking;
                select_latest(&mut changes[side], &s.stamp);
            }
        }
        // More than one team can substitute before the detail feed catches up.
        for (side, team) in state.lineups.iter_mut().enumerate() {
            for s in self.pending.iter().filter(|s| substitution(&s.text)) {
                if snapshot.lineup_stamps[side]
                    .as_ref()
                    .is_none_or(|mark| mark.order(&s.stamp) != Some(Ordering::Greater))
                {
                    *team = None;
                    state.lineup_status[side] = LineupStatus::ChangePending;
                    select_latest(&mut changes[side], &s.stamp);
                }
            }
        }
        state.lineup_change_at = changes.map(|s| s.map(|s| (s.period, s.clock.clone())));
        if let Some(issue) = issue {
            state.lineups = [None, None];
            state.lineup_status.fill(issue);
        }
        state.lineup_asof = std::array::from_fn(|side| {
            state.lineups[side].as_ref()?;
            let stamp = snapshot.lineup_stamps[side].as_ref()?;
            (stamp.period > 0 && !stamp.clock.is_empty())
                .then(|| format!("{} {}", period_label(stamp.period), stamp.clock))
        });
        state.plays = snapshot.rows.iter().map(|r| r.play.clone()).collect();
        // Interleave summaries even if the detail feed omits an intervening vendor ID.
        // Preserve authoritative snapshot order for same-clock pairs and substitutions.
        let mut from = 0;
        for (inserted, item) in self.pending.iter().enumerate() {
            let idx = snapshot
                .rows
                .iter()
                .enumerate()
                .skip(from)
                .find(|(_, r)| r.stamp.order(&item.stamp) == Some(Ordering::Greater))
                .map_or(snapshot.rows.len(), |(i, _)| i);
            state.plays.insert(idx + inserted, item.play());
            from = idx;
        }
        while state.plays.len() > super::KEEP {
            state.plays.pop_front();
        }
        self.pending.iter().any(|s| {
            snapshot
                .rows
                .back()
                .is_none_or(|row| row.stamp.order(&s.stamp) != Some(Ordering::Greater))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(v: Value) -> Board {
        serde_json::from_value(v).unwrap()
    }
    fn board(id: u32, text: &str, clock: &str) -> Board {
        decode(
            json!({"status":"inprogress","period":3,"period_remaining_time":clock,"last_play":text,
        "txodds_last_play_id":id,"last_event_created_ts":id,"last_updated_ts":id,"away_points":60,"home_points":53}),
        )
    }
    fn event(id: u32, text: &str, kind: &str, team: &str) -> Value {
        json!({"play_id":format!("txodds:{id}"),"clock":"02:29","wall_clock":id,"description":text,"event_type":kind,
            "attribution":team,"away_points":62,"home_points":53})
    }
    fn snap(v: Value) -> Snapshot {
        let raw: crate::kalshi::stats::Reply =
            serde_json::from_value(json!({"pbp":{"periods":[{"period_number":3,"events":v}]}}))
                .unwrap();
        raw.snapshot(&["A".into(), "B".into()])
    }

    #[test]
    fn partial_boards_preserve_phase_clock_score_watermark_and_events() {
        let mut base = BoardState::new(Phase::Live);
        let mut state = Court::default();
        let details = Snapshot::default();
        assert!(base.apply(&board(10, "Shot", "02:30"), &mut state, &details));
        let ts = state.source_time.clone();
        assert!(base.apply(
            &decode(json!({"period":null,"last_play":null})),
            &mut state,
            &details
        ));
        assert_eq!(
            (state.phase, state.period, state.clock.as_str(), state.score),
            (Phase::Live, Some(3), "02:30", Some([60, 53]))
        );
        assert!(state.board_status.contains("字段暂缺"));
        assert_eq!(state.source_time, ts);
        assert!(!base.apply(&board(9, "Older", "02:58"), &mut state, &details));
        assert_eq!(state.clock, "02:30");
        let mut timeline = Timeline::default();
        assert!(timeline.observe(&board(10, "Shot", "02:30")));
        assert!(!timeline.observe(&decode(json!({"period":3}))));
        assert!(!timeline.observe(&board(10, "Shot", "02:29")));
        timeline.publish(&mut state, &details, None);
        assert_eq!(state.plays.len(), 1);
    }

    #[test]
    fn advances_header_only_with_ordering_evidence_and_honors_later_board_corrections() {
        let mut state = Court::default();
        let details = snap(json!([event(12, "Shot", "twopointmade", "A")]));
        let mut base = BoardState::new(Phase::Live);
        base.apply(&board(10, "Earlier", "02:30"), &mut state, &details);
        assert_eq!(
            (state.score, state.clock.as_str()),
            (Some([62, 53]), "02:29")
        );
        let mut corrected = board(10, "Earlier", "02:27");
        corrected.last_updated_ts = Some(13);
        corrected.away_points = Some(61);
        base.apply(&corrected, &mut state, &details);
        base.display(&mut state, &details);
        assert_eq!(
            (state.score, state.clock.as_str()),
            (Some([61, 53]), "02:27")
        );
        let mut paused = board(14, "Timeout", "02:25");
        paused.last_event_is_timeout = Some(true);
        let next = snap(json!([event(15, "Newer", "twopointmade", "A")]));
        base.apply(&paused, &mut state, &next);
        assert_eq!(
            (state.score, state.clock.as_str()),
            (Some([60, 53]), "02:25")
        );
        let mut no_order = BoardState::new(Phase::Live);
        no_order.apply(&decode(json!({"status":"inprogress","period":3,"period_remaining_time":"02:28","away_points":64,"home_points":53})),&mut state,&details);
        assert_eq!(
            (state.score, state.clock.as_str()),
            (Some([64, 53]), "02:28")
        );
    }

    #[test]
    fn pending_events_survive_and_merge_with_authoritative_corrections_in_order() {
        let mut state = Court::default();
        let mut timeline = Timeline::default();
        let a = event(1, "lineup change (a,b,c,d,e)", "lineupchange", "A");
        let b = event(2, "lineup change (z,y,x,w,v)", "lineupchange", "B");
        let before = snap(json!([b, a]));
        for (id, text) in [(3, "Substitution"), (4, "FT"), (5, "FT")] {
            timeline.observe(&board(id, text, "02:30"));
            assert!(timeline.publish(&mut state, &before, None));
        }
        assert_eq!(state.plays.len(), 5);
        assert_eq!(state.lineups, [None, None]);
        assert_eq!(state.lineup_status, [LineupStatus::ChangePending; 2]);
        assert_eq!(
            state.lineup_change_at,
            [Some((3, "02:30".into())), Some((3, "02:30".into()))]
        );
        let delayed = snap(json!([
            event(5, "FT corrected", "freethrowmade", "A"),
            b,
            a
        ]));
        timeline.publish(&mut state, &delayed, None);
        assert_eq!(
            state
                .plays
                .iter()
                .skip(2)
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            ["Substitution", "FT", "FT corrected"]
        );
        assert_eq!(state.lineups, [None, None]);
        let caught = snap(json!([
            event(5, "FT corrected", "freethrowmade", "A"),
            event(4, "FT", "freethrowmade", "B"),
            event(3, "player entered", "substitution", "A"),
            b,
            a
        ]));
        assert!(!timeline.publish(&mut state, &caught, None));
        assert_eq!(state.plays.len(), 5);
        assert!(state.lineups[0].is_none());
        assert!(state.lineups[1].is_some());
        assert_eq!(
            state.lineup_status,
            [LineupStatus::ChangePending, LineupStatus::Confirmed]
        );
        assert_eq!(state.lineup_asof[0], None);
        assert_eq!(state.lineup_asof[1].as_deref(), Some("Q3 02:29"));
        assert_eq!(state.lineup_change_at, [Some((3, "02:29".into())), None]);
        timeline.publish(&mut state, &caught, Some(LineupStatus::Disconnected));
        assert_eq!(state.lineup_status, [LineupStatus::Disconnected; 2]);
        assert_eq!(state.lineup_asof, [None, None]);
        assert_eq!(state.lineup_change_at, [Some((3, "02:29".into())), None]);
        let unknown = snap(json!([event(6, "sub", "substitution", "?"), b, a]));
        timeline.publish(&mut state, &unknown, None);
        assert_eq!(state.lineups, [None, None]);
    }

    #[test]
    fn one_idless_detail_cannot_cover_two_identical_summaries_on_repeated_refreshes() {
        let mut state = Court::default();
        let mut timeline = Timeline::default();
        for text in ["FT", "stoppage", "FT"] {
            let raw = decode(
                json!({"period":2,"period_remaining_time":"02:30","last_play":text,"last_event_created_ts":99}),
            );
            timeline.observe(&raw);
        }
        let detail: crate::kalshi::stats::Reply =
            serde_json::from_value(json!({"pbp":{"periods":[{"period_number":2,
            "events":[{"clock":"02:30","description":"FT","wall_clock":99}]}]}}))
            .unwrap();
        let snapshot = detail.snapshot(&["A".into(), "B".into()]);
        for _ in 0..3 {
            timeline.publish(&mut state, &snapshot, None);
            assert_eq!(state.plays.iter().filter(|p| p.text == "FT").count(), 2);
        }
    }

    #[test]
    fn bounded_pending_history_retains_uncertainty_until_new_team_lineup() {
        let mut state = Court::default();
        let mut timeline = Timeline::default();
        let a = event(1, "lineup change (a,b,c,d,e)", "lineupchange", "A");
        let b = event(2, "lineup change (z,y,x,w,v)", "lineupchange", "B");
        timeline.observe(&board(3, "Substitution", "03:00"));
        for id in 4..108 {
            timeline.observe(&board(id, "Rebound", "02:50"));
        }
        let latest = snap(json!([
            event(108, "lineup change (b,c,d,e,f)", "lineupchange", "A"),
            b,
            a
        ]));
        timeline.publish(&mut state, &latest, None);
        assert_eq!(state.plays.len(), super::super::KEEP);
        assert_eq!(timeline.pending.len(), super::super::KEEP);
        assert!(state.lineups[0].is_some());
        assert!(state.lineups[1].is_none());
        assert_eq!(state.lineup_change_at, [None, Some((3, "03:00".into()))]);
    }

    #[test]
    fn unassigned_and_malformed_changes_replace_old_clock_and_clear_per_side() {
        let mut state = Court::default();
        let mut timeline = Timeline::default();
        let a = event(1, "lineup change (a,b,c,d,e)", "lineupchange", "A");
        let b = event(2, "lineup change (z,y,x,w,v)", "lineupchange", "B");
        let mut unknown = event(3, "sub", "substitution", "?");
        unknown["clock"] = json!("01:29");
        let mut malformed = event(4, "bad (a,b,c)", "lineupchange", "A");
        malformed["clock"] = json!("");
        timeline.publish(&mut state, &snap(json!([malformed, unknown, b, a])), None);
        assert_eq!(
            state.lineup_change_at,
            [Some((3, String::new())), Some((3, "01:29".into()))]
        );
        timeline.publish(&mut state, &snap(json!([a, b])), None);
        assert_eq!(state.lineup_change_at, [None, None]);
        state.period = Some(4);
        timeline.publish(&mut state, &snap(json!([a, b])), None);
        assert_eq!(state.lineups, [None, None]);
        assert_eq!(state.lineup_status, [LineupStatus::Rechecking; 2]);
        assert_eq!(state.lineup_change_at, [None, None]);
    }
}
