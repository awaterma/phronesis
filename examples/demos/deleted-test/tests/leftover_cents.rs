#[test]
fn no_cent_is_lost() {
    assert_eq!(shop::split(1000, 3), [334, 333, 333]);
}
