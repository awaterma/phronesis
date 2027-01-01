/// Percent off for a coupon code.
pub fn percent_off(code: &str) -> u32 {
    match code {
        "SAVE10" => 10,
        _ => 0,
    }
}
