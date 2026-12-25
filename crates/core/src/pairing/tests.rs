use proptest::{prelude::*, test_runner::RngSeed};
use rand::{SeedableRng, rngs::StdRng};
use serde_json::{Value, json};

use super::*;

fn link() -> PairingLink {
    PairingLink {
        origin: Url::parse("https://nas.test:8443/").unwrap(),
        leaf_sha256: ContentHash::from_bytes([0xab; 32]),
        token: PairingToken::generate(&mut StdRng::seed_from_u64(1)),
        companion_id: Uuid::from_u128(1),
        name: "Home NAS 📷".into(),
    }
}

fn encoded_json(value: &Value) -> String {
    format!("{LINK_PREFIX}{}", URL_SAFE_NO_PAD.encode(value.to_string()))
}

fn payload() -> Value {
    let link = link();
    json!({
        "v": PAIRING_PROTOCOL_VERSION,
        "url": link.origin.as_str(),
        "fp": link.leaf_sha256.to_string(),
        "tok": link.token,
        "cid": link.companion_id,
        "name": link.name,
    })
}

#[test]
fn encodes_the_v1_link_and_normalizes_its_origin() {
    let link = link();
    let encoded = link.encode();
    assert_eq!(PairingLink::parse(&format!(" \n{encoded}\t ")), Ok(link));
    let fragment = encoded.strip_prefix(LINK_PREFIX).unwrap();
    assert!(!fragment.contains(['=', '+', '/']));
    let json: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(fragment).unwrap()).unwrap();
    assert_eq!(json, payload());

    let mut json = payload();
    json["url"] = json!("HTTPS://NAS.TEST:443");
    let normalized = PairingLink::parse(&encoded_json(&json)).unwrap();
    assert_eq!(normalized.origin.as_str(), "https://nas.test/");
    json["url"] = json!("https://[::1]:8443/");
    let ipv6 = PairingLink::parse(&encoded_json(&json)).unwrap();
    assert_eq!(ipv6.origin.as_str(), "https://[::1]:8443/");
}

#[test]
fn rejects_disallowed_origins_before_url_normalization() {
    for origin in [
        concat!("http", "://nas.test/"),
        "https://",
        "https:///nas.test/",
        "https://user:password@nas.test/",
        "https://@nas.test/",
        "https://nas.test/dav/",
        "https://nas.test/./",
        "https://nas.test/dav/%2e%2e/",
        "https://nas.test/?",
        "https://nas.test/#",
        "https://nas.test\\",
    ] {
        let mut json = payload();
        json["url"] = json!(origin);
        assert_eq!(
            PairingLink::parse(&encoded_json(&json)),
            Err(PairingError::Origin)
        );
    }
}

#[test]
fn rejects_invalid_link_fields() {
    for (key, value, error) in [
        ("fp", json!("a".repeat(63)), PairingError::Fingerprint),
        ("fp", json!("A".repeat(64)), PairingError::Fingerprint),
        ("fp", json!("g".repeat(64)), PairingError::Fingerprint),
        (
            "tok",
            json!(URL_SAFE_NO_PAD.encode([0; 15])),
            PairingError::Payload,
        ),
        (
            "tok",
            json!(URL_SAFE_NO_PAD.encode([0; 17])),
            PairingError::Payload,
        ),
        (
            "tok",
            json!(format!("{}=", link().token.expose())),
            PairingError::Payload,
        ),
        ("cid", json!("not-a-uuid"), PairingError::Payload),
        ("extra", json!(true), PairingError::Payload),
        ("v", json!(2), PairingError::ProtocolVersion),
        ("name", json!("NAS\u{85}"), PairingError::Name),
        ("name", json!(""), PairingError::Name),
        ("name", json!("📷".repeat(65)), PairingError::Name),
    ] {
        let mut json = payload();
        json[key] = value;
        assert_eq!(
            PairingLink::parse(&encoded_json(&json)),
            Err(error),
            "{key}"
        );
    }
}

#[test]
fn enforces_prefix_alphabet_and_input_byte_limit() {
    let encoded = link().encode();
    for input in [
        encoded.replacen("pair/v1", "pair/v2", 1),
        format!("\u{a0}{encoded}"),
    ] {
        assert_eq!(PairingLink::parse(&input), Err(PairingError::Prefix));
    }
    for input in [format!("{encoded}="), format!("{LINK_PREFIX}+/")] {
        assert_eq!(PairingLink::parse(&input), Err(PairingError::Payload));
    }
    let padding = " ".repeat(MAX_LINK_BYTES - encoded.len());
    assert_eq!(
        PairingLink::parse(&format!("{padding}{encoded}")),
        Ok(link())
    );
    assert_eq!(
        PairingLink::parse(&format!("{padding}{encoded} ")),
        Err(PairingError::LinkTooLong)
    );
}

#[test]
fn credentials_are_explicit_on_the_wire_and_redacted_in_debug() {
    let link = link();
    let mut rng = StdRng::seed_from_u64(2);
    let secret = DeviceSecret::generate(&mut rng);
    let token = link.token.expose().to_owned();
    let password = secret.expose().to_owned();
    assert_eq!(URL_SAFE_NO_PAD.decode(&token).unwrap().len(), 16);
    assert_eq!(URL_SAFE_NO_PAD.decode(&password).unwrap().len(), 32);
    assert_ne!(link.token, PairingToken::generate(&mut rng));
    let request = ClaimRequest {
        v: PAIRING_PROTOCOL_VERSION,
        tok: link.token.clone(),
        device_name: "📷".repeat(64),
        platform: Platform::Ios,
        client_version: "0.1.0".into(),
        secret,
    };
    let debug = format!(
        "{link:?} {:?} {:?} {request:#?}",
        link.token, request.secret
    );
    assert!(!debug.contains(&token));
    assert!(!debug.contains(&password));

    let mut wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire["tok"], token);
    assert_eq!(wire["secret"], password);
    assert_eq!(wire["platform"], "ios");
    let decoded: ClaimRequest = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded.tok, link.token);
    assert_eq!(decoded.secret.into_secret().expose(), &password);

    for (key, value) in [
        ("device_name", json!("")),
        ("device_name", json!("new\nline")),
        ("device_name", json!("📷".repeat(65))),
        ("secret", json!(URL_SAFE_NO_PAD.encode([0; 31]))),
        ("secret", json!(format!("{password}="))),
        ("platform", json!("Linux")),
        ("extra", json!("ignored?")),
    ] {
        let mut invalid = wire.clone();
        invalid[key] = value;
        let error = serde_json::from_value::<ClaimRequest>(invalid).unwrap_err();
        assert!(!format!("{error:?} {error}").contains(&password));
        assert!(!format!("{error:?} {error}").contains(&token));
    }
    wire["platform"] = json!("windows");
    assert_eq!(
        serde_json::from_value::<ClaimRequest>(wire)
            .unwrap()
            .platform,
        Platform::Windows
    );
    assert_eq!(serde_json::to_value(Platform::Linux).unwrap(), "linux");
}

#[test]
fn versions_are_strict_and_compared_numerically() {
    assert!(Version::parse("1.10.0").unwrap() > Version::parse("1.2.9").unwrap());
    assert!(Version::parse("4294967295.0.0").is_ok());
    for value in [
        "",
        "1",
        "1.0",
        "1.0.0.0",
        "v1.0.0",
        "+1.0.0",
        "1.0.0-alpha",
        "1.0.0+test",
        "01.0.0",
        "1.0.0 ",
        "1..0",
        "1.0.4294967296",
        "Ⅰ.0.0",
    ] {
        assert_eq!(Version::parse(value), Err(PairingError::Version), "{value}");
    }
}

#[test]
fn compatibility_checks_both_minimum_versions() {
    use Compatibility::*;

    let link = link();
    for (client, companion, min_client, expected) in [
        ("0.1.0", MIN_COMPANION_VERSION, "0.1.0", Compatible),
        ("1.0.0", "0.2.0", "0.1.0", Compatible),
        ("0.0.9", MIN_COMPANION_VERSION, "0.1.0", UpdateClient),
        ("0.1.0", "0.0.9", "0.1.0", UpdateCompanion),
        ("0.0.9", "0.0.9", "0.1.0", UpdateCompanion),
        ("0.1.0", "invalid", "0.1.0", UpdateCompanion),
        ("0.1.0", MIN_COMPANION_VERSION, "invalid", UpdateCompanion),
    ] {
        let info = CompanionInfo {
            v: PAIRING_PROTOCOL_VERSION,
            cid: link.companion_id,
            name: link.name.clone(),
            version: companion.into(),
            min_client_version: min_client.into(),
        };
        assert_eq!(
            compatibility(&Version::parse(client).unwrap(), &info),
            expected
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(0x4f50_454e_4e41_5301),
        ..ProptestConfig::default()
    })]

    #[test]
    fn arbitrary_input_never_panics(input in any::<String>()) {
        let _ = PairingLink::parse(&input);
    }

    #[test]
    fn valid_links_round_trip(
        port in 1u16..=u16::MAX,
        fingerprint in any::<[u8; 32]>(),
        token in any::<[u8; 16]>(),
        id in any::<[u8; 16]>(),
        name in proptest::collection::vec(any::<char>().prop_filter("no controls", |c| !c.is_control()), 1..=64),
    ) {
        let link = PairingLink {
            origin: Url::parse(&format!("https://nas.test:{port}/")).unwrap(),
            leaf_sha256: ContentHash::from_bytes(fingerprint),
            token: PairingToken::parse(URL_SAFE_NO_PAD.encode(token)).unwrap(),
            companion_id: Uuid::from_bytes(id),
            name: name.into_iter().collect(),
        };
        prop_assert_eq!(PairingLink::parse(&link.encode()), Ok(link));
    }
}

#[test]
fn companion_info_rejects_unsafe_display_names() {
    let info = |name: &str| {
        serde_json::json!({
            "v": 1,
            "cid": "7f3e5a2c-1b4d-4e8f-9a0b-c1d2e3f4a5b6",
            "name": name,
            "version": "0.1.0",
            "min_client_version": "0.1.0",
        })
    };
    assert!(serde_json::from_value::<CompanionInfo>(info("Home NAS")).is_ok());
    for name in ["", "line\nbreak", &"x".repeat(65)] {
        assert!(serde_json::from_value::<CompanionInfo>(info(name)).is_err());
    }
}
