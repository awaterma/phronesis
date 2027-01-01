use crate::money::dollars;

/// What the order page shows.
pub fn total_line(cents: u32) -> String {
    format!("Total: {}", dollars(cents + shipping()))
}

/// The shipping price, in cents.
pub fn shipping() -> u32 {
    include_str!("../data/shipping.txt").trim().parse().unwrap_or(0) * 100
}

/// Small orders need a fee.
pub fn needs_fee(cents: u32) -> bool {
    cents < 1000
}
