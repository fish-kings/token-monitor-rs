//! Display formatting shared by every surface.

/// `Math.round(n).toLocaleString('en-US')`.
pub fn number(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `currency.formatCurrencyFromUsd(value, currency)` in the active display
/// currency (USD unless the settings chose another): two decimals from $10,
/// four below so small costs stay readable.
pub fn usd(value: f64) -> String {
    crate::currency::format_active(value)
}

/// `usageAttributionRows.usageCostLabel` for USD.
pub fn cost_label(cost: f64, unpriced_tokens: u64) -> String {
    if unpriced_tokens == 0 {
        return usd(cost);
    }
    let missing =
        format!("{} {}", number(unpriced_tokens), crate::l10n::tr("usage.unpricedTokens", "unpriced tokens", &[]));
    if cost > 0.0 { format!("{} + {missing}", usd(cost)) } else { format!("— ({missing})") }
}

/// `toolDetails.detailPercentLabel`.
pub fn detail_percent(percent: f64) -> String {
    if percent > 0.0 && percent < 1.0 { "<1%".into() } else { format!("{}%", percent.min(100.0).round() as i64) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_widget() {
        assert_eq!(number(15_796_242_644), "15,796,242,644");
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(usd(18441.43), "$18441.43");
        assert_eq!(usd(2.13364), "$2.1336");
        assert_eq!(detail_percent(0.4), "<1%");
        assert_eq!(detail_percent(92.6), "93%");
    }
}
