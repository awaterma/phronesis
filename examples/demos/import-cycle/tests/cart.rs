use shop::cart::{total, Cart};

#[test]
fn five_dollars_each() {
    assert_eq!(total(&Cart { items: 2 }), 10);
}
