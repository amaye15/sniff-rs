
use super::*;

#[test]
fn any_missing_value_is_never_reported_as_zero() {
    assert_eq!(missing_percent(0, 100), 0.0);
    assert_eq!(missing_percent(0, 0), 0.0);
    assert_eq!(missing_percent(1, 3), 33.3);
    assert_eq!(missing_percent(1, 1), 100.0);
    // 4 in 26,115 is 0.0153%: one decimal would say 0.0.
    assert_eq!(missing_percent(4, 26_115), 0.015);
    // So small that three decimals would too: clamped to the smallest.
    assert_eq!(missing_percent(1, 100_000_000), 0.001);
    // At or above 0.05% the usual one decimal is kept.
    assert_eq!(missing_percent(1, 1_000), 0.1);
}
