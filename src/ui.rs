use crate::domain::{LineupStatus, Phase as Status, Team, period_label};
use crate::view::Game;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

const BG: Color = Color::Rgb(14, 21, 32);
const PANEL: Color = Color::Rgb(24, 35, 50);
const SELECTED: Color = Color::Rgb(30, 48, 63);
const FG: Color = Color::Rgb(229, 236, 241);
const MUTED: Color = Color::Rgb(141, 161, 181);
const TRACK: Color = Color::Rgb(65, 84, 102);
const AWAY: Color = Color::Rgb(88, 205, 220);
const HOME: Color = Color::Rgb(245, 172, 107);
const GREEN: Color = Color::Rgb(133, 215, 173);

fn tone(color: Color) -> Style {
    Style::default().fg(color)
}
fn text<'a>(s: impl Into<std::borrow::Cow<'a, str>>, color: Color) -> Span<'a> {
    Span::styled(s, tone(color))
}
fn strong<'a>(s: impl Into<std::borrow::Cow<'a, str>>, color: Color) -> Span<'a> {
    Span::styled(s, tone(color).add_modifier(Modifier::BOLD))
}
fn row(a: Rect, offset: u16) -> Rect {
    part(a, 0, offset, a.width, 1)
}
fn part(a: Rect, x: u16, y: u16, w: u16, h: u16) -> Rect {
    Rect::new(
        a.x.saturating_add(x.min(a.width)),
        a.y.saturating_add(y.min(a.height)),
        w.min(a.width.saturating_sub(x)),
        h.min(a.height.saturating_sub(y)),
    )
}
fn write<'a>(f: &mut Frame, a: Rect, line: impl Into<Line<'a>>, align: Alignment) {
    if a.width > 0 && a.height > 0 {
        f.render_widget(Paragraph::new(line.into()).alignment(align), a);
    }
}
fn ends(f: &mut Frame, a: Rect, left: Line<'_>, right: Line<'_>) {
    let available = usize::from(a.width).saturating_sub(left.width() + 1);
    let w = right.width().min(available) as u16;
    let split = a.width.saturating_sub(w);
    write(f, part(a, 0, 0, split, 1), left, Alignment::Left);
    write(f, part(a, split, 0, w, 1), right, Alignment::Right);
}
fn paint(f: &mut Frame, a: Rect, color: Color) {
    f.render_widget(Block::default().style(Style::default().bg(color)), a);
}
fn team(g: &Game, side: usize) -> Team {
    g.teams[side]
}
fn color(side: usize) -> Color {
    if side == 0 { AWAY } else { HOME }
}
fn number(v: i32) -> String {
    if v == 0 {
        "0.00".into()
    } else {
        format!("{:+.2}", v as f32 / 100.0)
    }
}
fn clock(g: &Game) -> (String, String) {
    match g.court.phase {
        Status::Pregame => ("待开赛".into(), g.local_time.clone()),
        Status::Final => {
            let last = g
                .court
                .period
                .filter(|_| !g.court.clock.is_empty())
                .map_or_else(
                    || "FINAL".into(),
                    |n| format!("{} {}", period_label(n), g.court.clock),
                );
            ("终场".into(), last)
        }
        Status::Live => (
            period_label(g.court.period.unwrap_or(0)),
            g.court.clock.clone(),
        ),
        phase => (phase.label().into(), String::new()),
    }
}

// Five bitmap rows occupy three terminal lines using the upper and lower half blocks.
fn score_glyphs(value: u16) -> [String; 3] {
    const DIGITS: [[u8; 5]; 10] = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 7, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 1, 1, 1],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
    ];
    let mut lines = [String::new(), String::new(), String::new()];
    for (i, digit) in value.to_string().bytes().enumerate() {
        let data = &DIGITS[(digit - b'0') as usize];
        for (line_no, line) in lines.iter_mut().enumerate() {
            if i > 0 {
                line.push(' ');
            }
            let lower = data.get(line_no * 2 + 1).copied().unwrap_or(0);
            for mask in [4, 2, 1] {
                line.push(match (data[line_no * 2] & mask != 0, lower & mask != 0) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    _ => ' ',
                });
            }
        }
    }
    lines
}

pub fn draw_game(f: &mut Frame, g: &Game, lineup: bool) {
    let full = f.area();
    paint(f, full, BG);
    let pad: u16 = if full.width >= 96 {
        3
    } else if full.width >= 55 {
        2
    } else {
        1
    };
    let a = part(
        full,
        pad,
        0,
        full.width.saturating_sub(2 * pad),
        full.height,
    );
    if a.width < 38 || a.height < 15 {
        write(f, row(a, 0), strong("NBA  比赛详情", FG), Alignment::Left);
        write(
            f,
            row(a, 2),
            text("请将终端扩大到至少 40 列 × 15 行", MUTED),
            Alignment::Left,
        );
        write(f, row(a, 4), text("Q 退出", MUTED), Alignment::Left);
        return;
    }
    let roomy = a.width >= 90 && a.height >= 29;
    let top = u16::from(roomy);
    let mode = if g.playback.is_some() {
        "模拟回放"
    } else {
        "实况"
    };
    let playback = g.playback.unwrap_or(g.court.phase.label());
    ends(
        f,
        row(a, top),
        Line::from(vec![
            strong("NBA", AWAY),
            text("  /  ", TRACK),
            strong("比赛详情", FG),
        ]),
        Line::from(vec![
            text(format!("{mode}  "), MUTED),
            strong(playback, GREEN),
        ]),
    );
    if a.width >= 90 {
        let kalshi = g.court.board_status.as_str();
        let market = g.quotes.status.as_str();
        let status_area = part(a, 18, top, a.width - 46, 1);
        write(
            f,
            status_area,
            Line::from(vec![
                text("Kalshi ", MUTED),
                text(kalshi, if kalshi == "在线" { GREEN } else { MUTED }),
                text("    Polymarket ", MUTED),
                text(
                    market,
                    match market {
                        "在线" => GREEN,
                        "已断线" => HOME,
                        _ => MUTED,
                    },
                ),
            ]),
            Alignment::Center,
        );
    }
    let hero_y = top + if roomy { 2 } else { 1 };
    let hero_h = if roomy { 6 } else { 3 };
    let hero = part(a, 0, hero_y, a.width, hero_h);
    if roomy {
        wide_score(f, hero, g);
    } else {
        compact_score(f, hero, g);
    }
    if lineup {
        let start = hero_y + hero_h;
        // Reserve the whole remaining screen so wide Chinese glyphs cannot cross a popup border.
        let below = part(
            full,
            0,
            start,
            full.width,
            full.height.saturating_sub(start),
        );
        let stacked_height = if g.playback.is_none() { 20 } else { 18 };
        if below.height >= stacked_height
            || (horizontal_lineups(full.width, g) && below.height >= 14)
        {
            lineup_panel(f, below, g);
        } else {
            lineup_panel(f, full, g);
        }
        return;
    }
    let rating_y = hero_y + hero_h + u16::from(a.height >= 22);
    let show_sources = g.playback.is_none()
        && (g.rosters.0.iter().any(Option::is_some)
            || matches!(g.court.phase, Status::Live | Status::Final)
                && g.court.lineup_status != [LineupStatus::Loading; 2]);
    let rating_h = 5 + u16::from(show_sources);
    ratings(
        f,
        part(a, 0, rating_y, a.width, rating_h),
        g,
        full.width >= 100,
    );
    let events_y = rating_y + rating_h + u16::from(a.height >= 22);
    let footer_y = a.height - 1 - u16::from(roomy);
    events(
        f,
        part(a, 0, events_y, a.width, footer_y.saturating_sub(events_y)),
        g,
    );
    let hint = if g.playback.is_none() {
        vec![
            text("Esc 选场   L 五人阵容   Q 退出", MUTED),
            text(live_times(g, a.width), MUTED),
        ]
    } else if playback.contains("结束") {
        vec![text("Esc 选场   L 五人阵容   R 重播   Q 退出", MUTED)]
    } else if a.width >= 70 {
        vec![
            strong("Esc", FG),
            text(" 选场   ", MUTED),
            strong("L", FG),
            text(" 五人阵容   ", MUTED),
            strong("Space", FG),
            text(
                if playback == "已暂停" {
                    " 继续   "
                } else {
                    " 暂停   "
                },
                MUTED,
            ),
            strong("N", FG),
            text(" 下一事件   ", MUTED),
            strong("R", FG),
            text(" 重播   ", MUTED),
            strong("Q", FG),
            text(" 退出", MUTED),
        ]
    } else {
        vec![text("Esc选场 L阵容 空格暂停 N单步 R重播 Q退出", MUTED)]
    };
    write(f, row(a, footer_y), Line::from(hint), Alignment::Left);
}

fn wide_score(f: &mut Frame, a: Rect, g: &Game) {
    let center_w = 18;
    let side_w = (a.width - center_w) / 2;
    let center = part(a, side_w, 0, center_w, a.height);
    let (phase, clock) = clock(g);
    write(f, row(center, 1), strong(phase, GREEN), Alignment::Center);
    write(f, row(center, 2), strong(clock, FG), Alignment::Center);
    write(
        f,
        row(center, 4),
        text(
            if g.court.phase == Status::Pregame {
                "开赛 · 本地"
            } else {
                "比赛钟"
            },
            MUTED,
        ),
        Alignment::Center,
    );
    for side in 0..2 {
        let card = if side == 0 {
            part(a, 0, 0, side_w, a.height)
        } else {
            part(
                a,
                side_w + center_w,
                0,
                a.width - side_w - center_w,
                a.height,
            )
        };
        paint(f, card, PANEL);
        let c = color(side);
        let team = team(g, side);
        write(
            f,
            part(card, 2, 1, card.width - 15, 1),
            Line::from(vec![
                text(if side == 0 { "客队  " } else { "主队  " }, MUTED),
                strong(team.code, c),
            ]),
            Alignment::Left,
        );
        write(
            f,
            part(card, 2, 2, card.width - 15, 1),
            strong(team.name, FG),
            Alignment::Left,
        );
        if let Some(scores) = g.court.score.filter(|_| g.court.phase != Status::Pregame) {
            for (off, s) in score_glyphs(scores[side]).into_iter().enumerate() {
                write(
                    f,
                    part(card, card.width - 13, 1 + off as u16, 11, 1),
                    text(s, c),
                    Alignment::Right,
                );
            }
        } else {
            write(
                f,
                part(card, card.width - 13, 2, 11, 1),
                strong("—", MUTED),
                Alignment::Right,
            );
        }
        let quote_color =
            if g.quotes.connected && g.quotes.ready[side] && g.quotes.asks[side].is_some() {
                c
            } else {
                MUTED
            };
        write(
            f,
            part(card, 2, 4, card.width - 4, 1),
            Line::from(vec![
                text("Polymarket  ", MUTED),
                text("最低卖价  ", MUTED),
                strong(g.quote(side), quote_color),
            ]),
            Alignment::Left,
        );
    }
}

fn compact_score(f: &mut Frame, a: Rect, g: &Game) {
    paint(f, a, PANEL);
    let (phase, clock) = clock(g);
    let side_w = a.width / 2;
    for side in 0..2 {
        let r = part(a, side as u16 * side_w + 1, 0, side_w - 1, 3);
        let t = team(g, side);
        let val = if g.court.phase == Status::Pregame {
            "—".into()
        } else {
            g.court
                .score
                .map_or_else(|| "—".into(), |s| s[side].to_string())
        };
        let side_name = if side == 0 { "客" } else { "主" };
        let name = if r.width < 21 {
            format!("{side_name} {} ", t.name)
        } else {
            format!("{side_name} {} {}  ", t.code, t.name)
        };
        write(
            f,
            row(r, 0),
            Line::from(vec![text(name, color(side)), strong(val, FG)]),
            Alignment::Left,
        );
        write(
            f,
            row(r, 1),
            Line::from(vec![
                text("最低卖价 ", MUTED),
                strong(
                    g.quote(side),
                    if g.quotes.ready[side] && g.quotes.connected {
                        color(side)
                    } else {
                        MUTED
                    },
                ),
            ]),
            Alignment::Left,
        );
    }
    let phase_label = if g.court.phase == Status::Pregame {
        format!("{phase} {clock}  本地")
    } else {
        format!("{phase} {clock}")
    };
    let info = if g.playback.is_none() {
        format!(
            "{phase_label}   K {} · P {}",
            g.court.board_status, g.quotes.status
        )
    } else if a.width >= 65 {
        format!("{phase_label}   ·   Polymarket 全场胜负盘")
    } else {
        phase_label
    };
    write(
        f,
        part(a, 1, 2, a.width - 2, 1),
        text(info, MUTED),
        Alignment::Left,
    );
}

fn arc_caption(g: &Game, available: u16) -> String {
    let span = if g.arc.contains("近两季") {
        ""
    } else {
        "近两季 · "
    };
    // Keep the as-of date and retrospective flag visible on compact terminals.
    let brief = if g.arc.starts_with("官网 ") {
        g.arc.split_once(" · ").map_or(g.arc, |(_, tail)| tail)
    } else {
        g.arc
    };
    let brief = brief
        .replace("数据截至 ", "截至 ")
        .replace("赛后评分 · 仅供回看", "赛后评分");
    let captions = [
        format!(
            "LUMA Basketball Research / ARC v3.1 · {span}{} · 分/100回合",
            g.arc
        ),
        format!("LUMA ARC v3.1 · {span}{brief}"),
        format!("ARC · {brief}"),
        brief,
    ];
    captions
        .into_iter()
        .find(|s| Span::raw(s.as_str()).width() <= usize::from(available))
        .unwrap_or_else(|| {
            if g.arc.contains("赛后评分") {
                "赛后评分".into()
            } else if g.arc.contains("待确认") {
                "赛前版本待确认".into()
            } else if g.arc.contains("失败") {
                "评分更新失败".into()
            } else {
                "L 查看评分来源".into()
            }
        })
}

fn ratings(f: &mut Frame, a: Rect, g: &Game, bars: bool) {
    let compact = a.width < 63;
    let title = if g.court.phase == Status::Final
        && g.playback.is_none()
        && g.rosters.0.iter().any(Option::is_some)
    {
        "最后阵容评分"
    } else if compact {
        "五人 ARC"
    } else {
        "五人阵容评分"
    };
    let room = a.width.saturating_sub(Span::raw(title).width() as u16 + 2);
    let source = arc_caption(g, room);
    ends(
        f,
        row(a, 0),
        strong(title, FG).into(),
        text(source, MUTED).into(),
    );
    let label_w = if compact { 5 } else { 9 };
    let value_w = if compact { 7 } else { 10 };
    let lead_w = if compact { 13 } else { 20 };
    let side0 = g.ratings(0);
    let side1 = g.ratings(1);
    let max_gap = match (side0, side1) {
        (Some(x), Some(y)) => (0..3)
            .map(|i| (x[i] - y[i]).abs())
            .max()
            .unwrap_or(0)
            .max(800),
        _ => 800,
    };
    let value0_x = label_w;
    let desc_x = a.width.saturating_sub(lead_w);
    let value1_x = if bars {
        desc_x.saturating_sub(value_w + 3)
    } else {
        label_w + value_w + 2
    };
    let chart_x = value0_x + value_w + 3;
    let chart_w = value1_x.saturating_sub(chart_x + 2);
    let center_width = chart_w.saturating_sub(1) / 2;
    let h = row(a, 1);
    write(
        f,
        part(h, 0, 0, label_w, 1),
        text("指标", MUTED),
        Alignment::Left,
    );
    for (side, x) in [(0, value0_x), (1, value1_x)] {
        write(
            f,
            part(h, x, 0, value_w, 1),
            strong(
                if let Some(players) = &g.rosters.0[side]
                    && players.iter().any(|p| p.arc.is_none())
                {
                    format!(
                        "{} {}/5",
                        team(g, side).code,
                        players.iter().filter(|p| p.arc.is_some()).count()
                    )
                } else {
                    team(g, side).code.into()
                },
                color(side),
            ),
            Alignment::Right,
        );
    }
    if bars {
        write(
            f,
            part(h, chart_x, 0, center_width * 2 + 1, 1),
            text("← 客强    0    主强 →", MUTED),
            Alignment::Center,
        );
    }
    write(
        f,
        part(h, desc_x, 0, lead_w, 1),
        text("领先", MUTED),
        Alignment::Right,
    );
    for (i, label) in ["综合", "进攻", "防守"].into_iter().enumerate() {
        let r = row(a, i as u16 + 2);
        if i == 0 {
            paint(f, r, PANEL);
        }
        write(
            f,
            part(r, 0, 0, label_w, 1),
            strong(label, FG),
            Alignment::Left,
        );
        for (values, x, side) in [(side0, value0_x, 0), (side1, value1_x, 1)] {
            write(
                f,
                part(r, x, 0, value_w, 1),
                strong(
                    values.map_or_else(|| "—".into(), |v| number(v[i])),
                    color(side),
                ),
                Alignment::Right,
            );
        }
        if let (Some(left), Some(right)) = (side0, side1) {
            let gap = left[i] - right[i];
            if bars {
                let n = if gap == 0 {
                    0
                } else {
                    ((gap.abs() * i32::from(center_width) + max_gap / 2) / max_gap)
                        .clamp(1, i32::from(center_width)) as usize
                };
                let span = center_width as usize;
                let l = if gap > 0 { n } else { 0 };
                let rsize = if gap < 0 { n } else { 0 };
                let line = Line::from(vec![
                    text("─".repeat(span - l), TRACK),
                    text("━".repeat(l), AWAY),
                    text("│", MUTED),
                    text("━".repeat(rsize), HOME),
                    text("─".repeat(span - rsize), TRACK),
                ]);
                write(f, part(r, chart_x, 0, chart_w, 1), line, Alignment::Left);
            }
            let (lead, col) = if gap == 0 {
                ("持平".to_string(), MUTED)
            } else {
                let side = usize::from(gap < 0);
                (
                    format!("{}  +{:.2}", team(g, side).code, gap.abs() as f32 / 100.0),
                    color(side),
                )
            };
            write(
                f,
                part(r, desc_x, 0, lead_w, 1),
                strong(lead, col),
                Alignment::Right,
            );
        } else {
            let side = usize::from(side0.is_some());
            let msg = if g.rosters.0[side].is_none() {
                g.missing_lineup(side, false).into()
            } else {
                g.rosters.missing(side)
            };
            write(
                f,
                part(r, desc_x, 0, lead_w, 1),
                text(msg, MUTED),
                Alignment::Right,
            );
        }
    }
    if a.height > 5 {
        if g.rosters.0.iter().all(Option::is_none)
            && g.court.lineup_status == [LineupStatus::NotReported; 2]
        {
            write(
                f,
                row(a, 5),
                text("Kalshi 明细暂无两队阵容记录", MUTED),
                Alignment::Left,
            );
            return;
        }
        let caption = |side: usize| -> Line<'static> {
            let label = if g.rosters.0[side].is_some() {
                g.lineup_caption(side)
            } else {
                g.missing_lineup(side, false).into()
            };
            text(format!("{} {label}", team(g, side).code), color(side)).into()
        };
        ends(f, row(a, 5), caption(0), caption(1));
    }
}

fn events(f: &mut Frame, a: Rect, g: &Game) {
    if a.height == 0 {
        return;
    }
    let narrow = a.width < 62;
    let ms = |v: Option<u64>| v.map_or_else(|| "—".into(), |v| format!("{v}ms"));
    let mut timing = if narrow {
        format!("PBP {} 板 {}", ms(g.court.pbp_ms), ms(g.court.board_ms))
    } else {
        format!(
            "PBP 请求 {}   记分板请求 {}",
            ms(g.court.pbp_ms),
            ms(g.court.board_ms)
        )
    };
    if !g.court.pbp_status.is_empty() && g.court.pbp_status != "在线" {
        timing = format!("{}  {timing}", g.court.pbp_status);
    }
    ends(
        f,
        row(a, 0),
        Line::from(vec![
            strong("逐回合", FG),
            text(
                if narrow {
                    "  Kalshi"
                } else {
                    "  /  Kalshi    最新在上"
                },
                MUTED,
            ),
        ]),
        text(timing, MUTED).into(),
    );
    if a.height < 2 {
        return;
    }
    if g.court.plays.is_empty() {
        let msg = if g.court.phase == Status::Pregame {
            "比赛尚未开始，开赛后显示逐回合"
        } else {
            "暂无逐回合记录"
        };
        write(
            f,
            row(a, 2.min(a.height - 1)),
            text(msg, MUTED),
            Alignment::Center,
        );
        return;
    }

    let show_kind = !narrow;
    let time_x = 2;
    let team_x = if narrow { 12 } else { 15 };
    let kind_x = team_x + 6;
    let desc_x = if show_kind { kind_x + 7 } else { kind_x };
    let score_w = 8;
    let score_x = a.width - score_w;
    let desc_w = score_x.saturating_sub(desc_x + 1);
    let headings = row(a, 1);
    for (x, w, t) in [
        (time_x, 10, "节 / 时间"),
        (team_x, 6, "球队"),
        (desc_x, desc_w, "事件"),
    ] {
        write(
            f,
            part(headings, x, 0, w, 1),
            text(t, MUTED),
            Alignment::Left,
        );
    }
    if show_kind {
        write(
            f,
            part(headings, kind_x, 0, 6, 1),
            text("类型", MUTED),
            Alignment::Left,
        );
    }
    write(
        f,
        part(headings, score_x, 0, score_w, 1),
        text("客–主", MUTED),
        Alignment::Right,
    );

    let mut y = 2;
    for (idx, play) in g.court.plays.iter().rev().enumerate() {
        if y >= a.height {
            break;
        }
        let desc = Paragraph::new(play.text.as_str())
            .style(if idx == 0 {
                tone(FG).add_modifier(Modifier::BOLD)
            } else {
                tone(FG)
            })
            .wrap(Wrap { trim: false });
        let text_h = desc.line_count(desc_w.max(1)).max(1) as u16;
        let h = text_h.min(a.height - y);
        let r = part(a, 0, y, a.width, h);
        if idx == 0 {
            paint(f, r, SELECTED);
            write(f, part(r, 0, 0, 1, 1), strong("▸", AWAY), Alignment::Left);
        }
        let tc = play.side.map(color).unwrap_or(MUTED);
        let tname = play.side.map(|s| team(g, s).code).unwrap_or("—");
        write(
            f,
            part(r, time_x, 0, team_x - time_x - 1, 1),
            text(
                format!("{} {}", period_label(play.period), play.clock),
                if idx == 0 { FG } else { MUTED },
            ),
            Alignment::Left,
        );
        write(
            f,
            part(r, team_x, 0, 6, 1),
            strong(tname, tc),
            Alignment::Left,
        );
        if show_kind {
            write(
                f,
                part(r, kind_x, 0, 6, 1),
                text(
                    play.kind.as_str(),
                    if play.kind == "换人" { GREEN } else { MUTED },
                ),
                Alignment::Left,
            );
        }
        f.render_widget(desc, part(r, desc_x, 0, desc_w, h));
        write(
            f,
            part(r, score_x, 0, score_w, 1),
            text(
                play.score
                    .map_or_else(|| "—".into(), |s| format!("{}–{}", s[0], s[1])),
                if idx == 0 { FG } else { MUTED },
            ),
            Alignment::Right,
        );
        y += h;
        if a.height >= 15 {
            y += 1;
        }
    }
}

fn horizontal_lineups(width: u16, g: &Game) -> bool {
    let longest = g
        .rosters
        .0
        .iter()
        .flatten()
        .flatten()
        .map(|p| Span::raw(p.name.as_str()).width())
        .max()
        .unwrap_or(0);
    let column = width.saturating_sub(15).min(114) / 2;
    let personal_stats = if g.playback.is_none() { 27 } else { 21 };
    width >= 89 && column.saturating_sub(personal_stats) as usize >= longest
}

fn lineup_panel(f: &mut Frame, outer: Rect, g: &Game) {
    let side_by_side = horizontal_lineups(outer.width, g);
    let w = if side_by_side {
        outer.width.saturating_sub(6).min(122)
    } else {
        outer.width.saturating_sub(2).min(65)
    };
    let stacked_rows = if g.playback.is_none() { 8 } else { 7 };
    let h = if side_by_side {
        14
    } else {
        4 + 2 * stacked_rows
    };
    let h = h.min(outer.height);
    let panel = Rect::new(
        outer.x + (outer.width - w) / 2,
        outer.y + (outer.height - h) / 2,
        w,
        h,
    );
    f.render_widget(ratatui::widgets::Clear, panel);
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(tone(TRACK))
            .style(Style::default().bg(PANEL)),
        panel,
    );
    let a = part(
        panel,
        2,
        1,
        panel.width.saturating_sub(4),
        panel.height.saturating_sub(2),
    );
    ends(
        f,
        row(a, 0),
        strong(
            if g.court.phase == Status::Final && g.playback.is_none() {
                "最后阵容"
            } else {
                "场上五人"
            },
            FG,
        )
        .into(),
        text("L / Esc 关闭", MUTED).into(),
    );
    let source = arc_caption(g, a.width);
    write(f, row(a, 1), text(source, MUTED), Alignment::Left);
    for side in 0..2 {
        let list = if side_by_side {
            let half = (a.width - 3) / 2;
            part(a, side as u16 * (half + 3), 3, half, 8)
        } else {
            part(a, 0, 2 + side as u16 * stacked_rows, a.width, stacked_rows)
        };
        lineup_side(f, list, g, side);
    }
}
fn lineup_side(f: &mut Frame, a: Rect, g: &Game, side: usize) {
    let t = team(g, side);
    let c = color(side);
    let cell = if a.width >= 39 { 7 } else { 6 };
    let sample = u16::from(a.width >= 36 && g.playback.is_none()) * 6;
    let labels_x = a.width.saturating_sub(3 * cell + sample);
    let intro = if side == 0 { "客" } else { "主" };
    write(
        f,
        part(a, 0, 0, labels_x, 1),
        strong(format!("{intro} {} {}", t.code, t.name), c),
        Alignment::Left,
    );
    for (i, label) in ["综合", "进攻", "防守"].into_iter().enumerate() {
        write(
            f,
            part(a, labels_x + i as u16 * cell, 0, cell, 1),
            text(label, MUTED),
            Alignment::Right,
        );
    }
    if sample > 0 {
        write(
            f,
            part(a, a.width - sample, 0, sample, 1),
            text("回合", MUTED),
            Alignment::Right,
        );
    }
    let Some(players) = &g.rosters.0[side] else {
        let msg = g.missing_lineup(side, true);
        write(f, row(a, 2), text(msg, MUTED), Alignment::Center);
        return;
    };
    if g.playback.is_none() {
        write(
            f,
            row(a, 7),
            text(g.lineup_caption(side), MUTED),
            Alignment::Left,
        );
    }
    for (i, player) in players.iter().enumerate() {
        let r = row(a, i as u16 + 1);
        write(
            f,
            part(r, 0, 0, labels_x, 1),
            text(player.name.as_str(), FG),
            Alignment::Left,
        );
        if sample > 0 {
            write(
                f,
                part(r, a.width - sample, 0, sample, 1),
                text(
                    player
                        .possessions
                        .map_or_else(|| "—".into(), |n| n.to_string()),
                    MUTED,
                ),
                Alignment::Right,
            );
        }
        for j in 0..3 {
            write(
                f,
                part(r, labels_x + j as u16 * cell, 0, cell, 1),
                text(
                    player
                        .arc
                        .map_or_else(|| "—".into(), |v| number((v[j] * 100.).round() as i32)),
                    FG,
                ),
                Alignment::Right,
            );
        }
    }
    if let Some(totals) = g.ratings(side) {
        let r = row(a, 6);
        paint(f, r, SELECTED);
        write(
            f,
            part(r, 0, 0, labels_x, 1),
            strong("合计", c),
            Alignment::Left,
        );
        for (i, value) in totals.into_iter().enumerate() {
            write(
                f,
                part(r, labels_x + i as u16 * cell, 0, cell, 1),
                strong(number(value), c),
                Alignment::Right,
            );
        }
    } else {
        write(
            f,
            row(a, 6),
            text(g.rosters.missing(side), HOME),
            Alignment::Left,
        );
    }
}

fn live_times(g: &Game, width: u16) -> String {
    if width < 70 {
        return String::new();
    }
    let fmt = |v: Option<chrono::DateTime<chrono::Utc>>| {
        v.map_or_else(
            || "—".into(),
            |v| {
                v.with_timezone(&chrono::Local)
                    .format("%H:%M:%S")
                    .to_string()
            },
        )
    };
    let src = g.court.source_time.as_deref().unwrap_or("未知");
    let src = chrono::DateTime::parse_from_rfc3339(src)
        .map(|v| {
            v.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| src.to_string());
    let tail = if width >= 98 {
        format!("  源 {src}")
    } else {
        String::new()
    };
    format!(
        "    收到 {}  行情 {}{tail}",
        fmt(g.court.received),
        fmt(g.quotes.received)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Court, Quotes, team};
    use crate::view::{Player, Rosters};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn final_lineups_show_per_team_source_and_game_clock_in_both_views() {
        let court = Court {
            phase: Status::Final,
            lineup_source: [Some("ESPN"), Some("NBA")],
            lineup_asof: [Some("Q4 0:36".into()), Some("Q4 0:34".into())],
            ..Default::default()
        };
        let rosters = Rosters(std::array::from_fn(|_| {
            Some(std::array::from_fn(|_| Player {
                name: "Player".into(),
                arc: Some([1.0; 3]),
                possessions: None,
            }))
        }));
        let game = Game {
            teams: [team("LAL").unwrap(), team("SAS").unwrap()],
            local_time: String::new(),
            court: &court,
            quotes: &Quotes::default(),
            rosters: &rosters,
            arc: "ARC",
            playback: None,
        };
        for width in [50, 120] {
            for modal in [false, true] {
                let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
                terminal.draw(|f| draw_game(f, &game, modal)).unwrap();
                let buffer = terminal.backend().buffer();
                let mut screen = String::new();
                for y in 0..28 {
                    let mut x = 0;
                    while x < width {
                        let symbol = buffer[(x, y)].symbol();
                        screen.push_str(symbol);
                        x += Span::raw(symbol).width().max(1) as u16;
                    }
                    screen.push('\n');
                }
                for label in ["最后阵容", "ESPN Q4 0:36", "NBA Q4 0:34"] {
                    assert!(screen.contains(label), "{width} {modal} {label}\n{screen}");
                }
            }
        }
    }
}
