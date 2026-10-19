//! cargo run -p engine --example disk_index -- /tmp/example-index.bin
use engine::index::builder::DiskIndexWriter;
use engine::index::{
    cursor::CursorExt,
    ii::{PostingKind, PostingSource},
};

fn main() -> std::io::Result<()> {
    let path = std::env::args()
        .nth(1)
        .expect("pass a new output file path");
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()?
        .block_on(async {
            let mut writer = DiskIndexWriter::create(&path).await?;
            writer
                .append(
                    "rust",
                    [1, 3, 5, 1000].map(|id| engine::core::DocId::new(id).unwrap()),
                )
                .await?;
            writer
                .append(
                    "search",
                    [3, 9].map(|id| engine::core::DocId::new(id).unwrap()),
                )
                .await?;
            writer.finish().await?;
            let index = engine::index::loader::open(&path).await?;
            let PostingSource::DocId(source) = index.source("rust", PostingKind::DocId).unwrap();
            let mut cursor = source.cursor();
            let mut docs = [None; 16];
            loop {
                let count = cursor.next_n(&mut docs).await?;
                if count == 0 {
                    break;
                }
                for doc in &docs[..count] {
                    println!("{}", doc.unwrap());
                }
            }
            Ok(())
        })
}
