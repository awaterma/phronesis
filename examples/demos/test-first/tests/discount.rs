use shop::discount;

#[test]
fn small_orders_pay_full_price() {
    assert_eq!(discount(20), 0);
}
