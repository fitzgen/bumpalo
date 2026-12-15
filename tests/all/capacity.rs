use bumpalo::BumpBuilder;

#[test]
fn try_with_capacity_too_large() {
    // Shouldn't panic even though the capacity is too large for a `Layout`.
    let _ = BumpBuilder::new()
        .capacity(isize::MAX as usize + 1)
        .try_build();
}
