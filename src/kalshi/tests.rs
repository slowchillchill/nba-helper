use super::*;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[test]
fn identifies_both_teams_from_modern_and_older_milestones() {
    let (a, h) = ticker_teams("KXNBAGAME-26NOV27GSWPOR").unwrap();
    assert_eq!([a.code, h.code], ["GSW", "POR"]);
    let (a, h) = title_teams("Houston vs Oklahoma City");
    assert_eq!([a.code, h.code], ["HOU", "OKC"]);
    let (a, h) = title_teams("GS Warriors at LA Clippers");
    assert_eq!([a.code, h.code], ["GSW", "LAC"]);
    let (a, h) = title_teams("TBD at NY Knicks");
    assert_eq!([a.code, h.code], ["TBD", "NYK"]);
}

async fn scripted(
    mut socket: TcpStream,
    boards: Arc<AtomicUsize>,
    details: Arc<AtomicUsize>,
    inflight: Arc<AtomicUsize>,
) {
    let mut buf = [0; 1024];
    let mut used = 0;
    while !buf[..used].windows(4).any(|v| v == b"\r\n\r\n") {
        let n = socket.read(&mut buf[used..]).await.unwrap();
        if n == 0 {
            return;
        }
        used += n;
    }
    let line = String::from_utf8_lossy(&buf[..used]);
    let (status, body) = if line.starts_with("GET /game/game_stats ") {
        assert_eq!(inflight.fetch_add(1, SeqCst), 0, "overlapping stats");
        let n = details.fetch_add(1, SeqCst);
        if n == 0 {
            tokio::time::sleep(Duration::from_millis(1350)).await;
        }
        let id = if n == 0 {
            10
        } else if boards.load(SeqCst) >= 5 {
            21
        } else {
            11
        };
        let event = json!({"play_id":format!("txodds:{id}"), "description":format!("play {id}"),"clock":"01:00","event_type":"rebound"});
        let five = |attr| json!({"attribution":attr,"event_type":"lineupchange","description":"lineup change (a,b,c,d,e)","clock":"03:00"});
        inflight.fetch_sub(1, SeqCst);
        (
            200,
            json!({"pbp":{"periods":[{"period_number":3,"events":[event,five("A"),five("H")]}]}}),
        )
    } else {
        let n = boards.fetch_add(1, SeqCst);
        if n == 2 {
            (503, json!({}))
        } else {
            let id = match n {
                0 => 10,
                1..=3 => 11,
                _ => 21,
            };
            (
                200,
                json!({"live_data":{"milestone_id":"game","details":{"status":if n>=4 {"closed"} else {"inprogress"},
                "period":3,"period_remaining_time":"01:00","last_play":format!("play {id}"),"last_updated_ts":id,
                "txodds_last_play_id":id,"away_points":61,"home_points":60}}}),
            )
        }
    };
    let body = body.to_string();
    let headers = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(body.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn slow_detail_does_not_block_board_and_reconnection_restores_lineups() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/game", listener.local_addr().unwrap());
    let boards = Arc::new(AtomicUsize::new(0));
    let details = Arc::new(AtomicUsize::new(0));
    let inflight = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::spawn(scripted(
                socket,
                boards.clone(),
                details.clone(),
                inflight.clone(),
            ));
        }
    });
    let game = Match {
        id: "game".into(),
        start: Utc::now(),
        away: team("DAL").unwrap(),
        home: team("PHX").unwrap(),
        phase: Phase::Live,
        board_available: true,
        team_ids: ["A".into(), "H".into()],
        ticker: None,
    };
    let (tx, mut rx) = watch::channel(Court::default());
    let task = tokio::spawn(follow_game(
        Client::builder().no_proxy().build().unwrap(),
        game,
        tx,
        base,
    ));
    let mut saw_second_while_loading = false;
    let mut saw_disconnection = false;
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            rx.changed().await.unwrap();
            let s = rx.borrow_and_update();
            if s.plays.back().is_some_and(|p| p.text == "play 11") && s.pbp_ms.is_none() {
                saw_second_while_loading = true;
                assert_eq!(s.lineup_status, [LineupStatus::Loading; 2]);
            }
            if s.board_status.contains("503") {
                saw_disconnection = true;
                assert!(s.lineups.iter().all(Option::is_none));
                assert_eq!(s.lineup_status, [LineupStatus::Disconnected; 2]);
            }
            if s.phase == Phase::Final
                && s.pbp_status == "在线"
                && s.plays
                    .back()
                    .is_some_and(|p| p.text == "play 21" && p.kind == "篮板")
            {
                assert!(s.lineups.iter().all(Option::is_some));
                assert_eq!(s.lineup_status, [LineupStatus::Confirmed; 2]);
                assert_eq!(s.plays.len(), 3);
                assert_eq!(s.reconnects, 1);
                break;
            }
        }
    })
    .await
    .expect("live collector stalled");
    assert!(saw_second_while_loading && saw_disconnection);
    drop(rx);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    server.abort();
}
