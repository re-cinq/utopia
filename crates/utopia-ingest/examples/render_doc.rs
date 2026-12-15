//! Print a file as text, the way the ingest layer reads it: `cargo run -p utopia-ingest --example render_doc -- <file>`.
//! Seeing how a table or a docx gets read is much faster than waiting for a full extraction round (lesson from #744).
fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("need a file path");
    let bytes = std::fs::read(&path)?;
    let name = std::path::Path::new(&path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    match utopia_ingest::read(name, &bytes)? {
        utopia_ingest::Read::Parsed(parsed) => print!("{}", parsed.text),
        utopia_ingest::Read::Reading(reading) => {
            println!("{}", reading.text);
            for piece in reading.chunk(utopia_ingest::BUDGET_TOKENS) {
                println!("{}", serde_json::to_string(&piece.provenance.anchor)?);
            }
        }
    }
    Ok(())
}
