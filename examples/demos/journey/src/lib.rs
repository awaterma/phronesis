/// Price of an order, in dollars.
pub fn total(quantity: u32) -> u32 {
    quantity * 5
}

/// Shipping is free from $100.
pub fn shipping(total: u32) -> u32 {
    if total >= 100 { 0 } else { 8 }
}

/// Ten percent off from $50.
pub fn discount(total: u32) -> u32 {
    if total >= 50 { total / 10 } else { 0 }
}
