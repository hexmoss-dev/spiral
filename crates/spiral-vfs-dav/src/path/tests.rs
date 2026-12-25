use super::*;

#[test]
fn classifies_self_same_named_child_encoded_and_traversal_hrefs() {
    let base = Url::parse("http://dav.example:8080/root/sub/").expect("valid url");
    let requested = vec!["root".to_owned(), "sub".to_owned()];

    assert_eq!(
        classify_href("/root/sub/", &base, &requested),
        HrefRelation::SelfEntry
    );
    assert_eq!(
        classify_href("/root/sub", &base, &requested),
        HrefRelation::SelfEntry
    );
    assert_eq!(
        classify_href("http://dav.example:8080/root/sub/", &base, &requested),
        HrefRelation::SelfEntry
    );
    assert_eq!(
        classify_href("/root/sub/sub", &base, &requested),
        HrefRelation::Child("sub".to_owned())
    );
    assert_eq!(
        classify_href("/root/sub/sub/", &base, &requested),
        HrefRelation::Child("sub".to_owned())
    );
    assert_eq!(
        classify_href("/root/sub/hello%20world+1%25.txt", &base, &requested),
        HrefRelation::Child("hello world+1%.txt".to_owned())
    );
    assert_eq!(
        classify_href("/root/sub/../evil", &base, &requested),
        HrefRelation::Other
    );
    assert_eq!(
        classify_href("/root/sub/..%2Fevil", &base, &requested),
        HrefRelation::Other
    );
    assert_eq!(
        classify_href("../evil", &base, &requested),
        HrefRelation::Other
    );
    assert_eq!(
        classify_href("http://other.example/root/sub/file.txt", &base, &requested),
        HrefRelation::Other
    );
}

#[test]
fn builds_ipv6_base_url_without_credentials() {
    let uri = RemoteUri::parse("davs://alice@[2001:db8::1]:8443/My%20Files").expect("uri");
    let (url, segments, https_only) = base_url_from_remote(&uri).expect("base url");
    assert!(https_only);
    assert_eq!(segments, vec!["My Files"]);
    assert_eq!(url.as_str(), "https://[2001:db8::1]:8443/My%20Files/");
}
