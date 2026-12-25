use std::time::{Duration, SystemTime};

use super::*;

#[test]
fn pre_epoch_system_time_converts_without_error() {
    let pre = SystemTime::UNIX_EPOCH - Duration::new(1, 500_000_000);
    let ts = system_time_to_timestamp(pre).expect("pre-epoch timestamp");
    assert_eq!(ts.as_second(), -1);
    assert_eq!(ts.subsec_nanosecond(), -500_000_000);
}
