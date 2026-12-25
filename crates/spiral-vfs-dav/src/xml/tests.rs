use super::*;

#[test]
fn parses_http_dates_and_rfc3339_timestamps() {
    let expected = Timestamp::new(784_111_777, 0);
    assert_eq!(
        parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(expected)
    );
    assert_eq!(
        parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
        Some(expected)
    );
    assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(expected));
    assert_eq!(parse_rfc3339("1994-11-06T08:49:37Z"), Some(expected));
}

#[test]
fn refuses_dtd_and_ignores_non_2xx_propstats() {
    let with_dtd =
        br#"<?xml version="1.0"?><!DOCTYPE a [<!ENTITY x "boom">]><multistatus xmlns="DAV:"/>"#;
    assert!(parse_multistatus(with_dtd).is_err());

    let xml = br#"<?xml version="1.0"?>
        <x:multistatus xmlns:x="DAV:">
          <x:response>
            <x:href>/file.bin</x:href>
            <x:propstat>
              <x:prop><x:getcontentlength>42</x:getcontentlength></x:prop>
              <x:status>HTTP/1.1 200 OK</x:status>
            </x:propstat>
            <x:propstat>
              <x:prop><x:getcontentlength>9999</x:getcontentlength><x:quota-available-bytes/></x:prop>
              <x:status>HTTP/1.1 404 Not Found</x:status>
            </x:propstat>
          </x:response>
        </x:multistatus>"#;
    let parsed = parse_multistatus(xml).expect("valid multistatus");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].size, 42);
    assert_eq!(parsed[0].quota_available, None);
}

#[test]
fn enforces_propfind_body_cap() {
    let exact = vec![b'a'; 16];
    assert_eq!(
        read_capped_body(exact.as_slice(), 16)
            .expect("within cap")
            .len(),
        16
    );
    let over = vec![b'a'; 17];
    assert!(read_capped_body(over.as_slice(), 16).is_err());
}
