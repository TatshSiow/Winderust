use super::*;

#[test]
#[ignore = "requires HTTPS access to the published Winderust update manifest"]
fn live_update_manifest() {
    let manifest = check().expect("fetch and validate updates.json with WinHTTP");
    for channel in UpdateChannel::ALL {
        let latest = manifest.for_channel(channel);
        println!(
            "{channel:?} {:?}",
            latest.map(|check| &check.latest_version)
        );
    }
}

#[test]
fn both_channels_use_one_manifest_and_offer_only_newer_versions() {
    let body = br#"{"stable":"0.2.0","pre_release":"0.3.0-alpha.10"}"#;
    let manifest = parse_manifest(body, "0.3.0-alpha.9").unwrap();
    let stable = manifest.for_channel(UpdateChannel::Stable).unwrap();
    assert_eq!(stable.latest_version, "0.2.0");
    assert!(stable.available_update.is_none());
    let preview = manifest.for_channel(UpdateChannel::PreRelease).unwrap();
    assert_eq!(preview.latest_version, "0.3.0-alpha.10");
    assert_eq!(
        preview.available_update.as_ref().unwrap().url,
        "https://github.com/TatshSiow/Winderust/releases/tag/v0.3.0-alpha.10"
    );

    let newer = parse_manifest(
        br#"{"stable":"0.3.0","pre_release":"0.3.0"}"#,
        "0.3.0-alpha",
    )
    .unwrap();
    for channel in UpdateChannel::ALL {
        let release = newer.for_channel(channel).unwrap();
        assert_eq!(
            release.available_update.as_ref().unwrap().url,
            "https://github.com/TatshSiow/Winderust/releases/tag/v0.3.0"
        );
    }
}

#[test]
fn explicitly_empty_channels_have_no_release() {
    let empty = parse_manifest(br#"{"stable":null,"pre_release":null}"#, "1.0.0").unwrap();
    assert!(empty.stable.is_none());
    assert!(empty.pre_release.is_none());

    let preview = parse_manifest(
        br#"{"stable":null,"pre_release":"0.11.0-alpha+windows"}"#,
        "0.11.0-alpha",
    )
    .unwrap();
    assert!(preview.stable.is_none());
    let release = preview.pre_release.unwrap();
    assert_eq!(release.latest_version, "0.11.0-alpha+windows");
    assert!(release.available_update.is_none());
}

#[test]
fn malformed_or_inconsistent_manifests_cannot_offer_updates() {
    for body in [
        &b"invalid"[..],
        br#"{}"#,
        br#"[null,null]"#,
        br#"{"stable":null}"#,
        br#"{"pre_release":null}"#,
        br#"{"stable":null,"pre_release":null,"stable":null}"#,
        br#"{"stable":null,"pre_release":null,"url":"https://example.com"}"#,
        br#"{"stable":"1.0.0-alpha","pre_release":"1.0.0"}"#,
        br#"{"stable":"1.0.0","pre_release":null}"#,
        br#"{"stable":"1.0.0","pre_release":"1.0.0-alpha"}"#,
        br#"{"stable":null,"pre_release":42}"#,
        br#"{"stable":null,"pre_release":"v1.2.3"}"#,
        br#"{"stable":null,"pre_release":"1.2.3/../../other"}"#,
        br#"{"stable":null,"pre_release":"https://example.com"}"#,
        br#"{"stable":null,"pre_release":null}{}"#,
        b"\xff",
    ] {
        assert!(parse_manifest(body, "0.1.0").is_err(), "accepted {body:?}");
    }
    assert!(matches!(
        parse_manifest(br#"{"stable":null,"pre_release":null}"#, "invalid"),
        Err(UpdateCheckError::InvalidCurrentVersion(_))
    ));
}

#[test]
fn fragmented_manifest_requires_eof_and_enforces_the_limit() {
    fn fragmented(mut body: &[u8], chunk_size: usize) -> Result<UpdateManifest, UpdateCheckError> {
        read_manifest(200, |buffer| {
            let n = body.len().min(buffer.len()).min(chunk_size);
            buffer[..n].copy_from_slice(&body[..n]);
            body = &body[n..];
            Ok(n)
        })
    }
    let mut body = br#"{"stable":null,"pre_release":"0.2.0-alpha"}"#.to_vec();
    assert!(fragmented(&body, 1).unwrap().pre_release.is_some());
    body.resize(MAX_MANIFEST_BYTES, b' ');
    assert!(fragmented(&body, 97).is_ok());
    body.push(b' ');
    for size in [97, body.len()] {
        assert!(matches!(
            fragmented(&body, size),
            Err(UpdateCheckError::ResponseTooLarge)
        ));
    }
}

#[test]
fn http_and_read_failures_never_use_partial_release_data() {
    for status in [204, 301, 403, 404, 429, 503] {
        assert!(matches!(
            read_manifest(status, |_| panic!("unexpected body read")),
            Err(UpdateCheckError::HttpStatus(actual)) if actual == status
        ));
    }
    let mut first = true;
    let result = read_manifest(200, |buffer| {
        if !std::mem::take(&mut first) {
            return Err(UpdateCheckError::ReadTimeout);
        }
        let body = br#"{"stable":null,"pre_release":"1.2.3-alpha"}"#;
        buffer[..body.len()].copy_from_slice(body);
        Ok(body.len())
    });
    assert!(matches!(result, Err(UpdateCheckError::ReadTimeout)));
}
