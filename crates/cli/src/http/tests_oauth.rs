//! OAuth resource-server mode over the real router, with an ES256 key pair
//! minted per test and an in-test JWKS (no network). Without the `mcp`
//! feature only the metadata tests run and the token helpers sit idle.
#![cfg_attr(not(feature = "mcp"), allow(dead_code, unused_imports))]

use super::*;
use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use engine::auth::{ApiKeyStore, NewKey};
use engine::{AppContext, CommandRegistry, Db};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::{json, Value};
use tower::ServiceExt;

const ISS: &str = "https://auth.test";
const RESOURCE: &str = "https://api.test/mcp";
const METADATA: &str = "https://api.test/.well-known/oauth-protected-resource/mcp";

/// An ES256 signing key and its public JWK.
struct Signer {
    key: EncodingKey,
    jwk: Value,
}

fn signer(kid: &str) -> Signer {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    // Uncompressed SEC1 point: 0x04 || x || y.
    let point = pair.public_key().as_ref();
    Signer {
        key: EncodingKey::from_ec_der(pkcs8.as_ref()),
        jwk: json!({
            "kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": kid,
            "x": B64.encode(&point[1..33]), "y": B64.encode(&point[33..65]),
        }),
    }
}

fn now() -> i64 {
    jsonwebtoken::get_current_timestamp() as i64
}

impl Signer {
    fn token(&self, kid: &str, claims: Value) -> String {
        let mut h = Header::new(Algorithm::ES256);
        h.kid = Some(kid.into());
        encode(&h, &claims, &self.key).unwrap()
    }
}

fn claims(scope: &str) -> Value {
    json!({ "iss": ISS, "aud": RESOURCE, "sub": "user-1", "exp": now() + 300, "scope": scope })
}

struct Fixture {
    app: Router,
    signer: Signer,
    api_key: String,
}

async fn fixture_with(tweak: impl FnOnce(&mut app_config::OAuthConfig)) -> Fixture {
    let db = Db::in_memory().await.unwrap();
    let (api_key, _) = ApiKeyStore::new(&db)
        .create(NewKey {
            user_id: "alice",
            name: "t",
            scopes: None,
            expires_in_days: None,
        })
        .await
        .unwrap();
    let signer = signer("k1");
    let jwks = serde_json::from_value(json!({ "keys": [signer.jwk.clone()] })).unwrap();
    let mut cfg = app_config::OAuthConfig {
        enabled: true,
        issuer: ISS.into(),
        resource: RESOURCE.into(),
        ..app_config::OAuthConfig::default()
    };
    tweak(&mut cfg);
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default().with_db(db)),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: true,
        },
        &ServeSettings::default().with_oauth(&cfg, jwks),
    );
    Fixture {
        app,
        signer,
        api_key,
    }
}

async fn fixture() -> Fixture {
    fixture_with(|_| {}).await
}

async fn body_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    if let Ok(v) = serde_json::from_str(&text) {
        return v;
    }
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .find_map(|d| serde_json::from_str(d.trim()).ok())
        .unwrap_or_else(|| panic!("no JSON in body: {text}"))
}

fn www_auth(resp: &Response) -> String {
    resp.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_owned()
}

fn get(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).unwrap()
}

#[test]
fn oauth_needs_auth_on() {
    let mut cfg = app_config::get_config().clone();
    cfg.auth.enabled = Some(false);
    cfg.oauth = app_config::OAuthConfig {
        enabled: true,
        issuer: ISS.into(),
        resource: RESOURCE.into(),
        ..app_config::OAuthConfig::default()
    };
    let err = ServeSettings::from_config(&cfg).err().unwrap();
    assert!(err.contains("auth.enabled"), "{err}");
    cfg.oauth.resource = String::new();
    cfg.auth.enabled = Some(true);
    let err = ServeSettings::from_config(&cfg).err().unwrap();
    assert!(err.contains("oauth.resource"), "{err}");
}

#[tokio::test]
async fn metadata_is_served_at_both_well_known_uris() {
    let f = fixture().await;
    for uri in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
    ] {
        let resp = f.app.clone().oneshot(get(uri)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json"));
        let doc = body_json(resp).await;
        assert_eq!(doc["resource"], RESOURCE);
        assert_eq!(doc["authorization_servers"], json!([ISS]));
        assert_eq!(
            doc["scopes_supported"],
            json!(["services:read", "services:execute"])
        );
        assert_eq!(doc["bearer_methods_supported"], json!(["header"]));
    }
}

#[tokio::test]
async fn metadata_is_absent_when_oauth_is_off() {
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default()),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &ServeSettings::default(),
    );
    let resp = app
        .oneshot(get("/.well-known/oauth-protected-resource/mcp"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[cfg(feature = "mcp")]
mod mcp {
    use super::*;

    fn call(token: Option<&str>, method: &str, params: Value) -> Request<Body> {
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" },
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let mut b = Request::post("/mcp")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method);
        if let Some(name) = params_name(&body) {
            b = b.header("mcp-name", name);
        }
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        b.body(Body::from(body.to_string())).unwrap()
    }

    fn params_name(body: &Value) -> Option<String> {
        body["params"]["name"].as_str().map(str::to_owned)
    }

    fn tool(token: &str, name: &str, args: Value) -> Request<Body> {
        call(
            Some(token),
            "tools/call",
            json!({ "name": name, "arguments": args }),
        )
    }

    #[tokio::test]
    async fn no_token_is_401_with_the_resource_metadata_challenge() {
        let f = fixture().await;
        let resp = f
            .app
            .oneshot(call(None, "tools/list", json!({})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            www_auth(&resp),
            format!("Bearer resource_metadata=\"{METADATA}\", scope=\"services:read\"")
        );
    }

    #[tokio::test]
    async fn a_valid_token_can_create_and_list_its_notes() {
        let f = fixture().await;
        let t = f
            .signer
            .token("k1", claims("services:read services:execute"));
        let created = f
            .app
            .clone()
            .oneshot(tool(&t, "note_create", json!({"body": "via oauth"})))
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        assert_eq!(body_json(created).await["result"]["isError"], false);
        let listed = body_json(
            f.app
                .oneshot(tool(&t, "note_list", json!({})))
                .await
                .unwrap(),
        )
        .await;
        let notes = listed["result"]["structuredContent"]["notes"]
            .as_array()
            .unwrap();
        assert_eq!(notes.len(), 1, "{listed}");
    }

    #[tokio::test]
    async fn an_empty_x_api_key_does_not_hide_the_bearer_token() {
        let f = fixture().await;
        let t = f.signer.token("k1", claims("services:read"));
        let mut req = call(Some(&t), "tools/list", json!({}));
        req.headers_mut()
            .insert("x-api-key", axum::http::HeaderValue::from_static(""));
        let resp = f.app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    async fn assert_invalid(f: &Fixture, token: &str, why: &str) {
        let resp = f
            .app
            .clone()
            .oneshot(call(Some(token), "tools/list", json!({})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{why}");
        let h = www_auth(&resp);
        assert!(h.contains("error=\"invalid_token\""), "{why}: {h}");
        assert!(
            h.contains(&format!("resource_metadata=\"{METADATA}\"")),
            "{h}"
        );
        assert!(h.contains(why), "{why}: {h}");
    }

    #[tokio::test]
    async fn bad_tokens_are_401_invalid_token() {
        let f = fixture().await;
        let mut c = claims("services:read");
        c["aud"] = json!("https://other.test/mcp");
        assert_invalid(&f, &f.signer.token("k1", c), "audience").await;

        let mut c = claims("services:read");
        c["exp"] = json!(now() - 3600);
        assert_invalid(&f, &f.signer.token("k1", c), "expired").await;

        let mut c = claims("services:read");
        c["iss"] = json!("https://evil.test");
        assert_invalid(&f, &f.signer.token("k1", c), "issuer").await;

        // Signed by a key the JWKS does not hold, under a known and an unknown kid.
        let other = signer("k1");
        assert_invalid(&f, &other.token("k1", claims("services:read")), "signature").await;
        assert_invalid(
            &f,
            &other.token("k9", claims("services:read")),
            "unknown signing key",
        )
        .await;

        // Symmetric algorithms are never accepted.
        let hs = encode(
            &Header::new(Algorithm::HS256),
            &claims("services:read"),
            &EncodingKey::from_secret(b"0123456789abcdef0123456789abcdef").unwrap(),
        )
        .unwrap();
        assert_invalid(&f, &hs, "algorithm").await;
        assert_invalid(&f, "not.a.jwt", "malformed").await;
        let mut c = claims("services:read");
        c["sub"] = json!(" ");
        assert_invalid(&f, &f.signer.token("k1", c), "no subject").await;
    }

    #[tokio::test]
    async fn missing_scope_is_403_insufficient_scope() {
        let f = fixture().await;
        let read_only = f.signer.token("k1", claims("services:read"));
        let resp = f
            .app
            .clone()
            .oneshot(tool(&read_only, "note_create", json!({"body": "x"})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let h = www_auth(&resp);
        assert!(
            h.starts_with("Bearer error=\"insufficient_scope\", scope=\"services:execute\""),
            "{h}"
        );
        assert!(
            h.contains(&format!("resource_metadata=\"{METADATA}\"")),
            "{h}"
        );
        assert_eq!(body_json(resp).await["error"]["code"], "PERMISSION_DENIED");

        // Reads still work with the read scope.
        let ok = f
            .app
            .clone()
            .oneshot(tool(&read_only, "note_list", json!({})))
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);

        // No recognised scope at all: even listing tools needs services:read.
        let none = f.signer.token("k1", claims("openid profile"));
        let resp = f
            .app
            .oneshot(call(Some(&none), "tools/list", json!({})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert!(www_auth(&resp).contains("scope=\"services:read\""));
    }

    #[tokio::test]
    async fn api_keys_keep_working_unless_turned_off() {
        let f = fixture().await;
        let resp = f
            .app
            .oneshot(tool(&f.api_key, "note_list", json!({})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let f = fixture_with(|c| c.allow_sk_keys = false).await;
        let resp = f
            .app
            .oneshot(tool(&f.api_key, "note_list", json!({})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(www_auth(&resp).contains("error=\"invalid_token\""));
    }

    #[tokio::test]
    async fn rest_api_stays_on_api_keys() {
        let f = fixture().await;
        let t = f.signer.token("k1", claims("services:read"));
        let r = Request::get("/api/v1/commands")
            .header("authorization", format!("Bearer {t}"))
            .body(Body::empty())
            .unwrap();
        let resp = f.app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(www_auth(&resp), "Bearer");
        let r = Request::get("/api/v1/commands")
            .header("x-api-key", &f.api_key)
            .body(Body::empty())
            .unwrap();
        assert_eq!(f.app.oneshot(r).await.unwrap().status(), StatusCode::OK);
    }
}
