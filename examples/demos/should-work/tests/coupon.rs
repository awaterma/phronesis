use shop::percent_off;

#[test]
fn accepts_what_customers_type() {
    assert_eq!(percent_off("SAVE10"), 10);
    assert_eq!(percent_off(" save10 "), 10);
}
