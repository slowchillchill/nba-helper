//! Deterministic, offline excerpts. Fixtures, plays, prices and network timings are simulated.
//! Player ARC data: LUMA Basketball Research, ARC v3.1, two seasons ending 2024–25.
//! https://github.com/lumahoops/NBA/tree/main/arc/v3.1 (CC BY 4.0).

use std::collections::VecDeque;

pub const DAYS: [&str; 3] = ["2026-11-26", "2026-11-27", "2026-11-28"];
const PLAY_INTERVAL_MS: u64 = 4_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Live,
    Pregame,
    Final,
}

pub use crate::domain::Team;

const fn team(code: &'static str, name: &'static str) -> Team {
    Team { code, name }
}

const OKC: Team = team("OKC", "雷霆");
const HOU: Team = team("HOU", "火箭");
const DAL: Team = team("DAL", "独行侠");
const PHX: Team = team("PHX", "太阳");
const BOS: Team = team("BOS", "凯尔特人");
const NYK: Team = team("NYK", "尼克斯");
const GSW: Team = team("GSW", "勇士");
const LAL: Team = team("LAL", "湖人");

#[derive(Clone, Copy, Debug)]
pub struct Fixture {
    pub local_time: &'static str,
    pub away: Team,
    pub home: Team,
    pub status: Status,
    pub market: bool,
}

const fn fixture(
    local_time: &'static str,
    away: Team,
    home: Team,
    status: Status,
    market: bool,
) -> Fixture {
    Fixture {
        local_time,
        away,
        home,
        status,
        market,
    }
}

pub fn schedule(day: usize) -> &'static [Fixture] {
    use Status::*;
    const PREVIOUS: &[Fixture] = &[fixture("08:00", BOS, NYK, Final, true)];
    const TODAY: &[Fixture] = &[
        fixture("09:00", OKC, HOU, Live, true),
        fixture("09:30", DAL, PHX, Live, true),
        fixture("11:00", BOS, NYK, Pregame, true),
        fixture("07:00", GSW, LAL, Final, true),
    ];
    const NEXT: &[Fixture] = &[
        fixture("07:30", HOU, OKC, Pregame, false),
        fixture("09:30", NYK, BOS, Pregame, true),
    ];
    [PREVIOUS, TODAY, NEXT].get(day).copied().unwrap_or(&[])
}

#[derive(Clone, Copy, Debug)]
pub struct Player {
    pub name: &'static str,
    pub net: i16,
    pub offense: i16,
    pub defense: i16,
}

const fn player(name: &'static str, net: i16, offense: i16, defense: i16) -> Player {
    Player {
        name,
        net,
        offense,
        defense,
    }
}

const EASON: Player = player("伊森", 245, 92, 154);
const CARUSO: Player = player("卡鲁索", 277, -46, 323);
const OKC_FIVE: [Player; 5] = [
    player("亚历山大", 1238, 1009, 229),
    player("多尔特", -167, -147, -20),
    player("华莱士", -202, -233, 31),
    player("霍姆格伦", 188, 127, 61),
    player("哈尔滕施泰因", 212, 68, 144),
];
const HOU_FIVE: [Player; 5] = [
    player("杜兰特", 511, 440, 72),
    player("阿门·汤普森", 274, 95, 179),
    player("小贾巴里·史密斯", -155, -163, 8),
    player("申京", 390, 198, 192),
    player("亚当斯", 44, 13, 31),
];
const PHX_FIVE: [Player; 5] = [
    player("布克", 169, 377, -208),
    player("格雷森·阿伦", -24, 174, -198),
    player("迪龙·布鲁克斯", -142, -144, 2),
    player("罗伊斯·奥尼尔", 12, -84, 96),
    player("马克·威廉姆斯", -16, 91, -107),
];
const BOS_FIVE: [Player; 5] = [
    player("塔图姆", 437, 323, 114),
    player("杰伦·布朗", 68, 190, -122),
    player("怀特", 279, 157, 122),
    player("普里查德", 111, 237, -126),
    player("豪瑟", 51, 134, -83),
];
const NYK_FIVE: [Player; 5] = [
    player("布伦森", 421, 554, -134),
    player("阿奴诺比", 339, 21, 318),
    player("哈特", -27, -4, -22),
    player("布里奇斯", 78, -23, 100),
    player("唐斯", 344, 408, -64),
];

fn lineup(team: Team) -> Option<[Player; 5]> {
    match team.code {
        "OKC" => Some(OKC_FIVE),
        "HOU" => Some(HOU_FIVE),
        "PHX" => Some(PHX_FIVE),
        "BOS" => Some(BOS_FIVE),
        "NYK" => Some(NYK_FIVE),
        _ => None,
    }
}

pub struct Play {
    pub period: u8,
    pub clock: &'static str,
    pub side: Option<usize>,
    pub text: &'static str,
    pub score: [u16; 2],
    pub kind: &'static str,
}

#[derive(Clone, Copy)]
struct Action {
    clock: &'static str,
    side: usize,
    kind: &'static str,
    text: &'static str,
    points: u16,
    substitution: Option<(usize, Player)>,
}

const fn action(
    clock: &'static str,
    side: usize,
    kind: &'static str,
    text: &'static str,
    points: u16,
) -> Action {
    Action {
        clock,
        side,
        kind,
        text,
        points,
        substitution: None,
    }
}

const fn substitution(
    clock: &'static str,
    side: usize,
    text: &'static str,
    slot: usize,
    player: Player,
) -> Action {
    Action {
        substitution: Some((slot, player)),
        ..action(clock, side, "换人", text, 0)
    }
}

const OKC_HISTORY: &[Action] = &[
    action("09:31", 1, "投篮", "杜兰特底角三分偏出", 0),
    action("09:29", 0, "篮板", "霍姆格伦收下防守篮板", 0),
    action("09:19", 0, "得分", "亚历山大突破上篮命中", 2),
    action("09:05", 1, "得分", "申京背身转体，篮下勾手命中", 2),
    action("08:55", 0, "得分", "多尔特接球切入，反手上篮命中", 2),
    action("08:49", 1, "得分", "杜兰特肘区跳投命中", 2),
    action("08:42", 0, "得分", "亚历山大借掩护，中距离跳投命中", 2),
    action("08:42", 1, "暂停", "火箭请求暂停", 0),
];
const OKC_CLIP: &[Action] = &[
    substitution("08:42", 1, "伊森上场，换下亚当斯", 4, EASON),
    action("08:30", 1, "得分", "杜兰特接申京分球，命中三分", 3),
    action("08:18", 0, "投篮", "亚历山大急停跳投偏出", 0),
    action("08:16", 1, "篮板", "伊森抢到防守篮板", 0),
    action("08:07", 1, "得分", "阿门·汤普森快攻上篮命中", 2),
    action("08:07", 0, "暂停", "雷霆请求暂停", 0),
    substitution("08:07", 0, "卡鲁索上场，换下华莱士", 2, CARUSO),
    action("07:53", 0, "得分", "霍姆格伦在篮下接球扣篮", 2),
    action("07:38", 1, "失误", "传球出界，球权转换", 0),
    action("07:26", 0, "得分", "卡鲁索底角三分命中", 3),
];
const PHX_HISTORY: &[Action] = &[
    action("10:35", 1, "得分", "布克强侧突破抛投命中", 2),
    action("10:23", 0, "得分", "独行侠快攻上篮命中", 2),
    action("10:10", 1, "投篮", "布鲁克斯三分出手偏出", 0),
    action("10:08", 0, "篮板", "独行侠抢下后场篮板", 0),
    action("10:04", 0, "暂停", "独行侠请求暂停", 0),
];
const PHX_CLIP: &[Action] = &[
    action("09:54", 0, "失误", "运球失误，太阳获得球权", 0),
    action("09:39", 1, "得分", "布克突破后仰跳投命中", 2),
    action("09:26", 0, "得分", "独行侠左翼三分命中", 3),
    action("09:12", 1, "投篮", "布克高位急停跳投偏出", 0),
    action("09:10", 0, "篮板", "独行侠收下防守篮板", 0),
    action("08:58", 0, "得分", "独行侠转换进攻上篮命中", 2),
    action("08:58", 1, "暂停", "太阳请求暂停", 0),
];
const OPENING: &[Action] = &[
    action("12:00", 1, "跳球", "开场跳球，主队取得球权", 0),
    action("11:43", 1, "得分", "主队借掩护突破上篮命中", 2),
    action("11:29", 0, "得分", "客队底角三分命中", 3),
    action("11:13", 1, "失误", "主队传球出界", 0),
    action("10:58", 0, "投篮", "客队后仰跳投偏出", 0),
    action("10:56", 1, "篮板", "主队抢下后场篮板", 0),
];
const CLOSING: &[Action] = &[
    action("00:28", 1, "得分", "主队左翼三分命中", 3),
    action("00:14", 0, "得分", "客队突破后上篮得分", 2),
    action("00:08", 0, "犯规", "客队战术犯规", 0),
    action("00:08", 1, "得分", "主队第一罚命中", 1),
    action("00:08", 1, "得分", "主队第二罚命中", 1),
    action("00:01", 0, "投篮", "客队压哨三分偏出", 0),
];

pub struct Game {
    pub fixture: Fixture,
    pub period: u8,
    pub clock: String,
    pub score: [u16; 2],
    pub quotes: [Option<u8>; 2],
    pub quote_connected: bool,
    pub rosters: [Option<[Player; 5]>; 2],
    pub plays: VecDeque<Play>,
    pub pbp_ms: u16,
    pub board_ms: u16,
    pub elapsed_ms: u64,
    clip: &'static [Action],
    next_index: usize,
    first_play_ms: u64,
}

impl Game {
    pub fn new(fixture: Fixture) -> Self {
        let (history, clip, score, period) = match fixture.status {
            Status::Pregame => (&[][..], OPENING, [0, 0], 0),
            Status::Final => (CLOSING, &[][..], [102, 104], 4),
            Status::Live if fixture.away.code == "OKC" => (OKC_HISTORY, OKC_CLIP, [72, 72], 3),
            Status::Live => (PHX_HISTORY, PHX_CLIP, [55, 63], 3),
        };
        let mut game = Self {
            fixture,
            period,
            clock: String::new(),
            score,
            quotes: [None; 2],
            quote_connected: false,
            rosters: [None; 2],
            plays: VecDeque::with_capacity(100),
            pbp_ms: 146,
            board_ms: 82,
            elapsed_ms: 0,
            clip,
            next_index: 0,
            first_play_ms: if fixture.status == Status::Pregame {
                20_000
            } else {
                PLAY_INTERVAL_MS
            },
        };
        if fixture.status == Status::Live {
            game.rosters = [lineup(fixture.away), lineup(fixture.home)];
        }
        for &event in history {
            game.record(event);
        }
        if fixture.status == Status::Final {
            game.clock = "00:00".into();
            game.plays.push_back(Play {
                period: 4,
                clock: "00:00",
                side: None,
                text: "比赛结束",
                score: game.score,
                kind: "终场",
            });
        }
        game.update_quotes();
        game
    }

    #[cfg(test)]
    pub fn ratings(&self, side: usize) -> Option<[i16; 3]> {
        self.rosters.get(side)?.as_ref().map(|five| {
            five.iter().fold([0; 3], |mut sum, p| {
                sum[0] += p.net;
                sum[1] += p.offense;
                sum[2] += p.defense;
                sum
            })
        })
    }

    pub fn replay_finished(&self) -> bool {
        self.next_index == self.clip.len()
    }

    pub fn next_play(&mut self) {
        if !self.replay_finished() {
            let next_time = self.first_play_ms + self.next_index as u64 * PLAY_INTERVAL_MS;
            self.advance(next_time.saturating_sub(self.elapsed_ms));
        }
    }

    pub fn advance(&mut self, delta_ms: u64) -> bool {
        if self.replay_finished() {
            return false;
        }
        let before = (
            self.quotes,
            self.quote_connected,
            self.board_ms,
            self.next_index,
        );
        self.elapsed_ms = self
            .elapsed_ms
            .saturating_add(delta_ms)
            .min(self.first_play_ms + (self.clip.len() as u64 - 1) * PLAY_INTERVAL_MS);
        let due = self
            .elapsed_ms
            .checked_sub(self.first_play_ms)
            .map_or(0, |since_first| {
                (1 + since_first / PLAY_INTERVAL_MS) as usize
            });
        while self.next_index < due {
            if self.fixture.status == Status::Pregame {
                self.fixture.status = Status::Live;
                self.period = 1;
                self.rosters = [lineup(self.fixture.away), lineup(self.fixture.home)];
            }
            self.record(self.clip[self.next_index]);
            self.next_index += 1;
            self.pbp_ms = [157, 114, 168, 139][self.next_index % 4];
        }
        self.board_ms = [82, 76, 93, 81, 88][(self.elapsed_ms / 1_000 % 5) as usize];
        self.update_quotes();
        before
            != (
                self.quotes,
                self.quote_connected,
                self.board_ms,
                self.next_index,
            )
    }

    fn record(&mut self, event: Action) {
        self.clock.clear();
        self.clock.push_str(event.clock);
        self.score[event.side] += event.points;
        if let Some((slot, incoming)) = event.substitution
            && let Some(lineup) = &mut self.rosters[event.side]
        {
            lineup[slot] = incoming;
        }
        if self.plays.len() == 100 {
            self.plays.pop_front();
        }
        self.plays.push_back(Play {
            period: self.period,
            clock: event.clock,
            side: Some(event.side),
            score: self.score,
            kind: event.kind,
            text: event.text,
        });
    }

    fn update_quotes(&mut self) {
        if self.fixture.status == Status::Final || !self.fixture.market {
            return;
        }
        // Hold the last known book during the scripted disconnect.
        self.quote_connected = !(20_900..23_000).contains(&self.elapsed_ms);
        let book_time = if self.quote_connected {
            self.elapsed_ms
        } else {
            20_899
        };
        let (away, home) = match self.fixture.away.code {
            "DAL" => (24, 77),
            "OKC" => (55, 46),
            _ => (48, 53),
        };
        let (away_move, home_move) = match book_time % 4_000 {
            0..400 => (0, 0),
            400..850 => (1, 0),
            850..1_530 => (1, -1),
            1_530..2_000 => (2, -1),
            2_000..2_850 => (2, -2),
            2_850..3_250 => (2, -1),
            3_250..3_650 => (1, -1),
            _ => (1, 0),
        };
        self.quotes = [
            Some((away + away_move) as u8),
            Some((home + home_move) as u8),
        ];
        if (13_250..14_500).contains(&book_time) {
            self.quotes[1] = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_quotes_then_substitution() {
        let mut game = Game::new(schedule(1)[0]);
        assert_eq!(game.ratings(0), Some([1269, 824, 445]));
        assert_eq!(game.ratings(1), Some([1064, 583, 482]));
        assert_eq!(game.score, [78, 76]);
        let count = game.plays.len();
        assert!(!game.advance(180));
        assert!(game.advance(220));
        assert_eq!(game.quotes, [Some(56), Some(46)]);
        assert_eq!(game.plays.len(), count);
        game.next_play();
        assert_eq!(game.elapsed_ms, 4_000);
        assert_eq!(game.plays.back().unwrap().kind, "换人");
        assert_eq!(game.score, [78, 76]);
        assert_eq!(game.ratings(1), Some([1265, 662, 605]));
    }

    #[test]
    fn missing_five_and_unlisted_market() {
        let mut partial = Game::new(schedule(1)[1]);
        assert_eq!(partial.ratings(0), None);
        assert!(partial.ratings(1).is_some());
        partial.advance(13_300);
        assert_eq!(partial.quotes[1], None);
        partial.advance(8_000);
        assert!(!partial.quote_connected);
        partial.advance(2_000);
        assert!(partial.quote_connected);
        let mut waiting = Game::new(schedule(2)[0]);
        assert_eq!(waiting.quotes, [None, None]);
        waiting.next_play();
        assert_eq!(waiting.fixture.status, Status::Live);
        assert_eq!(waiting.period, 1);
        assert!(waiting.ratings(0).is_some());
        assert_eq!(waiting.quotes, [None, None]);
    }
}
