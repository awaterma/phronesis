use shop::order::needs_fee;

#[test]
fn small_orders_need_a_fee() {
    assert!(needs_fee(999));
    assert!(!needs_fee(1000));
}
