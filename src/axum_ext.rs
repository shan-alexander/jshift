//! Optional **axum** extractors (feature `axum`).
//!
//! Map request bodies to jshift types **without** building `serde_json::Value`:
//!
//! | Type | Request | Response |
//! | --- | --- | --- |
//! | [`JshiftJson<T>`] | body → `T: JsonView` **+ retained raw bytes** | **open** `write_into` on raw (unknowns kept); schema-only if built without a body |
//! | [`JshiftDoc`] | body → [`TypedDoc`] | raw buffer as `application/json` |
//!
//! Prefer these over `axum::Json<T>` when `T` is a jshift view (sparse decode,
//! open mutate). Prefer [`JshiftDoc`] when you only need path ops on the buffer
//! without a typed view.
//!
//! # Open vs closed response ([`JshiftJson`])
//!
//! Extraction keeps the **request body**. Returning that same extractor after
//! editing `value` re-emits via [`JsonView::write_into`] on a copy of the body —
//! unknown keys are preserved (open document).
//!
//! Building a response with [`JshiftJson::new`] / [`From`] (no raw body) uses
//! [`JsonView::to_schema_bytes`] (closed card). Use that when the handler
//! invents a response that was never the request body.
//!
//! # Example
//!
//! ```ignore
//! use axum::{routing::post, Router};
//! use jshift::{JshiftJson, JsonView};
//!
//! #[derive(JsonView)]
//! struct CreateUser {
//!     #[json(path = "email")]
//!     email: String,
//! }
//!
//! // Open round-trip: return the extractor (raw retained) so extras survive.
//! async fn create(mut req: JshiftJson<CreateUser>) -> JshiftJson<CreateUser> {
//!     req.value.email = req.value.email.to_lowercase();
//!     req
//! }
//!
//! // Closed card: no request body attached.
//! async fn minted() -> JshiftJson<CreateUser> {
//!     JshiftJson::new(CreateUser { email: "a@b.c".into() })
//! }
//!
//! let app = Router::new().route("/users", post(create));
//! ```
//!
//! # Content-Type
//!
//! Accepts `application/json` and any `*/*+json` subtype (RFC 6839), compared
//! **case-insensitively**, with optional parameters (`charset=utf-8`).
//!
//! # Rejection map
//!
//! | Failure | Status |
//! | --- | --- |
//! | Missing / wrong Content-Type | **415** Unsupported Media Type |
//! | Body read error | **400** Bad Request |
//! | [`JsonView`] decode error | **422** Unprocessable Entity |
//!
//! Body size limits remain the responsibility of axum’s `DefaultBodyLimit` (or
//! your reverse proxy) — same as `axum::Json`.

use std::fmt;
use std::ops::{Deref, DerefMut};

use crate::error::Error as JshiftError;
use crate::typed_doc::TypedDoc;
use crate::view::JsonView;
use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

/// Axum extractor/response for `T: JsonView`.
///
/// # Request
///
/// Requires a JSON `Content-Type`, buffers the body, decodes with
/// [`JsonView::read_from`] (path-selective), and **retains the raw bytes** for
/// open response encoding.
///
/// # Response
///
/// | How built | Encode path |
/// | --- | --- |
/// | From extractor (has raw body) | [`JsonView::write_into`] on a clone of the body — **unknowns preserved** |
/// | [`JshiftJson::new`] / [`From`] / [`JshiftJson::closed`] | [`JsonView::to_schema_bytes`] — **schema-only card** |
///
/// # Ergonomics
///
/// * [`Deref`] / [`DerefMut`] to `T` (`req.email` works).
/// * Public field [`value`](Self::value) for explicit access.
/// * Prefer returning the **same** `JshiftJson` after edits for open round-trip.
#[derive(Debug, Clone)]
pub struct JshiftJson<T> {
    /// Typed view (schema fields).
    pub value: T,
    /// Original request body when extracted; `None` → closed schema response.
    raw: Option<Vec<u8>>,
}

impl<T> JshiftJson<T> {
    /// Wrap a value **without** a raw body (response will be schema-only).
    #[inline]
    pub const fn new(value: T) -> Self {
        Self { value, raw: None }
    }

    /// Alias of [`new`](Self::new): closed card, no open document.
    #[inline]
    pub const fn closed(value: T) -> Self {
        Self::new(value)
    }

    /// Build from a view plus optional raw body (open response if `raw` is `Some`).
    #[inline]
    pub fn from_parts(value: T, raw: Option<Vec<u8>>) -> Self {
        Self { value, raw }
    }

    /// Unwrap the typed view (drops retained body).
    #[inline]
    pub fn into_inner(self) -> T {
        self.value
    }

    /// Split into view + optional raw body.
    #[inline]
    pub fn into_parts(self) -> (T, Option<Vec<u8>>) {
        (self.value, self.raw)
    }

    /// Borrow the retained request body, if any.
    #[inline]
    pub fn raw(&self) -> Option<&[u8]> {
        self.raw.as_deref()
    }

    /// Whether a request body is retained for open response encoding.
    #[inline]
    pub fn has_raw(&self) -> bool {
        self.raw.is_some()
    }

    /// Drop the retained body so the next response uses schema-only emit.
    #[inline]
    pub fn into_closed(self) -> Self {
        Self {
            value: self.value,
            raw: None,
        }
    }

    /// Replace the typed value, keeping the same raw body (open path unchanged).
    #[inline]
    pub fn map_value<U>(self, f: impl FnOnce(T) -> U) -> JshiftJson<U> {
        JshiftJson {
            value: f(self.value),
            raw: self.raw,
        }
    }
}

impl<T: Default> Default for JshiftJson<T> {
    #[inline]
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for JshiftJson<T> {
    /// Closed wrapper (no raw body). Prefer returning an extracted `JshiftJson`
    /// when you need open unknown-field preservation on the way out.
    #[inline]
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Deref for JshiftJson<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T> DerefMut for JshiftJson<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

/// Axum extractor/response for a raw [`TypedDoc`] (owned body bytes).
///
/// Use when the handler should **path-scan and/or mutate in place** and forward
/// the buffer (unknown fields preserved) without a typed view. Prefer
/// [`JshiftJson`] when you want both a typed projection **and** open round-trip.
#[derive(Debug, Clone)]
pub struct JshiftDoc(pub TypedDoc);

impl JshiftDoc {
    /// Wrap a document.
    #[inline]
    pub fn new(doc: TypedDoc) -> Self {
        Self(doc)
    }

    /// Unwrap into [`TypedDoc`].
    #[inline]
    pub fn into_inner(self) -> TypedDoc {
        self.0
    }
}

impl From<TypedDoc> for JshiftDoc {
    #[inline]
    fn from(doc: TypedDoc) -> Self {
        Self(doc)
    }
}

impl Deref for JshiftDoc {
    type Target = TypedDoc;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for JshiftDoc {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Rejection when jshift JSON extraction fails.
#[derive(Debug)]
pub enum JshiftRejection {
    /// Missing or non-JSON `Content-Type`.
    MissingJsonContentType,
    /// Failed to buffer the request body.
    Body(String),
    /// [`JsonView::read_from`] (or related) failed.
    Decode(JshiftError),
}

impl fmt::Display for JshiftRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JshiftRejection::MissingJsonContentType => {
                f.write_str("Expected request with `Content-Type: application/json`")
            }
            JshiftRejection::Body(e) => write!(f, "Failed to read request body: {e}"),
            JshiftRejection::Decode(e) => write!(f, "Failed to decode JSON body: {e}"),
        }
    }
}

impl std::error::Error for JshiftRejection {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            JshiftRejection::Decode(e) => Some(e),
            _ => None,
        }
    }
}

impl IntoResponse for JshiftRejection {
    fn into_response(self) -> Response {
        let status = match &self {
            JshiftRejection::MissingJsonContentType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            JshiftRejection::Body(_) => StatusCode::BAD_REQUEST,
            JshiftRejection::Decode(_) => StatusCode::UNPROCESSABLE_ENTITY,
        };
        let mut body = Vec::with_capacity(64 + self.to_string().len());
        body.extend_from_slice(br#"{"error":"#);
        crate::convert::write_json_string(&mut body, &self.to_string());
        body.push(b'}');
        let mut res = (status, body).into_response();
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        res
    }
}

/// `application/json` or `*+json`, case-insensitive, parameters ignored.
#[inline]
fn json_content_type(headers: &HeaderMap) -> bool {
    let Some(ct) = headers.get(header::CONTENT_TYPE) else {
        return false;
    };
    let Ok(s) = ct.to_str() else {
        return false;
    };
    let mime = s.split(';').next().unwrap_or("").trim();
    if mime.eq_ignore_ascii_case("application/json") {
        return true;
    }
    let b = mime.as_bytes();
    b.len() >= 5 && b[b.len() - 5..].eq_ignore_ascii_case(b"+json")
}

/// Prefer reclaiming a unique `Bytes` buffer as `Vec<u8>` (no second copy).
#[inline]
fn bytes_into_vec(bytes: Bytes) -> Vec<u8> {
    Vec::from(bytes)
}

fn json_response(bytes: Vec<u8>) -> Response {
    let mut res = bytes.into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    res
}

fn encode_error_response(e: impl fmt::Display) -> Response {
    let mut body = Vec::new();
    body.extend_from_slice(br#"{"error":"#);
    crate::convert::write_json_string(&mut body, &format!("jshift response encode failed: {e}"));
    body.push(b'}');
    let mut res = (StatusCode::INTERNAL_SERVER_ERROR, body).into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    res
}

impl<S, T> FromRequest<S> for JshiftJson<T>
where
    T: JsonView,
    S: Send + Sync,
{
    type Rejection = JshiftRejection;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        if !json_content_type(req.headers()) {
            return Err(JshiftRejection::MissingJsonContentType);
        }
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| JshiftRejection::Body(e.to_string()))?;
        let raw = bytes_into_vec(bytes);
        let value = T::read_from(&raw).map_err(JshiftRejection::Decode)?;
        Ok(JshiftJson {
            value,
            raw: Some(raw),
        })
    }
}

impl<S> FromRequest<S> for JshiftDoc
where
    S: Send + Sync,
{
    type Rejection = JshiftRejection;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        if !json_content_type(req.headers()) {
            return Err(JshiftRejection::MissingJsonContentType);
        }
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| JshiftRejection::Body(e.to_string()))?;
        Ok(JshiftDoc(TypedDoc::from_vec(bytes_into_vec(bytes))))
    }
}

impl<T: JsonView> IntoResponse for JshiftJson<T> {
    fn into_response(self) -> Response {
        match self.raw {
            // Open path: patch schema fields into the original body.
            Some(mut buf) => match self.value.write_into(&mut buf) {
                Ok(()) => json_response(buf),
                Err(e) => encode_error_response(e),
            },
            // Closed path: no request body attached.
            None => match self.value.to_schema_bytes() {
                Ok(bytes) => json_response(bytes),
                Err(e) => encode_error_response(e),
            },
        }
    }
}

impl IntoResponse for JshiftDoc {
    fn into_response(self) -> Response {
        json_response(self.0.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{find_value, parse_path, FromJsonSlice, ProjectPlan, ToJsonBytes};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct IdOnly {
        id: u64,
    }

    impl JsonView for IdOnly {
        fn read_from(json: &[u8]) -> Result<Self, crate::Error> {
            let slice = find_value(json, &parse_path("id"))?;
            Ok(Self {
                id: u64::from_json_slice(slice).ok_or(crate::Error::TypeMismatch {
                    expected: "u64",
                    found: "bad",
                })?,
            })
        }
        fn write_into(&self, json: &mut Vec<u8>) -> Result<(), crate::Error> {
            crate::upsert_at_path(json, &parse_path("id"), &self.id.to_json_bytes())
        }
        fn project_plan() -> ProjectPlan {
            ProjectPlan::from_paths(&["id"]).unwrap()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn jshift_json_open_response_preserves_unknowns() {
        // Return the same extractor so raw body is kept → open write_into.
        async fn handler(mut req: JshiftJson<IdOnly>) -> JshiftJson<IdOnly> {
            req.value.id += 1;
            req
        }

        let app = axum::Router::new().route("/", axum::routing::post(handler));
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .body(Body::from(r#"{"id":7,"noise":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let s = std::str::from_utf8(&body).unwrap();
        assert!(s.contains("\"id\":8"), "{s}");
        assert!(s.contains("\"noise\""), "unknowns must survive open response: {s}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn jshift_json_closed_response_is_schema_only() {
        async fn handler(req: JshiftJson<IdOnly>) -> JshiftJson<IdOnly> {
            // Drop raw → schema-only emit
            JshiftJson::closed(IdOnly {
                id: req.value.id + 1,
            })
        }

        let app = axum::Router::new().route("/", axum::routing::post(handler));
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"id":7,"noise":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let s = std::str::from_utf8(&body).unwrap();
        assert!(s.contains("\"id\":8"));
        assert!(!s.contains("noise"), "closed must drop unknowns: {s}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn accepts_json_suffix_and_case() {
        async fn handler(req: JshiftJson<IdOnly>) -> JshiftJson<IdOnly> {
            req
        }
        let app = axum::Router::new().route("/", axum::routing::post(handler));
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "Application/vnd.api+JSON")
                    .body(Body::from(r#"{"id":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_non_json_content_type() {
        async fn handler(req: JshiftJson<IdOnly>) -> JshiftJson<IdOnly> {
            req
        }
        let app = axum::Router::new().route("/", axum::routing::post(handler));
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from(r#"{"id":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert!(body.starts_with(b"{\"error\":"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn decode_error_is_422() {
        async fn handler(req: JshiftJson<IdOnly>) -> JshiftJson<IdOnly> {
            req
        }
        let app = axum::Router::new().route("/", axum::routing::post(handler));
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"nope":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn jshift_doc_preserves_unknowns() {
        async fn handler(JshiftDoc(mut doc): JshiftDoc) -> JshiftDoc {
            let _ = doc.mutate().upsert("seen", &true);
            JshiftDoc(doc)
        }
        let app = axum::Router::new().route("/", axum::routing::post(handler));
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"keep":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let s = std::str::from_utf8(&body).unwrap();
        assert!(s.contains("\"keep\""));
        assert!(s.contains("\"seen\""));
    }

    #[test]
    fn content_type_helpers() {
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("APPLICATION/JSON"),
        );
        assert!(json_content_type(&h));
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.api+json"),
        );
        assert!(json_content_type(&h));
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/json"));
        assert!(!json_content_type(&h));
    }
}
