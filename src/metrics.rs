// Optional JSONL diagnostics. Fixed latency histograms bound memory across a full game.
use crate::domain::{Court, Match, Quotes};
use anyhow::Result;
use serde_json::json;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    time::{Duration, Instant},
};

pub struct Metrics {
    file: Option<BufWriter<File>>,
    started: Instant,
    last_report: Instant,
    previous: [Option<Instant>; 2],
    latency: [u64; 1002],
    all_latency: [u64; 1002],
    revisions: [u64; 2],
    coalesced: [u64; 2],
    unmeasured: u64,
    max_pending: [u64; 2],
    peak_rss: u64,
    frames: u64,
}

impl Metrics {
    pub fn open() -> Result<Self> {
        let file = std::env::var_os("NBA_HELPER_METRICS")
            .map(|path| OpenOptions::new().create(true).append(true).open(path))
            .transpose()?
            .map(BufWriter::new);
        let now = Instant::now();
        Ok(Self {
            file,
            started: now,
            last_report: now,
            previous: [None; 2],
            latency: [0; 1002],
            all_latency: [0; 1002],
            revisions: [0; 2],
            coalesced: [0; 2],
            unmeasured: 0,
            max_pending: [0; 2],
            peak_rss: 0,
            frames: 0,
        })
    }
    pub fn start(&mut self, game: &Match) -> Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        self.started = Instant::now();
        self.last_report = self.started;
        self.previous = [None; 2];
        self.latency.fill(0);
        self.all_latency.fill(0);
        self.revisions = [0; 2];
        self.coalesced = [0; 2];
        self.unmeasured = 0;
        self.max_pending = [0; 2];
        self.frames = 0;
        self.peak_rss = 0;
        writeln!(
            file,
            "{}",
            json!({"event":"open","game":game.id,"ticker":game.ticker,"teams":[game.away.code,game.home.code],"utc":chrono::Utc::now()})
        )?;
        file.flush()?;
        Ok(())
    }
    pub fn frame(&mut self, now: Instant, court: &Court, quotes: &Quotes) -> Result<()> {
        if self.file.is_none() {
            return Ok(());
        }
        self.frames += 1;
        let bucket = |t: Instant| {
            (now.saturating_duration_since(t).as_micros().div_ceil(1000)).min(1001) as usize
        };
        for (side, (arrival, delivery)) in [
            (court.arrival, &court.delivery),
            (quotes.arrival, &quotes.delivery),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(t) = arrival
                && self.previous[side] != Some(t)
            {
                self.previous[side] = Some(t);
                self.latency[bucket(t)] += 1;
            }
            let pending = delivery.revision.saturating_sub(self.revisions[side]);
            self.revisions[side] = delivery.revision;
            self.max_pending[side] = self.max_pending[side].max(pending);
            self.coalesced[side] += pending.saturating_sub(1);
            if let Some(history) = &delivery.recent {
                let retained = pending.min(history.len() as u64);
                self.unmeasured += pending - retained;
                for stamp in history.iter().rev().take(retained as usize) {
                    self.all_latency[bucket(*stamp)] += 1;
                }
            }
        }
        if self.frames == 1 || now - self.last_report >= Duration::from_secs(15) {
            self.report("sample", court, quotes)?;
        }
        Ok(())
    }
    pub fn finish(&mut self, court: &Court, quotes: &Quotes) -> Result<()> {
        self.report("close", court, quotes)
    }
    fn report(&mut self, event: &str, court: &Court, quotes: &Quotes) -> Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        let now = Instant::now();
        let proc_status = fs::read_to_string("/proc/self/status").unwrap_or_default();
        let proc_kib = |field: &str| {
            proc_status
                .lines()
                .find(|l| l.starts_with(field))?
                .split_whitespace()
                .nth(1)?
                .parse::<u64>()
                .ok()
        };
        let rss = proc_kib("VmRSS:");
        let kernel_peak = proc_kib("VmHWM:");
        self.peak_rss = self.peak_rss.max(rss.unwrap_or(0));
        let samples: u64 = self.latency.iter().sum();
        let p95 = percentile95(&self.latency);
        let elapsed = (now - self.started).as_secs_f64();
        let bytes = court.bytes + quotes.bytes;
        writeln!(
            file,
            "{}",
            json!({"event":event,"elapsed_s":elapsed,"frames":self.frames,"display_samples":samples,
            "receive_to_terminal_p95_ms":p95,"all_updates_to_frame_p95_ms":percentile95(&self.all_latency),
            "updates":self.revisions,"coalesced":self.coalesced,"pending_peak":self.max_pending,
            "unmeasured_updates":self.unmeasured,"process_peak_rss_kib":kernel_peak,"rss_kib":rss,"sampled_peak_rss_kib":self.peak_rss,"kalshi_bytes":court.bytes,"ws_bytes":quotes.bytes,
            "body_bytes_per_minute":(bytes as f64*60./elapsed.max(0.001)).round() as u64,
            "reconnects":[court.reconnects,quotes.reconnects],"pbp_ms":court.pbp_ms,"board_ms":court.board_ms,
            "board":court.board_status,"pbp":court.pbp_status,"market":quotes.status,"ready":quotes.ready,"phase":court.phase.label(),
            "plays":court.plays.len(),"lineups":court.lineups.each_ref().map(Option::is_some)})
        )?;
        file.flush()?;
        self.last_report = now;
        Ok(())
    }
}

fn percentile95(histogram: &[u64; 1002]) -> Option<usize> {
    let count: u64 = histogram.iter().sum();
    if count == 0 {
        return None;
    }
    let goal = (count * 95).div_ceil(100);
    let mut acc = 0;
    histogram.iter().position(|n| {
        acc += n;
        acc >= goal
    })
}
