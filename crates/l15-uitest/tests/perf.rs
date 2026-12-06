//! Timing of the field on a 2,000-card store, with a real window and real input. Slow (it
//! creates 2,000 cards) and only meaningful with the optimised binaries, so it runs only when
//! asked for:
//!
//!     L15_PERF=1 UITEST_RELEASE=1 UITEST_THREADS=1 scripts/uitest.sh --test perf
//!
//! It prints `PERF ...` lines: typing stopped -> the card is in the foreground, typing stopped ->
//! the field has settled (nothing moved for 200 ms), and the animation frame rate while the cards
//! slide. Frames are `requestAnimationFrame` callbacks in the page (what the page gets to draw),
//! not what the X server puts on a screen.
mod common;

use l15_uitest::harness;
use std::time::{Duration, Instant};

/// A deterministic word list and a generator over it (an LCG: no dependency, same text every run).
fn vocab() -> Vec<String> {
    (0..400).map(|i| format!("w{i}")).collect()
}
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n
    }
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p).round() as usize]
}

#[tokio::test(flavor = "multi_thread")]
async fn the_field_on_a_two_thousand_card_store() {
    if std::env::var_os("L15_PERF").is_none() {
        eprintln!("SKIPPED the_field_on_a_two_thousand_card_store: set L15_PERF=1");
        return;
    }
    let Some(h) = harness!("perf_field") else {
        return;
    };
    let client = h.client();
    let words = vocab();
    let mut rng = Lcg(42);
    let t0 = Instant::now();
    let mut ids = vec![];
    for i in 0..2000 {
        let body: Vec<&str> = (0..30)
            .map(|_| words[rng.next(words.len())].as_str())
            .collect();
        ids.push(
            client
                .create(
                    &format!("Card {i}"),
                    &format!("zq{i}x yk{i}q {}", body.join(" ")),
                )
                .await
                .unwrap(),
        );
    }
    let draft_id = client.create("Perf draft", "").await.unwrap();
    eprintln!("PERF created 2000 cards in {:?}", t0.elapsed());
    common::start_writing(&h, "Perf draft");
    h.wait_for("the draft open", |s| s.open.is_some());
    h.settle();

    let (mut to_front, mut to_settled, mut fps, mut worst_gap, mut p95_gap) =
        (vec![], vec![], vec![], vec![], vec![]);
    for round in 0..8usize {
        let target = 150 + round * 237;
        let extra: Vec<&str> = (0..2)
            .map(|_| words[rng.next(words.len())].as_str())
            .collect();
        // `zq{target}x yk{target}q` are two words only the target card has: together they outweigh any two
        // common words another card shares with the text. The paragraph before is a filler with no
        // word to match (the query is this paragraph and the one before it): else the previous
        // round's target, matched by its own unique word, would tie with this one on score.
        let para = format!(
            "notes on zq{target}x yk{target}q and {}\n\nok so\n\n",
            extra.join(" ")
        );
        let _ = h.frames();
        h.type_text(&para);
        let typed = Instant::now();
        let id = &ids[target];
        // Front: poll fast. Settled: nothing in the snapshot changed for 200 ms.
        let (mut front_at, mut last_n, mut last_change) = (None, 0, Instant::now());
        let settled_at = loop {
            let Some(s) = h.state() else { continue };
            if s.n != last_n {
                last_n = s.n;
                last_change = Instant::now();
            }
            if front_at.is_none() && s.card(id).is_some_and(|c| c.front()) {
                front_at = Some(typed.elapsed());
            }
            if front_at.is_some() && last_change.elapsed() >= Duration::from_millis(200) {
                break last_change.duration_since(typed);
            }
            if typed.elapsed() >= Duration::from_secs(15) {
                let paras: Vec<String> = s
                    .body
                    .clone()
                    .unwrap_or_default()
                    .split("\n\n")
                    .filter(|p| !p.trim().is_empty())
                    .map(str::to_string)
                    .collect();
                let last2 = paras[paras.len().saturating_sub(2)..].join(" ");
                let hits = client
                    .related(&format!("Perf draft {last2}"), &draft_id, 20)
                    .await
                    .unwrap();
                let rank = hits.iter().position(|x| x.id == *id);
                let scores: Vec<String> = hits.iter().map(|x| format!("{:.1}", x.score)).collect();
                eprintln!("PERF DEBUG server rank of target {rank:?}; scores {scores:?}");
                eprintln!("PERF DEBUG field slots {:?}", s.positions());
            }
            assert!(
                typed.elapsed() < Duration::from_secs(15),
                "the field never settled: front at {front_at:?}, snapshot {last_n} changed {:?} ago, target card {:?}",
                last_change.elapsed(),
                s.card(id).map(|c| (c.slot(), c.depth()))
            );
            std::thread::sleep(Duration::from_millis(4));
        };
        let frames = h.frames();
        // Frames while the cards were moving: from the front moment to the settled moment.
        let from = frames.len().saturating_sub(1);
        let _ = from;
        let mut gaps: Vec<f64> = frames.windows(2).map(|w| w[1] - w[0]).collect();
        let span = frames.last().unwrap_or(&0.0) - frames.first().unwrap_or(&0.0);
        eprintln!(
            "PERF round {round}: card in front {:?}, settled {:?} after the last key; {} frames in {:.0} ms",
            front_at.unwrap(),
            settled_at,
            frames.len(),
            span
        );
        to_front.push(front_at.unwrap().as_secs_f64() * 1e3);
        to_settled.push(settled_at.as_secs_f64() * 1e3);
        // Only the window the animation ran in counts: the last 600 ms of frames up to settling.
        if frames.len() > 10 && !gaps.is_empty() {
            let tail = frames.last().unwrap();
            let moving: Vec<f64> = frames
                .iter()
                .copied()
                .filter(|t| tail - t <= 800.0 && tail - t >= 200.0)
                .collect();
            if moving.len() > 3 {
                let dur = moving.last().unwrap() - moving.first().unwrap();
                fps.push((moving.len() - 1) as f64 / (dur / 1e3));
            }
            worst_gap.push(gaps.iter().cloned().fold(0.0, f64::max));
            p95_gap.push(percentile(&mut gaps, 0.95));
        }
    }
    let med = |v: &mut Vec<f64>| {
        if v.is_empty() {
            f64::NAN
        } else {
            percentile(v, 0.5)
        }
    };
    eprintln!(
        "PERF summary (8 rounds, 2000 cards): typing stopped -> card in front p50 {:.0} ms p95 {:.0} ms; -> settled p50 {:.0} ms p95 {:.0} ms",
        med(&mut to_front.clone()),
        percentile(&mut to_front, 0.95),
        med(&mut to_settled.clone()),
        percentile(&mut to_settled, 0.95)
    );
    eprintln!(
        "PERF summary frame rate during the slide: median {:.1} fps; frame gap p95 {:.1} ms, worst {:.1} ms",
        med(&mut fps),
        med(&mut p95_gap),
        worst_gap.iter().cloned().fold(0.0, f64::max)
    );
}
