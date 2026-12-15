//! The authorization server's signing keys: fetched from `jwks_url` (or the
//! `jwks_uri` in its RFC 8414 / OpenID metadata), cached for
//! `jwks_cache_secs`, and refetched early when a token names an unknown `kid`
//! (key rotation), at most once per [`MIN_REFETCH`].

use jsonwebtoken::jwk::{
    AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyAlgorithm, PublicKeyUse,
};
use jsonwebtoken::{Algorithm, DecodingKey};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Floor between two fetches, so tokens with random `kid`s cannot turn the
/// server into a JWKS hammer.
const MIN_REFETCH: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Why no key could be produced.
#[derive(Debug)]
pub(crate) enum KeyError {
    /// The token names no key we have (an attacker, or a rotation we have not
    /// seen yet and may not refetch for).
    Unknown,
    /// The JWKS could not be fetched at all (the detail is logged).
    Unavailable,
}

enum Source {
    Url(String),
    /// Find `jwks_uri` in the issuer's metadata on first use.
    Discover(String),
    #[cfg(test)]
    Static,
}

struct State {
    set: Option<JwkSet>,
    fetched_at: Option<Instant>,
    /// Last fetch attempt, successful or not (the [`MIN_REFETCH`] clock).
    last_attempt: Option<Instant>,
}

pub(crate) struct JwksCache {
    source: Source,
    ttl: Duration,
    http: reqwest::Client,
    /// Short critical sections only; never held across a fetch.
    state: Mutex<State>,
    /// Single flight: one task fetches while the others keep reading `state`.
    fetching: tokio::sync::Mutex<()>,
}

impl JwksCache {
    pub(crate) fn new(jwks_url: Option<&str>, issuer: &str, ttl: Duration) -> Self {
        let source = match jwks_url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => Source::Url(u.to_owned()),
            None => Source::Discover(issuer.to_owned()),
        };
        Self::build(source, ttl, None)
    }

    #[cfg(test)]
    pub(crate) fn fixed(set: JwkSet) -> Self {
        Self::build(Source::Static, Duration::MAX, Some(set))
    }

    fn build(source: Source, ttl: Duration, set: Option<JwkSet>) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        // Signing keys are trusted, so never follow a redirect off TLS.
        let policy = reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 {
                a.error("too many redirects")
            } else if secure(a.url()) {
                a.follow()
            } else {
                a.error("redirect to a non-https URL")
            }
        });
        let http = reqwest::Client::builder()
            .timeout(FETCH_TIMEOUT)
            .redirect(policy)
            .build()
            .unwrap_or_default();
        Self {
            source,
            ttl,
            http,
            state: Mutex::new(State {
                fetched_at: set.as_ref().map(|_| Instant::now()),
                last_attempt: None,
                set,
            }),
            fetching: tokio::sync::Mutex::new(()),
        }
    }

    /// The verification key for a token header. A fresh cached key is
    /// returned without waiting on any fetch in progress.
    pub(crate) async fn key_for(
        &self,
        kid: Option<&str>,
        alg: Algorithm,
    ) -> Result<DecodingKey, KeyError> {
        if let Some(found) = self.cached(kid, alg, true) {
            return found;
        }
        let _flight = self.fetching.lock().await;
        // Another task may have refreshed while we waited.
        if let Some(found) = self.cached(kid, alg, true) {
            return found;
        }
        let (stale, missing, may_fetch) = {
            let st = self.lock();
            let stale = st.fetched_at.is_none_or(|t| t.elapsed() >= self.ttl);
            let missing = st.set.as_ref().and_then(|s| select(s, kid, alg)).is_none();
            (stale, missing, can_fetch(&st))
        };
        // Stale, or possibly a rotation: refetch, at most once per MIN_REFETCH.
        if (stale || missing) && may_fetch {
            self.refresh().await;
        }
        if let Some(found) = self.cached(kid, alg, false) {
            return found;
        }
        if self.lock().set.is_none() {
            return Err(KeyError::Unavailable);
        }
        Err(KeyError::Unknown)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A poisoned lock only means a panic mid-update; the state is valid.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The key from the cached set; with `fresh_only`, only while the set is
    /// within its TTL.
    fn cached(
        &self,
        kid: Option<&str>,
        alg: Algorithm,
        fresh_only: bool,
    ) -> Option<Result<DecodingKey, KeyError>> {
        let st = self.lock();
        if fresh_only && st.fetched_at.is_none_or(|t| t.elapsed() >= self.ttl) {
            return None;
        }
        st.set.as_ref().and_then(|s| select(s, kid, alg))
    }

    /// Refetch with no state lock held; on failure keep the previous set.
    async fn refresh(&self) {
        self.lock().last_attempt = Some(Instant::now());
        #[cfg(test)]
        let current = self.lock().set.clone();
        #[cfg(not(test))]
        let current = None;
        match self.fetch(current).await {
            Ok(set) => {
                let mut st = self.lock();
                st.set = Some(set);
                st.fetched_at = Some(Instant::now());
            }
            Err(e) => tracing::error!(error = %e, "oauth: fetching the JWKS failed"),
        }
    }

    /// A discovered `jwks_uri` is looked up again on every fetch (at most
    /// once per TTL or [`MIN_REFETCH`]), so an issuer that moves its keys is
    /// followed without a restart.
    #[cfg_attr(not(test), allow(unused_variables))]
    async fn fetch(&self, current: Option<JwkSet>) -> Result<JwkSet, String> {
        let url = match &self.source {
            #[cfg(test)]
            Source::Static => return current.ok_or("no static JWKS".to_owned()),
            Source::Url(u) => u.clone(),
            Source::Discover(issuer) => self.discover(issuer).await?,
        };
        self.get_json::<JwkSet>(&url).await
    }

    /// `jwks_uri` from the issuer's metadata, trying the RFC 8414 and OpenID
    /// well-known locations in the order the MCP spec gives clients. The
    /// document's `issuer` must equal ours (RFC 8414 section 3.3).
    async fn discover(&self, issuer: &str) -> Result<String, String> {
        #[derive(serde::Deserialize)]
        struct Meta {
            issuer: String,
            jwks_uri: Option<String>,
        }
        let mut last = String::from("no metadata location");
        for url in metadata_urls(issuer) {
            match self.get_json::<Meta>(&url).await {
                Ok(m) if m.issuer != issuer => {
                    return Err(format!("{url} names issuer {:?}", m.issuer));
                }
                // RFC 8414 lets a document omit jwks_uri; try the next one.
                Ok(Meta { jwks_uri: None, .. }) => last = format!("{url} has no jwks_uri"),
                Ok(Meta {
                    jwks_uri: Some(u), ..
                }) => return Ok(u),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        let parsed = reqwest::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
        if !secure(&parsed) {
            return Err(format!("{url}: signing keys are only fetched over https"));
        }
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("GET {url}: HTTP {}", resp.status()));
        }
        resp.json::<T>()
            .await
            .map_err(|e| format!("GET {url}: bad JSON: {e}"))
    }
}

/// Startup check for a configured `jwks_url`: a fetch endpoint, so a query
/// is fine, but the transport rule of [`secure`] applies.
pub(crate) fn check_fetch_url(key: &str, value: &str) -> Result<(), String> {
    match reqwest::Url::parse(value) {
        Ok(u) if secure(&u) => Ok(()),
        Ok(_) => Err(format!(
            "{key} must be an https URL (http only for localhost) (got {value:?})"
        )),
        Err(e) => Err(format!("{key} is not a URL: {e} (got {value:?})")),
    }
}

/// https, or plain http to a loopback host (local dev and tests).
fn secure(url: &reqwest::Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        ),
        _ => false,
    }
}

fn can_fetch(st: &State) -> bool {
    st.last_attempt.is_none_or(|t| t.elapsed() >= MIN_REFETCH)
}

/// RFC 8414 section 3.1 path insertion, then the OpenID variants.
pub(crate) fn metadata_urls(issuer: &str) -> Vec<String> {
    let issuer = issuer.trim_end_matches('/');
    let (origin, path) = match issuer.find("://").map(|i| i + 3) {
        Some(start) => match issuer[start..].find('/') {
            Some(slash) => issuer.split_at(start + slash),
            None => (issuer, ""),
        },
        None => (issuer, ""),
    };
    let mut urls = vec![
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{origin}/.well-known/openid-configuration{path}"),
    ];
    if !path.is_empty() {
        urls.push(format!("{issuer}/.well-known/openid-configuration"));
    }
    urls
}

/// Pick the signing key for `alg`: by `kid` when the token names one, else
/// the only compatible key. Keys marked for encryption, or for another
/// algorithm, never verify a signature.
fn select(
    set: &JwkSet,
    kid: Option<&str>,
    alg: Algorithm,
) -> Option<Result<DecodingKey, KeyError>> {
    let fits = |k: &&Jwk| {
        !matches!(k.common.public_key_use, Some(PublicKeyUse::Encryption))
            && key_type_matches(&k.algorithm, alg)
            && k.common
                .key_algorithm
                .is_none_or(|ka| key_alg_matches(ka, alg))
    };
    let jwk = match kid {
        Some(kid) => set.find(kid).filter(fits)?,
        None => {
            let mut it = set.keys.iter().filter(fits);
            let only = it.next()?;
            if it.next().is_some() {
                return None;
            }
            only
        }
    };
    Some(DecodingKey::from_jwk(jwk).map_err(|_| KeyError::Unknown))
}

/// Whether a key of this type (and curve) can verify `alg` at all, so a
/// `kid`-less token is not refused as ambiguous over keys that never fit.
fn key_type_matches(params: &AlgorithmParameters, alg: Algorithm) -> bool {
    use Algorithm as A;
    match params {
        AlgorithmParameters::RSA(_) => matches!(
            alg,
            A::RS256 | A::RS384 | A::RS512 | A::PS256 | A::PS384 | A::PS512
        ),
        AlgorithmParameters::EllipticCurve(p) => matches!(
            (&p.curve, alg),
            (EllipticCurve::P256, A::ES256) | (EllipticCurve::P384, A::ES384)
        ),
        AlgorithmParameters::OctetKeyPair(p) => {
            matches!((&p.curve, alg), (EllipticCurve::Ed25519, A::EdDSA))
        }
        _ => false,
    }
}

fn key_alg_matches(ka: KeyAlgorithm, alg: Algorithm) -> bool {
    matches!(
        (ka, alg),
        (KeyAlgorithm::RS256, Algorithm::RS256)
            | (KeyAlgorithm::RS384, Algorithm::RS384)
            | (KeyAlgorithm::RS512, Algorithm::RS512)
            | (KeyAlgorithm::PS256, Algorithm::PS256)
            | (KeyAlgorithm::PS384, Algorithm::PS384)
            | (KeyAlgorithm::PS512, Algorithm::PS512)
            | (KeyAlgorithm::ES256, Algorithm::ES256)
            | (KeyAlgorithm::ES384, Algorithm::ES384)
            | (KeyAlgorithm::EdDSA, Algorithm::EdDSA)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwk(json: serde_json::Value) -> Jwk {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn a_kidless_token_skips_keys_of_another_type() {
        let rsa = jwk(serde_json::json!({
            "kty": "RSA", "use": "sig",
            "n": "sXchDaQebHnPiGvyDOAT4saGEUetSyo9MKLOoWFsueri23bOdgWp4Dy1WlUzewbgBHod5pcM9H95GQRV3JDXboIRROSBigeC5yjU1hGzHHyXss8UDprecbAYxknTcQkhslANGRUZmdTOQ5qTRsLAt6BTYuyvVRdhS8exSZEy_c4gs_7svlJJQ4H9_NxsiIoLwAEk7-Q3UXERGYw_75IDrGA84-lA_-Ct4eTlXHBIY2EaV7t7LjJaynVJCpkv4LKjTTAumiGUIuQhrNhZLuF_RJLqHpM2kgWFLU7-VTdL1VbC2tejvcI2BlMkEpk1BzBZI0KQB0GaDWFLN-aEAw3vRw",
            "e": "AQAB"
        }));
        let ec = jwk(serde_json::json!({
            "kty": "EC", "crv": "P-256", "use": "sig",
            "x": "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
            "y": "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"
        }));
        let set = JwkSet {
            keys: vec![rsa, ec],
        };
        assert!(matches!(select(&set, None, Algorithm::ES256), Some(Ok(_))));
        assert!(matches!(select(&set, None, Algorithm::RS256), Some(Ok(_))));
        assert!(select(&set, None, Algorithm::ES384).is_none());
    }

    #[tokio::test]
    async fn discovery_moves_on_when_a_document_has_no_jwks_uri() {
        use axum::{routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let (i1, i2) = (issuer.clone(), issuer.clone());
        let app = Router::new()
            .route(
                "/.well-known/oauth-authorization-server",
                get(move || async move { Json(serde_json::json!({ "issuer": i1 })) }),
            )
            .route(
                "/.well-known/openid-configuration",
                get(move || async move {
                    Json(serde_json::json!({ "issuer": i2, "jwks_uri": format!("{i2}/keys") }))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cache = JwksCache::new(None, &issuer, Duration::from_secs(60));
        assert_eq!(
            cache.discover(&issuer).await.unwrap(),
            format!("{issuer}/keys")
        );
    }

    #[test]
    fn only_tls_or_loopback_urls_are_fetched() {
        let ok = |u: &str| secure(&reqwest::Url::parse(u).unwrap());
        assert!(ok("https://auth.example.com/jwks"));
        assert!(ok("http://localhost:8080/jwks"));
        assert!(ok("http://127.0.0.1/jwks"));
        assert!(!ok("http://auth.example.com/jwks"));
        assert!(!ok("file:///etc/jwks.json"));
    }

    #[test]
    fn metadata_locations_follow_rfc8414_path_insertion() {
        assert_eq!(
            metadata_urls("https://auth.example.com"),
            vec![
                "https://auth.example.com/.well-known/oauth-authorization-server",
                "https://auth.example.com/.well-known/openid-configuration",
            ]
        );
        assert_eq!(
            metadata_urls("https://auth.example.com/tenant1"),
            vec![
                "https://auth.example.com/.well-known/oauth-authorization-server/tenant1",
                "https://auth.example.com/.well-known/openid-configuration/tenant1",
                "https://auth.example.com/tenant1/.well-known/openid-configuration",
            ]
        );
    }
}
