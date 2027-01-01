use shop::*;

#[test]
fn five_dollars_each() {
    assert_eq!(total(3), 15);
}
