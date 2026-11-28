// Presentation state shared by the interactive replay and the live feeds.
use crate::domain::{Court, LineupStatus, LivePlay, Phase, Quotes, Team};
use crate::model;
use std::collections::VecDeque;

pub struct Player {
    pub name: String,
    pub arc: Option<[f64; 3]>,
    pub possessions: Option<i64>,
}

#[derive(Default)]
pub struct Rosters(pub [Option<[Player; 5]>; 2]);

impl Rosters {
    pub fn totals(&self, side: usize) -> Option<[i32; 3]> {
        let mut sum = [0.0; 3];
        for player in self.0.get(side)?.as_ref()? {
            for (total, value) in sum.iter_mut().zip(player.arc?) {
                *total += value;
            }
        }
        Some(sum.map(|n| (n * 100.0).round() as i32))
    }
    pub fn missing(&self, side: usize) -> String {
        self.0[side].as_ref().map_or_else(
            || "阵容待确认".into(),
            |players| {
                format!(
                    "评分资料 {}/5",
                    players.iter().filter(|p| p.arc.is_some()).count()
                )
            },
        )
    }
}

pub struct Game<'a> {
    pub teams: [Team; 2],
    pub local_time: String,
    pub court: &'a Court,
    pub quotes: &'a Quotes,
    pub rosters: &'a Rosters,
    pub arc: &'a str,
    pub playback: Option<&'a str>,
}

impl Game<'_> {
    pub fn missing_lineup(&self, side: usize, detail: bool) -> &'static str {
        match self.court.phase {
            Phase::Pregame => {
                return if detail {
                    "等待开赛名单"
                } else {
                    "待开赛"
                };
            }
            Phase::Postponed => return "比赛延期",
            Phase::Cancelled => return "比赛取消",
            _ => {}
        }
        if self.playback.is_some() {
            return "阵容待确认";
        }
        match (self.court.lineup_status[side], detail) {
            (LineupStatus::NotReported, true) => "Kalshi 明细暂无本队阵容记录",
            (LineupStatus::NotReported, false) => "未报阵容",
            (LineupStatus::ChangePending, true) => "Kalshi 已报阵容变动，等待完整五人",
            (LineupStatus::ChangePending, false) => "换人待核实",
            (LineupStatus::Rechecking, true) => "正在复核 Kalshi 最新阵容",
            (LineupStatus::Rechecking, false) => "阵容复核中",
            (LineupStatus::Unavailable, true) => "Kalshi 比赛明细暂缺",
            (LineupStatus::Unavailable, false) => "明细暂缺",
            (LineupStatus::Disconnected, true) => "Kalshi 连接中断，等待重试",
            (LineupStatus::Disconnected, false) => "连接中断",
            (_, true) => "正在读取 Kalshi 阵容",
            (_, false) => "正在读阵容",
        }
    }

    pub fn lineup_caption(&self, side: usize) -> String {
        let source = self.court.lineup_source[side].unwrap_or("Kalshi");
        match self.court.lineup_asof[side].as_deref() {
            Some(clock) => format!("{source} {clock}"),
            None => source.into(),
        }
    }

    pub fn ratings(&self, side: usize) -> Option<[i32; 3]> {
        self.rosters.totals(side)
    }
    pub fn quote(&self, side: usize) -> String {
        let q = self.quotes;
        let value = q.asks[side].map(|n| {
            let s = format!("{:.4}", f64::from(n) / 10_000.0);
            format!("{}¢", s.trim_end_matches('0').trim_end_matches('.'))
        });
        if !q.connected {
            return value.map_or_else(|| q.status.clone(), |v| format!("{v} · 断线"));
        }
        if !q.ready[side] {
            return value.map_or_else(|| "等待快照".into(), |v| format!("{v} · 待新快照"));
        }
        value.unwrap_or_else(|| "无卖单".into())
    }
}

impl From<model::Status> for Phase {
    fn from(s: model::Status) -> Self {
        match s {
            model::Status::Live => Self::Live,
            model::Status::Pregame => Self::Pregame,
            model::Status::Final => Self::Final,
        }
    }
}

pub fn draw_demo(f: &mut ratatui::Frame, demo: &model::Game, paused: bool, lineup: bool) {
    let phase: Phase = demo.fixture.status.into();
    let plays: VecDeque<_> = demo
        .plays
        .iter()
        .map(|p| LivePlay {
            period: p.period,
            clock: p.clock.into(),
            side: p.side,
            text: p.text.into(),
            kind: p.kind.into(),
            score: Some(p.score),
        })
        .collect();
    let board_status = match phase {
        Phase::Pregame => "待开赛",
        Phase::Final => "终场",
        _ => "在线",
    };
    let court = Court {
        phase,
        clock: demo.clock.clone(),
        period: Some(demo.period),
        score: Some(demo.score),
        plays,
        board_status: board_status.into(),
        board_ms: Some(demo.board_ms.into()),
        pbp_ms: Some(demo.pbp_ms.into()),
        ..Default::default()
    };
    let market = if phase == Phase::Final {
        "已收盘"
    } else if !demo.fixture.market {
        "待匹配"
    } else if demo.quote_connected {
        "在线"
    } else {
        "已断线"
    };
    let quotes = Quotes {
        asks: demo.quotes.map(|p| p.map(|v| u32::from(v) * 10_000)),
        ready: [true; 2],
        status: market.into(),
        connected: demo.quote_connected,
        ..Default::default()
    };
    let rosters = Rosters(demo.rosters.map(|r| {
        r.map(|ps| {
            ps.map(|p| Player {
                name: p.name.to_string(),
                arc: Some([p.net, p.offense, p.defense].map(|n| f64::from(n) / 100.0)),
                possessions: None,
            })
        })
    }));
    let playback = if demo.replay_finished() {
        if phase == Phase::Final {
            "已结束"
        } else {
            "片段结束 · R 重播"
        }
    } else if paused {
        "已暂停"
    } else {
        "播放中"
    };
    let g = Game {
        teams: [demo.fixture.away, demo.fixture.home],
        local_time: demo.fixture.local_time.into(),
        court: &court,
        quotes: &quotes,
        rosters: &rosters,
        arc: "近两季至 2024–25",
        playback: Some(playback),
    };
    crate::ui::draw_game(f, &g, lineup);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn totals_round_after_sum_and_require_all_five() {
        let mut r = Rosters([
            Some(std::array::from_fn(|_| Player {
                name: String::new(),
                arc: Some([0.004; 3]),
                possessions: None,
            })),
            None,
        ]);
        assert_eq!(r.totals(0), Some([2; 3]));
        r.0[0].as_mut().unwrap()[0].arc = None;
        assert_eq!(r.totals(0), None);
        assert_eq!(r.missing(0), "评分资料 4/5");
    }
}
