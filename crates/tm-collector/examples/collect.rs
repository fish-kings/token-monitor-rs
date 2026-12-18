//! Print one collection: `cargo run -p tm-collector --example collect`.

use tm_collector::{CollectOptions, Tokscale, collect_once};
use tm_core::format;

fn main() -> anyhow::Result<()> {
    let tokscale = Tokscale::locate().ok_or_else(|| anyhow::anyhow!("tokscale not found"))?;
    println!("tokscale: {}", tokscale.path().display());
    let summary = collect_once(&tokscale, &CollectOptions::default())?;
    for (name, period) in [("today", &summary.today), ("month", &summary.month), ("allTime", &summary.all_time)] {
        println!("{name}: {} tokens, {}", format::number(period.totals.tokens), format::usd(period.totals.cost_usd));
        let mut clients: Vec<_> = period.clients.iter().collect();
        clients.sort_by_key(|a| std::cmp::Reverse(a.1.tokens));
        for (id, t) in clients {
            println!("  {id:<12} {:>16} {:>10}", format::number(t.tokens), format::usd(t.cost_usd));
        }
    }
    Ok(())
}
