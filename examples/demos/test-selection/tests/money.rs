use shop::money::dollars;

#[test]
fn shows_dollars() {
    assert_eq!(dollars(1234), "$12.34");
}
