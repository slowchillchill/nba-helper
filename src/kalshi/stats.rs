use super::{KEEP, score::Stamp};
use crate::domain::{Athlete, LineupStatus, LivePlay};
use serde::Deserialize;
use std::collections::{HashSet, VecDeque};

#[derive(Deserialize)]
pub(super) struct Reply {
    pub pbp: Option<Periods>,
}

#[derive(Deserialize)]
pub(super) struct Periods {
    pub periods: Vec<Period>,
}

#[derive(Deserialize)]
pub(super) struct Period {
    period_number: u8,
    #[serde(default)]
    period_type: String,
    pub events: Vec<Event>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Event {
    attribution: String,
    description: String,
    clock: String,
    event_type: String,
    away_points: Option<u16>,
    home_points: Option<u16>,
    play_id: Option<String>,
    wall_clock: Option<i64>,
}

pub(super) fn period_number(number: u8, period_type: &str) -> u8 {
    if period_type.eq_ignore_ascii_case("overtime") {
        4u8.saturating_add(number)
    } else {
        number
    }
}

#[derive(Default)]
pub(super) struct Snapshot {
    pub period: Option<u8>,
    pub rows: VecDeque<Row>,
    pub lineups: [Option<[Athlete; 5]>; 2],
    pub lineup_status: [LineupStatus; 2],
    pub lineup_stamps: [Option<Stamp>; 2],
}

pub(super) struct Row {
    pub stamp: Stamp,
    pub play: LivePlay,
}

impl Reply {
    // Kalshi returns the *entire* currently authoritative snapshot, newest first within each period.
    // Rebuilding the visible tail handles silent corrections, deletions, and multiplicity for ID-less plays.
    pub(super) fn snapshot(self, team_ids: &[String; 2]) -> Snapshot {
        let mut snapshot = Snapshot::default();
        let Some(mut pbp) = self.pbp else {
            return snapshot;
        };
        if pbp.periods.iter().all(|p| p.events.is_empty()) {
            return snapshot;
        }
        snapshot.lineup_status.fill(LineupStatus::NotReported);
        pbp.periods
            .sort_by_key(|p| std::cmp::Reverse(period_number(p.period_number, &p.period_type)));
        let mut ids = HashSet::new();
        let mut latest_lineup = [false; 2];
        for p in pbp.periods {
            let number = period_number(p.period_number, &p.period_type);
            if !p.events.is_empty() {
                snapshot.period.get_or_insert(number);
            }
            for e in p.events {
                if let Some(id) = e.play_id.as_deref().filter(|v| !v.is_empty())
                    && !ids.insert(id.to_owned())
                {
                    continue;
                }
                let stamp = Stamp {
                    id: e.play_id,
                    ts: e.wall_clock,
                    period: number,
                    clock: e.clock,
                };
                let side = team_ids
                    .iter()
                    .position(|id| !id.is_empty() && *id == e.attribution);
                if matches!(e.event_type.as_str(), "lineupchange" | "substitution") {
                    if let Some(side) = side {
                        if !latest_lineup[side] {
                            snapshot.lineup_stamps[side] = Some(stamp.clone());
                            snapshot.lineup_status[side] = LineupStatus::ChangePending;
                            if e.event_type == "lineupchange" {
                                snapshot.lineups[side] = lineup(&e.description);
                                if snapshot.lineups[side].is_some() {
                                    snapshot.lineup_status[side] = LineupStatus::Confirmed;
                                }
                            }
                            latest_lineup[side] = true;
                        }
                    } else {
                        // Unknown attribution could refer to either team. Older evidence cannot resolve it.
                        for (side, observed) in latest_lineup.iter().enumerate() {
                            if !observed {
                                snapshot.lineup_stamps[side] = Some(stamp.clone());
                                snapshot.lineup_status[side] = LineupStatus::ChangePending;
                            }
                        }
                        latest_lineup = [true; 2];
                    }
                }
                if snapshot.rows.len() < KEEP && !e.description.is_empty() {
                    snapshot.rows.push_front(Row {
                        play: LivePlay {
                            period: number,
                            clock: stamp.clock.clone(),
                            side,
                            text: e.description,
                            kind: kind(&e.event_type).into(),
                            score: e.away_points.zip(e.home_points).map(|(a, h)| [a, h]),
                        },
                        stamp,
                    });
                }
                if snapshot.rows.len() == KEEP && latest_lineup == [true; 2] {
                    return snapshot;
                }
            }
        }
        snapshot
    }
}

fn lineup(description: &str) -> Option<[Athlete; 5]> {
    let (_, names) = description.rsplit_once('(')?;
    let names = names.trim().trim_end_matches('.').strip_suffix(')')?;
    let mut unique = HashSet::new();
    let mut players = Vec::with_capacity(5);
    for name in names.split(',').map(str::trim) {
        if name.is_empty() || !unique.insert(name.to_lowercase()) {
            return None;
        }
        players.push(Athlete {
            name: name.to_owned(),
            nba_id: None,
        });
    }
    players.try_into().ok()
}

fn kind(raw: &str) -> &'static str {
    match raw {
        "lineupchange" | "substitution" => "换人",
        "threepointmade" | "twopointmade" => "得分",
        "threepointmiss" | "twopointmiss" => "投失",
        "freethrowmade" | "freethrowmiss" => "罚球",
        "rebound" => "篮板",
        "turnover" => "失误",
        "teamtimeout" | "officialtimeout" | "challengetimeout" => "暂停",
        "opentip" | "jumpball" => "跳球",
        "endperiod" | "startperiod" => "节次",
        "review" => "回看",
        s if s.ends_with("foul") => "犯规",
        _ => "事件",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snap(events: serde_json::Value) -> Snapshot {
        let reply:Reply=serde_json::from_value(json!({"pbp":{"periods":[{"period_number":1,"period_type":"overtime","events":events}]}})).unwrap();
        reply.snapshot(&["A".into(), "B".into()])
    }

    #[test]
    fn latest_lineups_per_team_and_invalid_replacement() {
        let line = |who, names| json!({"attribution":who,"event_type":"lineupchange","description":format!("lineup change ({names})")});
        let good = line("B", "6, 7, 8, 9, 10");
        let snapshot = snap(json!([
            line("A", "1, 2, 2, 4, 5"),
            good,
            line("A", "1, 2, 3, 4, 5")
        ]));
        assert!(snapshot.lineups[0].is_none());
        assert_eq!(snapshot.lineups[1].as_ref().unwrap()[4].name, "10");
        assert_eq!(
            snapshot.lineup_status,
            [LineupStatus::ChangePending, LineupStatus::Confirmed]
        );
        assert_eq!(snapshot.rows[0].play.period, 5);
    }

    #[test]
    fn received_plays_without_lineups_are_distinct_from_loading_or_a_partial_team_list() {
        let plays =
            snap(json!([{"event_type":"freethrowmade","attribution":"B","description":"FT"}]));
        assert_eq!(plays.lineup_status, [LineupStatus::NotReported; 2]);
        assert_eq!(snap(json!([])).lineup_status, [LineupStatus::Loading; 2]);
        let one = snap(
            json!([{"event_type":"lineupchange","attribution":"A","description":"Five (a,b,c,d,e)"}]),
        );
        assert_eq!(
            one.lineup_status,
            [LineupStatus::Confirmed, LineupStatus::NotReported]
        );
    }

    #[test]
    fn lineup_lookup_extends_beyond_the_visible_play_limit() {
        let mut events = vec![json!({"event_type":"rebound","description":"Rebound"}); KEEP + 1];
        for side in ["A", "B"] {
            events.push(json!({
                "event_type": "lineupchange", "attribution": side,
                "description": "Lineup change (a,b,c,d,e)"
            }));
        }
        let snapshot = snap(json!(events));
        assert_eq!(snapshot.rows.len(), KEEP);
        assert!(snapshot.rows.iter().all(|row| row.play.kind == "篮板"));
        assert_eq!(snapshot.lineup_status, [LineupStatus::Confirmed; 2]);
        assert!(snapshot.lineups.iter().all(Option::is_some));
    }

    #[test]
    fn authoritative_snapshot_preserves_identical_plays_without_ids() {
        let play =
            json!({"event_type":"freethrowmade","clock":"0:07","description":"FT","wall_clock":4});
        let id_play = |text| json!({"play_id":"txodds:10","description":text,"clock":"0:07"});
        let snapshot = snap(json!([id_play("corrected"), id_play("older"), play, play]));
        assert_eq!(
            snapshot
                .rows
                .iter()
                .map(|r| r.play.text.as_str())
                .collect::<Vec<_>>(),
            ["FT", "FT", "corrected"]
        );
    }
}
