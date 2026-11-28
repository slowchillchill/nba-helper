use chrono::{DateTime, Utc};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Team {
    pub code: &'static str,
    pub name: &'static str,
}

// Competition feeds use both NBA and vendor abbreviations.
const TEAMS: &[(&str, &str, &str)] = &[
    ("ATL", "老鹰", "Atlanta Hawks|Atlanta|Hawks"),
    ("BOS", "凯尔特人", "Boston Celtics|Boston|Celtics"),
    ("BKN", "篮网", "Brooklyn Nets|Brooklyn|Nets|BRK"),
    ("CHA", "黄蜂", "Charlotte Hornets|Charlotte|Hornets|CHO"),
    ("CHI", "公牛", "Chicago Bulls|Chicago|Bulls"),
    (
        "CLE",
        "骑士",
        "Cleveland Cavaliers|Cleveland|Cavaliers|Cavs",
    ),
    ("DAL", "独行侠", "Dallas Mavericks|Dallas|Mavericks|Mavs"),
    ("DEN", "掘金", "Denver Nuggets|Denver|Nuggets"),
    ("DET", "活塞", "Detroit Pistons|Detroit|Pistons"),
    (
        "GSW",
        "勇士",
        "Golden State Warriors|Golden State|Warriors|GS",
    ),
    ("HOU", "火箭", "Houston Rockets|Houston|Rockets"),
    ("IND", "步行者", "Indiana Pacers|Indiana|Pacers"),
    ("LAC", "快船", "LA Clippers|Los Angeles Clippers|Clippers"),
    ("LAL", "湖人", "LA Lakers|Los Angeles Lakers|Lakers"),
    ("MEM", "灰熊", "Memphis Grizzlies|Memphis|Grizzlies"),
    ("MIA", "热火", "Miami Heat|Miami|Heat"),
    ("MIL", "雄鹿", "Milwaukee Bucks|Milwaukee|Bucks"),
    (
        "MIN",
        "森林狼",
        "Minnesota Timberwolves|Minnesota|Timberwolves|Wolves",
    ),
    (
        "NOP",
        "鹈鹕",
        "New Orleans Pelicans|New Orleans|Pelicans|NO",
    ),
    ("NYK", "尼克斯", "New York Knicks|New York|Knicks|NY"),
    ("OKC", "雷霆", "Oklahoma City Thunder|Oklahoma City|Thunder"),
    ("ORL", "魔术", "Orlando Magic|Orlando|Magic"),
    (
        "PHI",
        "76人",
        "Philadelphia 76ers|Philadelphia|76ers|Sixers",
    ),
    ("PHX", "太阳", "Phoenix Suns|Phoenix|Suns|PHO"),
    (
        "POR",
        "开拓者",
        "Portland Trail Blazers|Portland Trailblazers|Portland|Trail Blazers|Blazers",
    ),
    ("SAC", "国王", "Sacramento Kings|Sacramento|Kings"),
    ("SAS", "马刺", "San Antonio Spurs|San Antonio|Spurs|SA"),
    ("TOR", "猛龙", "Toronto Raptors|Toronto|Raptors"),
    ("UTA", "爵士", "Utah Jazz|Utah|Jazz|UTAH"),
    ("WAS", "奇才", "Washington Wizards|Washington|Wizards|WSH"),
];

pub fn team(value: &str) -> Option<Team> {
    let value = value.trim();
    TEAMS.iter().find_map(|&(code, name, aliases)| {
        (code.eq_ignore_ascii_case(value)
            || name == value
            || aliases
                .split('|')
                .any(|alias| alias.eq_ignore_ascii_case(value)))
        .then_some(Team { code, name })
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Phase {
    Pregame,
    Live,
    Final,
    Postponed,
    Cancelled,
    #[default]
    Unknown,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pregame => "赛前",
            Self::Live => "进行中",
            Self::Final => "已结束",
            Self::Postponed => "延期",
            Self::Cancelled => "取消",
            Self::Unknown => "状态待确认",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Match {
    pub id: String,
    pub start: DateTime<Utc>,
    pub away: Team,
    pub home: Team,
    pub phase: Phase,
    pub board_available: bool,
    pub team_ids: [String; 2],
    pub ticker: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Athlete {
    pub name: String,
    pub nba_id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LivePlay {
    pub period: u8,
    pub clock: String,
    pub side: Option<usize>,
    pub text: String,
    pub kind: String,
    pub score: Option<[u16; 2]>,
}

// Timestamps are retained only for opt-in diagnostics. Source tasks never
// wait for a terminal frame, even when a reader stops consuming output.
#[derive(Clone, Debug)]
pub struct Delivery {
    pub revision: u64,
    pub recent: Option<VecDeque<std::time::Instant>>,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            revision: 0,
            recent: std::env::var_os("NBA_HELPER_METRICS").map(|_| VecDeque::with_capacity(128)),
        }
    }
}

impl Delivery {
    pub fn record(&mut self, arrival: std::time::Instant) {
        self.revision += 1;
        if let Some(recent) = &mut self.recent {
            if recent.len() == 128 {
                recent.pop_front();
            }
            recent.push_back(arrival);
        }
    }
}

pub fn period_label(p: u8) -> String {
    match p {
        0 => "—".into(),
        1..=4 => format!("Q{p}"),
        _ => format!("OT{}", p - 4),
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineupStatus {
    #[default]
    Loading,
    NotReported,
    Confirmed,
    ChangePending,
    Rechecking,
    Unavailable,
    Disconnected,
}

#[derive(Clone, Debug, Default)]
pub struct Court {
    pub phase: Phase,
    pub period: Option<u8>,
    pub clock: String,
    pub score: Option<[u16; 2]>,
    pub plays: VecDeque<LivePlay>,
    pub lineups: [Option<[Athlete; 5]>; 2],
    pub lineup_status: [LineupStatus; 2],
    /// Latest unresolved substitution for each side (period and remaining game clock).
    pub lineup_change_at: [Option<(u8, String)>; 2],
    pub lineup_source: [Option<&'static str>; 2],
    pub lineup_asof: [Option<String>; 2],
    pub board_ms: Option<u64>,
    pub pbp_ms: Option<u64>,
    pub board_status: String,
    pub pbp_status: String,
    pub source_time: Option<String>,
    pub received: Option<DateTime<Utc>>,
    pub bytes: u64,
    pub reconnects: u64,
    pub arrival: Option<std::time::Instant>,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, Default)]
pub struct Quotes {
    pub asks: [Option<u32>; 2],
    pub ready: [bool; 2],
    pub status: String,
    pub connected: bool,
    pub received: Option<DateTime<Utc>>,
    pub reconnects: u64,
    pub arrival: Option<std::time::Instant>,
    pub delivery: Delivery,
    pub bytes: u64,
}
