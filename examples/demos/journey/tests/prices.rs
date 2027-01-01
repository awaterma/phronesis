use shop::{discount, shipping, total};

#[test]
fn prices_stay_the_same() {
    assert_eq!(total(3), 15);
    assert_eq!(discount(40), 0);
    assert_eq!(discount(50), 5);
}

#[test]
fn shipping_is_free_from_100() {
    assert_eq!(shipping(99), 8);
    assert_eq!(shipping(100), 0);
}
