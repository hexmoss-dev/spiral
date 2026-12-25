use super::*;

#[test]
fn encodes_rfc4648_basic_header_and_redacts_debug() {
    let creds = AuthCredentials {
        username: "Aladdin".to_owned(),
        password: "open sesame".to_owned(),
    };
    assert!(!format!("{creds:?}").contains("open sesame"));
    assert_eq!(
        format_basic_header(&creds.username, &creds.password).as_str(),
        "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
    );
}

#[test]
fn prefers_digest_when_combined_with_basic_challenge() {
    let header = r#"Basic realm="files", Digest realm="files", qop="auth, auth-int", nonce="abc123", algorithm=MD5"#;
    let parts = split_challenges(header);
    assert_eq!(parts.len(), 2);
    assert!(matches!(
        select_challenge(&[header.to_owned()]),
        Some(ParsedChallenge::Digest(_))
    ));
}
