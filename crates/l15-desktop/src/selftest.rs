//! `L15_SELFTEST=1 l15-desktop`: drives the real window like a user would (DOM events, a second
//! writer through the API), prints one `SELFTEST {...}` line to stderr and exits. It is how the
//! numbers in the README were measured; the logic it exercises is covered by cargo tests.
use l15_client::{Client, LiveCard};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// Run JS and wait for its `dioxus.send` (see `app::call` for why the script is kept alive).
async fn js<T: serde::de::DeserializeOwned>(code: &str) -> T {
    crate::app::call(code)
        .await
        .unwrap_or_else(|| panic!("eval failed: {code}"))
}

/// Wait up to `ms` for the JS expression to be truthy; returns how long it took.
async fn until(expr: &str, ms: u64) -> Option<f64> {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        if js::<bool>(&format!("dioxus.send(!!({expr}))")).await {
            return Some(t0.elapsed().as_secs_f64() * 1e3);
        }
        sleep(Duration::from_millis(5)).await;
    }
    None
}

/// (this process, this process + descendants) proportional set size in kB.
fn mem_tree_kb() -> (u64, u64) {
    let me = std::process::id();
    let mut procs: Vec<(u32, u32)> = vec![];
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(st) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(rest) = st.rsplit_once(')').map(|x| x.1) else {
            continue;
        };
        if let Some(pp) = rest.split_whitespace().nth(1).and_then(|s| s.parse().ok()) {
            procs.push((pid, pp));
        }
    }
    let mut set = vec![me];
    loop {
        let more: Vec<u32> = procs
            .iter()
            .filter(|(p, pp)| set.contains(pp) && !set.contains(p))
            .map(|x| x.0)
            .collect();
        if more.is_empty() {
            break;
        }
        set.extend(more);
    }
    let pss = |pid: u32| -> u64 {
        std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Pss:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
            })
            .unwrap_or(0)
    };
    (pss(me), set.iter().map(|p| pss(*p)).sum())
}

pub async fn run(api: String) {
    crate::trace::enable();
    let client = Client::new(&api);
    let mut out: Vec<(String, String)> = vec![];
    let mut rec = |k: &str, v: String| {
        eprintln!("selftest {k} = {v}");
        out.push((k.to_string(), v))
    };

    sleep(Duration::from_millis(1500)).await;
    let id = client
        .create("Selftest", "# Hi\n\nSome text here for the caret.\n")
        .await
        .expect("create");
    // The card list lives in the search overlay (Ctrl-K).
    js::<bool>("document.dispatchEvent(new KeyboardEvent('keydown', {key: 'k', ctrlKey: true, bubbles: true})); dioxus.send(true)").await;
    rec("list_shows_new_card", format!("{}", until("[...document.querySelectorAll('.list div')].some(d => d.textContent === 'Selftest')", 3000).await.is_some()));
    js::<bool>("[...document.querySelectorAll('.list div')].find(d => d.textContent === 'Selftest').click(); dioxus.send(true)").await;
    rec("open_shows_body", format!("{}", until("document.getElementById('ta') && document.getElementById('ta').value.startsWith('# Hi')", 3000).await.is_some()));
    // The preview is hidden until Ctrl-P.
    js::<bool>("document.dispatchEvent(new KeyboardEvent('keydown', {key: 'p', ctrlKey: true, bubbles: true})); dioxus.send(true)").await;
    rec("preview_rendered", format!("{}", until("document.querySelector('#pv h1') && document.querySelector('#pv h1').textContent === 'Hi'", 3000).await.is_some()));

    // Caret at 20, a peer inserts 7 chars at 0: the caret must end at 27.
    js::<bool>("const t = document.getElementById('ta'); t.focus(); t.setSelectionRange(20, 20); dioxus.send(true)").await;
    let mut peer = LiveCard::open(client.clone(), &id)
        .await
        .expect("peer open");
    peer.insert(0, "REMOTE ").expect("peer insert");
    let t0 = Instant::now();
    peer.push().await.expect("peer push");
    let ms = until(
        "document.getElementById('ta').value.startsWith('REMOTE ')",
        3000,
    )
    .await;
    rec(
        "remote_to_textarea_ms",
        format!("{:.0}", ms.unwrap_or(-1.0)),
    );
    let _ = t0;
    sleep(Duration::from_millis(100)).await;
    rec("caret_expected", "27".into());
    rec(
        "caret_after_remote_edit",
        format!(
            "{}",
            js::<i64>("dioxus.send(document.getElementById('ta').selectionStart)").await
        ),
    );
    rec(
        "preview_has_remote",
        format!(
            "{}",
            until(
                "document.getElementById('pv').textContent.includes('REMOTE')",
                2000
            )
            .await
            .is_some()
        ),
    );

    // A selection survives a remote edit before it.
    js::<bool>("const t = document.getElementById('ta'); t.focus(); t.setSelectionRange(10, 15); dioxus.send(true)").await;
    peer.insert(0, "AB").expect("peer insert");
    peer.push().await.expect("peer push");
    until("document.getElementById('ta').value.startsWith('AB')", 3000).await;
    sleep(Duration::from_millis(100)).await;
    rec("selection_expected", "12,17".into());
    rec(
        "selection_after_remote_edit",
        js::<String>("const t = document.getElementById('ta'); dioxus.send(t.selectionStart + ',' + t.selectionEnd)").await,
    );

    // Does the field's undo history survive a remote edit? Type with execCommand (which keeps
    // an undo entry), let a peer edit the start, then undo once.
    js::<bool>("const t = document.getElementById('ta'); t.focus(); t.setSelectionRange(t.value.length, t.value.length); document.execCommand('insertText', false, 'UNDOME'); await new Promise(r => setTimeout(r, 0)); dioxus.send(true)").await;
    sleep(Duration::from_millis(100)).await;
    peer.insert(0, "CD").expect("peer insert");
    peer.push().await.expect("peer push");
    until("document.getElementById('ta').value.startsWith('CD')", 3000).await;
    sleep(Duration::from_millis(100)).await;
    let undone = js::<String>("const t = document.getElementById('ta'); t.focus(); const ok = document.execCommand('undo'); await new Promise(r => setTimeout(r, 50)); dioxus.send(ok + ':' + t.value.includes('UNDOME') + ':' + t.value.startsWith('CD'))").await;
    rec("undo_after_remote_edit_ok_stillhas_startswithCD", undone);
    sleep(Duration::from_millis(600)).await;
    let local = js::<String>("dioxus.send(document.getElementById('ta').value)").await;
    let server = client.get(&id).await.expect("get").body;
    rec("server_matches_after_undo", format!("{}", local == server));

    // Preview: remote images are not loaded (neither from Markdown nor injected by script, which
    // the CSP stops), and a link click does not navigate the WebView.
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let h = hits.clone();
    std::thread::spawn(move || {
        for _ in listener.incoming().flatten() {
            h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let at = js::<i64>("dioxus.send(document.getElementById('ta').value.length)").await;
    peer.pull().await.expect("pull");
    peer.insert(
        at as usize,
        &format!(
            "\n\n![beacon](http://127.0.0.1:{port}/md.png) [lnk](https://example.invalid/x)\n"
        ),
    )
    .expect("peer insert");
    peer.push().await.expect("peer push");
    rec(
        "preview_has_link",
        format!(
            "{}",
            until(
                "[...document.querySelectorAll('#pv a')].some(a => a.textContent === 'lnk')",
                3000
            )
            .await
            .is_some()
        ),
    );
    js::<bool>(&format!("new Image().src = 'http://127.0.0.1:{port}/script.png'; await new Promise(r => setTimeout(r, 500)); dioxus.send(true)")).await;
    rec(
        "preview_has_img_element",
        js::<String>("dioxus.send(String(!!document.querySelector('#pv img')))").await,
    );
    let href_before = js::<String>("dioxus.send(location.href)").await;
    js::<bool>("[...document.querySelectorAll('#pv a')].find(a => a.textContent === 'lnk').click(); await new Promise(r => setTimeout(r, 500)); dioxus.send(true)").await;
    let href_after = js::<String>("dioxus.send(location.href)").await;
    rec(
        "link_click_left_webview_alone",
        format!(
            "{}",
            href_before == href_after
                && until("document.getElementById('ta') !== null", 1000)
                    .await
                    .is_some()
        ),
    );
    rec(
        "loopback_connections_from_preview",
        hits.load(std::sync::atomic::Ordering::SeqCst).to_string(),
    );

    // Typing 50 characters at the end, as input events; time until the preview shows each.
    js::<bool>("const t = document.getElementById('ta'); t.focus(); t.setSelectionRange(t.value.length, t.value.length); dioxus.send(true)").await;
    let mut lat = vec![];
    for i in 0..50 {
        let before =
            js::<i64>("dioxus.send(document.getElementById('pv').textContent.length)").await;
        let ch = if i % 10 == 9 { "\\n\\n" } else { "x" };
        let t0 = Instant::now();
        let r = js::<String>(&format!("try {{ const t = document.getElementById('ta'); t.setRangeText('{ch}', t.selectionStart, t.selectionEnd, 'end'); t.dispatchEvent(new InputEvent('input', {{bubbles: true, inputType: 'insertText', data: '{ch}'}})); await new Promise(r => setTimeout(r, 0)); dioxus.send('ok'); }} catch (e) {{ dioxus.send('ERR ' + e); }}")).await;
        assert_eq!(r, "ok");
        if ch == "x" {
            until(
                &format!("document.getElementById('pv').textContent.length > {before}"),
                2000,
            )
            .await;
            lat.push(t0.elapsed().as_secs_f64() * 1e3);
        }
    }
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    rec(
        "keystroke_to_preview_ms_p50",
        format!("{:.0}", lat[lat.len() / 2]),
    );
    rec(
        "typing_input_to_preview_polled_ms_p50",
        format!("{:.0}", lat[lat.len() / 2]),
    );
    rec(
        "keystroke_to_preview_ms_p95",
        format!("{:.0}", lat[lat.len() * 95 / 100]),
    );
    rec(
        "typing_input_to_preview_polled_ms_p95",
        format!("{:.0}", lat[lat.len() * 95 / 100]),
    );
    sleep(Duration::from_millis(900)).await; // debounce + push
    let local = js::<String>("dioxus.send(document.getElementById('ta').value)").await;
    let server = client.get(&id).await.expect("get").body;
    rec("server_matches_textarea", format!("{}", local == server));

    // The same typing while the field of cards re-ranks and slides. 40 cards whose words the
    // typed text keeps naming, so the nearest cards change every few hundred milliseconds; the
    // page counts the transitions that start and the animation frames it gets.
    for i in 0..40 {
        // Each card also names its next two neighbours, so a topic in the text lifts three cards and
        // the ranking keeps changing as the text moves on.
        let (a, b) = ((i + 1) % 40, (i + 2) % 40);
        client
            .create(
                &format!("Topic {i}"),
                &format!(
                    "topic{i} topic{a} topic{b} is about some things. I wrote this down after a long conversation, and the details are still fresh enough to be useful. The main point is to keep it small: one idea, in plain words, with a pointer to the next card. Later I want to link this to the cards on the same subject and see which ones turn out to be related, and which are only close in words."
                ),
            )
            .await
            .expect("create topic");
    }
    sleep(Duration::from_millis(600)).await;
    // Experiments: `L15_SELFTEST_CSS` is injected as a style sheet before the field is measured.
    if let Ok(css) = std::env::var("L15_SELFTEST_CSS") {
        let css = css.replace('\\', "\\\\").replace('\'', "\\'");
        js::<bool>(&format!("const st = document.createElement('style'); st.textContent = '{css}'; document.head.appendChild(st); dioxus.send(true)")).await;
    }
    js::<bool>("window.__tr = 0; document.addEventListener('transitionstart', (e) => { if (e.target.classList && e.target.classList.contains('card') && e.propertyName === 'transform') window.__tr++; }, true); window.__fr = []; const f = (t) => { window.__fr.push(t); requestAnimationFrame(f); }; requestAnimationFrame(f); dioxus.send(true)").await;
    js::<bool>("const t = document.getElementById('ta'); t.focus(); t.setSelectionRange(t.value.length, t.value.length); dioxus.send(true)").await;
    // The page's own view of the same latency (no polling): from the input event to the first
    // change of the preview, plus the hop recorder (`trace::HOOK_JS`).
    js::<bool>("window.__t0 = 0; window.__tm = 0; window.__fm = 0; new MutationObserver((l) => { window.__fm += l.length; }).observe(document.getElementById('field'), {subtree: true, childList: true, attributes: true, characterData: true}); new MutationObserver(() => { if (window.__tm < window.__t0) window.__tm = performance.now(); }).observe(document.getElementById('pv'), {subtree: true, childList: true, characterData: true}); dioxus.send(true)").await;
    rec(
        "hop_hooks_found",
        format!("{}", js::<bool>(crate::trace::HOOK_JS).await),
    );
    rec("gdk_probe", crate::trace::gdk_probe());
    rec(
        "page_size_and_device_pixel_ratio",
        js::<String>("dioxus.send(`${innerWidth}x${innerHeight} @${devicePixelRatio}`)").await,
    );
    // Page clock (performance.now) against CLOCK_MONOTONIC: the reading from the round trip with
    // the shortest wait, as (monotonic - page clock) in ns, plus how long that wait was.
    let mut best = (i64::MAX, 0i64);
    for _ in 0..200 {
        let a = crate::trace::mono_ns();
        let p = js::<f64>(crate::trace::NOW_JS).await;
        let b = crate::trace::mono_ns();
        if b - a < best.0 {
            best = (b - a, (a + b) / 2 - (p * 1e6) as i64);
        }
    }
    let (clock_rtt_ns, clock_offset_ns) = best;
    rec("clock_roundtrip_us_min", format!("{}", clock_rtt_ns / 1000));
    // Words are joined by no-break spaces: the preview collapses an ordinary space at the end of the
    // text, so typing one would never show there (and the wait for it would time out).
    let slide_text: String = (0..14)
        .map(|i| format!("\u{a0}topic{}", (i * 2 + 3) % 40))
        .collect::<Vec<_>>()
        .join("");
    // Words no card contains: the text near the caret changes, the nearest cards do not.
    let still_text: String = "\u{a0}qzx".repeat(14);
    let mut phases: Vec<(String, String, String)> = vec![];
    let profile = std::env::var("L15_SELFTEST_PROFILE").ok();
    if profile.is_some() {
        crate::prof::start();
    }
    // The sliding phase comes first, from the field the topic cards just filled; the others
    // then measure that same field frozen, and hidden.
    for (name, text, css) in [
        // The old name: the sliding phase keeps the keys the README has always quoted.
        ("field_animating", &slide_text, None),
        ("field_still", &still_text, None),
        (
            "field_hidden",
            &still_text,
            Some("#field { display: none !important }"),
        ),
    ] {
        if let Some(css) = css {
            js::<bool>(&format!("let st = document.getElementById('__phase_css'); if (!st) {{ st = document.createElement('style'); st.id = '__phase_css'; document.head.appendChild(st); }} st.textContent = '{css}'; dioxus.send(true)")).await;
            sleep(Duration::from_millis(600)).await;
        }
        sleep(Duration::from_millis(1200)).await; // let the last re-rank settle
        // The field is frozen (the page's mouseenter: re-ranks wait) for the still phases, so
        // they measure a field full of cards that does not move.
        if name != "field_animating" {
            js::<bool>("document.getElementById('field').dispatchEvent(new MouseEvent('mouseenter')); dioxus.send(true)").await;
            sleep(Duration::from_millis(300)).await;
        }
        let t_start = crate::trace::mono_ns();
        let js_dump = typing_phase(name, text, &mut rec).await;
        phases.push((name.to_string(), format!("{t_start}"), js_dump));
    }
    if let Some(path) = &profile {
        crate::prof::dump(path);
    }
    if let Ok(path) = std::env::var("L15_SELFTEST_TRACE") {
        let (marks, gdk) = crate::trace::dump();
        let phases: Vec<String> = phases
            .iter()
            .map(|(n, t, d)| format!("{{\"name\":\"{n}\",\"t_start_ns\":{t},\"page\":{d}}}"))
            .collect();
        let _ = std::fs::write(
            path,
            format!(
                "{{\"clock_offset_ns\":{clock_offset_ns},\"clock_rtt_ns\":{clock_rtt_ns},\"rust\":{marks},\"gdk\":{gdk},\"phases\":[{}]}}",
                phases.join(",")
            ),
        );
    }

    // Title typing.
    js::<bool>("const t = document.querySelector('input.title'); t.value = 'Renamed'; t.dispatchEvent(new InputEvent('input', {bubbles: true})); await new Promise(r => setTimeout(r, 0)); dioxus.send(true)").await;
    sleep(Duration::from_millis(900)).await;
    rec(
        "title_pushed",
        format!("{}", client.get(&id).await.expect("get").title == "Renamed"),
    );
    js::<bool>("document.dispatchEvent(new KeyboardEvent('keydown', {key: 'k', ctrlKey: true, bubbles: true})); dioxus.send(true)").await;
    rec("list_shows_rename", format!("{}", until("[...document.querySelectorAll('.list div')].some(d => d.textContent === 'Renamed')", 3000).await.is_some()));

    // Ctrl-N: a new card, with the title field focused.
    js::<bool>("document.querySelector('.app').dispatchEvent(new KeyboardEvent('keydown', {key: 'n', ctrlKey: true, bubbles: true})); await new Promise(r => setTimeout(r, 0)); dioxus.send(true)").await;
    rec("ctrl_n_focuses_new_title", format!("{}", until("document.activeElement && document.activeElement.className === 'title' && document.activeElement.value === 'Untitled'", 3000).await.is_some()));
    sleep(Duration::from_millis(2500)).await;
    let (own, total) = mem_tree_kb();
    rec("pss_kb_self_idle", own.to_string());
    rec("pss_kb_process_tree_idle", total.to_string());

    let fields: Vec<String> = out
        .iter()
        .map(|(k, v)| format!("\"{k}\": \"{v}\""))
        .collect();
    eprintln!("SELFTEST {{{}}}", fields.join(", "));
    sleep(Duration::from_millis(300)).await;
    std::process::exit(0);
}

/// Type `text` one character at a time at a typist's pace into the textarea (synthetic input
/// events, as always here), recording per keystroke: how long until a polled check sees the
/// preview grow (`input_to_preview_polled`, Rust clock, includes the eval round trips) and how
/// long until the page's own MutationObserver sees the preview change (`input_to_preview_mutation`,
/// page clock). Neither includes painting or presentation; the hop trace (`trace`) does. Returns
/// the page's raw records as JSON.
async fn typing_phase(p: &str, text: &str, rec: &mut impl FnMut(&str, String)) -> String {
    js::<bool>("window.__tr = 0; window.__fm = 0; window.__fr = []; dioxus.send(true)").await;
    rec(
        &format!("{p}_field_at_start"),
        js::<String>("const f = document.getElementById('field'); dioxus.send(`cards=${document.querySelectorAll('.card').length} frozen=${f && f.dataset.frozen} queued=${f && f.dataset.queued} hover=${f && f.matches(':hover')} active=${document.activeElement && document.activeElement.id} titles=${[...document.querySelectorAll('.card .ctitle')].map(x => x.textContent).join('|')}`)").await,
    );
    js::<bool>(crate::trace::HOOK_JS).await;
    let mut lat = vec![];
    let mut inpage = vec![];
    // `L15_SELFTEST_QUIET=1`: the whole typing runs inside one script in the page (no polling,
    // no reads between keystrokes, 60 ms apart), so the harness adds no load of its own; only the
    // page's and Rust's own timestamps are kept (the hop trace), not the polled latencies.
    if std::env::var_os("L15_SELFTEST_QUIET").is_some() {
        let codes: Vec<String> = text.chars().map(|c| (c as u32).to_string()).collect();
        let r = js::<String>(&format!("try {{ const t = document.getElementById('ta'); for (const code of [{}]) {{ const ch = String.fromCodePoint(code); const r = {{ d: performance.now() }}; t.setRangeText(ch, t.selectionStart, t.selectionEnd, 'end'); t.dispatchEvent(new InputEvent('input', {{bubbles: true, inputType: 'insertText', data: ch}})); r.a = performance.now(); r.seq = window.__l15.seq; window.__h.rec.push(r); await new Promise(r => setTimeout(r, 60)); }} dioxus.send('ok'); }} catch (e) {{ dioxus.send('ERR ' + e); }}", codes.join(","))).await;
        assert_eq!(r, "ok");
    } else {
        for ch in text.chars() {
            let before =
                js::<i64>("dioxus.send(document.getElementById('pv').textContent.length)").await;
            let t0 = Instant::now();
            let r = js::<String>(&format!("try {{ const t = document.getElementById('ta'); const r = {{ d: performance.now() }}; window.__t0 = r.d; t.setRangeText('{ch}', t.selectionStart, t.selectionEnd, 'end'); t.dispatchEvent(new InputEvent('input', {{bubbles: true, inputType: 'insertText', data: '{ch}'}})); r.a = performance.now(); r.seq = window.__l15.seq; window.__h.rec.push(r); await new Promise(r => setTimeout(r, 0)); dioxus.send('ok'); }} catch (e) {{ dioxus.send('ERR ' + e); }}")).await;
            assert_eq!(r, "ok");
            until(
                &format!("document.getElementById('pv').textContent.length > {before}"),
                2000,
            )
            .await;
            lat.push(t0.elapsed().as_secs_f64() * 1e3);
            inpage.push(js::<f64>("dioxus.send(window.__tm - window.__t0)").await);
            // A typist's pace, not a burst: the field gets its turn between keystrokes.
            sleep(Duration::from_millis(30)).await;
        }
    }
    sleep(Duration::from_millis(900)).await; // let the last re-rank slide
    let slowest: Vec<f64> = {
        let mut s = lat.clone();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        s[s.len().saturating_sub(10)..].to_vec()
    };
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    inpage.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let q = |v: &[f64], pc: usize| {
        format!(
            "{:.0}",
            v[(v.len() * pc / 100).min(v.len().saturating_sub(1))]
        )
    };
    // Old names (they said "keystroke_to_preview" and "page_internal"; see the README) stay
    // for the sliding phase, which is the one the README has always quoted.
    let old = p == "field_animating";
    if !lat.is_empty() {
        rec(&format!("{p}_keystrokes"), format!("{}", lat.len()));
        rec(&format!("{p}_input_to_preview_polled_ms_p50"), q(&lat, 50));
        rec(&format!("{p}_input_to_preview_polled_ms_p95"), q(&lat, 95));
        rec(
            &format!("{p}_input_to_preview_mutation_ms_p50"),
            q(&inpage, 50),
        );
        rec(
            &format!("{p}_input_to_preview_mutation_ms_p95"),
            q(&inpage, 95),
        );
        rec(
            &format!("{p}_input_to_preview_polled_ms_slowest_10"),
            format!("{slowest:.0?}"),
        );
        if old {
            rec("field_animating_keystroke_to_preview_ms_p50", q(&lat, 50));
            rec("field_animating_keystroke_to_preview_ms_p95", q(&lat, 95));
            rec("field_animating_page_internal_ms_p50", q(&inpage, 50));
            rec("field_animating_page_internal_ms_p95", q(&inpage, 95));
            rec(
                "field_animating_keystroke_ms_slowest_10",
                format!("{slowest:.0?}"),
            );
        }
    }
    let mutations = js::<i64>("dioxus.send(window.__fm)").await;
    let transitions = js::<i64>("dioxus.send(window.__tr)").await;
    rec(
        &format!("{p}_dom_mutations_during_typing"),
        format!("{mutations}"),
    );
    rec(
        &format!("{p}_card_transitions_started"),
        format!("{transitions}"),
    );
    if old {
        rec("field_dom_mutations_during_typing", format!("{mutations}"));
        rec("field_card_transitions_started", format!("{transitions}"));
    }
    let frames = js::<Vec<f64>>("dioxus.send(window.__fr)").await;
    let gaps: Vec<f64> = frames.windows(2).map(|w| w[1] - w[0]).collect();
    if let (Some(first), Some(last)) = (frames.first(), frames.last()) {
        let fps = format!(
            "{:.1}",
            (frames.len() as f64 - 1.0) / ((last - first) / 1e3)
        );
        let worst = format!("{:.0}", gaps.iter().cloned().fold(0.0, f64::max));
        rec(&format!("{p}_page_frames_per_second"), fps.clone());
        rec(&format!("{p}_page_frame_gap_worst_ms"), worst.clone());
        if old {
            rec("page_frames_per_second_during_typing_and_slides", fps);
            rec("page_frame_gap_worst_ms", worst);
        }
    }
    js::<String>("dioxus.send(JSON.stringify({ raf: window.__h.raf, ws: window.__h.ws, recv: window.__h.recv, flush: window.__h.flush, mut: window.__h.mut, rec: window.__h.rec, interp: window.__h.interp, tr: window.__tr, fm: window.__fm }))").await
}
