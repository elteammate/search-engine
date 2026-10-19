//! Add RAM-loadable skip indexes to legacy files, without rewriting postings.
fn main() -> std::io::Result<()> {
    for path in std::env::args().skip(1) {
        eprintln!("Building skips for {path}…");
        let count = engine::index::skip_index::build(&path)?;
        eprintln!("{count} blocks indexed");
    }
    Ok(())
}
