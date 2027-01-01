use shop::percent_off;

#[test]
fn known_codes_work() {
    assert_eq!(percent_off("SAVE10"), 10);
    assert_eq!(percent_off("SAVE99"), 0);
}

#[test]
fn bug_12_accepts_what_customers_type() {
    assert_eq!(percent_off(" save10 "), 10);
}
