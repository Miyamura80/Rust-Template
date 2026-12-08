//! The authorization server's signing keys: fetched from `jwks_url` (or the
//! `jwks_uri` in its RFC 8414 / OpenID metadata), cached for
//! `jwks_cache_secs`, and refetched early when a token names an unknown `kid`
//! (key rotation), at most once per [`MIN_REFETCH`].

use jsonwebtoken::jwk::{Jwk, JwkSet, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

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
    /// Resolved `jwks_uri` once discovery succeeded.
    url: Option<String>,
}

pub(crate) struct JwksCache {
    source: Source,
    ttl: Duration,
    http: reqwest::Client,
    state: Mutex<State>,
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
        let http = reqwest::Client::builder()
            .timeout(FETCH_TIMEOUT)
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
                url: None,
            }),
        }
    }

    /// The verification key for a token header.
    pub(crate) async fn key_for(
        &self,
        kid: Option<&str>,
        alg: Algorithm,
    ) -> Result<DecodingKey, KeyError> {
        let mut st = self.state.lock().await;
        let stale = st.fetched_at.is_none_or(|t| t.elapsed() >= self.ttl);
        if stale && can_fetch(&st) {
            self.refresh(&mut st).await;
        }
        if st.set.is_none() {
            return Err(KeyError::Unavailable);
        }
        if let Some(key) = st.set.as_ref().and_then(|s| select(s, kid, alg)) {
            return key;
        }
        // Possibly a rotation: refetch, but not more often than MIN_REFETCH.
        if can_fetch(&st) {
            self.refresh(&mut st).await;
            if let Some(key) = st.set.as_ref().and_then(|s| select(s, kid, alg)) {
                return key;
            }
        }
        Err(KeyError::Unknown)
    }

    /// Refetch; on failure keep serving the previous set, if any.
    async fn refresh(&self, st: &mut State) {
        st.last_attempt = Some(Instant::now());
        match self.fetch(st).await {
            Ok(set) => {
                st.set = Some(set);
                st.fetched_at = Some(Instant::now());
            }
            Err(e) => tracing::error!(error = %e, "oauth: fetching the JWKS failed"),
        }
    }

    async fn fetch(&self, st: &mut State) -> Result<JwkSet, String> {
        let url = match (&self.source, &st.url) {
            #[cfg(test)]
            (Source::Static, _) => return st.set.clone().ok_or("no static JWKS".to_owned()),
            (Source::Url(u), _) | (Source::Discover(_), Some(u)) => u.clone(),
            (Source::Discover(issuer), None) => {
                let u = self.discover(issuer).await?;
                st.url = Some(u.clone());
                u
            }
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
                Ok(m) => return m.jwks_uri.ok_or_else(|| format!("{url} has no jwks_uri")),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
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
    use super::metadata_urls;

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
