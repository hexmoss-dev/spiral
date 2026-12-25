use super::*;

#[test]
fn size_formatting_respects_decimal_and_binary() {
    assert_eq!(format_size(500, SizeUnits::Decimal), "500 B");
    assert_eq!(format_size(1500, SizeUnits::Decimal), "1.50 kB");
    assert_eq!(format_size(2_500_000, SizeUnits::Decimal), "2.50 MB");
    assert_eq!(format_size(1024, SizeUnits::Binary), "1.00 KiB");
    assert_eq!(format_size(1024 * 1024, SizeUnits::Binary), "1.00 MiB");
    assert_eq!(format_size(1024_u64.pow(5), SizeUnits::Binary), "1.00 PiB");
}

#[test]
fn a_type_is_a_word_from_the_name_where_it_has_an_extension() {
    assert_eq!(extension("Report.PDF").as_deref(), Some("pdf"));
    assert_eq!(extension("backup.tar.gz").as_deref(), Some("tar.gz"));
    assert_eq!(extension(".bashrc"), None, "a dot first");
    assert_eq!(extension("libfoo.so.6"), None, "a bare number");
    assert_eq!(extension("notes.longer-than"), None);
    assert_eq!(extension("photo.jpeg2000x"), None, "past eight");
    assert_eq!(extension("Makefile"), None);
}

#[test]
fn a_folder_in_the_home_folder_is_shown_from_the_tilde() {
    let home = meridian_dirs::home();
    assert_eq!(folder_shown(&home), "~");
    assert_eq!(folder_shown(&home.join("Music/Live")), "~/Music/Live");
    assert_eq!(folder_shown(Path::new("/usr/share")), "/usr/share");
}

#[test]
fn an_access_level_reads_back_as_it_was_set() {
    for shift in [6, 3, 0] {
        for level in 0..FILE_LEVELS.len() {
            let mode = with_access_level(0o751, shift, level, false);
            assert_eq!(access_level(mode, shift, false), level);
        }
        for level in 0..DIR_LEVELS.len() {
            let mode = with_access_level(0o751, shift, level, true);
            assert_eq!(access_level(mode, shift, true), level);
        }
    }
}

#[test]
fn a_file_keeps_its_execute_bits_and_other_classes_through_a_level() {
    assert_eq!(with_access_level(0o755, 3, 0, false), 0o715);
    assert_eq!(with_access_level(0o644, 0, 2, false), 0o646);
    assert_eq!(with_access_level(0o700, 6, 1, true), 0o400);
    assert_eq!(access_level(0o300, 6, true), 0, "writing without reading");
    assert_eq!(access_level(0o600, 6, true), 3);
}

#[test]
fn permissions_string_matches_unix_format() {
    assert_eq!(format_permissions(0o755, true, false), "drwxr-xr-x");
    assert_eq!(format_permissions(0o644, false, false), "-rw-r--r--");
    assert_eq!(format_permissions(0o777, false, true), "lrwxrwxrwx");
}

#[test]
fn with_access_level_clamps_out_of_bounds_level() {
    assert_eq!(
        with_access_level(0o600, 6, 99, false),
        with_access_level(0o600, 6, FILE_LEVELS.len() - 1, false)
    );
    assert_eq!(
        with_access_level(0o700, 6, 99, true),
        with_access_level(0o700, 6, DIR_LEVELS.len() - 1, true)
    );
}

#[test]
fn full_and_relative_dates_follow_clock_format() {
    let tz = TimeZone::system();
    let today = Timestamp::now().to_zoned_datetime(tz.clone()).date();
    let afternoon = tz
        .to_ambiguous_zoned_datetime(today.at(14, 35, 0, 0))
        .compatible()
        .expect("local afternoon timestamp")
        .timestamp();

    assert!(full_date(&afternoon, true).ends_with(", 14:35"));
    assert!(full_date(&afternoon, false).ends_with(", 2:35 PM"));
    assert_eq!(relative_date(&afternoon, true), "14:35");
    assert_eq!(relative_date(&afternoon, false), "2:35 PM");
}
