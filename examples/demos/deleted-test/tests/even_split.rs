#[test]
fn ten_dollars_between_two() {
    assert_eq!(shop::split(1000, 2), [500, 500]);
}
