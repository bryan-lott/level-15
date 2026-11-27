//! Realistic workload: a Loro document per writer, typing one keystroke per update.
use loro::{ExportMode, LoroDoc, VersionVector};
use rand::{Rng, RngExt, SeedableRng, rngs::StdRng};

pub struct Typist {
    pub doc: LoroDoc,
    vv: VersionVector,
}

impl Typist {
    pub fn new(peer: u64) -> Self {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer).unwrap();
        let vv = doc.oplog_vv();
        Typist { doc, vv }
    }
    /// Insert `s` at `pos` (clamped) and return the update since the last call.
    pub fn type_at(&mut self, pos: usize, s: &str) -> Vec<u8> {
        let t = self.doc.get_text("body");
        let pos = pos.min(t.len_unicode());
        t.insert(pos, s).unwrap();
        self.doc.commit();
        self.take()
    }
    pub fn append(&mut self, s: &str) -> Vec<u8> {
        self.type_at(usize::MAX, s)
    }
    /// Updates since the last take.
    pub fn take(&mut self) -> Vec<u8> {
        let u = self.doc.export(ExportMode::updates(&self.vv)).unwrap();
        self.vv = self.doc.oplog_vv();
        u
    }
    pub fn text(&self) -> String {
        self.doc.get_text("body").to_string()
    }
}

/// Merge blobs into a fresh doc and return the body text.
pub fn merge(blobs: &[Vec<u8>]) -> String {
    let doc = LoroDoc::new();
    for b in blobs {
        doc.import(b).unwrap();
    }
    doc.get_text("body").to_string()
}

pub fn snapshot(blobs: &[Vec<u8>]) -> Vec<u8> {
    let doc = LoroDoc::new();
    for b in blobs {
        doc.import(b).unwrap();
    }
    doc.export(ExportMode::Snapshot).unwrap()
}

const VOCAB: &[&str] = &[
    "graph", "notecard", "memory", "river", "garden", "kernel", "lantern", "harbor", "orbit",
    "prism", "copper", "falcon", "meadow", "signal", "vector", "ember", "glacier", "cobalt",
    "willow", "tundra", "beacon", "quartz", "saffron", "thunder", "velvet", "atlas", "canyon",
    "drift", "echo", "fjord", "granite", "hollow", "ivory", "juniper", "kestrel", "lagoon",
    "mosaic", "nebula", "obsidian", "pepper", "quiver", "raven", "summit", "timber", "umber",
    "vortex", "walnut", "yarrow", "zephyr", "running", "runs", "ran", "planning", "plans", "café",
];

/// A Markdown card body with a heading, prose, a list, a `[[link]]`, and sometimes a mermaid block.
pub fn markdown_card(rng: &mut StdRng, n: usize, links: &[String]) -> (String, String) {
    let w = |rng: &mut StdRng| VOCAB[rng.random_range(0..VOCAB.len())];
    let title = format!("{} {} {n}", w(rng), w(rng));
    let mut body = format!("# {title}\n\n");
    for _ in 0..rng.random_range(2..5) {
        let len = rng.random_range(8..30);
        let s: Vec<&str> = (0..len).map(|_| w(rng)).collect();
        body.push_str(&s.join(" "));
        body.push_str(".\n\n");
    }
    body.push_str(&format!("- {}\n- {}\n\n", w(rng), w(rng)));
    for l in links {
        body.push_str(&format!("See [[{l}]].\n"));
    }
    if rng.random_bool(0.2) {
        body.push_str(&format!(
            "\n```mermaid\nflowchart LR\n  {} --> {}\n```\n",
            w(rng),
            w(rng)
        ));
    }
    (title, body)
}

pub fn rng(seed: u64) -> StdRng {
    StdRng::seed_from_u64(seed)
}

#[allow(dead_code)]
fn _assert_rng<R: Rng>() {}
