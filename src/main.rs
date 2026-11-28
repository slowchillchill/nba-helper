mod domain;
mod kalshi;
mod lineup;
mod live;
mod metrics;
mod model;
mod polymarket;
mod ratings;
mod schedule;
mod ui;
mod view;

use std::env;
use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use model::{DAYS, Game};

const SAMPLE_DAY: usize = 1;
const REPLAY_POLL: Duration = Duration::from_millis(40);

struct Demo {
    day: usize,
    selected: usize,
    game: Option<Game>,
    paused: bool,
    lineup: bool,
}

impl Demo {
    fn new(open_game: bool) -> Self {
        let mut demo = Self {
            day: SAMPLE_DAY,
            selected: 0,
            game: None,
            paused: false,
            lineup: false,
        };
        if open_game {
            demo.open_selected();
        }
        demo
    }

    fn open_selected(&mut self) {
        if let Some(fixture) = model::schedule(self.day).get(self.selected) {
            self.game = Some(Game::new(*fixture));
            self.paused = false;
            self.lineup = false;
        }
    }

    fn is_playing(&self) -> bool {
        !self.paused
            && self
                .game
                .as_ref()
                .is_some_and(|game| !game.replay_finished())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if let Some(game) = self.game.as_mut() {
            match key.code {
                KeyCode::Esc if self.lineup => self.lineup = false,
                KeyCode::Esc => self.game = None,
                KeyCode::Char('l' | 'L') => self.lineup = !self.lineup,
                KeyCode::Char(' ') if !game.replay_finished() => self.paused = !self.paused,
                KeyCode::Char('n' | 'N') if !game.replay_finished() => {
                    game.next_play();
                    self.paused = true;
                }
                KeyCode::Char('r' | 'R') => self.open_selected(),
                _ => {}
            }
        } else {
            let last = model::schedule(self.day).len().saturating_sub(1);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
                KeyCode::Left if self.day > 0 => {
                    self.day -= 1;
                    self.selected = 0;
                }
                KeyCode::Right if self.day + 1 < DAYS.len() => {
                    self.day += 1;
                    self.selected = 0;
                }
                KeyCode::Enter => self.open_selected(),
                _ => {}
            }
        }
    }
}

fn run(terminal: &mut ratatui::DefaultTerminal, mut demo: Demo) -> io::Result<()> {
    let mut dirty = true;
    let mut previous = Instant::now();
    loop {
        if dirty {
            terminal.draw(|frame| match &demo.game {
                Some(game) => view::draw_demo(frame, game, demo.paused, demo.lineup),
                None => schedule::draw_demo(frame, demo.day, demo.selected),
            })?;
            dirty = false;
        }

        let playing = demo.is_playing();
        let input = if playing {
            event::poll(REPLAY_POLL)?.then(event::read).transpose()?
        } else {
            Some(event::read()?)
        };
        let now = Instant::now();
        if playing {
            let delta = now.duration_since(previous).as_millis() as u64;
            if let Some(game) = &mut demo.game {
                dirty |= game.advance(delta);
            }
            previous += Duration::from_millis(delta);
        } else {
            previous = now;
        }

        match input {
            Some(Event::Key(key))
                if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
            {
                if matches!(key.code, KeyCode::Char('q' | 'Q'))
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    return Ok(());
                }
                demo.handle_key(key);
                dirty = true;
            }
            Some(Event::Resize(_, _)) => dirty = true,
            _ => {}
        }
    }
}

enum Mode {
    Demo(bool),
    Live(Option<chrono::NaiveDate>),
    Help,
}

fn mode(args: &[String]) -> anyhow::Result<Mode> {
    Ok(match args {
        [] => Mode::Live(None),
        [flag] if flag == "--demo" => Mode::Demo(false),
        [flag] if flag == "--game" => Mode::Demo(true),
        [flag, game] if flag == "--demo" && game == "--game" => Mode::Demo(true),
        [flag, day] if flag == "--date" => {
            Mode::Live(Some(chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")?))
        }
        [flag] if flag == "--help" || flag == "-h" => Mode::Help,
        _ => anyhow::bail!("可用参数见 --help"),
    })
}

fn main() -> anyhow::Result<()> {
    let mode = mode(&env::args().skip(1).collect::<Vec<_>>())?;
    if matches!(mode, Mode::Help) {
        println!(
            "NBA 场上阵容与实时盘口终端
  nba-helper                    打开今天的真实赛程（美东）
  nba-helper --date YYYY-MM-DD  查看指定比赛日
  nba-helper --demo              打开离线演示赛程
  nba-helper --game              直接进入已验收的离线回放
  Q                             退出"
        );
        return Ok(());
    }
    anyhow::ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "请在交互式终端中运行"
    );
    let mut terminal = ratatui::try_init()?;
    let result = match mode {
        Mode::Demo(open_game) => run(&mut terminal, Demo::new(open_game)).map_err(Into::into),
        Mode::Live(day) => start_live(&mut terminal, day),
        Mode::Help => unreachable!(),
    };
    let restored = ratatui::try_restore();
    result.and(restored.map_err(Into::into))
}

fn start_live(
    terminal: &mut ratatui::DefaultTerminal,
    day: Option<chrono::NaiveDate>,
) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(live::run(terminal, day))
}
