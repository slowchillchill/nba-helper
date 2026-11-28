//! Opt-in local CLOB burst measurement. Run in release mode with --ignored --nocapture.

use std::{
    ffi::OsStr,
    fs::File,
    io::{LineWriter, Read},
    os::unix::ffi::OsStrExt,
    thread,
    time::Instant,
};

use ratatui::{Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};
use rustix::{
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{Winsize, tcsetwinsize},
};
use tokio::net::TcpListener;

use super::*;
use crate::{
    domain::{Athlete, Court, Delivery, LivePlay, Phase},
    live::FRAME_INTERVAL,
    ui::draw_game,
    view::{Game, Player, Rosters},
};

const WIDTH: u16 = 112;
const HEIGHT: u16 = 36;
const BURSTS: u32 = 180;
const UPDATES: u32 = 48;
const PERIOD: Duration = Duration::from_millis(20);

fn fixture() -> (Court, Rosters) {
    let lineups = std::array::from_fn(|side| {
        Some(std::array::from_fn(|i| Athlete {
            name: format!("球员 {}-{i}", side + 1),
            nba_id: Some((side * 5 + i + 1) as i64),
        }))
    });
    let rosters = Rosters(lineups.each_ref().map(|side| {
        side.as_ref().map(|players| {
            players.each_ref().map(|p| Player {
                name: p.name.clone(),
                arc: Some([1.25, 0.63, 0.62]),
                possessions: Some(4200),
            })
        })
    }));
    let court = Court {
        phase: Phase::Live,
        period: Some(3),
        score: Some([78, 76]),
        clock: "08:42".into(),
        board_status: "在线".into(),
        pbp_status: "在线".into(),
        board_ms: Some(108),
        pbp_ms: Some(165),
        received: Some(Utc::now()),
        source_time: Some("2026-11-28T02:00:00Z".into()),
        lineups,
        plays: (0..100)
            .map(|i| LivePlay {
                period: 3,
                clock: "08:42".into(),
                side: Some(i % 2),
                text: format!("第 {i} 条逐回合，底角接球出手，队友拿到防守篮板。"),
                kind: "篮板".into(),
                score: Some([78, 76]),
            })
            .collect(),
        ..Default::default()
    };
    (court, rosters)
}

// Read the other end concurrently, like a terminal emulator. Counting drained bytes
// checks the test actually writes ANSI output to a PTY.
fn pty() -> Result<(File, thread::JoinHandle<std::io::Result<u64>>)> {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let name = ptsname(&master, Vec::new())?;
    let slave = File::options()
        .read(true)
        .write(true)
        .open(OsStr::from_bytes(name.to_bytes()))?;
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: HEIGHT,
            ws_col: WIDTH,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    let join = thread::spawn(move || {
        let mut file = File::from(master);
        let mut buf = [0; 16_384];
        let mut total = 0;
        loop {
            match file.read(&mut buf) {
                Ok(0) => return Ok(total),
                Ok(n) => total += n as u64,
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                    return Ok(total);
                }
                Err(e) => return Err(e),
            }
        }
    });
    Ok((slave, join))
}

fn level(side: usize, sequence: u32) -> u32 {
    // Distinct monotone values make a rewind or a stale final snapshot detectable.
    if side == 0 {
        400_000 + sequence
    } else {
        600_000 - sequence
    }
}

async fn publish(listener: TcpListener) -> Result<u64> {
    let (socket, _) = listener.accept().await?;
    socket.set_nodelay(true)?;
    let mut stream = tokio_tungstenite::accept_async(socket).await?;
    let sub = stream.next().await.context("missing subscription")??;
    let sub: Value = serde_json::from_str(sub.to_text()?)?;
    ensure!(
        sub["assets_ids"] == json!(["10", "20"]),
        "unexpected subscription"
    );
    let book = |id, stamp, price| json!({"event_type":"book","asset_id":id,"asks":[{"price":price,"size":"6"}],"timestamp":stamp});
    let open = json!([book("10", 0, ".4"), book("20", 0, ".6")]).to_string();
    let mut bytes = open.len() as u64;
    stream.send(Message::text(open)).await?;
    let mut bursts = time::interval(PERIOD);
    bursts.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    for b in 0..BURSTS {
        bursts.tick().await;
        for i in 0..UPDATES {
            let seq = b * UPDATES + i + 1;
            let side = i as usize % 2;
            let msg = json!({
                "event_type":"best_bid_ask","market":"0xab",
                "asset_id":(["10","20"][side]), "timestamp":seq,
                "best_ask":format!("0.{:06}",level(side,seq)),
            })
            .to_string();
            bytes += msg.len() as u64;
            stream.feed(Message::text(msg)).await?;
        }
        // A delayed full replacement from before the first update follows every burst.
        let old = book("10", 0, ".99").to_string();
        bytes += old.len() as u64;
        stream.feed(Message::text(old)).await?;
        stream.flush().await?;
    }
    stream
        .send(Message::text(
            json!({"event_type":"market_resolved","market":"0xab"}).to_string(),
        ))
        .await?;
    Ok(bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "local terminal latency measurement; run in --release mode"]
async fn quote_burst_to_pty() -> Result<()> {
    time::timeout(Duration::from_secs(20), measure()).await?
}

async fn measure() -> Result<()> {
    let (file, reader) = pty()?;
    let backend = CrosstermBackend::new(LineWriter::new(file));
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, WIDTH, HEIGHT)),
        },
    )?;
    let addr = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", addr.local_addr()?);
    let server = tokio::spawn(publish(addr));
    let listing = Listing {
        kickoff: Utc::now(),
        clubs: ["DAL", "PHX"],
        condition: "0xab".into(),
        assets: ["10".into(), "20".into()],
        state: State::Open,
    };
    let (tx, mut rx) = watch::channel(Quotes {
        delivery: Delivery {
            recent: Some(std::collections::VecDeque::with_capacity(128)),
            ..Default::default()
        },
        ..Default::default()
    });
    let client = tokio::spawn(async move { quotes(&url, &listing, &tx).await });
    let (court, rosters) = fixture();
    let teams = [team("DAL").unwrap(), team("PHX").unwrap()];
    assert_eq!(court.plays.len(), 100);
    assert!(court.lineups.iter().all(Option::is_some));
    let mut dirty = true;
    let mut open = true;
    let mut next_draw = Instant::now();
    let mut latencies = Vec::new();
    let mut previous = None;
    let mut previous_revision = 0;
    let mut all_waits = Vec::new();
    let mut frames = 0usize;
    let mut last = [None, None];
    let count = BURSTS * UPDATES;
    let expected = [Some(level(0, count - 1)), Some(level(1, count))];
    let mut final_text_checked = false;
    loop {
        if dirty && Instant::now() >= next_draw {
            let q = rx.borrow_and_update();
            let g = Game {
                teams,
                local_time: "11-28 09:00".into(),
                court: &court,
                quotes: &q,
                rosters: &rosters,
                arc: "ARC 近两季",
                playback: None,
            };
            let frame = terminal.draw(|f| draw_game(f, &g, false))?;
            let flushed = Instant::now();
            frames += 1;
            let revision_count = (q.delivery.revision - previous_revision) as usize;
            let recent = q
                .delivery
                .recent
                .as_ref()
                .expect("arrival diagnostics enabled");
            ensure!(
                revision_count <= recent.len(),
                "arrival ring overflowed between visible frames"
            );
            all_waits.extend(
                recent
                    .iter()
                    .rev()
                    .take(revision_count)
                    .map(|&t| flushed.duration_since(t)),
            );
            previous_revision = q.delivery.revision;
            if let Some(arrival) = q.arrival.filter(|t| Some(*t) != previous) {
                latencies.push(flushed.duration_since(arrival));
                previous = Some(arrival);
            }
            if q.ready == [true, true] {
                if let [Some(prev_away), Some(prev_home)] = last {
                    assert!(q.asks[0] >= Some(prev_away) && q.asks[1] <= Some(prev_home));
                }
                last = q.asks;
                assert_ne!(q.asks[0], Some(990_000));
            }
            if last == expected && !final_text_checked {
                let text: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
                assert!(text.contains("40.8639¢") && text.contains("59.136¢"));
                final_text_checked = true;
            }
            next_draw = flushed + FRAME_INTERVAL;
            dirty = false;
        }
        if !open && !dirty {
            break;
        }
        tokio::select! {
            changed = rx.changed(), if open => { open = changed.is_ok(); dirty = true; }
            _ = time::sleep_until(next_draw.into()), if dirty => {}
        }
    }
    client.await??;
    let bytes = server.await??;
    assert_eq!(rx.borrow().bytes, bytes);
    assert_eq!(last, expected);
    assert!(final_text_checked);
    drop(terminal);
    let drained = reader.join().expect("terminal reader stopped")?;
    ensure!(drained > 1000, "empty terminal recording");
    assert_eq!(
        all_waits.len(),
        count as usize + 1,
        "every changed quote and the initial book should reach the next frame"
    );
    all_waits.sort_unstable();
    latencies.sort_unstable();
    let all_p95 = all_waits[(all_waits.len() * 95).div_ceil(100) - 1];
    ensure!(latencies.len() > 100, "too few rendered quote samples");
    let p95 = latencies[(latencies.len() * 95).div_ceil(100) - 1];
    println!(
        "PTY {WIDTH}x{HEIGHT}, quotes={count}, stale_books={BURSTS}, quote_frames={}, all_frames={frames}, ws_bytes={bytes}, pty_bytes={drained}, final={last:?}, visible_p95_ms={:.3}, visible_max_ms={:.3}, all_waits={}, all_waits_p95_ms={:.3}",
        latencies.len(),
        p95.as_secs_f64() * 1000.,
        latencies.last().unwrap().as_secs_f64() * 1000.,
        all_waits.len(),
        all_p95.as_secs_f64() * 1000.
    );
    ensure!(
        p95 <= Duration::from_millis(50) && all_p95 <= Duration::from_millis(50),
        "display latency exceeded 50 ms"
    );
    Ok(())
}
