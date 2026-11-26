//! MongoDB 8.3 adapter: one document per blob, change streams for the feed,
//! `$search` (mongot, Lucene) for full text, a multikey index for backlinks.
use crate::store::{Blob, Store};
use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt, TryStreamExt};
use mongodb::bson::{Bson, Document, doc, oid::ObjectId, spec::BinarySubtype, Binary};
use mongodb::{Client, Collection, IndexModel, options::ReplaceOptions};

pub struct Mongo {
    blobs: Collection<Document>,
    idx: Collection<Document>,
}

impl Mongo {
    pub async fn connect(uri: &str) -> Result<Self> {
        let c = Client::with_uri_str(uri).await?;
        let db = c.database("level15");
        let blobs = db.collection::<Document>("blobs");
        let idx = db.collection::<Document>("idx");
        blobs.create_index(IndexModel::builder().keys(doc! {"card": 1}).build()).await?;
        idx.create_index(IndexModel::builder().keys(doc! {"links": 1}).build()).await?;
        // A search index is created asynchronously by mongot; creating it twice is an error.
        let existing = db.run_command(doc! {"listSearchIndexes": "idx"}).await;
        let has = existing
            .ok()
            .and_then(|d| d.get_document("cursor").ok().and_then(|c| c.get_array("firstBatch").ok()).map(|a| !a.is_empty()))
            .unwrap_or(false);
        if !has {
            db.run_command(doc! {
                "createSearchIndexes": "idx",
                "indexes": [{"name": "default", "definition": {"mappings": {"dynamic": false, "fields": {
                    "text": {"type": "string", "analyzer": "lucene.english"}}}}}]
            })
            .await
            .context("createSearchIndexes")?;
        }
        // Querying a search index before it is queryable is an error, not an empty result.
        let t0 = std::time::Instant::now();
        loop {
            let st: Vec<Document> = idx.aggregate(vec![doc! {"$listSearchIndexes": {}}]).await?.try_collect().await?;
            if st.iter().any(|d| d.get_bool("queryable").unwrap_or(false)) {
                break;
            }
            anyhow::ensure!(t0.elapsed().as_secs() < 120, "search index not queryable after 120s");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok(Mongo { blobs, idx })
    }
}

#[async_trait]
impl Store for Mongo {
    fn name(&self) -> &'static str {
        "mongo"
    }
    async fn reset(&self) -> Result<()> {
        self.blobs.delete_many(doc! {}).await?;
        self.idx.delete_many(doc! {}).await?;
        Ok(())
    }
    async fn append(&self, card: &str, author: &str, bytes: &[u8]) -> Result<String> {
        let r = self
            .blobs
            .insert_one(doc! {"card": card, "author": author,
                "bytes": Binary { subtype: BinarySubtype::Generic, bytes: bytes.to_vec() }})
            .await?;
        Ok(r.inserted_id.as_object_id().context("oid")?.to_hex())
    }
    async fn load(&self, card: &str) -> Result<Vec<Blob>> {
        let docs: Vec<Document> = self.blobs.find(doc! {"card": card}).await?.try_collect().await?;
        docs.into_iter()
            .map(|d| {
                let bytes = match d.get("bytes") {
                    Some(Bson::Binary(b)) => b.bytes.clone(),
                    _ => vec![],
                };
                Ok(Blob { id: d.get_object_id("_id")?.to_hex(), author: d.get_str("author")?.into(), bytes })
            })
            .collect()
    }
    async fn compact(&self, card: &str, author: &str, snapshot: &[u8], covered: &[String]) -> Result<()> {
        self.append(card, author, snapshot).await?;
        let ids: Vec<ObjectId> = covered.iter().map(|s| ObjectId::parse_str(s)).collect::<Result<_, _>>()?;
        self.blobs.delete_many(doc! {"_id": {"$in": ids}}).await?;
        Ok(())
    }
    async fn put_index(&self, card: &str, title: &str, body: &str, links: &[String]) -> Result<()> {
        self.idx
            .replace_one(doc! {"_id": card}, doc! {"_id": card, "title": title, "body": body,
                "text": format!("{title} {body}"), "links": links})
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await?;
        Ok(())
    }
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let words = crate::mem::words(query);
        if words.is_empty() {
            return Ok(vec![]);
        }
        let must: Vec<Document> = words.iter().map(|w| doc! {"text": {"query": w, "path": "text"}}).collect();
        let pipeline = vec![
            doc! {"$search": {"index": "default", "compound": {"must": must}}},
            doc! {"$limit": limit as i64},
            doc! {"$project": {"_id": 1}},
        ];
        let docs: Vec<Document> = self.idx.aggregate(pipeline).await?.try_collect().await?;
        Ok(docs.iter().filter_map(|d| d.get_str("_id").ok().map(String::from)).collect())
    }
    async fn backlinks(&self, card: &str) -> Result<Vec<String>> {
        let docs: Vec<Document> = self.idx.find(doc! {"links": card}).projection(doc! {"_id": 1}).await?.try_collect().await?;
        Ok(docs.iter().filter_map(|d| d.get_str("_id").ok().map(String::from)).collect())
    }
    async fn subscribe(&self) -> Result<BoxStream<'static, Result<String>>> {
        let cs = self.blobs.watch().pipeline(vec![doc! {"$match": {"operationType": "insert"}}]).await?;
        Ok(cs
            .map(|ev| {
                let ev = ev?;
                let d = ev.full_document.context("insert without fullDocument")?;
                Ok(d.get_str("card")?.to_string())
            })
            .boxed())
    }
}
