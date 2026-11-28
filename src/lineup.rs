//! Supplement only missing Kalshi lineups. Score, clock and play history always come from Kalshi.
mod espn;
mod nba;

use crate::domain::{Athlete, Court, LineupStatus, Match, Phase};
use anyhow::Result;
use reqwest::Client;
use std::time::{Duration, Instant};
use tokio::{sync::watch, task::JoinSet, time::MissedTickBehavior};

#[derive(Debug, Clone)]
pub(super) struct Sample {
    pub period: u8,
    pub clock: Option<f32>,
    pub phase: Phase,
    pub sides: [Option<[Athlete; 5]>; 2],
}

fn seconds(clock: &str) -> Option<f32> {
    let value = if let Some((m, s)) = clock.split_once(':') {
        let minutes: u8 = m.trim().parse().ok()?;
        let seconds: f32 = s.parse().ok()?;
        if !(0.0..60.0).contains(&seconds) {
            return None;
        }
        f32::from(minutes) * 60.0 + seconds
    } else {
        clock.trim().parse().ok()?
    };
    (value.is_finite() && (0.0..=720.).contains(&value)).then_some(value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Nba,
    Espn,
}
impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Nba => "NBA",
            Self::Espn => "ESPN",
        }
    }
    fn index(self) -> usize {
        match self {
            Self::Nba => 0,
            Self::Espn => 1,
        }
    }
    async fn discover(self, client: &Client, game: &Match) -> Result<String> {
        match self {
            Self::Nba => nba::discover(client, game).await,
            Self::Espn => espn::discover(client, game).await,
        }
    }
    async fn fetch(self, client: &Client, id: &str, game: &Match) -> Result<Sample> {
        match self {
            Self::Nba => nba::fetch(client, id, game).await,
            Self::Espn => espn::fetch(client, id, game).await,
        }
    }
}

struct Feed {
    id: Option<String>,
    sample: Option<(Instant, Sample)>,
    next: Instant,
    in_flight: bool,
    attempted: bool,
}

impl Feed {
    fn new(now: Instant) -> Self {
        Self {
            id: None,
            sample: None,
            next: now,
            in_flight: false,
            attempted: false,
        }
    }
    fn aligned(&self, court: &Court, now: Instant) -> Option<&Sample> {
        let (at, sample) = self.sample.as_ref()?;
        if court.phase == Phase::Final && sample.phase == Phase::Final {
            if court.period.is_some_and(|n| n != sample.period) {
                return None;
            }
            return Some(sample);
        }
        if court.phase != Phase::Live
            || sample.phase != Phase::Live
            || court.period != Some(sample.period)
            || now.saturating_duration_since(*at) > Duration::from_secs(15)
        {
            return None;
        }
        // Publishers can be several plays apart, especially across a period change.
        // Keep the feed clock visible for every lineup that passes the alignment check.
        let delta = sample.clock? - seconds(&court.clock)?;
        (-5.0..=12.0).contains(&delta).then_some(sample)
    }
    fn lineup(&self, side: usize, court: &Court, now: Instant) -> Option<(&Sample, &[Athlete; 5])> {
        let sample = self.aligned(court, now)?;
        if sample.phase == Phase::Live
            && let Some((period, clock)) = &court.lineup_change_at[side]
        {
            // Both feeds can publish different fives during the same stopped second.
            // Only a later game instant proves this sample followed the reported change.
            if *period == 0 || sample.period < *period {
                return None;
            }
            if sample.period == *period && sample.clock? >= seconds(clock)? {
                return None;
            }
        }
        Some((sample, sample.sides[side].as_ref()?))
    }
    fn complete_final(&self, court: &Court) -> bool {
        self.sample.as_ref().is_some_and(|(_, s)| {
            s.phase == Phase::Final
                && court.phase == Phase::Final
                && court.period.is_none_or(|n| n == s.period)
                && (0..2).all(|side| court.lineups[side].is_some() || s.sides[side].is_some())
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Extra {
    players: [Athlete; 5],
    source: &'static str,
    asof: String,
}

fn stamp(s: &Sample) -> String {
    let period = if s.period > 4 {
        format!("OT{}", s.period - 4)
    } else {
        format!("Q{}", s.period)
    };
    match s.clock {
        Some(v) if v.is_finite() && v >= 0.0 => {
            let tenths = (v * 10.).round() as u32;
            let m = tenths / 600;
            let sec = (tenths / 10) % 60;
            if tenths.is_multiple_of(10) {
                format!("{period} {m}:{sec:02}")
            } else {
                format!("{period} {m}:{sec:02}.{}", tenths % 10)
            }
        }
        _ => period,
    }
}

fn supplement(court: &Court, feeds: &[Feed; 2], now: Instant) -> [Option<Extra>; 2] {
    std::array::from_fn(|side| {
        if court.lineups[side].is_some() {
            return None;
        }
        [Provider::Nba, Provider::Espn].into_iter().find_map(|p| {
            let (sample, players) = feeds[p.index()].lineup(side, court, now)?;
            Some(Extra {
                players: players.clone(),
                source: p.name(),
                asof: stamp(sample),
            })
        })
    })
}

struct Reply {
    provider: Provider,
    id: Option<String>,
    sample: Option<Sample>,
}
async fn load(provider: Provider, client: Client, game: Match, cached_id: Option<String>) -> Reply {
    let id = match cached_id {
        Some(id) => Some(id),
        None => provider.discover(&client, &game).await.ok(),
    };
    let sample = match &id {
        Some(id) => provider.fetch(&client, id, &game).await.ok(),
        None => None,
    };
    Reply {
        provider,
        id,
        sample,
    }
}

pub async fn follow(
    client: Client,
    game: Match,
    mut kalshi: watch::Receiver<Court>,
    tx: watch::Sender<Court>,
) {
    let now = Instant::now();
    let mut feeds = [Feed::new(now), Feed::new(now)];
    let mut jobs = JoinSet::<Reply>::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut first_missing = None;
    let mut applied = [None, None];
    let mut raw = kalshi.borrow_and_update().clone();
    let mut changed = true;
    loop {
        let now = Instant::now();
        let extras = supplement(&raw, &feeds, now);
        if changed || applied != extras {
            let mut merged = raw.clone();
            for (side, extra) in extras.iter().enumerate() {
                if let Some(extra) = extra {
                    merged.lineups[side] = Some(extra.players.clone());
                    merged.lineup_status[side] = LineupStatus::Confirmed;
                    merged.lineup_source[side] = Some(extra.source);
                    merged.lineup_asof[side] = Some(extra.asof.clone());
                }
            }
            tx.send_replace(merged);
            applied = extras;
        }
        let need = raw.lineups.iter().any(Option::is_none)
            && (raw.phase == Phase::Live
                || (raw.phase == Phase::Final
                    && (0..2).any(|side| raw.lineups[side].is_none() && applied[side].is_none())));
        if need {
            let since = *first_missing.get_or_insert(now);
            let nba = &feeds[0];
            let confirmed_missing = raw.pbp_ms.is_some();
            let ready = confirmed_missing || now - since >= Duration::from_secs(2);
            let need_espn = (0..2)
                .any(|side| raw.lineups[side].is_none() && nba.lineup(side, &raw, now).is_none());
            let espn_due = need_espn && (nba.attempted || now - since >= Duration::from_secs(3));
            for p in [Provider::Nba, Provider::Espn] {
                let f = &mut feeds[p.index()];
                if !ready
                    || (p == Provider::Espn && !espn_due)
                    || f.in_flight
                    || now < f.next
                    || f.complete_final(&raw)
                {
                    continue;
                }
                f.in_flight = true;
                jobs.spawn(load(p, client.clone(), game.clone(), f.id.clone()));
            }
        } else {
            first_missing = None
        }
        changed = false;
        tokio::select! {
            _=tx.closed()=>return,
            updated=kalshi.changed()=>{
                if updated.is_err(){return}
                raw.clone_from(&kalshi.borrow_and_update());
                changed=true;
            }
            reply=jobs.join_next(),if !jobs.is_empty()=>{
                let Some(Ok(reply))=reply else {continue};
                let f=&mut feeds[reply.provider.index()];
                f.in_flight=false;
                f.attempted=true;
                f.id=reply.id;
                let received=Instant::now();
                let wait=match reply.sample {
                    Some(s)=>{
                        let final_partial=s.phase==Phase::Final && s.sides.iter().any(Option::is_none);
                        f.sample=Some((received,s));
                        if final_partial {30} else {4}
                    }
                    None=>{
                        f.sample=None;
                        match reply.provider {Provider::Nba=>90,Provider::Espn=>12}
                    }
                };
                f.next=received+Duration::from_secs(wait);
            }
            _=tick.tick(),if need=>{}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn five(name: &str) -> [Athlete; 5] {
        std::array::from_fn(|i| Athlete {
            name: format!("{name}{i}"),
            nba_id: None,
        })
    }
    fn feed(source: &str, elapsed: u64) -> Feed {
        let now = Instant::now();
        let mut f = Feed::new(now);
        f.sample = Some((
            now - Duration::from_secs(elapsed),
            Sample {
                phase: Phase::Live,
                period: 4,
                clock: Some(36.2),
                sides: [Some(five(source)), Some(five(source))],
            },
        ));
        f
    }
    #[test]
    fn prefers_sources_per_side_and_rejects_stale_cross_period_or_future_lineups() {
        let mut court = Court {
            phase: Phase::Live,
            period: Some(4),
            clock: "0:36".into(),
            ..Court::default()
        };
        let now = Instant::now();
        let mut feeds = [feed("official", 0), feed("backup", 0)];
        feeds[0].sample.as_mut().unwrap().1.sides[1] = None;
        let both = supplement(&court, &feeds, now);
        assert_eq!(both[0].as_ref().unwrap().source, "NBA");
        assert_eq!(both[1].as_ref().unwrap().asof, "Q4 0:36.2");
        assert_eq!(both[1].as_ref().unwrap().source, "ESPN");
        court.lineups[1] = Some(five("Kalshi"));
        assert!(supplement(&court, &feeds, now)[1].is_none());
        court.period = Some(3);
        assert_eq!(supplement(&court, &feeds, now), [None, None]);
        court.period = Some(4);
        court.clock = "0:56".into();
        assert_eq!(supplement(&court, &feeds, now), [None, None]);
        court.clock = "0:36".into();
        assert_eq!(
            supplement(&court, &feeds, now + Duration::from_secs(17)),
            [None, None]
        );
    }

    #[test]
    fn pending_substitution_requires_evidence_after_the_stopped_clock_for_its_team() {
        let mut court = Court {
            phase: Phase::Live,
            period: Some(4),
            clock: "0:36".into(),
            lineup_change_at: [Some((4, "0:36.2".into())), None],
            ..Court::default()
        };
        let now = Instant::now();
        let mut feeds = [feed("official", 0), feed("backup", 0)];
        assert!(supplement(&court, &feeds, now)[0].is_none());
        assert_eq!(
            supplement(&court, &feeds, now)[1].as_ref().unwrap().source,
            "NBA"
        );
        feeds[1].sample.as_mut().unwrap().1.clock = Some(35.9);
        assert_eq!(
            supplement(&court, &feeds, now)[0].as_ref().unwrap().source,
            "ESPN"
        );
        court.lineup_change_at[0] = Some((4, String::new()));
        assert!(supplement(&court, &feeds, now)[0].is_none());
        court.lineup_change_at[0] = Some((3, String::new()));
        assert!(supplement(&court, &feeds, now)[0].is_some());
    }
}
