//! A scripted second writer for experiments: `peer <api> <card-id> <pos> <text> [times] [ms]`.
//! Inserts `text` at char `pos` of the card `times` times, `ms` apart, pushing each as a CRDT op.
use l15_dioxus_spike::{api::Api, edit};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let api = Api::new(&a[1], "peer");
    let (id, pos, text) = (&a[2], a[3].parse::<usize>()?, &a[4]);
    let times: usize = a.get(5).map_or(1, |s| s.parse().unwrap_or(1));
    let ms: u64 = a.get(6).map_or(500, |s| s.parse().unwrap_or(500));
    let mut card = api.open(id, 777).await?;
    for _ in 0..times {
        let since = card.version();
        edit::apply(
            &mut card,
            &edit::Edit {
                pos,
                del: 0,
                ins: text.clone(),
            },
        )?;
        api.push(id, &card, &since).await?;
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    Ok(())
}
