//! Config validation, metadata shape, scope mapping and challenge syntax.
//! Signed-token cases run over the router in `http/tests_oauth.rs`.

use super::*;
use jsonwebtoken::jwk::JwkSet;

fn cfg(resource: &str) -> OAuthConfig {
    OAuthConfig {
        enabled: true,
        issuer: "https://auth.example.com".into(),
        resource: resource.into(),
        ..OAuthConfig::default()
    }
}

fn rs(c: &OAuthConfig) -> ResourceServer {
    ResourceServer::with_jwks(c, JwkSet { keys: vec![] }).unwrap()
}

#[test]
fn off_by_default() {
    assert!(ResourceServer::from_config(&OAuthConfig::default())
        .unwrap()
        .is_none());
}

#[test]
fn rejects_unusable_resource_and_issuer() {
    for bad in [
        "",
        "api.example.com/mcp",
        "http://api.example.com/mcp",
        "https://api.example.com/mcp#x",
        "https://api.example.com/mcp?a=1",
    ] {
        let err = ResourceServer::with_jwks(&cfg(bad), JwkSet { keys: vec![] });
        assert!(err.is_err(), "{bad:?} should be rejected");
    }
    let mut c = cfg("https://api.example.com/mcp");
    c.issuer = String::new();
    assert!(ResourceServer::with_jwks(&c, JwkSet { keys: vec![] }).is_err());
    // Loopback may use plain http (local development).
    assert!(
        ResourceServer::with_jwks(&cfg("http://localhost:8080/mcp"), JwkSet { keys: vec![] })
            .is_ok()
    );
}

#[test]
fn metadata_document_and_locations() {
    let r = rs(&cfg("https://api.example.com/mcp/"));
    assert_eq!(
        r.metadata(),
        &json!({
            "resource": "https://api.example.com/mcp/",
            "authorization_servers": ["https://auth.example.com"],
            "scopes_supported": ["services:read", "services:execute"],
            "bearer_methods_supported": ["header"],
        })
    );
    assert_eq!(
        r.metadata_paths(),
        [
            "/.well-known/oauth-protected-resource/mcp/",
            "/.well-known/oauth-protected-resource"
        ]
    );
    // RFC 9728: the trailing slash of a non-root path stays in the location.
    assert_eq!(
        r.challenge_401(None),
        "Bearer resource_metadata=\"https://api.example.com/.well-known/oauth-protected-resource/mcp/\", scope=\"services:read\""
    );
    let bare = rs(&cfg("https://api.example.com/mcp"));
    assert_eq!(
        bare.metadata_paths(),
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource"
        ]
    );
    // A resource at the origin root has one location.
    let root = rs(&cfg("https://api.example.com"));
    assert_eq!(
        root.metadata_paths(),
        ["/.well-known/oauth-protected-resource"]
    );
}

#[test]
fn challenges_follow_rfc6750_syntax() {
    let r = rs(&cfg("https://api.example.com/mcp"));
    assert_eq!(
        r.challenge_401(None),
        "Bearer resource_metadata=\"https://api.example.com/.well-known/oauth-protected-resource/mcp\", scope=\"services:read\""
    );
    let invalid = r.challenge_401(Some("token \"expired\""));
    let invalid = invalid.to_str().unwrap();
    assert!(invalid.contains("error=\"invalid_token\""), "{invalid}");
    assert!(
        invalid.contains("error_description=\"token expired\""),
        "{invalid}"
    );
    assert_eq!(
        r.challenge_403("services:execute", "needs execute"),
        "Bearer error=\"insufficient_scope\", scope=\"services:execute\", resource_metadata=\"https://api.example.com/.well-known/oauth-protected-resource/mcp\", error_description=\"needs execute\""
    );
}

#[test]
fn scopes_map_onto_the_template_scopes() {
    let mut c = cfg("https://api.example.com/mcp");
    c.scope_map
        .insert("mcp:tools".into(), "services:execute".into());
    let r = rs(&c);
    let s = |v: &str| Some(v.to_owned());
    // Unknown scopes and a bare `*` are dropped; execute implies read.
    assert_eq!(
        r.map_scopes(&s("openid * services:execute"), &None),
        vec!["services:execute", "services:read"]
    );
    assert_eq!(
        r.map_scopes(&None, &Some(Scp::Many(vec!["mcp:tools".into()]))),
        vec!["services:execute", "services:read"]
    );
    assert_eq!(
        r.map_scopes(&None, &Some(Scp::One("services:read".into()))),
        vec!["services:read"]
    );
    assert!(r.map_scopes(&None, &None).is_empty());
    // `services:*` passes through on purpose: the engine reads it as both.
    assert_eq!(r.map_scopes(&s("services:*"), &None), vec!["services:*"]);
    // With both claims, `scope` wins and `scp` is ignored.
    assert_eq!(
        r.map_scopes(
            &s("services:read"),
            &Some(Scp::One("services:execute".into()))
        ),
        vec!["services:read"]
    );
}

#[test]
fn challenges_name_the_authorization_servers_scopes() {
    let mut c = cfg("https://api.example.com/mcp");
    c.scope_map
        .insert("mcp:read".into(), "services:read".into());
    c.scope_map
        .insert("mcp:write".into(), "services:execute".into());
    c.scope_map
        .insert("api:all".into(), "services:execute".into());
    c.scopes_supported = vec!["mcp:read".into(), "mcp:write".into()];
    let r = rs(&c);
    let first = r.challenge_401(None);
    assert!(
        first.to_str().unwrap().contains("scope=\"mcp:read\""),
        "{first:?}"
    );
    let read = r.challenge_403("services:read", "x");
    assert!(
        read.to_str().unwrap().contains("scope=\"mcp:read\""),
        "{read:?}"
    );
    let step_up = r.challenge_403("services:execute", "x");
    // The advertised mapping wins over the alphabetically first one.
    assert!(
        step_up.to_str().unwrap().contains("scope=\"mcp:write\""),
        "{step_up:?}"
    );
    // Metadata advertises the configured list as is.
    assert_eq!(
        r.metadata()["scopes_supported"],
        json!(["mcp:read", "mcp:write"])
    );
    // Unadvertised mappings still beat the template name.
    c.scopes_supported.clear();
    let r = rs(&c);
    let step_up = r.challenge_403("services:execute", "x");
    assert!(
        step_up.to_str().unwrap().contains("scope=\"api:all\""),
        "{step_up:?}"
    );
    // With the default list, the metadata names the mapped scopes instead.
    c.scopes_supported = OAuthConfig::default().scopes_supported;
    let r = rs(&c);
    assert_eq!(
        r.metadata()["scopes_supported"],
        json!(["api:all", "mcp:read", "mcp:write"])
    );
}

#[test]
fn a_partial_scope_map_keeps_the_unmapped_template_scope() {
    // Only execute is renamed: read keeps its template name, so the metadata
    // must still advertise it next to the issuer's name for execute.
    let mut c = cfg("https://api.example.com/mcp");
    c.scope_map
        .insert("mcp:write".into(), "services:execute".into());
    let r = rs(&c);
    assert_eq!(
        r.metadata()["scopes_supported"],
        json!(["services:read", "mcp:write"])
    );
    let first = r.challenge_401(None);
    assert!(
        first.to_str().unwrap().contains("scope=\"services:read\""),
        "{first:?}"
    );
    let step_up = r.challenge_403("services:execute", "x");
    assert!(
        step_up.to_str().unwrap().contains("scope=\"mcp:write\""),
        "{step_up:?}"
    );
    // A template name used as a key is listed once, not twice.
    let mut c = cfg("https://api.example.com/mcp");
    c.scope_map
        .insert("services:read".into(), "services:execute".into());
    assert_eq!(
        rs(&c).metadata()["scopes_supported"],
        json!(["services:read"])
    );
}

#[test]
fn a_trailing_slash_resource_is_kept_verbatim() {
    let r = rs(&cfg("https://api.example.com/mcp/"));
    assert_eq!(r.metadata()["resource"], "https://api.example.com/mcp/");
    assert_eq!(r.resource, "https://api.example.com/mcp/");
}

#[test]
fn a_plain_http_jwks_url_is_refused() {
    let mut c = cfg("https://api.example.com/mcp");
    c.enabled = true;
    c.jwks_url = Some("http://auth.example.com/jwks".into());
    let err = ResourceServer::from_config(&c).err().expect("rejected");
    assert!(err.contains("oauth.jwks_url"), "{err}");
    c.jwks_url = Some("http://localhost:9000/jwks".into());
    assert!(ResourceServer::from_config(&c).is_ok());
    // A query is fine on a fetch endpoint.
    c.jwks_url = Some("https://auth.example.com/jwks?appid=mcp".into());
    assert!(ResourceServer::from_config(&c).is_ok());
}

#[test]
fn scope_map_targets_must_be_template_scopes() {
    for bad in ["*", "services:*", "admin", ""] {
        let mut c = cfg("https://api.example.com/mcp");
        c.scope_map.insert("mcp:all".into(), bad.into());
        let err = ResourceServer::with_jwks(&c, JwkSet { keys: vec![] })
            .err()
            .unwrap_or_else(|| panic!("{bad:?} was accepted"));
        assert!(err.contains("oauth.scope_map"), "{err}");
    }
}
