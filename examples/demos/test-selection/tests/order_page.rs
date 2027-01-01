use shop::order::total_line;

#[test]
fn total_includes_shipping() {
    assert_eq!(total_line(1000), "Total: $15.00");
}
