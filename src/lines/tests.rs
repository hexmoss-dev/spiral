use super::Lines;

#[test]
fn pushes_replaces_and_removes_lines() {
    let lines = Lines::new(vec!["a".into()]);
    lines.push("b".into());
    assert_eq!(lines.to_vec(), ["a", "b"]);
    lines.replace(vec!["c".into()]);
    assert_eq!(lines.to_vec(), ["c"]);
    lines.remove(0);
    assert_eq!(lines.to_vec(), Vec::<String>::new());
}
