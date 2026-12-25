use super::*;

#[test]
fn a_folder_for_several_files_is_named_after_what_they_share() {
    let names = |n: &[&str]| {
        n.iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        common_name(&names(&["Trip 2024 - 01.jpg", "Trip 2024 - 02.jpg"])),
        "Trip 2024"
    );
    assert_eq!(common_name(&names(&["report.pdf", "report.odt"])), "report");
    assert_eq!(
        common_name(&names(&["IMG_1234.jpg", "IMG_1256.jpg"])),
        "IMG"
    );
    assert_eq!(common_name(&names(&["ab1.txt", "ab2.txt"])), "");
    assert_eq!(common_name(&names(&["one", "two"])), "");
}

#[test]
fn validates_slashes_dots_and_hidden_warning() {
    assert!(matches!(
        validate("a/b", None, false, None),
        Verdict::Error(_)
    ));
    assert!(matches!(
        validate("a\0b", None, false, None),
        Verdict::Error(_)
    ));
    assert!(matches!(
        validate("..", None, true, None),
        Verdict::Error(_)
    ));
    assert!(matches!(
        validate(".secret", None, false, None),
        Verdict::Warning(_)
    ));
    assert_eq!(validate(".secret", Some(".old"), false, None), Verdict::Ok);
    assert_eq!(validate("notes.txt", None, false, Some(255)), Verdict::Ok);
}
