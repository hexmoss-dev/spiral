use super::*;

#[test]
fn available_cache_hits_within_generation_and_reprobes_on_change_or_expiry() {
    AVAILABLE_CACHE.with(|cache| cache.set(None));
    let start = Instant::now();
    let mut probes = 0u32;

    assert!(available_at(10, start, || {
        probes += 1;
        true
    }));
    assert_eq!(probes, 1);

    // Same generation within TTL reuses cached value without calling probe.
    assert!(available_at(10, start + Duration::from_secs(1), || {
        probes += 1;
        false
    }));
    assert_eq!(probes, 1);

    // Generation bump invalidates cache and re-probes.
    assert!(!available_at(11, start + Duration::from_secs(1), || {
        probes += 1;
        false
    }));
    assert_eq!(probes, 2);

    // TTL expiry re-probes even when generation is unchanged.
    assert!(available_at(
        11,
        start + Duration::from_secs(1) + AVAILABLE_TTL,
        || {
            probes += 1;
            true
        }
    ));
    assert_eq!(probes, 3);

    AVAILABLE_CACHE.with(|cache| cache.set(None));
}

#[test]
fn available_respects_configured_executable_and_prefs_invalidation() {
    let previous = crate::prefs::general().terminal;
    let before_gen = crate::prefs::generation();
    crate::prefs::change_general(|g| g.terminal = "sh".to_owned());
    assert!(crate::prefs::generation() > before_gen);
    assert!(available());
    crate::prefs::change_general(|g| g.terminal = previous);
}
