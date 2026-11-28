use crate::domain::{Phase, Team};
use crate::model::{DAYS, schedule};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

const BG: Color = Color::Rgb(14, 21, 32);
const FG: Color = Color::Rgb(229, 236, 241);
const MUTED: Color = Color::Rgb(141, 161, 181);
const RULE: Color = Color::Rgb(56, 76, 95);
const FOCUS: Color = Color::Rgb(27, 50, 65);
const AWAY: Color = Color::Rgb(88, 205, 220);
const HOME: Color = Color::Rgb(245, 172, 107);
const LIVE: Color = Color::Rgb(127, 219, 165);

fn ink(c: Color) -> Style {
    Style::default().fg(c)
}

fn bold(c: Color) -> Style {
    ink(c).add_modifier(Modifier::BOLD)
}

fn line_at(f: &mut Frame, area: Rect, y: u16, content: Line) {
    if y < area.bottom() {
        f.render_widget(Paragraph::new(content), Rect::new(area.x, y, area.width, 1));
    }
}

fn divider(f: &mut Frame, area: Rect, y: u16) {
    line_at(
        f,
        area,
        y,
        Line::styled("─".repeat(area.width.into()), ink(RULE)),
    );
}

pub struct Row {
    pub time: String,
    pub away: Team,
    pub home: Team,
    pub phase: Phase,
    pub market: String,
    pub board_available: bool,
}

pub fn draw_demo(f: &mut Frame, day: usize, selected: usize) {
    let games: Vec<_> = schedule(day)
        .iter()
        .map(|g| Row {
            time: g.local_time.into(),
            away: g.away,
            home: g.home,
            phase: g.status.into(),
            board_available: true,
            market: if g.market { "已匹配" } else { "待匹配" }.into(),
        })
        .collect();
    draw_schedule(f, DAYS[day], selected, &games, true, "");
}
pub fn draw_schedule(
    f: &mut Frame,
    day: &str,
    selected: usize,
    games: &[Row],
    demo: bool,
    message: &str,
) {
    let area = f.area();
    f.render_widget(Block::default().style(Style::default().bg(BG)), area);
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pad = if area.width >= 76 { 3 } else { 1 };
    let body = Rect::new(
        area.x + pad.min(area.width),
        area.y,
        area.width.saturating_sub(2 * pad),
        area.height,
    );
    if body.width < 26 || body.height < 9 {
        line_at(f, body, body.y, Line::styled("请扩大终端窗口", bold(FG)));
        return;
    }
    let selected = selected.min(games.len().saturating_sub(1));
    let narrow = body.width < 65;
    let title_y = body.y + u16::from(body.height >= 17);
    let title = Rect::new(body.x, title_y, body.width, 1);
    let header = Layout::horizontal([Constraint::Min(1), Constraint::Length(10)]).split(title);
    line_at(
        f,
        header[0],
        title_y,
        Line::from(vec![
            Span::styled("NBA", bold(FG)),
            Span::styled("  /  ", ink(RULE)),
            Span::styled("比赛选择", bold(FG)),
        ]),
    );
    f.render_widget(
        Paragraph::new(if demo { "模拟回放" } else { "实时赛程" })
            .style(bold(HOME))
            .alignment(Alignment::Right),
        header[1],
    );
    divider(f, body, title_y + 1);

    let day_y = title_y + 2 + u16::from(body.height >= 19);
    let live = games.iter().filter(|g| g.phase == Phase::Live).count();
    let mut nav = vec![
        Span::styled("‹ ", ink(AWAY)),
        Span::styled(day, bold(FG)),
        Span::styled(" ›", ink(AWAY)),
        Span::styled("  美东比赛日", ink(MUTED)),
    ];
    if body.width >= 59 {
        nav.push(Span::styled(format!("     {} 场", games.len()), ink(FG)));
        if live > 0 {
            nav.push(Span::styled(format!("  ·  {} 场进行中", live), ink(LIVE)));
        }
    }
    if !message.is_empty() {
        nav.push(Span::styled(format!("  {message}"), ink(HOME)));
    }
    line_at(f, body, day_y, Line::from(nav));
    let labels_y = day_y + 1 + u16::from(body.height >= 19);
    let table = Rect::new(body.x, labels_y, body.width, 1);
    let columns = Layout::horizontal([
        Constraint::Length(3),
        Constraint::Length(12),
        Constraint::Fill(1),
        Constraint::Fill(1),
        Constraint::Length(10),
        Constraint::Length(10),
        Constraint::Length(11),
    ])
    .split(table);
    if narrow {
        line_at(
            f,
            body,
            labels_y,
            Line::styled("  本地开赛    客队 / 主队", ink(MUTED)),
        );
    } else {
        for (col, label) in columns.iter().skip(1).zip([
            "本地开赛",
            "客队",
            "主队",
            "比赛状态",
            "Kalshi",
            "Polymarket",
        ]) {
            line_at(f, *col, labels_y, Line::styled(label, ink(MUTED)));
        }
    }
    let first_y = labels_y + 1;
    let footer_y = body.bottom() - 1 - u16::from(body.height >= 17);
    let space = footer_y.saturating_sub(first_y + 1);
    let row_h: u16 = if narrow || body.height >= 23 { 2 } else { 1 };
    let visible = usize::from(space / row_h);
    let start = (selected + 1).saturating_sub(visible);
    for (i, game) in games.iter().enumerate().skip(start).take(visible) {
        let y = first_y + (i - start) as u16 * row_h;
        let row = Rect::new(body.x, y, body.width, row_h);
        let active = i == selected;
        if active {
            f.render_widget(Block::default().style(Style::default().bg(FOCUS)), row);
        }
        let state = game.phase.label();
        let (state_color, coverage) = match game.phase {
            Phase::Live => (LIVE, "逐回合"),
            Phase::Pregame => (HOME, "待开赛"),
            Phase::Final => (MUTED, "可回看"),
            _ => (MUTED, "待确认"),
        };
        let coverage = if !demo {
            if game.board_available {
                "记分板"
            } else {
                "待核实"
            }
        } else {
            coverage
        };
        let market = game.market.as_str();
        let marker = if active { "▌" } else { " " };
        if narrow {
            line_at(
                f,
                row,
                y,
                Line::from(vec![
                    Span::styled(
                        format!("{} {}  ", marker, game.time.as_str()),
                        if active { bold(FG) } else { ink(MUTED) },
                    ),
                    Span::styled(game.away.name, bold(AWAY)),
                    Span::styled(" / ", ink(MUTED)),
                    Span::styled(game.home.name, bold(HOME)),
                    Span::styled(format!("  {}", state), ink(state_color)),
                ]),
            );
            let detail = if body.width >= 43 {
                format!("  Kalshi {}   Polymarket {}", coverage, market)
            } else {
                format!("  {} · 盘口{}", coverage, market)
            };
            line_at(f, row, y + 1, Line::styled(detail, ink(MUTED)));
            continue;
        }
        let cell = |index: usize| Rect::new(columns[index].x, y, columns[index].width, row_h);
        line_at(f, cell(0), y, Line::styled(marker, bold(AWAY)));
        line_at(f, cell(1), y, Line::styled(game.time.as_str(), ink(FG)));
        for (index, team, color) in [(2, game.away, AWAY), (3, game.home, HOME)] {
            let mut name = vec![Span::styled(team.name, bold(color))];
            if columns[index].width >= 17 {
                name.push(Span::styled(format!("  {}", team.code), ink(MUTED)));
            }
            line_at(f, cell(index), y, Line::from(name));
        }
        line_at(f, cell(4), y, Line::styled(state, ink(state_color)));
        line_at(f, cell(5), y, Line::styled(coverage, ink(FG)));
        line_at(
            f,
            cell(6),
            y,
            Line::styled(market, ink(if market == "已匹配" { FG } else { MUTED })),
        );
    }
    if games.is_empty() {
        line_at(
            f,
            body,
            first_y,
            Line::styled(
                if !message.is_empty() {
                    message
                } else {
                    "当天没有比赛"
                },
                ink(MUTED),
            ),
        );
    }
    divider(f, body, footer_y - 1);
    let keys = match body.width {
        58.. => "↑↓ 选择比赛    ←→ 切换比赛日    Enter 打开    Q 退出",
        35.. => "↑↓ 选场  ←→ 换日  ↵ 打开  Q 退出",
        _ => "↑↓选  ←→日  ↵开  Q退",
    };
    line_at(f, body, footer_y, Line::styled(keys, ink(MUTED)));
}
