use super::*;

#[test]
fn enforces_same_origin_and_blocks_https_downgrade() {
    let https = Url::parse("https://dav.example/files/").expect("url");
    let https_default_port = Url::parse("https://DAV.EXAMPLE:443/other").expect("url");
    let https_alt_port = Url::parse("https://dav.example:8443/files/").expect("url");
    let http = Url::parse("http://dav.example/files/").expect("url");
    let other_host = Url::parse("https://cdn.example/files/").expect("url");

    assert!(same_origin(&https, &https_default_port));
    assert!(!same_origin(&https, &https_alt_port));
    assert!(!same_origin(&https, &http));
    assert!(!same_origin(&https, &other_host));

    let err = resolve_redirect(&https, "http://dav.example/files/", true)
        .expect_err("downgrade rejected");
    assert!(err.to_string().contains("downgrade"));
    assert!(resolve_redirect(&https, "ftp://dav.example/files/", false).is_err());
    assert_eq!(
        resolve_redirect(&https, "/next/", true)
            .expect("relative redirect")
            .as_str(),
        "https://dav.example/next/"
    );
}

#[test]
fn pinned_verifier_accepts_only_matching_sha256_digest() {
    install_crypto_provider();
    let leaf = CertificateDer::from(vec![0x30, 0x82, 0x01, 0x0a]);
    let other = CertificateDer::from(vec![0x30, 0x82, 0x01, 0x0b]);
    let expected: [u8; 32] = Sha256::digest(leaf.as_ref()).into();
    let verifier = CustomCertVerifier {
        mode: VerifyMode::Pin(expected),
        algorithms: active_provider().signature_verification_algorithms,
    };
    let server_name = ServerName::try_from("dav.example").expect("server name");
    assert!(
        verifier
            .verify_server_cert(&leaf, &[], &server_name, &[], UnixTime::now())
            .is_ok()
    );
    assert!(
        verifier
            .verify_server_cert(&other, &[], &server_name, &[], UnixTime::now())
            .is_err()
    );
}
