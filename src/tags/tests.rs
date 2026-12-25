use super::*;

#[test]
fn a_tag_another_program_wrote_is_read_without_control_characters() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note");
    std::fs::write(&file, b"").unwrap();
    rustix::fs::setxattr(
        &file,
        XATTR_NAME,
        b"Red\tfile:///etc\nBlue, Green",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    assert_eq!(read_xattr(&file), ["Redfile:///etcBlue", "Green"]);
}

#[test]
fn a_file_carries_one_offered_tag_at_a_time_beside_another_program_s() {
    let offered = ["Red".to_owned(), "Blue".to_owned()];
    let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        applied(names(&["Red", "draft"]), "Blue", true, &offered),
        names(&["draft", "Blue"])
    );
    assert_eq!(
        applied(names(&["Blue"]), "Blue", true, &offered),
        names(&["Blue"])
    );
    assert_eq!(
        applied(names(&["Blue", "draft"]), "Blue", false, &offered),
        names(&["draft"])
    );
}
