//! Prints each row a renderer's output makes, with its OSC 1717 records:
//! `git diff | OSC1717=V1 delta | cargo run -p poorgit-term --example dump-grid -- 120`
use std::io::Read;

use anyhow::Result;
use poorgit_term::DiffTerminal;

fn main() -> Result<()> {
    let columns = std::env::args()
        .nth(1)
        .map_or(Ok(120), |columns| columns.parse())?;
    let mut output = Vec::new();
    std::io::stdin().read_to_end(&mut output)?;
    let mut terminal = DiffTerminal::new(columns, 4, true)?;
    terminal.write(&output)?;
    for (index, row) in terminal.read(true)?.1.iter().enumerate() {
        let links = row
            .formatted(0..row.text.len())
            .filter(|(_, format)| format.link.is_some())
            .count();
        println!("{index:4} {}", row.text);
        for record in &row.records {
            println!("       ↳ {record:?}");
        }
        if links > 0 {
            println!("       ↳ {links} links");
        }
    }
    Ok(())
}
