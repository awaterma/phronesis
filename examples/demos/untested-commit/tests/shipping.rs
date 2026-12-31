use shop::shipping;

#[test]
fn small_orders_pay_shipping() {
    assert_eq!(shipping(20), 5);
}

#[test]
fn orders_of_100_ship_free() {
    assert_eq!(shipping(100), 0);
}
