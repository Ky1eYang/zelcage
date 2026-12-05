//! Authentication middleware: Bearer Token (Dashboard/WS/MCP) + optional
//! `OAuth2` JWT validation & RFC 9728 metadata for `/mcp`.

use std::fmt::Write as _;
use std::io::Read as _;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::{Deserialize, Serialize};

/// Shared secret. `Debug` is redacted so the token never reaches logs.
#[derive(Clone)]
pub struct BearerToken(Arc<str>);

impl std::fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BearerToken(<redacted>)")
    }
}

impl BearerToken {
    pub fn new(token: impl Into<Arc<str>>) -> Self {
        Self(token.into())
    }

    /// Constant-time comparison (length is not secret).
    pub fn verify(&self, candidate: &str) -> bool {
        let a = self.0.as_bytes();
        let b = candidate.as_bytes();
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// Generates a 128-bit cryptographically random token (32 lowercase hex chars) from `/dev/urandom`.
pub fn generate_random_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(&mut bytes)?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

/// Extracts `Authorization: Bearer <token>`.
pub fn bearer_from_header(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Extracts a token for WebSocket upgrades either from `Authorization: Bearer`
/// or from `Sec-WebSocket-Protocol: zelcage.v1, bearer.<token>` (never URL query).
pub fn ws_token_from_headers(headers: &HeaderMap) -> Option<&str> {
    if let Some(tok) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(bearer_from_header)
    {
        return Some(tok);
    }
    headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(',')
                .map(str::trim)
                .find_map(|p| p.strip_prefix("bearer."))
        })
}

pub async fn require_bearer(
    State(token): State<Option<BearerToken>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(token) = token else {
        return next.run(req).await;
    };
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(bearer_from_header)
        .is_some_and(|t| token.verify(t));
    if ok {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "unauthorized",
        )
            .into_response()
    }
}

pub async fn require_ws_bearer(
    State(token): State<Option<BearerToken>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(token) = token else {
        return next.run(req).await;
    };
    let ok = ws_token_from_headers(req.headers()).is_some_and(|t| token.verify(t));
    if ok {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "unauthorized",
        )
            .into_response()
    }
}

/// `OAuth2` configuration for `/mcp` and `/.well-known/oauth-protected-resource`.
#[derive(Clone)]
pub struct OAuth2Config {
    pub resource_url: String,
    pub issuer: String,
    pub audience: String,
    pub decoding_key: DecodingKey,
    pub algorithm: Algorithm,
    pub leeway_secs: u64,
    pub scopes_supported: Vec<String>,
}

impl std::fmt::Debug for OAuth2Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2Config")
            .field("resource_url", &self.resource_url)
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct OAuth2Validator {
    config: OAuth2Config,
    validation: Validation,
}

#[derive(Debug, Deserialize)]
struct JwtClaims {
    #[allow(dead_code)]
    sub: Option<String>,
    #[allow(dead_code)]
    exp: Option<u64>,
}

impl OAuth2Validator {
    pub fn new(config: OAuth2Config) -> Self {
        let _ = jsonwebtoken::crypto::rust_crypto::DEFAULT_PROVIDER.install_default();
        let mut validation = Validation::new(config.algorithm);
        validation.leeway = config.leeway_secs;
        validation.validate_exp = true;
        validation.set_issuer(std::slice::from_ref(&config.issuer));
        validation.set_audience(std::slice::from_ref(&config.audience));
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        Self { config, validation }
    }

    pub fn verify_jwt(&self, token: &str) -> bool {
        decode::<JwtClaims>(token, &self.config.decoding_key, &self.validation).is_ok()
    }

    pub fn metadata(&self) -> ProtectedResourceMetadata {
        let scopes = if self.config.scopes_supported.is_empty() {
            vec!["mcp:tools".to_owned()]
        } else {
            self.config.scopes_supported.clone()
        };
        ProtectedResourceMetadata {
            resource: self.config.resource_url.clone(),
            authorization_servers: vec![self.config.issuer.clone()],
            scopes_supported: scopes,
            bearer_methods_supported: vec!["header".to_owned()],
        }
    }
}

/// RFC 9728 OAuth 2.0 Protected Resource Metadata (required by MCP `OAuth2` spec).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    pub resource: String,
    pub authorization_servers: Vec<String>,
    pub scopes_supported: Vec<String>,
    pub bearer_methods_supported: Vec<String>,
}

/// Auth policy for `/mcp`.
#[derive(Debug, Clone)]
pub enum McpAuth {
    None,
    Bearer(BearerToken),
    OAuth2(Arc<OAuth2Validator>),
}

impl McpAuth {
    pub fn verify(&self, token: &str) -> bool {
        match self {
            Self::None => true,
            Self::Bearer(b) => b.verify(token),
            Self::OAuth2(v) => v.verify_jwt(token),
        }
    }

    pub fn oauth2_metadata(&self) -> Option<ProtectedResourceMetadata> {
        match self {
            Self::None | Self::Bearer(_) => None,
            Self::OAuth2(v) => Some(v.metadata()),
        }
    }
}

pub async fn oauth_protected_resource(State(auth): State<McpAuth>) -> Response {
    match auth.oauth2_metadata() {
        Some(meta) => (StatusCode::OK, Json(meta)).into_response(),
        None => (StatusCode::NOT_FOUND, "oauth2 not enabled").into_response(),
    }
}

pub async fn require_mcp_auth(State(auth): State<McpAuth>, req: Request, next: Next) -> Response {
    if matches!(auth, McpAuth::None) {
        return next.run(req).await;
    }
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(bearer_from_header)
        .is_some_and(|t| auth.verify(t));
    if ok {
        next.run(req).await
    } else {
        let challenge = match &auth {
            McpAuth::None | McpAuth::Bearer(_) => "Bearer".to_owned(),
            McpAuth::OAuth2(v) => format!(
                "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
                v.config.resource_url.trim_end_matches('/')
            ),
        };
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
            "unauthorized",
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_and_parse() {
        let t = BearerToken::new("s3cret");
        assert!(t.verify("s3cret"));
        assert!(!t.verify("s3cres"));
        assert!(!t.verify("s3cret!"));
        assert_eq!(bearer_from_header("Bearer abc"), Some("abc"));
        assert_eq!(bearer_from_header("bearer  abc "), Some("abc"));
        assert_eq!(bearer_from_header("Basic abc"), None);
        assert_eq!(format!("{t:?}"), "BearerToken(<redacted>)");
    }

    #[test]
    fn ws_subprotocol_token_extraction() {
        let mut h = HeaderMap::new();
        h.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            "zelcage.v1, bearer.my-token-123".parse().unwrap(),
        );
        assert_eq!(ws_token_from_headers(&h), Some("my-token-123"));
    }

    #[test]
    fn random_token_is_32_lowercase_hex_and_unique() {
        let a = generate_random_token().unwrap();
        let b = generate_random_token().unwrap();
        assert_eq!(a.len(), 32);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        assert_ne!(a, b);
    }
}
