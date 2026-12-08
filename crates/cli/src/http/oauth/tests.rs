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
            "resource": "https://api.example.com/mcp",
            "authorization_servers": ["https://auth.example.com"],
            "scopes_supported": ["services:read", "services:execute"],
            "bearer_methods_supported": ["header"],
        })
    );
    assert_eq!(
        r.metadata_paths(),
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
}
